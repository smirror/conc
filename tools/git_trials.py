"""Compare two local arithmetic edits from one Git commit and one VM checkpoint."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import difflib
import hashlib
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import tempfile
import threading
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from tools import agent_trials as agents
from tools.trial_vm import BOOT_ID, prepared

REPO = agents.isolate.REPO
FIXTURE = Path('fixtures/git-trials')
TARGET = str(FIXTURE / 'price.c')
PINS = {'price.c': 'c24e67f5279194bb0862061d35e4f8f123f2898b33e07862f27ec4e2e7634636',
        'check.c': '670a25368c80da7023dc12669f10c4e8a81365f350178a54446d1cae14344fbb'}
MAX_BYTES = 3000
MAX_NS = 100_000_000


def sha(data):
    return hashlib.sha256(data).hexdigest()


def git(cwd, home, *args):
    env = dict(agents.environment(home), GIT_CONFIG_NOSYSTEM='1', GIT_CONFIG_GLOBAL=os.devnull,
               GIT_ALLOW_PROTOCOL='file', GIT_NO_LAZY_FETCH='1', GIT_NO_REPLACE_OBJECTS='1')
    return subprocess.run(['git', '-c', 'core.hooksPath=/dev/null', *args], cwd=cwd, env=env,
                          stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, check=True, timeout=30).stdout


def checkout(root, index, commit):
    # Never check out arbitrary paths (including attributes, filters or symlinks).
    clone = root / f'agent-{index}'
    git(root, root, 'clone', '-q', '--local', '--no-hardlinks', '--no-checkout', '--template=', REPO, clone)
    git(clone, root, 'update-ref', '--no-deref', 'HEAD', commit)
    git(clone, root, 'read-tree', commit)
    if git(clone, root, 'rev-parse', 'HEAD').decode().strip() != commit:
        raise ValueError('checkout commit mismatch')
    work = clone / FIXTURE
    work.mkdir(parents=True)
    for name, expected in PINS.items():
        data = git(clone, root, 'cat-file', 'blob', f'{commit}:{FIXTURE}/{name}')
        if sha(data) != expected:
            raise ValueError(f'untrusted fixture: {name}')
        (work / name).write_bytes(data)
    return work


def build(work, linker, source):
    if (work / 'price.c').read_text() != source or sha((work / 'check.c').read_bytes()) != PINS['check.c']:
        raise ValueError('build input mismatch')
    for cmd in (['clang', '--target=aarch64-linux-gnu', '-Oz', '-ffreestanding', '-fno-stack-protector',
                 '-c', 'price.c', 'check.c'],
                [linker, '-flavor', 'gnu', '-static', '--strip-all', '--no-rosegment', '-z',
                 'max-page-size=4096', '-o', 'candidate', 'price.o', 'check.o']):
        subprocess.run(cmd, cwd=work, env=agents.environment(work), stdin=subprocess.DEVNULL,
                       check=True, timeout=agents.BUILD_SECONDS)
    binary = (work / 'candidate').read_bytes()
    if not binary.startswith(b'\x7fELF') or len(binary) > MAX_BYTES:
        raise ValueError('expected tiny ELF')
    return binary


def validate(pair, boot=None):
    if not isinstance(pair, list) or len(pair) != 2:
        raise ValueError('expected a pair')
    elapsed = []
    for i, row in enumerate(pair):
        if (not isinstance(row, dict) or set(row) != {'boot_id', 'index', 'output', 'status', 'overlap_ns'}
                or type(row['index']) is not int or row['index'] != i or type(row['status']) is not int
                or not isinstance(row['boot_id'], str) or not BOOT_ID.fullmatch(row['boot_id'])
                or row['boot_id'] != (pair[0]['boot_id'] if boot is None else boot)
                or type(row['overlap_ns']) is not int or row['overlap_ns'] <= 0
                or row['overlap_ns'] != pair[0]['overlap_ns'] or not isinstance(row['output'], str)):
            raise ValueError('invalid checkpoint evidence')
        if row['status'] == 1 and row['output'] == 'FAIL':
            elapsed.append(None)
        elif row['status'] == 0 and re.fullmatch(r'PASS [1-9][0-9]{0,18}', row['output']):
            elapsed.append(int(row['output'][5:]))
        else:
            raise ValueError('invalid test evidence')
    return elapsed


def edit(work, model, baseline, feedback, seed, barrier, cancel, rejected):
    path = work / 'price.c'
    current = path.read_text()
    barrier.wait(timeout=10)
    agents.check_cancel(cancel)
    begin = time.monotonic_ns()
    feedback += '\nRequired examples: total(3,7,2) = 23; total(0,6,2) = 2; total(9,0,7) = 7.'
    rejected.add(current.split('\treturn ')[1].split(';')[0])
    proposed = agents.proposal(model, agents.environment(work), work, current, feedback, seed,
                               language='C', rejected=rejected)
    end = time.monotonic_ns()
    agents.check_cancel(cancel)
    # The shared grammar generates only an expression, not C punctuation.
    prefix = baseline.split('\treturn ')[0] + '\treturn '
    match = re.fullmatch(re.escape(prefix) + '(' + agents.EXPRESSION.pattern + r')\n}\n', proposed)
    if not match:
        raise ValueError('invalid C edit')
    if sorted(match[1].split()[::2]) != ['price', 'shipping', 'units']:
        raise ValueError('expected each formal once')
    updated = prefix + match[1] + ';\n}\n'
    path.write_text(updated)
    patch = ''.join(difflib.unified_diff(baseline.splitlines(True), updated.splitlines(True),
                                         fromfile='a/' + TARGET, tofile='b/' + TARGET))
    return updated, dict(seed=seed, begin_ns=begin, end_ns=end, diff=patch,
                         input_sha256=agents.digest(current), candidate_sha256=agents.digest(updated))


def compare(attempts):
    eligible = []
    for step, attempt in enumerate(attempts):
        for index, row in enumerate(attempt['agents']):
            ns = row['elapsed_ns']
            if ns is None:
                row['decision'] = 'failed'
            elif not row['diff']:
                row['decision'] = 'unchanged'
            elif ns > MAX_NS:
                row['decision'] = 'too-slow'
            else:
                row['decision'] = 'runner-up'
                eligible.append((ns, step, index))
    if eligible:
        ns, step, index = min(eligible)
        attempts[step]['agents'][index]['decision'] = 'selected'
        return dict(step=step, index=index, elapsed_ns=ns)
    return None


def trials(works, model, linker, evaluate, limit, cancel):
    agents.check_cancel(cancel)
    baseline = (works[0] / 'price.c').read_text()
    binaries = [build(work, linker, baseline) for work in works]
    if binaries[0] != binaries[1]:
        raise ValueError('non-reproducible baseline')
    agents.check_cancel(cancel)
    initial = evaluate(binaries)
    if validate(initial) != [None, None]:
        raise ValueError('expected two failing controls')
    control = dict(tests=initial, elf_sha256=sha(binaries[0]), elf_bytes=len(binaries[0]))
    attempts = []
    feedback = initial
    rejected = [set(), set()]
    with ThreadPoolExecutor(max_workers=2) as pool:
        for step in range(limit):
            agents.check_cancel(cancel)
            barrier = threading.Barrier(2)
            jobs = [pool.submit(edit, work, model, baseline, feedback[i]['output'], 173 + 100*i + step,
                                barrier, cancel, rejected[i]) for i, work in enumerate(works)]
            sources, rows = zip(*(job.result() for job in jobs))
            overlap = min(r['end_ns'] for r in rows) - max(r['begin_ns'] for r in rows)
            if overlap <= 0:
                raise ValueError('no parallel inference')
            agents.check_cancel(cancel)
            binaries = [build(work, linker, code) for work, code in zip(works, sources)]
            agents.check_cancel(cancel)
            feedback = evaluate(binaries)
            elapsed = validate(feedback, initial[0]['boot_id'])
            for i, row in enumerate(rows):
                row.update(test=feedback[i], elapsed_ns=elapsed[i], elf_sha256=sha(binaries[i]),
                           elf_bytes=len(binaries[i]))
            attempts.append(dict(inference_overlap_ns=overlap, agents=rows))
            pick = compare(attempts)
            if pick:
                index = pick['index']
                selected = (works[index] / 'price.c').read_text()
                if selected == baseline or agents.digest(selected) != rows[index]['candidate_sha256']:
                    raise ValueError('selected source mismatch')
                return control, attempts, pick, selected
    return control, attempts, None, None


def publish(out, report, selected, cancel):
    agents.publish(out, report, selected, cancel, language='C')


def check_destination(out):
    # Lexical prefix checks miss differently cased paths on standard APFS.
    parent = out.parent.resolve(strict=True)
    if any(path.samefile(REPO) for path in (parent, *parent.parents)):
        raise ValueError('report must be outside the repository')


def run(args, cancel):
    check_destination(args.out)
    if args.attempts not in (1, 2, 3):
        raise ValueError('expected 1..3 pairs and a report outside the repository')
    if os.path.lexists(args.out):
        raise FileExistsError(args.out)
    agents.check_cancel(cancel)
    model = agents.model_file(args.model)
    agents.check_cancel(cancel)
    lib = subprocess.check_output(['rustc', '--print', 'target-libdir'], text=True, timeout=30).strip()
    linker = Path(lib).parent / 'bin/rust-lld'
    with tempfile.TemporaryDirectory(prefix='tera-git-') as tmp:
        root = Path(tmp)
        commit = git(REPO, root, 'rev-parse', '--verify', 'HEAD^{commit}').decode().strip()
        works = [checkout(root, i, commit) for i in range(2)]
        agents.check_cancel(cancel)
        with prepared(args.kernel.resolve()) as evaluate:
            print('Git checkpoint ready', flush=True)
            control, attempts, pick, selected = trials(works, model, linker, evaluate, args.attempts, cancel)
    budget = dict(pairs=args.attempts, agents=2, threads_per_inference=1, tokens=agents.TOKENS,
                  inference_seconds=agents.INFERENCE_SECONDS, build_command_seconds=agents.BUILD_SECONDS,
                  max_elf_bytes=MAX_BYTES, cases=6, repetitions=100000, max_elapsed_ns=MAX_NS,
                  vcpus=1, ram_mib=256, pair_seconds=30, test_seconds=2, address_space_mib=32)
    report = dict(commit=commit, target=TARGET, fixture_sha256=PINS, model=agents.MODEL, revision=agents.REVISION,
                  model_sha256=agents.SHA256, budget=budget, baseline=control, attempts=attempts, selected=pick)
    check_destination(args.out)
    publish(args.out, report, selected, cancel)
    return 0 if pick else 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('out', type=Path)
    parser.add_argument('--model', type=Path, required=True)
    parser.add_argument('--attempts', type=int, choices=(1, 2, 3), default=3)
    parser.add_argument('--kernel', type=Path, default=agents.isolate.KERNEL)
    args = parser.parse_args()
    cancel = threading.Event()
    for sig in (signal.SIGHUP, signal.SIGINT, signal.SIGTERM):
        signal.signal(sig, lambda *_: cancel.set())
    try:
        return run(args, cancel)
    except (OSError, ValueError, subprocess.SubprocessError, RuntimeError, threading.BrokenBarrierError) as error:
        print('git trials:', error, file=sys.stderr)
        return 130 if cancel.is_set() else 125


if __name__ == '__main__':
    sys.exit(main())
