"""Resume an ordinary, unmodified BusyBox awk process in fresh QEMU processes."""
import argparse
import hashlib
import io
import os
from pathlib import Path
import re
import subprocess
import sys
import tarfile
import tempfile
from unittest.mock import patch

from vm import BUSYBOX, DIGEST, REPO

sys.path.insert(0, str(REPO))
from tools.vm_branch import branch


INIT = r'''#!/bin/busybox sh
set -eu
[ -c /dev/ttyAMA0 ] || /bin/busybox mount -t devtmpfs devtmpfs /dev
exec </dev/ttyAMA0 >/dev/ttyAMA0 2>&1
/bin/busybox stty raw -echo
/bin/busybox mount -t proc proc /proc
echo READY
/bin/busybox cat /proc/sys/kernel/random/boot_id
# A three-item running total. The application does not know about the split.
/bin/busybox awk '
! /^-?[0-9]+$/ { exit 1 }
{ total += $1; print NR, total; fflush() }
NR == 3 { exit }
' || exec /bin/busybox poweroff -f
/bin/busybox cat /proc/sys/kernel/random/boot_id
echo DONE
exec /bin/busybox poweroff -f
'''


def make_image(root):
    package = subprocess.check_output(['curl', '-fsSL', '--max-time', '30', BUSYBOX])
    if hashlib.sha256(package).hexdigest() != DIGEST:
        raise ValueError('unexpected BusyBox package digest')
    for directory in ['bin', 'dev', 'proc']:
        (root / directory).mkdir()
    with tarfile.open(fileobj=io.BytesIO(package), mode='r:gz', ignore_zeros=True) as apk:
        (root / 'bin/busybox').write_bytes(apk.extractfile('bin/busybox.static').read())
    (root / 'bin/busybox').chmod(0o755)
    (root / 'init').write_text(INIT)
    (root / 'init').chmod(0o755)
    subprocess.run(['tar', '--format', 'iso9660', '-cf', 'guest.iso', 'bin', 'dev', 'proc', 'init'],
                   cwd=root, env=dict(os.environ, COPYFILE_DISABLE='1'), check=True)
    return root / 'guest.iso'


def verify(kernel):
    with tempfile.TemporaryDirectory(prefix='tera-awk-') as tmp:
        image = make_image(Path(tmp))

        def split(tails):
            return branch(kernel, image, b'41\n12\n', tails,
                          ready=b'READY', split=b'2 53', done=b'DONE')

        # Observe the actual child processes and the private snapshot directory.
        children = []
        launch = subprocess.Popen

        def observe(*args, **kwargs):
            child = launch(*args, **kwargs)
            children.append(child)
            return child

        with patch.object(tempfile, 'tempdir', tmp), patch.object(subprocess, 'Popen', observe):
            before, after = split([b'5\n', b'-17\n', b'5\n'])
            boot, first = before
            if not re.fullmatch(b'[0-9a-f-]{36}', boot) or first != b'1 41':
                raise RuntimeError('unexpected initial running total')
            if after != [[b'3 58', boot], [b'3 36', boot], [b'3 58', boot]]:
                raise RuntimeError('restored boot, line number or running total did not match')
            if len(children) != 4 or any(c.returncode != 0 for c in children):
                raise RuntimeError('expected one source and three clean restores')
            try:
                split([b'5\n', b'invalid\n', b'5\n'])
            except RuntimeError as error:
                if 'closed before expected response' not in str(error):
                    raise
            else:
                raise RuntimeError('unexpected guest shutdown accepted')
        if len(children) != 7 or any(c.returncode is None for c in children):
            raise RuntimeError('unexpected VM count or unreaped child')
        if list(Path(tmp).glob('tera-branch-*')):
            raise RuntimeError('temporary VM state still present')
    print('VM branch: PASS; 3 restores, same boot, totals 58/36/58; early shutdown refused, cleanup OK')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kernel', default='/Applications/Docker.app/Contents/Resources/linuxkit/kernel')
    verify(parser.parse_args().kernel)
