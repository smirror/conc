"""Two local test-driven coding agents; only a passing diff may leave the workspaces."""
import argparse
import concurrent.futures
import difflib
import hashlib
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

import isolate

MODEL = 'Qwen/Qwen2.5-Coder-0.5B-Instruct-GGUF'
REVISION = 'ebb2015119c907b064c512bf053e945850b5875f'
SHA256 = '1d9614638d18024d0fbb36575a15f1302a3adf044df10345688ec4f6e1c4ff32'
URL = f'https://huggingface.co/{MODEL}/resolve/{REVISION}/qwen2.5-coder-0.5b-instruct-q4_k_m.gguf'
FIXTURE = isolate.REPO / 'fixtures/agent'
GRAMMAR = '''root ::= " " term op term op term "\\n"
term ::= "units" | "price" | "shipping"
op ::= " + " | " - " | " * "
'''
# Enforce the edit boundary independently of the model's grammar. No comments,
# function calls, imports, filesystem paths or tool commands are accepted.
TERM = r'(?:units|price|shipping)'
EXPRESSION = re.compile(TERM + r'(?: [*+-] ' + TERM + r'){2}')


def model_file(path, tmp, env):
    if path is None:
        path = tmp / 'model.gguf'
        subprocess.run(['curl', '-q', '--proto', '=https', '--proto-redir', '=https', '-fsSL',
                        '--max-time', '160', '--max-filesize', '491400064', '-o', path, URL],
                       cwd=tmp, env=env, check=True, timeout=170)
    with path.open('rb') as f:
        if hashlib.file_digest(f, 'sha256').hexdigest() != SHA256:
            raise ValueError('model digest mismatch')
    return path.resolve()


def proposal(model, env, root, code, feedback, seed):
    prompt = ("<|im_start|>system\nYou are a Go coding agent. Fix the reported test failure. "
              "Respond with the corrected return expression only.<|im_end|>\n"
              f"<|im_start|>user\n{code}\nTest output:\n{feedback}\n"
              "Compute the total cost for units items at price each, then add shipping once. "
              "Use each parameter once, with two arithmetic operators.<|im_end|>\n<|im_start|>assistant\nreturn")
    result = subprocess.run(['llama-completion', '--offline', '-m', model, '-ngl', '0',
                             '-t', '2', '-c', '1024', '-n', '32', '--no-conversation',
                             '--no-display-prompt', '--no-warmup', '--log-verbosity', '1', '--no-perf',
                             '--seed', str(seed), '--temp', '0.6', '--grammar', GRAMMAR, '-p', prompt],
                            env=env, cwd=root, stdin=subprocess.DEVNULL, capture_output=True,
                            text=True, check=True, timeout=60)
    expr = result.stdout.strip().removesuffix('[end of text]').strip()
    if not EXPRESSION.fullmatch(expr):
        raise ValueError(f'invalid agent edit: {expr[:128]!r}')
    return code[:code.index('\treturn ')] + '\treturn ' + expr + '\n}\n'


def evaluate(work, env, vm, code, kernel):
    # Only trusted scaffolding and the validated expression reach the compiler.
    # No dependency resolution or build scripts. Execute the resulting binary in
    # the guest only. Reuse the signed launcher, never the guest or its disk.
    (work / 'price.go').write_text(code)
    app = work / 'candidate'
    subprocess.run(['go', 'build', '-trimpath', '-buildvcs=false', '-o', app, 'price.go', 'check.go'],
                   cwd=work, env=dict(env, GOOS='linux', GOARCH='arm64', CGO_ENABLED='0',
                                      GOPROXY='off', GOWORK='off', GOTOOLCHAIN='local'),
                   check=True, timeout=90)
    with tempfile.TemporaryDirectory(dir=work) as tmp:
        directory = Path(tmp)
        key = secrets.token_bytes(32)
        shutil.copyfile(vm / 'init', directory / 'init')
        isolate.stage(directory, env, app, [], key, timeout_ms=2000)
        guest = subprocess.run([vm / 'vm', kernel], cwd=directory, env=env,
                               stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, check=True, timeout=30)
        report = isolate.authenticate(guest.stdout, key)
    if report['truncated'] or report['status'] not in (0, 1):
        raise ValueError(f'unexpected evaluator result: {report}')
    if report['status'] == 0 and report['output'].strip() != '5 cases passed':
        raise ValueError('incomplete test output')
    return report


def agent(index, root, model, vm, kernel, baseline, initial, barrier, cancel):
    work = root / f'agent-{index}'
    work.mkdir(mode=0o700)
    env = environment(work)
    shutil.copyfile(FIXTURE / 'check.go', work / 'check.go')
    (work / 'price.go').write_text(baseline)
    attempts = []
    feedback = initial
    start = time.monotonic_ns()
    barrier.wait(timeout=10)
    for step in range(3):
        if cancel.is_set():
            raise InterruptedError('cancelled before edit')
        current = (work / 'price.go').read_text()
        begin = time.monotonic_ns()
        seed = 73 + index * 100 + step
        updated = proposal(model, env, work, current, feedback, seed)
        end = time.monotonic_ns()
        if cancel.is_set():
            raise InterruptedError('cancelled before testing')
        report = evaluate(work, env, vm, updated, kernel)
        patch = ''.join(difflib.unified_diff(baseline.splitlines(True), updated.splitlines(True),
                                            fromfile='a/price.go', tofile='b/price.go'))
        attempts.append(dict(seed=seed, begin_ns=begin, end_ns=end, test=report, diff=patch))
        if report['status'] == 0 and patch:
            break
        feedback = report['output']
    return dict(id=index, start_ns=start, finish_ns=time.monotonic_ns(), attempts=attempts)


def environment(tmp):
    return dict(PATH=os.environ['PATH'], HOME=str(tmp), TMPDIR=str(tmp), COPYFILE_DISABLE='1',
                GOMAXPROCS='2', HF_HUB_OFFLINE='1')


def run(args, cancel):
    baseline = (FIXTURE / 'price.go').read_text()
    if args.out.resolve().is_relative_to(FIXTURE.resolve()):
        raise ValueError('report must be outside source')
    if args.out.exists():
        raise FileExistsError(args.out)
    if not isolate.TERA.is_file() or not args.kernel.is_file():
        raise ValueError('build Linux/arm64 tera and supply a kernel first')
    with tempfile.TemporaryDirectory(prefix='tera-agents-') as tmp:
        root = Path(tmp)
        env = environment(root)
        model = model_file(args.model, root, env)
        isolate.build(root, env)
        shutil.copyfile(FIXTURE / 'check.go', root / 'check.go')
        initial = evaluate(root, env, root, baseline, args.kernel)
        if initial['status'] != 1 or 'want' not in initial['output']:
            raise ValueError('expected failing baseline')
        print('Baseline:', initial['output'].strip(), flush=True)
        barrier = threading.Barrier(2, action=lambda: print('Two agents ready', flush=True))
        with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
            workers = [pool.submit(agent, i, root, model, root, args.kernel, baseline,
                                   initial['output'], barrier, cancel) for i in (1, 2)]
            runs = [job.result() for job in workers]
        first = [r['attempts'][0] for r in runs]
        overlap = min(a['end_ns'] for a in first) - max(a['begin_ns'] for a in first)
        tests = [a['test'] for r in runs for a in r['attempts']] + [initial]
        if overlap <= 0 or len({t['boot_id'] for t in tests}) != len(tests):
            raise ValueError('missing parallel inference or fresh VM proof')
        if (FIXTURE / 'price.go').read_text() != baseline:
            raise ValueError('original changed')
        if cancel.is_set():
            raise InterruptedError('cancelled; no candidate selected')
        passing = [r for r in runs if r['attempts'][-1]['test']['status'] == 0 and r['attempts'][-1]['diff']]
        pick = min(passing, key=lambda r: (len(r['attempts']), r['id']), default=None)
        result = dict(model=MODEL, revision=REVISION, sha256=SHA256, overlap_ns=overlap,
                      baseline=initial, policy=dict(isolate.PROFILE, timeout_ms=2000),
                      agents=runs, selected=pick['id'] if pick else None)
        args.out.mkdir(mode=0o700)
        (args.out / 'comparison.json').write_text(json.dumps(result, indent=2) + '\n')
        if pick:
            source = root / f"agent-{pick['id']}" / 'price.go'
            shutil.copyfile(source, args.out / 'selected.go')
        for r in runs:
            last = r['attempts'][-1]
            print('agent', r['id'], 'attempts', len(r['attempts']), last['test']['boot_id'],
                  last['test']['output'].strip(), last['diff'].splitlines()[-2:] if last['diff'] else 'no edit')
        print('overlap_ns', overlap, 'selected', result['selected'])
    return 0 if pick else 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('out', type=Path, help='new report directory outside the fixture')
    models = parser.add_mutually_exclusive_group(required=True)
    models.add_argument('--model', type=Path, help='local pinned GGUF')
    models.add_argument('--download', action='store_true', help='fetch the pinned public GGUF temporarily')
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
