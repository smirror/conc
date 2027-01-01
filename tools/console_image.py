"""Build a read-only, synthetic console fixture from a pinned arm64 BusyBox."""
import hashlib
import io
import os
import shutil
import subprocess
import tarfile

DIGEST = '109b73f1c6cddcc7b4f16daf95fa2c2b907c80fe19287978a30f84c5efdc336c'
INIT = r'''#!/bin/busybox sh
set -eu
[ -c /dev/ttyAMA0 ] || /bin/busybox mount -t devtmpfs devtmpfs /dev
exec </dev/ttyAMA0 >/dev/ttyAMA0 2>&1
/bin/busybox stty raw -echo
/bin/busybox mount -t proc proc /proc
echo READY
/bin/busybox cat /proc/sys/kernel/random/boot_id
@PROGRAM@
/bin/busybox cat /proc/sys/kernel/random/boot_id
echo DONE
exec /bin/busybox poweroff -f
'''


def image(root, program, package, *, terra=None, tera=None):
    if tera is not None:  # Legacy fixture keyword, not a second guest executable.
        if terra is not None:
            raise ValueError('supply only one guest executable')
        terra = tera
    if hashlib.sha256(package).hexdigest() != DIGEST:
        raise ValueError('unexpected BusyBox package digest')
    for directory in ['bin', 'dev', 'proc']:
        (root / directory).mkdir()
    with tarfile.open(fileobj=io.BytesIO(package), mode='r:gz', ignore_zeros=True) as apk:
        (root / 'bin/busybox').write_bytes(apk.extractfile('bin/busybox.static').read())
    (root / 'bin/busybox').chmod(0o755)
    if terra is not None:
        shutil.copyfile(terra, root / 'bin/terra')
        (root / 'bin/terra').chmod(0o755)
    (root / 'init').write_text(INIT.replace('@PROGRAM@', program))
    (root / 'init').chmod(0o755)
    subprocess.run(['tar', '--format', 'iso9660', '-cf', 'guest.iso', 'bin', 'dev', 'proc', 'init'],
                   cwd=root, env=dict(os.environ, COPYFILE_DISABLE='1'), check=True, timeout=30)
    return root / 'guest.iso'
