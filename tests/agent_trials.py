"""End-to-end local model inference, VM tests, comparison and cancellation."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'tools'))
import agent_trials as agents


def run(out, tmp, model):
    baseline = (agents.FIXTURE / 'price.go').read_bytes()
    command = [sys.executable, '-B', agents.__file__, '--model', model]
    env = agents.environment(tmp)
    invalid = tmp / 'invalid'
    invalid.write_bytes(b'not a model')
    result = subprocess.run([*command[:-1], invalid, tmp / 'rejected'], env=env, capture_output=True)
    assert result.returncode == 125 and b'model digest mismatch' in result.stderr
    assert not (tmp / 'rejected').exists() and not list(tmp.glob('tera-agents-*'))
    subprocess.run([*command, out], check=True, env=env, timeout=500)
    report = json.loads((out / 'comparison.json').read_bytes())
    assert len(report['agents']) == 2 and report['overlap_ns'] > 0
    assert report['baseline']['status'] == 1
    profile = report['policy']
    assert profile['timeout_ms'] == 2000 and profile['access'] == {'execute': ['/bin'], 'write': ['/out']}
    assert profile['limits'] == {'cpu_quota_us': 100000, 'memory_bytes': 268435456, 'pids': 64}
    boots = {report['baseline']['boot_id']}
    for agent in report['agents']:
        for attempt in agent['attempts']:
            result = attempt['test']
            assert result['verified'] and result['network'].endswith('ENETUNREACH')
            assert result['boot_id'] not in boots
            boots.add(result['boot_id'])
    pick = next(a for a in report['agents'] if a['id'] == report['selected'])
    last = pick['attempts'][-1]
    assert last['test']['status'] == 0 and '5 cases passed' in last['test']['output']
    selected = (out / 'selected.go').read_text()
    assert selected.encode() != baseline and ('+' + selected.splitlines()[-2] + '\n') in last['diff']
    assert sorted(p.name for p in out.iterdir()) == ['comparison.json', 'selected.go']
    assert not list(tmp.glob('tera-agents-*'))
    print('verified CPU/memory/pids + 2s deadline, independent offline boots:', len(boots), flush=True)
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
    assert (agents.FIXTURE / 'price.go').read_bytes() == baseline
    print('digest refusal, existing output preserved, live SIGTERM: 130; workspaces removed; source unchanged')
    print('source sha256', hashlib.sha256(baseline).hexdigest())


if __name__ == '__main__':
    if len(sys.argv) != 2 or not __debug__:
        raise SystemExit('usage: python3 -B tests/agent_trials.py NEW_REPORT')
    with tempfile.TemporaryDirectory(prefix='tera-live-model-') as directory:
        root = Path(directory)
        source = os.environ.get('TERA_MODEL')
        model = agents.model_file(Path(source) if source else None, root, agents.environment(root))
        run(Path(sys.argv[1]).resolve(), root, model)
    assert not root.exists()
    print('Agent tests: PASS, temporary model area removed')
