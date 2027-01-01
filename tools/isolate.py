"""Run one static Linux/arm64 executable under terra in a disposable offline VM."""
import argparse
import hmac
import json
import os
from pathlib import Path
import platform
import plistlib
import secrets
import selectors
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import time

REPO = Path(__file__).resolve().parents[1]
KERNEL = Path('/Applications/Docker.app/Contents/Resources/linuxkit/kernel')
TARGET = Path(os.environ.get('CARGO_TARGET_DIR', REPO / 'target')).resolve()
TERRA = TARGET / 'aarch64-unknown-linux-musl/debug/terra'
# Includes boot messages and the signed JSON (up to six bytes per escaped byte).
MAX_CONSOLE_BYTES = 64 * 1024
OUT_BYTES = 1024 * 1024
PROFILE = {
    'access': {'execute': ['/bin'], 'write': ['/out']},
    'limits': {'cpu_quota_us': 100000, 'memory_bytes': 268435456, 'pids': 64},
}


def build(directory, env):
    # vm.swift boots /bin/sh as PID 1. Install a fixed supervisor there, not a shell.
    guest = dict(env, GOOS='linux', GOARCH='arm64', CGO_ENABLED='0',
                 GOTOOLCHAIN='local', GOPROXY='off', GOWORK='off')
    subprocess.run(['go', 'build', '-buildvcs=false', '-trimpath', '-o', 'init',
                    Path(__file__).with_name('isolate-init.go').resolve()],
                   cwd=directory, check=True, env=guest, timeout=90)
    (directory / 'vm.plist').write_bytes(plistlib.dumps({'com.apple.security.virtualization': True}))
    subprocess.run(['swiftc', REPO / 'tests/vm.swift', '-module-cache-path', 'modules', '-o', 'vm'],
                   cwd=directory, env=env, check=True, timeout=90)
    subprocess.run(['codesign', '-s', '-', '-f', '--entitlements', 'vm.plist', 'vm'],
                   cwd=directory, env=env, check=True, timeout=30)


def stage(directory, env, app, args, key, *, timeout_ms=None, out_bytes=OUT_BYTES):
    root = directory / 'iso'
    for name in ('bin', 'dev', 'run', 'sys', 'proc'):
        (root / name).mkdir(parents=True)
    # Never archive the host path itself, its attributes or adjacent files.
    if not stat.S_ISREG(app.lstat().st_mode):
        raise ValueError('expected a regular executable, not a link or device')
    with os.fdopen(os.open(app, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), 'rb') as src:
        info = os.fstat(src.fileno())
        if not stat.S_ISREG(info.st_mode) or info.st_size > 64 * 1024 * 1024:
            raise ValueError('expected a regular executable of at most 64 MiB')
        header = src.read(20)
        if not header.startswith(b'\x7fELF\x02\x01') or header[18:] != b'\xb7\x00':
            raise ValueError('expected a Linux/arm64 ELF executable')
        with (root / 'app').open('wb') as dst:
            dst.write(header)
            shutil.copyfileobj(src, dst)
    for source, dest in [(TERRA, 'terra'), (directory / 'init', 'bin/sh')]:
        shutil.copyfile(source, root / dest)
        (root / dest).chmod(0o755)
    (root / 'key').write_bytes(key)
    (root / 'args').write_text(json.dumps(args))
    (root / 'outbytes').write_text(json.dumps(out_bytes))
    profile = dict(PROFILE)
    if timeout_ms is not None:
        profile['timeout_ms'] = timeout_ms
    (root / 'profile').write_text(json.dumps(profile))
    subprocess.run(['tar', '--format', 'iso9660', '-cf', 'disk.iso', '-C', 'iso', '.'],
                   env=env, cwd=directory, check=True, timeout=30)


def authenticate(console, key):
    records = [line.rstrip(b'\r') for line in console.split(b'\n') if line.startswith(b'TERA-RESULT ')]
    if len(records) != 1:
        raise ValueError('missing or ambiguous VM result')
    _, tag, body = records[0].split(b' ', 2)
    expected = hmac.digest(key, body, 'sha256').hex().encode()
    if not hmac.compare_digest(tag, expected):
        raise ValueError('unauthenticated VM result')
    report = json.loads(body)
    if report.get('verified') is not True:
        raise ValueError('guest isolation failed: ' + json.dumps(report['output']))
    return report


def collect(vm, timeout):
    # Bound the entire serial stream before parsing, not just the workload output.
    deadline = time.monotonic() + timeout
    console = bytearray()
    with selectors.DefaultSelector() as selector:
        selector.register(vm.stdout, selectors.EVENT_READ)
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0 or not selector.select(remaining):
                raise subprocess.TimeoutExpired(vm.args, timeout, output=bytes(console))
            chunk = os.read(vm.stdout.fileno(), MAX_CONSOLE_BYTES + 1 - len(console))
            if not chunk:
                break
            console.extend(chunk)
            if len(console) > MAX_CONSOLE_BYTES:
                raise ValueError('VM console byte limit exceeded')
    # EOF is not evidence of a normal guest shutdown. Share the read deadline.
    status = vm.wait(timeout=max(0, deadline - time.monotonic()))
    if status:
        raise subprocess.CalledProcessError(status, vm.args, output=bytes(console))
    return bytes(console)


def isolate(options):
    if sys.platform != 'darwin' or platform.machine() != 'arm64':
        raise ValueError('requires Apple Silicon macOS and Virtualization.framework')
    kernel = options.kernel.resolve(strict=True)
    if not kernel.is_file() or not TERRA.is_file():
        raise ValueError('missing Linux kernel or Linux/arm64 terra build')
    if not 1 <= options.timeout <= 300:
        raise ValueError('VM timeout must be 1..300 seconds')
    with tempfile.TemporaryDirectory(prefix='tera-isolate-') as tmp:
        directory = Path(tmp)
        env = {'HOME': tmp, 'TMPDIR': tmp, 'PATH': os.environ['PATH'], 'COPYFILE_DISABLE': '1'}
        build(directory, env)
        key = secrets.token_bytes(32)
        stage(directory, env, options.app, options.args, key,
              out_bytes=getattr(options, 'out_bytes', OUT_BYTES))
        with subprocess.Popen(['./vm', kernel], cwd=directory, env=env, stdin=subprocess.DEVNULL,
                              stdout=subprocess.PIPE) as vm:
            try:
                console = collect(vm, options.timeout)
            finally:
                if vm.returncode is None:
                    vm.kill()  # Popen.__exit__ waits before the staging directory is removed.
        return authenticate(console, key)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kernel', type=Path, default=KERNEL)
    parser.add_argument('--timeout', type=int, default=30, help='VM wall time in seconds (default: 30)')
    parser.add_argument('--out-bytes', type=int, default=OUT_BYTES,
                        help='guest page-aligned output capacity in bytes (default/max: 1048576)')
    parser.add_argument('app', type=Path)
    parser.add_argument('args', nargs=argparse.REMAINDER)
    options = parser.parse_args()
    try:
        report = isolate(options)
    except subprocess.TimeoutExpired as error:
        print(f'isolate: {error.cmd[0]} deadline exceeded', file=sys.stderr)
        return 124
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        print(f'isolate: {error}', file=sys.stderr)
        return 125
    print(json.dumps(report))
    return report['status']


if __name__ == '__main__':
    def terminate(signum, frame):
        raise SystemExit(128 + signum)

    signal.signal(signal.SIGTERM, terminate)
    signal.signal(signal.SIGHUP, terminate)
    sys.exit(main())
