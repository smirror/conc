"""End-to-end local model inference, VM tests, comparison and cancellation."""
import copy
import difflib
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
from types import SimpleNamespace
from unittest import TestCase, mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from tools import agent_trials as agents


def child_environment(tmp):
    env = agents.environment(tmp)
    if 'CARGO_TARGET_DIR' in os.environ:
        env['CARGO_TARGET_DIR'] = str(Path(os.environ['CARGO_TARGET_DIR']).resolve())
    return env


def originals():
    return {name: (agents.FIXTURE / name).read_bytes() for name in ('price.go', 'check.go')}


def check_report(out, baseline, attempts):
    report = json.loads((out / 'comparison.json').read_bytes())
    assert report['sha256'] == agents.SHA256 and report['revision'] == agents.REVISION
    assert report['baseline_sha256'] == hashlib.sha256(baseline).hexdigest()
    assert report['budget'] == dict(jobs=2, attempts_per_agent=attempts, threads_per_inference=1,
                                    tokens=32, inference_seconds=60, build_seconds=90,
                                    vm_seconds=30, console_bytes=65536)
    runs = report['agents']
    assert [r['id'] for r in runs] == [1, 2]
    first = [r['attempts'][0] for r in runs]
    assert first[0]['seed'] != first[1]['seed']
    assert min(a['end_ns'] for a in first) - max(a['begin_ns'] for a in first) == report['overlap_ns'] > 0
    profile = report['policy']
    assert profile['timeout_ms'] == 2000 and profile['access'] == {'execute': ['/bin'], 'write': ['/out']}
    assert profile['limits'] == {'cpu_quota_us': 100000, 'memory_bytes': 268435456, 'pids': 64}
    assert report['baseline']['status'] == 1
    boots = set()
    for test in [report['baseline']] + [a['test'] for r in runs for a in r['attempts']]:
        assert test['verified'] and not test['truncated'] and test['network'].endswith('ENETUNREACH')
        assert test['policy'] == profile and test['boot_id'] and test['boot_id'] not in boots
        boots.add(test['boot_id'])
    for run in runs:
        previous = report['baseline_sha256']
        assert 1 <= len(run['attempts']) <= attempts
        for attempt in run['attempts']:
            assert attempt['input_sha256'] == previous
            previous = attempt['candidate_sha256']
            assert bool(attempt['diff']) == (previous != report['baseline_sha256'])
            if attempt['test']['status'] == 0:
                assert attempt['test']['output'] == '5 cases passed\n'
                assert attempt['decision'] == ('eligible' if attempt['diff'] else 'unchanged')
            else:
                assert attempt['test']['status'] == 1 and attempt['decision'] == 'failed'
    print('verified CPU/memory/pids + 2s deadline, independent offline boots:', len(boots), flush=True)
    return report


def controls(tmp, model, original, report):
    # Substitute only the proposals. Exercise the actual compiler, VM and publication path.
    out = tmp / 'all-fail'
    args = SimpleNamespace(out=out, model=model, kernel=agents.isolate.KERNEL, jobs=2, attempts=1)
    ready = threading.Barrier(2)

    def wrong(model, env, root, code, feedback, seed):
        assert code.encode() == original['price.go'] and feedback == report['baseline']['output']
        ready.wait(timeout=10)
        return code.replace('units + price', 'units - price' if seed == 173 else 'price - units')

    with mock.patch.object(agents, 'proposal', wrong), mock.patch.object(tempfile, 'tempdir', str(tmp)):
        assert agents.run(args, threading.Event()) == 1
    failed = check_report(out, original['price.go'], 1)
    assert failed['selected'] is None and list(out.iterdir()) == [out / 'comparison.json']
    for run in failed['agents']:
        assert run['decision'] == 'rejected' and run['attempts'][0]['diff']
        assert run['attempts'][0]['test']['status'] == 1
    assert originals() == original and not list(tmp.glob('tera-agents-*'))

    with mock.patch.object(subprocess, 'run', return_value=SimpleNamespace(stdout='units * price + shipping')) as call:
        agents.proposal(model, agents.environment(tmp), tmp, original['price.go'].decode(), 'failure', 173)
    argv = call.call_args.args[0]
    assert '--offline' in argv and call.call_args.kwargs['timeout'] == 60
    for flag, value in [('-t', '1'), ('-tb', '1'), ('-ngl', '0'), ('-n', '32')]:
        assert argv[argv.index(flag) + 1] == value

    raises = TestCase().assertRaises
    for change in (dict(verified=False), dict(policy={}), dict(truncated=True), dict(boot_id=''),
                   dict(status=0, output='partial'), dict(network='unknown')):
        with raises(ValueError):
            agents.validate(dict(report['baseline'], **change))
    runs = copy.deepcopy(report['agents'])
    first, second = (r['attempts'][0] for r in runs)
    second['begin_ns'] = first['end_ns']
    with raises(ValueError):
        agents.compare(report['baseline'], runs, 2)
    runs = copy.deepcopy(report['agents'])
    runs[0]['attempts'][0]['test']['boot_id'] = report['baseline']['boot_id']
    with raises(ValueError):
        agents.compare(report['baseline'], runs, 2)
    runs = copy.deepcopy(report['agents'])
    for run in runs:
        run['attempts'][-1]['diff'] = ''
    assert agents.compare(report['baseline'], runs, 2)[1] is None

    # TERM during launcher preparation must not start even the baseline evaluation.
    cancel = threading.Event()
    args.out = tmp / 'build-cancelled'
    with (mock.patch.object(agents, 'model_file', return_value=model),
          mock.patch.object(agents.isolate, 'build', side_effect=lambda *_: cancel.set()),
          mock.patch.object(agents, 'evaluate') as evaluate, raises(InterruptedError)):
        agents.run(args, cancel)
    evaluate.assert_not_called()
    assert not args.out.exists()

    # Exercise the exclusive rename itself, bypassing run's early existence check.
    empty = tmp / 'empty'
    empty.mkdir()
    inode = empty.stat().st_ino
    with raises(FileExistsError):
        agents.publish(empty, report, 'candidate', threading.Event())
    assert empty.stat().st_ino == inode and not list(empty.iterdir())

    broken = tmp / 'broken'
    with mock.patch('builtins.print', side_effect=BrokenPipeError), raises(BrokenPipeError):
        agents.publish(broken, report, 'candidate', threading.Event())
    assert not broken.exists() and not list(tmp.glob('.tera-report-*'))

    # Late interruption, after writing the candidate but before publication completes.
    cancel = threading.Event()
    write = Path.write_text

    def interrupt(path, text):
        written = write(path, text)
        assert path.parent.parent == tmp and not late.exists()
        if path.name == 'selected.go':
            cancel.set()
        return written

    late = tmp / 'late'
    with mock.patch.object(Path, 'write_text', interrupt), raises(InterruptedError):
        agents.publish(late, report, 'candidate', cancel)
    assert not late.exists() and not list(tmp.glob('.tera-report-*')) and originals() == original
    print('all-fail, rejected evidence, unchanged candidates and late cancellation: PASS')


def verify_trials(out, tmp, model):
    original = originals()
    baseline = original['price.go']
    command = [sys.executable, '-B', agents.__file__, '--model', model]
    env = child_environment(tmp)
    invalid = tmp / 'invalid'
    invalid.write_bytes(b'not a model')
    # A custom empty target must not silently use the repository's built terra.
    with mock.patch.dict(os.environ, CARGO_TARGET_DIR=str(tmp / 'missing-target')):
        custom = child_environment(tmp)
        assert Path(custom['CARGO_TARGET_DIR']) == (tmp / 'missing-target').resolve()
        result = subprocess.run([*command[:-1], invalid, tmp / 'rejected'],
                                env=custom, capture_output=True, timeout=10)
        assert result.returncode == 125 and b'build Linux/arm64 terra' in result.stderr
    for option, value in [('--jobs', 0), ('--jobs', 3), ('--attempts', 0), ('--attempts', 4)]:
        result = subprocess.run([*command, option, str(value), tmp / 'rejected'], env=env, capture_output=True)
        assert result.returncode == 2
    result = subprocess.run([*command[:-1], invalid, tmp / 'rejected'], env=env, capture_output=True)
    assert result.returncode == 125 and b'model digest mismatch' in result.stderr
    assert not (tmp / 'rejected').exists() and not list(tmp.glob('tera-agents-*'))
    subprocess.run([*command, out], check=True, env=env, timeout=500)
    report = check_report(out, baseline, 3)
    passing = [r for r in report['agents'] if r['attempts'][-1]['decision'] == 'eligible']
    pick = min(passing, key=lambda r: (len(r['attempts']), r['id']))
    assert [r['id'] for r in report['agents'] if r['decision'] == 'selected'] == [report['selected']] == [pick['id']]
    last = pick['attempts'][-1]
    selected = (out / 'selected.go').read_text()
    assert selected.encode() != baseline and hashlib.sha256(selected.encode()).hexdigest() == last['candidate_sha256']
    assert last['diff'] == ''.join(difflib.unified_diff(baseline.decode().splitlines(True), selected.splitlines(True),
                                                       fromfile='a/price.go', tofile='b/price.go'))
    assert sorted(p.name for p in out.iterdir()) == ['comparison.json', 'selected.go']
    assert originals() == original and not list(tmp.glob('tera-agents-*'))
    controls(tmp, model, original, report)
    rejected = subprocess.run([*command, out], env=env, capture_output=True, timeout=10)
    assert rejected.returncode == 125 and (out / 'selected.go').read_text() == selected
    interrupted = tmp / 'cancelled'
    with subprocess.Popen([*command, interrupted], env=env, stdout=subprocess.PIPE, text=True) as proc:
        try:
            for line in proc.stdout:
                if 'Two agents ready' in line:
                    proc.terminate()
                    break
            assert proc.wait(timeout=180) == 130
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait()
    assert not interrupted.exists() and not list(tmp.glob('tera-agents-*'))
    assert originals() == original
    print('digest refusal, existing output preserved, live SIGTERM: 130; workspaces removed; source unchanged')
    print('source sha256', hashlib.sha256(baseline).hexdigest())


if __name__ == '__main__':
    if len(sys.argv) != 2 or not __debug__ or not os.environ.get('TERA_MODEL'):
        raise SystemExit('usage: TERA_MODEL=/path/to/model.gguf python3 -B tests/agent_trials.py NEW_REPORT')
    with tempfile.TemporaryDirectory(prefix='tera-live-model-') as directory:
        root = Path(directory)
        verify_trials(Path(sys.argv[1]).resolve(), root, Path(os.environ['TERA_MODEL']).resolve(strict=True))
    assert not root.exists()
    print('Agent tests: PASS, temporary workspaces removed')
