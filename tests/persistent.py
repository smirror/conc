"""Cold restore across two offline VMs. Only a synthetic bundle crosses boots."""
import argparse
import base64
import json
from pathlib import Path
import re
import shutil
import sys
import tempfile

import vm


def phase(root, name, kernel, archive=None):
    d = root / name
    iso = d / 'iso'
    shutil.copytree(root / 'common', iso, symlinks=True)
    shutil.copy(vm.TESTS / 'persistent' / f'{name}.sh', iso / 'tests/exchange.sh')
    (iso / 'stage').write_text('SUITES="exchange"\n' + (vm.TESTS / 'guest.sh').read_text())
    if archive is not None:
        (iso / 'checkpoint.tar').write_bytes(archive)
    output = vm.boot(d, kernel)
    log, _, rest = output.partition('BEGIN-CHECKPOINT')
    payload, _, tail = rest.partition('END-CHECKPOINT')
    lines = (log + tail).splitlines()
    for line in lines:
        if line.startswith(('SAVED ', 'RESTORED ', 'CONTROL ', 'REJECTED ', 'checkpoint ', '{"boot_id"')):
            print(line)
    if 'VM-TEST-PASS' not in lines:
        raise RuntimeError('guest failed: ' + '\n'.join(lines[-10:]))
    return lines, payload


def check_reports(lines, operation, saved, boot, count):
    reports = [json.loads(line) for line in lines if line.startswith('{')]
    if len(reports) != count or any(
            report.get('operation') != operation or report.get('format') != 'tera.cooperative.v1'
            or report.get('saved_boot_id') != saved or report.get('boot_id') != boot
            for report in reports):
        raise RuntimeError(f'inconsistent {operation} reports or boot IDs')


def verify(root, kernel):
    common = root / 'common'
    vm.stage(common, [], False)
    vm.run(sys.executable, vm.TESTS / 'checkpoint-assets.py', common)
    first, payload = phase(root, 'save', kernel)
    [(_, old, nonce)] = [line.split() for line in first if line.startswith('SAVED ')]
    check_reports(first, 'save', old, old, 1)
    rows = [line.split() for line in first if line.startswith('CONTROL ')]
    controls = {name: digest for _, name, digest in rows}
    if (len(rows) != 2 or set(controls) != {'a', 'b'} or controls['a'] == controls['b']
            or not all(re.fullmatch('[0-9a-f]{64}', digest) for digest in controls.values())):
        raise RuntimeError('expected two distinct uninterrupted controls')
    bundle = base64.b64decode(''.join(payload.split()), validate=True)
    if not 0 < len(bundle) < 65536 or not re.fullmatch('[0-9a-f]{32}', nonce):
        raise RuntimeError('incomplete checkpoint')
    # No host directory or disk is shared; VM #1 has already stopped.
    second, _ = phase(root, 'restore', kernel, bundle)
    rows = [line.split() for line in second if line.startswith('RESTORED ')]
    if len(rows) != 2 or {row[1] for row in rows} != {'a', 'b'} or len({row[2] for row in rows}) != 1:
        raise RuntimeError('missing or inconsistent restores')
    for _, name, boot, restored, count, digest in rows:
        if (boot == old or nonce != restored or digest != controls[name]
                or count != {'a': '5', 'b': '4'}[name]):
            raise RuntimeError('boot identity, saved state or invoice mismatch')
    check_reports(second, 'restore', old, rows[0][2], 2)
    faults = ('version', 'architecture', 'program', 'manifest', 'snapshot', 'state',
              'empty', 'missing', 'corrupt', 'mode', 'bad_input')
    rejected = [line for line in second if line.startswith('REJECTED ')]
    if sorted(rejected) != sorted(f'REJECTED {fault} exit=125' for fault in faults):
        raise RuntimeError('missing or unexpected refusal controls')
    if 'checkpoint original preserved; failed output removed' not in second:
        raise RuntimeError('missing preservation or cleanup check')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kernel', default='/Applications/Docker.app/Contents/Resources/linuxkit/kernel')
    with tempfile.TemporaryDirectory(prefix='tera-durable-') as tmp:
        verify(Path(tmp), parser.parse_args().kernel)
    if Path(tmp).exists():
        raise RuntimeError('temporary VM directory still present')
    print('persistent: PASS; independent boots, both uninterrupted controls matched, temporary disks removed')
