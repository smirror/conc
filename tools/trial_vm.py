"""Evaluate two tiny trusted arm64 test programs from one prepared VM."""
import base64
from contextlib import contextmanager
import hashlib
import os
from pathlib import Path
import re
import tempfile
import time

from .console_image import image
from .vm_branch import checkpoint

# No host path, model text or shell command crosses the serial port. Only
# bounded test images built from the pinned fixture and expression grammar.
PROGRAM = r'''b=/bin/busybox
read -r start
[ "$start" = prepare ]
$b mkdir /dev/test
$b mount -t tmpfs -o size=64k,nr_inodes=8,nosuid,nodev tmpfs /dev/test
cd /dev/test
echo SPLIT
[ ! -e candidate ]
IFS= read -r encoded
printf '%s' "$encoded" | $b base64 -d >candidate
$b chmod 500 candidate
$b sha256sum candidate
read -r run
[ "$run" = run ]
code=0
(ulimit -t 2; ulimit -v 32768; exec /bin/busybox timeout -s KILL 2 ./candidate </dev/null) || code=$?
echo "exit=$code"
read -r finish
[ "$finish" = finish ]'''


BOOT_ID = re.compile(r'[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}')


def _evaluate(snapshot, binaries):
    if len(binaries) != 2 or any(not blob.startswith(b'\x7fELF') or len(blob) > 3000 for blob in binaries):
        raise ValueError('expected two bounded test images')
    boot, = snapshot.before
    if not BOOT_ID.fullmatch(boot.decode('ascii')):
        raise RuntimeError('missing source VM identity')
    with snapshot.restore(2, timeout=30) as machines:
        if machines[0][0].pid == machines[1][0].pid:
            raise RuntimeError('expected distinct VM processes')
        consoles = [console for _, console in machines]
        for console, blob in zip(consoles, binaries, strict=True):
            console.send(base64.b64encode(blob) + b'\n')
        for console, blob in zip(consoles, binaries, strict=True):
            if console.line() != hashlib.sha256(blob).hexdigest().encode() + b'  candidate':
                raise RuntimeError('guest build digest mismatch')
        # Both verified guests wait at run, then both wait at finish. Measure
        # their common live window, not simultaneous CPU time in the test.
        begin = time.monotonic_ns()
        for console in consoles:
            console.send(b'run\n')
        rows = []
        for index, console in enumerate(consoles):
            output = console.line().decode('ascii')
            status = console.line()
            if status not in (b'exit=0', b'exit=1'):
                raise RuntimeError('incomplete test execution')
            rows.append(dict(boot_id=boot.decode(), index=index, output=output, status=int(status[-1:])))
        overlap = time.monotonic_ns() - begin
        for console, row in zip(consoles, rows):
            row['overlap_ns'] = overlap
            console.send(b'finish\n')
            if console.through(b'DONE') != [boot]:
                raise RuntimeError('restored boot mismatch')
    return rows


@contextmanager
def prepared(kernel):
    path = os.environ.get('TERA_BUSYBOX_APK')
    if not path:
        raise ValueError('set TERA_BUSYBOX_APK to the pinned local BusyBox package')
    with tempfile.TemporaryDirectory(prefix='tera-eval-') as tmp:
        with Path(path).open('rb') as f:
            iso = image(Path(tmp), PROGRAM, f.read(4 * 1024 * 1024))
        with checkpoint(kernel, iso, b'prepare\n', ready=b'READY', split=b'SPLIT', cow=True,
                        measure=False, timeout=30) as snapshot:
            yield lambda binaries: _evaluate(snapshot, binaries)
