"""Live local Qwen + Git + saved-state trials, with negative controls."""
import argparse
from contextlib import contextmanager
import difflib
import hashlib
import json
import os
from pathlib import Path
import select
import subprocess
import sys
import tempfile
import threading
from types import SimpleNamespace
from unittest import TestCase, mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from tools import git_trials as trials

raises = TestCase().assertRaises


def git(*args):
    return subprocess.check_output(['git', '-c', 'core.hooksPath=/dev/null', *args], cwd=trials.REPO)


def original():
    root = trials.REPO / trials.FIXTURE
    return git('rev-parse', 'HEAD').decode().strip(), [(root / name).read_bytes() for name in trials.PINS]


def verify(out, commit):
    report = json.loads((out / 'comparison.json').read_bytes())
    assert report['commit'] == commit and report['target'] == trials.TARGET
    baseline = git('cat-file', 'blob', f'{commit}:{trials.TARGET}').decode()
    assert report['fixture_sha256'] == trials.PINS
    assert report['model_sha256'] == trials.agents.SHA256 and report['revision'] == trials.agents.REVISION
    assert report['budget']['threads_per_inference'] == 1 and report['budget']['agents'] == 2
    assert report['budget']['max_elapsed_ns'] == 100_000_000
    initial = report['baseline']['tests']
    assert trials.validate(initial) == [None, None]
    boot = initial[0]['boot_id']
    previous = [hashlib.sha256(baseline.encode()).hexdigest()] * 2
    assert 1 <= len(report['attempts']) <= report['budget']['pairs'] <= 3
    eligible = []
    for step, attempt in enumerate(report['attempts']):
        rows = attempt['agents']
        assert len(rows) == 2 and rows[0]['seed'] != rows[1]['seed']
        overlap = min(r['end_ns'] for r in rows) - max(r['begin_ns'] for r in rows)
        assert overlap == attempt['inference_overlap_ns'] > 0
        assert trials.validate([r['test'] for r in rows], boot) == [r['elapsed_ns'] for r in rows]
        for i, row in enumerate(rows):
            assert row['input_sha256'] == previous[i]
            previous[i] = row['candidate_sha256']
            assert bool(row['diff']) == (previous[i] != trials.PINS['price.c'])
            assert 0 < row['elf_bytes'] <= 3000 and len(row['elf_sha256']) == 64
            if row['test']['status']:
                assert row['decision'] == 'failed'
            elif row['elapsed_ns'] > trials.MAX_NS:
                assert row['decision'] == 'too-slow'
            else:
                assert row['diff'] and row['decision'] in ('selected', 'runner-up')
                eligible.append((row['elapsed_ns'], step, i))
    if not eligible:
        assert report['selected'] is None and list(out.iterdir()) == [out / 'comparison.json']
        return report
    ns, step, i = min(eligible)
    assert report['selected'] == dict(step=step, index=i, elapsed_ns=ns)
    row = report['attempts'][step]['agents'][i]
    assert row['decision'] == 'selected'
    assert sorted(f.name for f in out.iterdir()) == ['comparison.json', 'selected.c']
    code = (out / 'selected.c').read_text()
    assert hashlib.sha256(code.encode()).hexdigest() == row['candidate_sha256']
    assert ''.join(difflib.unified_diff(baseline.splitlines(True), code.splitlines(True),
                                        fromfile='a/' + trials.TARGET, tofile='b/' + trials.TARGET)) == row['diff']
    return report


def negatives(tmp, report):
    pair = report['baseline']['tests']
    for boot in ['-' * 36, 'a' * 36, 'not-a-boot']:
        with raises(ValueError):
            trials.validate([dict(row, boot_id=boot) for row in pair])
    alias = trials.REPO.with_name(trials.REPO.name.swapcase())
    for repo in [trials.REPO, alias]:
        if repo.exists() and repo.samefile(trials.REPO):
            with raises(ValueError):
                trials.check_destination(repo / trials.FIXTURE / 'new-report')
    for change in (dict(boot_id='other'), dict(index=False), dict(status=True), dict(overlap_ns=0),
                   dict(overlap_ns=pair[0]['overlap_ns'] + 1), dict(output='PASS 1'), dict(status=0),
                   dict(status=0, output='PASS 0'), dict(status=0, output='PASS 1\n'), dict(output=None)):
        with raises(ValueError):
            trials.validate([pair[0], dict(pair[1], **change)])
    for bad in (pair[:1], pair[::-1], [pair[0], {}], None):
        with raises(ValueError):
            trials.validate(bad)
    with raises(ValueError):
        trials.validate(pair, 'different checkpoint')
    for times, expected in [([1, 1], 0), ([2, 1], 1), ([None, trials.MAX_NS + 1], None)]:
        pick = trials.compare([dict(agents=[dict(diff='edit', elapsed_ns=n) for n in times])])
        assert (pick and pick['index']) == expected

    # No replacement even if an empty destination appears after the early check.
    empty = tmp / 'existing'
    empty.mkdir()
    inode = empty.stat().st_ino
    with raises(FileExistsError):
        trials.publish(empty, report, 'test', threading.Event())
    assert empty.stat().st_ino == inode and not list(empty.iterdir())
    cancel = threading.Event()
    write = Path.write_text

    def interrupt(path, text):
        result = write(path, text)
        if path.name == 'selected.c':
            cancel.set()
        return result

    with mock.patch.object(Path, 'write_text', interrupt), raises(InterruptedError):
        trials.publish(tmp / 'late', report, 'test', cancel)
    assert not (tmp / 'late').exists() and not list(tmp.glob('.tera-report-*'))


def controls(tmp, model, kernel, commit):
    args = SimpleNamespace(out=tmp / 'failed', model=model, attempts=2, kernel=kernel)
    barrier = threading.Barrier(2)
    roots = set()

    def wrong(model, env, work, code, feedback, seed, *, language, rejected):
        assert language == 'C' and feedback.startswith('FAIL\nRequired examples:')
        assert 'units + price + shipping' in rejected
        clone = work.parents[1]
        assert clone != trials.REPO and (clone / '.git').is_dir()
        head = subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=clone, env=env, timeout=10)
        assert head.decode().strip() == commit
        roots.add(clone)
        barrier.wait(timeout=10)
        expr = 'units - price + shipping' if seed < 200 else 'price - units + shipping'
        return code.split('\treturn ')[0] + '\treturn ' + expr + '\n}\n'

    # Swap only the proposals; both failed rounds use actual builds and restores.
    with mock.patch.object(trials.agents, 'proposal', wrong):
        status = trials.run(args, threading.Event())
        assert status == 1
    assert len(roots) == 2 and not any(path.exists() for path in roots)
    failed = verify(args.out, commit)
    assert len(failed['attempts']) == 2 and failed['selected'] is None
    cancel = threading.Event()
    args.out = tmp / 'cancelled'

    @contextmanager
    def interrupt(kernel):
        cancel.set()
        yield mock.Mock(side_effect=AssertionError('evaluated after cancellation'))

    with mock.patch.object(trials, 'prepared', interrupt), raises(InterruptedError):
        trials.run(args, cancel)
    assert not args.out.exists()


def live_interrupt(tmp, model, kernel):
    out = tmp / 'interrupted'
    command = [sys.executable, '-B', trials.__file__, '--model', model, '--kernel', kernel, out]
    with subprocess.Popen(command, stdout=subprocess.PIPE, env=dict(os.environ, TMPDIR=str(tmp))) as proc:
        try:
            ready, _, _ = select.select([proc.stdout], [], [], 90)
            if not ready:
                raise TimeoutError('checkpoint readiness deadline')
            marker = proc.stdout.readline()
            assert marker == b'Git checkpoint ready\n'
        finally:
            proc.terminate()
            status = proc.wait(timeout=240)
    assert status == 130 and not out.exists()
    assert not any(tmp.glob('tera-branch-*')) and not any(tmp.glob('tera-eval-*'))
    print('Git checkpoint TERM: 130, no output or checkpoint left')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('out', type=Path)
    parser.add_argument('--kernel', type=Path, default=trials.agents.isolate.KERNEL)
    args = parser.parse_args()
    if not __debug__ or not os.environ.get('TERA_MODEL'):
        parser.error('enable assertions and set TERA_MODEL to the pinned local GGUF')
    model = Path(os.environ['TERA_MODEL']).resolve(strict=True)
    before = original()
    with tempfile.TemporaryDirectory(prefix='tera-git-tests-') as directory:
        tmp = Path(directory)
        with mock.patch.object(tempfile, 'tempdir', directory):
            subprocess.run([sys.executable, '-B', trials.__file__, '--model', model, '--kernel', args.kernel,
                            args.out], env=dict(os.environ, TMPDIR=directory), check=True)
            report = verify(args.out, before[0])
            assert report['selected'] is not None
            negatives(tmp, report)
            controls(tmp, model, args.kernel, before[0])
            live_interrupt(tmp, model, args.kernel)
            assert not list(tmp.glob('tera-git-*')) and not list(tmp.glob('.tera-report-*'))
    assert not tmp.exists() and original() == before
    print('Git trials: PASS', before[0], report['selected'])


if __name__ == '__main__':
    main()
