"""Run the documented checks on a fresh export of HEAD. Only the JSON is public."""
import argparse
import json
import os
from pathlib import Path
import platform
import re
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
HOST = {
    'helpers': 'python3 -B -m unittest discover -s tests -p test_*.py -v',
    'docs': 'python3 -B tools/check_docs.py',
    'fmt': 'cargo fmt --check',
    'clippy-host': 'cargo clippy --locked --all-targets -- -D warnings',
    'cli': 'cargo test --locked',
    'scratch': 'cargo run --locked --bin tera -- scenario check examples/scratch.json',
    'termination-example': 'cargo run --locked --bin tera -- scenario check examples/termination.json',
}
FULL = {
    'clippy-linux': 'cargo clippy --locked --target aarch64-unknown-linux-musl --all-targets -- -D warnings',
    'vm': 'python3 -B tests/vm.py busybox preflight limits constraints policy faults access branches replay trials oci containerd',
    'scenario': 'python3 -B tests/vm.py scenario apps stream checkpoint audit wire',
    'effects': 'python3 -B tests/vm.py termination monitor',
    'durable': 'python3 -B tests/persistent.py',
    'upstream': 'python3 -B tests/vm.py --upstream-defaults containerd',
}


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


def check(command, cwd, log):
    argv = command.split()
    if argv[0] == 'python3':
        argv[0] = sys.executable
    env = os.environ.copy()
    env.pop('CARGO_TARGET_DIR', None)
    try:
        with log.open('xb') as stream:
            result = subprocess.run(argv, cwd=cwd, env=env, stdout=stream, stderr=subprocess.STDOUT)
    except OSError:
        return {'status': 'failed', 'exit': None, 'reason': 'could not start command or open log'}
    return {'status': 'passed' if result.returncode == 0 else 'failed', 'exit': result.returncode}


def verify(sha, cwd, logs, full):
    # The runner defines both the required checks and the pass criteria.
    # Never label a modified runner's result with the exported commit ID.
    if Path(__file__).read_bytes() != (cwd / 'tools/verify.py').read_bytes():
        raise SystemExit('tools/verify.py differs from the commit under test')
    tools = versions(cwd, full)
    rows = []
    for name, command in {**HOST, **FULL}.items():
        if not full and name in FULL:
            result = {'status': 'skipped', 'exit': None, 'reason': 'requires --full'}
        else:
            result = check(command, cwd, logs / (name + '.log'))
        rows.append({'name': name, 'command': command, **result})
    states = {row['status'] for row in rows}
    if 'failed' in states:
        status = 'failed'
    elif 'skipped' in states or None in tools.values():
        status = 'incomplete'
    else:
        status = 'passed'
    # Do not serialize logs, environment, user-supplied paths or exception messages.
    return {'sha': sha, 'tools': tools, 'status': status, 'checks': rows}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    scope = parser.add_mutually_exclusive_group(required=True)
    scope.add_argument('--host-only', action='store_true', help='skip Linux target and VM checks (exit 2)')
    scope.add_argument('--full', action='store_true', help='include offline Linux VM checks on Apple Silicon')
    parser.add_argument('--logs', type=Path, required=True, help='new directory for private raw logs')
    args = parser.parse_args()
    sha = subprocess.check_output(['git', 'rev-parse', '--verify', 'HEAD^{commit}'], cwd=ROOT,
                                  text=True).strip()
    if not re.fullmatch(r'[0-9a-f]{40}(?:[0-9a-f]{24})?', sha):
        raise SystemExit('invalid Git revision')
    args.logs.mkdir(mode=0o700, parents=True, exist_ok=False)
    with tempfile.TemporaryDirectory(prefix='tera-verification-') as tmp:
        archive = subprocess.check_output(['git', 'archive', '--format=tar', sha], cwd=ROOT)
        subprocess.run(['tar', '-xf', '-'], input=archive, cwd=tmp, check=True)
        report = verify(sha, Path(tmp), args.logs, args.full)
    print(json.dumps(report, indent=2))
    return {'passed': 0, 'failed': 1, 'incomplete': 2}[report['status']]


if __name__ == '__main__':
    sys.exit(main())
