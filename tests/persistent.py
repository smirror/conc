"""Cold restore across two offline VMs. Only a synthetic bundle crosses boots."""
import argparse
import base64
from pathlib import Path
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


def verify(root, kernel):
    common = root / 'common'
    vm.stage(common, [], False)
    vm.run(sys.executable, vm.TESTS / 'checkpoint-assets.py', common)
    first, payload = phase(root, 'save', kernel)
    _, old, nonce = next(line.split() for line in first if line.startswith('SAVED '))
    controls = {name: digest for _, name, digest in
                (line.split() for line in first if line.startswith('CONTROL '))}
    bundle = base64.b64decode(''.join(payload.split()), validate=True)
    if not 0 < len(bundle) < 65536 or len(nonce) != 32 or set(controls) != {'a', 'b'}:
        raise RuntimeError('incomplete checkpoint or controls')
    # No host directory or disk is shared; VM #1 has already stopped.
    second, _ = phase(root, 'restore', kernel, bundle)
    rows = [line.split() for line in second if line.startswith('RESTORED ')]
    if len(rows) != 2 or {row[1] for row in rows} != {'a', 'b'} or len({row[2] for row in rows}) != 1:
        raise RuntimeError('missing or inconsistent restores')
    for _, name, boot, restored, count, digest in rows:
        if (boot == old or nonce != restored or digest != controls[name]
                or count != {'a': '5', 'b': '4'}[name]):
            raise RuntimeError('boot identity, saved state or invoice mismatch')
    if controls['a'] == controls['b']:
        raise RuntimeError('controls must differ')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kernel', default='/Applications/Docker.app/Contents/Resources/linuxkit/kernel')
    with tempfile.TemporaryDirectory(prefix='tera-durable-') as tmp:
        verify(Path(tmp), parser.parse_args().kernel)
    if Path(tmp).exists():
        raise RuntimeError('temporary VM directory still present')
    print('persistent: PASS; independent boots, both uninterrupted controls matched, temporary disks removed')
