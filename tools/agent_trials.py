"""Two local test-driven coding agents; only a passing diff may leave the workspaces."""
import argparse
import concurrent.futures
import ctypes
import difflib
import hashlib
from itertools import permutations, product
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time

if __package__:
    from . import isolate
else:
    import isolate

MODEL = 'Qwen/Qwen2.5-Coder-0.5B-Instruct-GGUF'
REVISION = 'ebb2015119c907b064c512bf053e945850b5875f'
SHA256 = '1d9614638d18024d0fbb36575a15f1302a3adf044df10345688ec4f6e1c4ff32'
POLICY = dict(isolate.PROFILE, timeout_ms=2000)
TOKENS = 32
INFERENCE_SECONDS = 60
BUILD_SECONDS = 90
VM_SECONDS = 30
FIXTURE = isolate.REPO / 'fixtures/agent'
GRAMMAR = '''root ::= " " term op term op term "\\n"
term ::= "units" | "price" | "shipping"
op ::= " + " | " - " | " * "
'''
# Enforce the edit boundary independently of the model's grammar. No comments,
# function calls, imports, filesystem paths or tool commands are accepted.
TERM = r'(?:units|price|shipping)'
EXPRESSION = re.compile(TERM + r'(?: [*+-] ' + TERM + r'){2}')


def model_file(path):
    with path.open('rb') as f:
        if hashlib.file_digest(f, 'sha256').hexdigest() != SHA256:
            raise ValueError('model digest mismatch')
    return path.resolve()


def proposal(model, env, root, code, feedback, seed, *, language='Go', rejected=()):
    prompt = (f"<|im_start|>system\nYou are a {language} coding agent. Fix the reported test failure. "
              "Respond with the corrected return expression only.<|im_end|>\n"
              f"<|im_start|>user\n{code}\nTest output:\n{feedback}\n"
              "Compute the total cost for units items at price each, then add shipping once. "
              "Use each parameter once, with two arithmetic operators.<|im_end|>\n<|im_start|>assistant\nreturn")
    grammar = GRAMMAR
    if language == 'C':
        # Avoid repeating a failed proposal within the agent's current partition.
        # Permuting an all-sum or all-product expression cannot change the result.
        options = []
        rejected_ops = [s.split()[1::2] for s in rejected]
        # Give parallel agents different leading terms and rotate each retry.
        terms = ('units', 'price', 'shipping')
        for a, b, c in permutations(terms):
            if a != terms[seed % len(terms)]:
                continue
            for op, other in product('+-*', repeat=2):
                expr = f'{a} {op} {b} {other} {c}'
                if expr in rejected or (op == other != '-' and [op, other] in rejected_ops):
                    continue
                options.append(json.dumps(' ' + expr + '\n'))
        grammar = 'root ::= ' + ' | '.join(options) + '\n'
    result = subprocess.run(['llama-completion', '--offline', '-m', model, '-ngl', '0',
                             '-t', '1', '-tb', '1', '-c', '1024', '-n', str(TOKENS), '--no-conversation',
                             '--no-display-prompt', '--no-warmup', '--log-verbosity', '1', '--no-perf',
                             '--seed', str(seed), '--temp', '0.6', '--grammar', grammar, '-p', prompt],
                            env=env, cwd=root, stdin=subprocess.DEVNULL, capture_output=True,
                            text=True, check=True, timeout=INFERENCE_SECONDS)
    expr = result.stdout.strip().removesuffix('[end of text]').strip()
    if not EXPRESSION.fullmatch(expr):
        raise ValueError(f'invalid agent edit: {expr[:128]!r}')
    return code[:code.index('\treturn ')] + '\treturn ' + expr + '\n}\n'


def check_cancel(cancel):
    if cancel.is_set():
        raise InterruptedError('agent trials cancelled')


def evaluate(work, env, vm, code, kernel, cancel):
    # Only trusted scaffolding and the validated expression reach the compiler.
    # No dependency resolution or build scripts. Execute the resulting binary in
    # the guest only. Reuse the signed launcher, never the guest or its disk.
    check_cancel(cancel)
    (work / 'price.go').write_text(code)
    app = work / 'candidate'
    subprocess.run(['go', 'build', '-trimpath', '-buildvcs=false', '-o', app, 'price.go', 'check.go'],
                   cwd=work, env=dict(env, GOOS='linux', GOARCH='arm64', CGO_ENABLED='0',
                                      GOPROXY='off', GOWORK='off', GOTOOLCHAIN='local'),
                   check=True, timeout=BUILD_SECONDS)
    check_cancel(cancel)
    with tempfile.TemporaryDirectory(dir=work) as tmp:
        directory = Path(tmp)
        key = secrets.token_bytes(32)
        shutil.copyfile(vm / 'init', directory / 'init')
        isolate.stage(directory, env, app, [], key, timeout_ms=POLICY['timeout_ms'])
        profile = json.loads((directory / 'iso/profile').read_bytes())
        if profile != POLICY:
            raise ValueError('unexpected staged policy')
        check_cancel(cancel)
        with subprocess.Popen([vm / 'vm', kernel], cwd=directory, env=env,
                              stdin=subprocess.DEVNULL, stdout=subprocess.PIPE) as guest:
            try:
                console = isolate.collect(guest, VM_SECONDS)
            finally:
                if guest.returncode is None:
                    guest.kill()
        report = isolate.authenticate(console, key)
    # The one-use key links this staged profile to the supervisor's pre-exec audit.
    return dict(report, policy=profile)


def validate(report):
    if (report.get('verified') is not True or report.get('policy') != POLICY
            or report.get('network') != 'no NIC or active non-loopback; ENETUNREACH'
            or not isinstance(report.get('boot_id'), str) or not report['boot_id'].strip()
            or report.get('truncated') is not False or not isinstance(report.get('output'), str)
            or type(report.get('status')) is not int or report['status'] not in (0, 1)):
        raise ValueError('unexpected evaluator result')
    output = report['output']
    if report['status'] == 0:
        if output != '5 cases passed\n':
            raise ValueError('incomplete test output')
    elif not re.fullmatch(r'total\(\d+,\d+,\d+\): got -?\d+, want \d+\n', output):
        raise ValueError('missing test failure')


def digest(code):
    return hashlib.sha256(code.encode()).hexdigest()


def agent(index, root, model, kernel, baseline, initial, barrier, cancel, limit):
    work = root / f'agent-{index}'
    work.mkdir(mode=0o700)
    env = environment(work)
    shutil.copyfile(root / 'check.go', work / 'check.go')
    (work / 'price.go').write_text(baseline)
    attempts = []
    feedback = initial
    start = time.monotonic_ns()
    if barrier:
        barrier.wait(timeout=10)
    for step in range(limit):
        check_cancel(cancel)
        current = (work / 'price.go').read_text()
        begin = time.monotonic_ns()
        seed = 73 + index * 100 + step
        updated = proposal(model, env, work, current, feedback, seed)
        end = time.monotonic_ns()
        check_cancel(cancel)
        report = evaluate(work, env, root, updated, kernel, cancel)
        validate(report)
        patch = ''.join(difflib.unified_diff(baseline.splitlines(True), updated.splitlines(True),
                                            fromfile='a/price.go', tofile='b/price.go'))
        eligible = report['status'] == 0 and bool(patch)
        decision = 'eligible' if eligible else ('failed' if report['status'] else 'unchanged')
        attempts.append(dict(seed=seed, begin_ns=begin, end_ns=end, test=report, diff=patch,
                             input_sha256=digest(current), candidate_sha256=digest(updated), decision=decision))
        if eligible:
            break
        feedback = report['output']
    return dict(id=index, start_ns=start, finish_ns=time.monotonic_ns(), attempts=attempts), updated


def compare(initial, runs, jobs):
    first = [r['attempts'][0] for r in runs]
    overlap = max(0, min(a['end_ns'] for a in first) - max(a['begin_ns'] for a in first))
    tests = [a['test'] for r in runs for a in r['attempts']] + [initial]
    for test in tests:
        validate(test)
    if initial['status'] != 1 or (jobs == 2 and not overlap) or len({t['boot_id'] for t in tests}) != len(tests):
        raise ValueError('missing parallel inference or fresh VM proof')
    passing = []
    for run in runs:
        last = run['attempts'][-1]
        if last['test']['status'] == 0 and last['diff'] and last['decision'] == 'eligible':
            passing.append(run)
    pick = min(passing, key=lambda r: (len(r['attempts']), r['id']), default=None)
    for run in runs:
        run['decision'] = 'selected' if run is pick else ('runner-up' if run in passing else 'rejected')
    return overlap, pick


def publish(out, result, selected, cancel, *, language='Go'):
    filename = {'Go': 'selected.go', 'C': 'selected.c'}[language]
    check_cancel(cancel)
    with tempfile.TemporaryDirectory(prefix='.tera-report-', dir=out.parent) as tmp:
        staged = Path(tmp)
        (staged / 'comparison.json').write_text(json.dumps(result, indent=2) + '\n')
        if selected is not None:
            check_cancel(cancel)
            (staged / filename).write_text(selected)
        check_cancel(cancel)
        # A plain rename could silently replace an existing empty directory.
        rename = getattr(ctypes.CDLL(None, use_errno=True), 'renamex_np', None)
        if sys.platform != 'darwin' or rename is None:
            raise OSError('atomic exclusive publication requires macOS renamex_np')
        rename.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_uint]
        rename.restype = ctypes.c_int
        RENAME_EXCL = 0x00000004
        src, dst = os.fsencode(staged), os.fsencode(out)
        # Logging may fail (e.g. a closed pipe). Do it before committing output.
        if language == 'Go':
            print('overlap_ns', result['overlap_ns'], 'proposed', result['selected'], flush=True)
        check_cancel(cancel)
        if rename(src, dst, RENAME_EXCL) != 0:
            error = ctypes.get_errno()
            raise OSError(error, os.strerror(error), out)


def environment(tmp):
    return dict(PATH=os.environ['PATH'], HOME=str(tmp), TMPDIR=str(tmp), COPYFILE_DISABLE='1',
                GOMAXPROCS='1', HF_HUB_OFFLINE='1', OMP_NUM_THREADS='1', VECLIB_MAXIMUM_THREADS='1')


def run(args, cancel):
    if args.jobs not in (1, 2) or args.attempts not in range(1, 4):
        raise ValueError('expected 1..2 jobs and 1..3 attempts')
    original = {name: (FIXTURE / name).read_bytes() for name in ('price.go', 'check.go')}
    baseline = original['price.go'].decode()
    if args.out.resolve().is_relative_to(FIXTURE.resolve()):
        raise ValueError('report must be outside source')
    if args.out.exists():
        raise FileExistsError(args.out)
    if not isolate.TERRA.is_file() or not args.kernel.is_file():
        raise ValueError('build Linux/arm64 terra and supply a kernel first')
    with tempfile.TemporaryDirectory(prefix='tera-agents-') as tmp:
        root = Path(tmp)
        env = environment(root)
        model = model_file(args.model)
        check_cancel(cancel)
        isolate.build(root, env)
        check_cancel(cancel)
        (root / 'check.go').write_bytes(original['check.go'])
        initial = evaluate(root, env, root, baseline, args.kernel, cancel)
        check_cancel(cancel)
        validate(initial)
        if initial['status'] != 1:
            raise ValueError('expected failing baseline')
        print('Baseline:', initial['output'].strip(), flush=True)
        barrier = None
        if args.jobs == 2:
            barrier = threading.Barrier(2, action=lambda: print('Two agents ready', flush=True))
        with concurrent.futures.ThreadPoolExecutor(max_workers=args.jobs) as pool:
            workers = [pool.submit(agent, i, root, model, args.kernel, baseline, initial['output'],
                                   barrier, cancel, args.attempts) for i in (1, 2)]
            runs, sources = zip(*(job.result() for job in workers))
        check_cancel(cancel)
        overlap, pick = compare(initial, runs, args.jobs)
        selected = sources[pick['id'] - 1] if pick else None
        if pick and (selected == baseline or digest(selected) != pick['attempts'][-1]['candidate_sha256']):
            raise ValueError('selected source mismatch')
        budget = dict(jobs=args.jobs, attempts_per_agent=args.attempts, threads_per_inference=1,
                      tokens=TOKENS, inference_seconds=INFERENCE_SECONDS, build_seconds=BUILD_SECONDS,
                      vm_seconds=VM_SECONDS, console_bytes=isolate.MAX_CONSOLE_BYTES)
        result = dict(model=MODEL, revision=REVISION, sha256=SHA256, overlap_ns=overlap,
                      baseline=initial, baseline_sha256=digest(baseline), policy=POLICY, budget=budget,
                      agents=runs, selected=pick['id'] if pick else None)
        for r in runs:
            last = r['attempts'][-1]
            print('agent', r['id'], 'attempts', len(r['attempts']), last['test']['boot_id'],
                  last['test']['output'].strip(), last['diff'].splitlines()[-2:] if last['diff'] else 'no edit')
    if any((FIXTURE / name).read_bytes() != data for name, data in original.items()):
        raise ValueError('original changed')
    publish(args.out, result, selected, cancel)
    return 0 if pick else 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('out', type=Path, help='new report directory outside the fixture')
    parser.add_argument('--model', type=Path, required=True, help='local pinned GGUF')
    parser.add_argument('--jobs', type=int, choices=(1, 2), default=2, help='concurrent agents')
    parser.add_argument('--attempts', type=int, choices=(1, 2, 3), default=3, help='per agent')
    parser.add_argument('--kernel', type=Path, default=isolate.KERNEL)
    options = parser.parse_args()
    options.kernel = options.kernel.resolve()
    cancel = threading.Event()
    for sig in (signal.SIGHUP, signal.SIGINT, signal.SIGTERM):
        signal.signal(sig, lambda *_: cancel.set())
    try:
        return run(options, cancel)
    except (OSError, ValueError, subprocess.SubprocessError, threading.BrokenBarrierError) as error:
        print('agent trials:', error, file=sys.stderr)
        return 130 if cancel.is_set() else 125


if __name__ == '__main__':
    sys.exit(main())
