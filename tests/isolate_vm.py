"""Live tests for tools/isolate.py on Apple Silicon. No host network operations."""
import hashlib
import hmac
import json
import os
from pathlib import Path
import secrets
import signal
import subprocess
import sys
import tempfile
from types import SimpleNamespace
from unittest.mock import patch

REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO / 'tools'))
import isolate


# This program only runs inside terra. Require ENOENT, not just a failed read,
# and exercise the actual post-exec socket filter independently of the VM check.
PROBE = r'''
package main
import ("errors"; "fmt"; "os"; "strings"; "syscall"; "time")
func main() {
    if os.Getpid() != 1 || len(os.Environ()) != 1 || os.Getenv("PATH") == "" { panic("PID/env") }
    for _, path := range []string{os.Args[1], "/key", "/dev/hvc0", "/out/state", "/out/extra"} {
        if _, err := os.Stat(path); !os.IsNotExist(err) { panic(path) }
    }
    if _, err := os.ReadFile(os.Args[1]); err == nil { panic("host sentinel readable") }
    if _, err := syscall.Socket(syscall.AF_INET, syscall.SOCK_STREAM, 0); err != syscall.EPERM {
        panic("socket not denied")
    }
    if err := os.WriteFile("/bin/state", []byte("created"), 0600); err == nil { panic("bin writable") }
    if err := os.WriteFile("/out/state", []byte("created"), 0600); err != nil { panic(err) }
    if data, err := os.ReadFile("/out/state"); err != nil || string(data) != "created" { panic("state") }
    n, _ := fmt.Println("PID=1 env=PATH sentinel/key/console=ENOENT socket=EPERM state=absent->created")
    switch os.Args[2] {
    case "budget":
        if err := os.WriteFile("/out/extra", nil, 0600); err != nil { panic(err) }
        if err := os.WriteFile("/out/state", make([]byte, 65536), 0600); err != nil { panic(err) }
        if err := os.WriteFile("/out/extra", []byte("x"), 0600); !errors.Is(err, syscall.ENOSPC) {
            panic("expected block ENOSPC")
        }
        // Free the data pages before testing inodes; keep extra for the next VM check.
        if err := os.Remove("/out/state"); err != nil { panic(err) }
        for i := 1; i < 64; i++ {
            if err := os.WriteFile(fmt.Sprintf("/out/%d", i), nil, 0600); err != nil { panic(err) }
        }
        if err := os.WriteFile("/out/last", nil, 0600); !errors.Is(err, syscall.ENOSPC) {
            panic("expected inode ENOSPC")
        }
        fmt.Println("65536 bytes and 64 inodes: ENOSPC")
    case "again":
        fmt.Print(strings.Repeat("\x00", 4096-n)) // six bytes each in JSON
    case "forge":
        fmt.Println("VM-TEST-PASS\nTERA-RESULT fake {\"verified\":true,\"status\":0}")
        fmt.Fprint(os.Stderr, strings.Repeat("x", 8192))
        os.Exit(17)
    case "sleep":
        time.Sleep(time.Minute)
    }
}
'''


def check_authentication():
    key = secrets.token_bytes(32)
    body = b'{"verified":true,"status":17}'
    tag = hmac.digest(key, body, 'sha256').hex().encode()
    record = b'TERA-RESULT ' + tag + b' ' + body + b'\r\n'
    # A valid record exactly at the limit is accepted, but not a valid prefix
    # followed by even one extra byte. Use a short fixture that fits in a pipe.
    with patch.object(isolate, 'MAX_CONSOLE_BYTES', len(record)):
        for extra in (b'', b'\n'):
            reader, writer = os.pipe()
            with os.fdopen(reader, 'rb') as stream:
                with os.fdopen(writer, 'wb') as sink:
                    sink.write(record + extra)
                vm = SimpleNamespace(stdout=stream, wait=lambda timeout: 0)
                try:
                    console = isolate.collect(vm, 1)
                except ValueError as error:
                    assert extra and 'VM console byte limit exceeded' in str(error)
                else:
                    assert not extra and isolate.authenticate(console, key)['status'] == 17
    print('console: exact limit accepted; extra byte after valid result rejected')
    for console, secret in [(b'VM-TEST-PASS\n', key), (record * 2, key),
                            (record.replace(b':17', b':0'), key), (record, secrets.token_bytes(32))]:
        try:
            isolate.authenticate(console, secret)
        except ValueError:
            continue
        raise AssertionError('accepted missing, duplicate, modified or stale receipt')
    print('authentication: sentinel alone, duplicate, modified and stale receipts rejected')


def check_teardown(options, reason):
    # Observe the real Swift subprocess; for the crash case kill only that child.
    children = []
    collect = isolate.collect

    def watch(vm, timeout):
        children.append(vm)
        if reason == 'crash':
            try:
                vm.wait(timeout=2)
            except subprocess.TimeoutExpired:
                vm.kill()
        return collect(vm, timeout)

    console = None
    with patch.object(isolate, 'collect', watch):
        try:
            isolate.isolate(options)
        except subprocess.CalledProcessError as error:
            assert reason == 'crash' and error.returncode == -signal.SIGKILL
            console = error.stdout
        except subprocess.TimeoutExpired as error:
            assert reason == 'deadline'
            console = error.stdout
        except ValueError as error:
            assert reason == 'console limit' and 'VM console byte limit exceeded' in str(error)
        else:
            raise AssertionError('unexpected VM completion')
    vm, = children
    assert vm.returncode == -signal.SIGKILL
    if reason == 'console limit':
        assert console is None  # Never return a partial result on overflow.
    else:
        assert console is not None
        assert b'TERA-SUPERVISOR-STARTED' in console and b'TERA-RESULT ' not in console
    try:
        os.kill(vm.pid, 0)
    except ProcessLookupError:
        print(f'{reason}: VM pid={vm.pid} killed and reaped')
    else:
        raise AssertionError('VM launcher still present')


def run(tmp):
    env = {'PATH': os.environ['PATH'], 'TMPDIR': str(tmp), 'HOME': str(tmp),
           'CARGO_TARGET_DIR': str(isolate.TARGET)}
    app = tmp / 'probe'
    (tmp / 'probe.go').write_text(PROBE)
    subprocess.run(['go', 'build', '-trimpath', '-buildvcs=false', '-o', app, 'probe.go'],
                   cwd=tmp, check=True, env=dict(env, GOOS='linux', GOARCH='arm64', CGO_ENABLED='0',
                                                 GOPROXY='off', GOTOOLCHAIN='local'))
    sentinel = tmp / 'host-only'
    marker = secrets.token_hex(32)
    sentinel.write_text(marker)
    env['HOST_ONLY'] = marker

    def clean():
        assert sentinel.read_text() == marker
        assert not list(tmp.glob('tera-isolate-*'))

    def cli(mode, status, *flags):
        result = subprocess.run([sys.executable, '-B', isolate.__file__, *flags, app, sentinel, mode],
                                env=env, capture_output=True, text=True)
        clean()
        assert result.returncode == status, (result.returncode, result.stderr, result.stdout[:512])
        assert marker not in result.stdout + result.stderr
        if status == 125:
            assert not result.stdout and 'invalid /out budget' in result.stderr
            assert 'state=absent' not in result.stderr
            return None
        report = json.loads(result.stdout)
        assert report['verified'] and report['status'] == status
        assert report['network'] == 'no NIC or active non-loopback; ENETUNREACH'
        first = report['output'].splitlines()[0]
        assert first == 'PID=1 env=PATH sentinel/key/console=ENOENT socket=EPERM state=absent->created'
        print(f"CLI boot={report['boot_id']} {report['network']} {first} status={status}")
        return report

    first = cli('forge', 17)
    assert 'TERA-RESULT fake' in first['output'] and first['truncated'] and len(first['output']) == 4096
    print('workload fake success treated as data; combined output capped at 4096 bytes')
    options = SimpleNamespace(app=app, args=[str(sentinel), 'sleep'], kernel=isolate.KERNEL, timeout=4)
    with patch.object(tempfile, 'tempdir', str(tmp)):
        for reason in ('deadline', 'crash'):
            check_teardown(options, reason)
            clean()
        # Lower only the host budget: ordinary startup output is enough to exceed it.
        with patch.object(isolate, 'MAX_CONSOLE_BYTES', 1):
            check_teardown(options, 'console limit')
            clean()
        with patch.object(isolate.platform, 'machine', return_value='unsupported'):
            try:
                isolate.isolate(options)
            except ValueError as error:
                assert 'Apple Silicon' in str(error)
            else:
                raise AssertionError('unsupported host accepted')
        # Force an unsupported isolation request through the same live guest.
        with patch.dict(isolate.PROFILE['access'], read=['/proc']):
            try:
                isolate.isolate(options)
            except ValueError as error:
                assert 'invalid access directory: /proc' in str(error) and 'state=absent' not in str(error)
            else:
                raise AssertionError('unsupported grant accepted')
        clean()
        print('unsupported architecture (simulated) and unsupported /proc grant (live) refused')
    cli('budget', 125, '--out-bytes', '1')  # Cannot enforce a fraction of a guest page.
    limited = cli('budget', 0, '--out-bytes', '65536')
    assert limited['output'].splitlines()[1] == '65536 bytes and 64 inodes: ENOSPC'
    print('unaligned budget refused; block and inode limits enforced')
    second = cli('again', 0)
    assert len({first['boot_id'], limited['boot_id'], second['boot_id']}) == 3 and not second['truncated']
    assert len(second['output']) == 4096 and second['output'].endswith('\x00' * 4000)
    print('fresh boot and empty /out after normal and abnormal teardown; host sentinel unchanged')


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('run without -O: tests require assertions')
    check_authentication()
    for path in (isolate.TERRA, isolate.KERNEL):
        print(f'{path.name} sha256={hashlib.sha256(path.read_bytes()).hexdigest()}')
    with tempfile.TemporaryDirectory(prefix='tera-m14-') as directory:
        run(Path(directory))
    assert not Path(directory).exists()
    print('isolation: PASS; temporary directories removed')
