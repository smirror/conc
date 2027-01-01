"""Run the documented checks on a fresh export of HEAD. Only the JSON is public."""
import argparse
from contextlib import closing
import json
import os
from pathlib import Path
import platform
import re
import select
import shutil
import signal
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
HOST = {
    'helpers': 'python3 -B -m unittest discover -s tests -p test_*.py -v',
    'docs': 'python3 -B tools/check_docs.py',
    'fmt': 'cargo fmt --check',
    'clippy-host': 'cargo clippy --locked --all-targets -- -D warnings',
    'cli': 'cargo test --locked',
    'scratch': 'cargo run --locked --bin terra -- scenario check examples/scratch.json',
    'termination-example': 'cargo run --locked --bin terra -- scenario check examples/termination.json',
}
FULL = {
    'clippy-linux': 'cargo clippy --locked --target aarch64-unknown-linux-musl --all-targets -- -D warnings',
    'guest-build': 'cargo build --locked --target aarch64-unknown-linux-musl --bin terra',
    'vm': 'python3 -B tests/vm.py --skip-branch-benchmark busybox preflight limits constraints policy faults access branches replay trials oci containerd',
    'scenario': 'python3 -B tests/vm.py scenario apps stream checkpoint audit wire',
    'effects': 'python3 -B tests/vm.py termination monitor checker managed managed-recovery activity service',
    'durable': 'python3 -B tests/persistent.py',
    'upstream': 'python3 -B tests/vm.py --upstream-defaults containerd',
    'isolate': 'python3 -B tests/isolate_vm.py',
}
QEMU = {
    'branch': 'python3 -B tests/vm_branch.py --terra target/debug/terra',
    'sqlite': 'python3 -B tests/vm_sqlite.py',
    'faults': 'python3 -B tests/vm_faults.py --terra target/debug/terra',
    'http': 'python3 -B tests/vm_http.py --terra target/debug/terra --guest target/aarch64-unknown-linux-musl/debug/terra',
}
BENCH = {
    'branch-performance': 'python3 -B tests/vm.py branches',
    'performance': 'python3 -B tests/vm_bench.py --rounds 3',
}
MODELS = {
    'agent-trials': 'python3 -B tests/agent_trials.py ../agent-report',
    'git-trials': 'python3 -B tests/git_trials.py ../git-report',
}


def stages():
    return {'host': HOST, 'linux-vm': FULL, 'qemu': QEMU, 'performance': BENCH, 'model': MODELS}


def unavailable(stage, name, full, bench, models):
    if stage == 'host':
        return None
    if not full:
        return 'skipped', 'requires --full'
    if stage == 'performance' and not bench:
        return 'skipped', 'requires --bench and permission for performance measurements'
    if stage == 'model' and not models:
        return 'skipped', 'requires --models and permission for local inference'
    if (platform.system(), platform.machine()) != ('Darwin', 'arm64'):
        return 'unsupported', 'requires Apple Silicon macOS'
    if stage == 'model' and not os.environ.get('TERA_MODEL'):
        return 'skipped', 'requires a local model in TERA_MODEL'
    if stage == 'qemu' or name in ('performance', 'git-trials'):
        if not shutil.which('qemu-system-aarch64'):
            return 'unsupported', 'requires qemu-system-aarch64'
        if name not in ('branch', 'sqlite') and not os.environ.get('TERA_BUSYBOX_APK'):
            return 'skipped', 'requires local TERA_BUSYBOX_APK'
    return None


def version(command, prefix, cwd):
    # Tool banners can contain local installation paths and arbitrary text.
    try:
        output = subprocess.check_output(command.split(), cwd=cwd, stderr=subprocess.DEVNULL,
                                         timeout=20).decode(errors='replace')
    except (OSError, subprocess.SubprocessError):
        return None
    match = re.match(prefix + r'([0-9]+(?:\.[0-9]+){1,3})\b', output)
    return match[1] if match else None


def versions(cwd, full):
    tools = {'python': platform.python_version(),
             'cargo': version('cargo --version', 'cargo ', cwd),
             'rustc': version('rustc --version', 'rustc ', cwd),
             'rustfmt': version('rustfmt --version', 'rustfmt ', cwd),
             'clippy': version('cargo clippy --version', 'clippy ', cwd)}
    if full:
        tools['go'] = version('go version', 'go version go', cwd)
        tools['swift'] = version('swiftc --version', '(?:Apple )?Swift version ', cwd)
    return tools


def wait_until_exit(pid, stop):
    # macOS Python <3.13 lacks waitid. Observe exit without reaping on both OSes.
    if sys.platform == 'darwin':
        event = select.kevent(pid, filter=select.KQ_FILTER_PROC, flags=select.KQ_EV_ADD,
                              fflags=select.KQ_NOTE_EXIT)
        with closing(select.kqueue()) as queue:
            try:
                queue.control([event], 0)
            except ProcessLookupError:
                return  # already exited
            while not stop() and not queue.control(None, 1, 0.05):
                pass
    else:
        while not stop() and os.waitid(os.P_PID, pid, os.WEXITED | os.WNOHANG | os.WNOWAIT) is None:
            time.sleep(0.05)


def wait_for_check(proc, cancelled):
    # Pin the session leader until any escalation: a driver can exit before
    # a helper that ignored INT. Never signal a recycled group after wait().
    wait_until_exit(proc.pid, cancelled)
    if cancelled():
        try:
            os.killpg(proc.pid, signal.SIGINT)
            deadline = time.monotonic() + 10
            wait_until_exit(proc.pid, lambda: time.monotonic() >= deadline)
            os.killpg(proc.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass  # The group exited before signalling; still reap the leader below.
        except PermissionError:
            # Darwin returns EPERM, not ESRCH, for a group containing only
            # the unreaped leader. Only accept it after confirming exit.
            if sys.platform != 'darwin' or proc.poll() is None:
                raise
    proc.wait()


def check(command, cwd, log, cancelled=lambda: False):
    argv = command.split()
    if argv[0] == 'python3':
        argv[0] = sys.executable
    env = os.environ.copy()
    env.pop('CARGO_TARGET_DIR', None)
    env['CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER'] = 'rust-lld'
    proc = None
    try:
        with log.open('xb') as stream, subprocess.Popen(
                argv, cwd=cwd, env=env, stdout=stream, stderr=subprocess.STDOUT,
                start_new_session=True) as proc:
            wait_for_check(proc, cancelled)
    except OSError:
        if proc is not None:
            return {'status': 'failed', 'exit': proc.returncode, 'reason': 'could not supervise command'}
        return {'status': 'failed', 'exit': None, 'reason': 'could not start command or open log'}
    code = proc.returncode
    if cancelled() or code in (-signal.SIGINT, -signal.SIGTERM, 130, 143):
        return {'status': 'cancelled', 'exit': code, 'reason': 'interrupted'}
    if code != 0:
        return {'status': 'failed', 'exit': code, 'reason': 'command failed'}
    return {'status': 'passed', 'exit': 0}


def verify(sha, cwd, logs, full, *, bench=False, models=False, cancelled=lambda: False):
    # The runner defines both the required checks and the pass criteria.
    # Never label a modified runner's result with the exported commit ID.
    if Path(__file__).read_bytes() != (cwd / 'tools/verify.py').read_bytes():
        raise SystemExit('tools/verify.py differs from the commit under test')
    tools = versions(cwd, full)
    rows = []
    for stage, commands in stages().items():
        for name, command in commands.items():
            missing = unavailable(stage, name, full, bench, models)
            if cancelled():
                result = {'status': 'skipped', 'exit': None, 'reason': 'runner interrupted'}
            elif missing:
                result = {'status': missing[0], 'exit': None, 'reason': missing[1]}
            else:
                result = check(command, cwd, logs / (name + '.log'), cancelled)
            rows.append({'stage': stage, 'name': name, 'command': command, **result})
    ran = {row['status'] for row in rows if row['exit'] is not None}
    executed = next((state for state in ('failed', 'cancelled', 'passed') if state in ran), 'none')
    missing_versions = [name for name, value in tools.items() if value is None]
    complete = bool(rows) and not missing_versions and all(
        row['status'] in ('passed', 'failed') and row['exit'] is not None for row in rows)
    if any(row['status'] == 'failed' for row in rows):
        status = 'failed'
    else:
        status = 'passed' if complete else 'incomplete'
    # Do not serialize logs, environment, user-supplied paths or exception messages.
    return {'sha': sha, 'tools': tools, 'status': status, 'executed': executed,
            'complete': complete, 'missing_versions': missing_versions, 'checks': rows}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    scope = parser.add_mutually_exclusive_group(required=True)
    scope.add_argument('--host-only', action='store_true', help='skip Linux target and VM checks (exit 2)')
    scope.add_argument('--full', action='store_true', help='include offline Linux VM checks on Apple Silicon')
    parser.add_argument('--bench', action='store_true', help='opt in to branch and QEMU/HVF benchmarks')
    parser.add_argument('--models', action='store_true', help='opt in to both local inference suites')
    parser.add_argument('--logs', type=Path, required=True, help='new directory for private raw logs')
    args = parser.parse_args()
    if not __debug__:
        parser.error('verification requires Python assertions')
    if not args.full and (args.bench or args.models):
        parser.error('--bench and --models require --full')
    sha = subprocess.check_output(['git', 'rev-parse', '--verify', 'HEAD^{commit}'], cwd=ROOT,
                                  text=True).strip()
    if not re.fullmatch(r'[0-9a-f]{40}(?:[0-9a-f]{24})?', sha):
        raise SystemExit('invalid Git revision')
    args.logs.mkdir(mode=0o700, parents=True, exist_ok=False)
    with tempfile.TemporaryDirectory(prefix='tera-verification-') as tmp:
        cwd = Path(tmp) / 'source'
        if args.models and not unavailable('model', 'git-trials', True, args.bench, True):
            # The Git fixture needs the exact commit, not the user's working tree.
            subprocess.run(['git', 'clone', '-q', '--no-checkout', '--no-hardlinks', '--template=',
                            '--local', ROOT, cwd], check=True)
            subprocess.run(['git', 'update-ref', '--no-deref', 'HEAD', sha], cwd=cwd, check=True)
        else:
            cwd.mkdir()
        archive = subprocess.check_output(['git', 'archive', '--format=tar', sha], cwd=ROOT)
        subprocess.run(['tar', '-xf', '-'], input=archive, cwd=cwd, check=True)
        interrupted = False

        def cancel(*_):
            nonlocal interrupted
            interrupted = True

        for sig in (signal.SIGINT, signal.SIGTERM):
            signal.signal(sig, cancel)
        report = verify(sha, cwd, args.logs, args.full, bench=args.bench, models=args.models,
                        cancelled=lambda: interrupted)
    print(json.dumps(report, indent=2))
    return {'passed': 0, 'failed': 1, 'incomplete': 2}[report['status']]


if __name__ == '__main__':
    sys.exit(main())
