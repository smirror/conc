"""Resume unmodified BusyBox awk and bc processes in fresh QEMU processes."""
import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import tarfile
import tempfile
import time
from unittest.mock import patch

from vm import BUSYBOX, DIGEST, REPO

sys.path.insert(0, str(REPO))
from tools.vm_branch import Channel, _command, _machine, branch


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

AWK = r'''/bin/busybox awk '
! /^-?[0-9]+$/ { exit 1 }
{ total += $1; print NR, total; fflush() }
NR == 3 { exit }
' || exec /bin/busybox poweroff -f'''
# Pipe five lines without the interactive terminal editor or input echo.
BC = r'''for i in 1 2 3 4 5; do
    IFS= read -r line
    printf '%s\n' "$line"
done | /bin/busybox bc -q || exec /bin/busybox poweroff -f'''
PREFIX = b'x=17\nx=x*3\nx\n'
TAILS = [b'x+7\nquit\n', b'x*2\nquit\n', b'x+7\nquit\n']


def make_image(root, program=AWK):
    source = os.environ.get('TERA_BUSYBOX_APK')
    package = (Path(source).read_bytes() if source else
               subprocess.check_output(['curl', '-fsSL', '--max-time', '30', BUSYBOX]))
    if hashlib.sha256(package).hexdigest() != DIGEST:
        raise ValueError('unexpected BusyBox package digest')
    for directory in ['bin', 'dev', 'proc']:
        (root / directory).mkdir()
    with tarfile.open(fileobj=io.BytesIO(package), mode='r:gz', ignore_zeros=True) as apk:
        (root / 'bin/busybox').write_bytes(apk.extractfile('bin/busybox.static').read())
    (root / 'bin/busybox').chmod(0o755)
    (root / 'init').write_text(INIT.replace('@PROGRAM@', program))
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
        # Deliver cancellation after the OS has launched QEMU but before the
        # caller receives its handle. The supervisor must still reap it.
        def cancel_at_spawn(*args, **kwargs):
            child = observe(*args, **kwargs)
            signal.raise_signal(signal.SIGINT)
            return child

        with patch.object(tempfile, 'tempdir', tmp), patch.object(subprocess, 'Popen', cancel_at_spawn):
            try:
                split([b'5\n', b'5\n'])
            except KeyboardInterrupt:
                assert len(children) == 8 and children[-1].returncode is not None
            else:
                raise RuntimeError('launch cancellation was ignored')
        if list(Path(tmp).glob('tera-branch-*')):
            raise RuntimeError('temporary VM state still present')
    print('VM branch: PASS; 3 restores, same boot, totals 58/36/58; early shutdown refused, spawn cancelled, cleanup OK')


def verify_bc(kernel):
    with tempfile.TemporaryDirectory(prefix='tera-bc-') as tmp:
        image = make_image(Path(tmp), BC)
        # No stop, migration or restore in either continuous control.
        controls = {}
        for tail in dict.fromkeys(TAILS):
            with _machine(_command(kernel, image), tmp, time.monotonic() + 30, False) as (_, console):
                console.through(b'READY')
                console.send(PREFIX + tail)
                boot, subtotal, value, end = console.through(b'DONE')
                assert boot == end and subtotal == b'51'
                controls[tail] = value
        sent = []
        send = Channel.send

        def observe(channel, data):
            if not data.startswith(b'{'):
                sent.append(data)
            send(channel, data)

        with patch.object(tempfile, 'tempdir', tmp), patch.object(Channel, 'send', observe):
            (boot,), after = branch(kernel, image, PREFIX, TAILS,
                                    ready=b'READY', split=b'51', done=b'DONE')
        assert sent == [PREFIX, *TAILS] and re.fullmatch(b'[0-9a-f-]{36}', boot)
        assert [controls[t] for t in TAILS] == [b'58', b'102', b'58']
        assert after == [[controls[t], boot] for t in TAILS]
        assert not list(Path(tmp).glob('tera-branch-*'))
    print('bc: PASS; prefix once, continuous controls match 58/102/58, same boot, cleanup OK')


def verify_cli(kernel, tera):
    with tempfile.TemporaryDirectory(prefix='tera-cli-') as tmp:
        root = Path(tmp)
        image = make_image(root)
        plan = root / 'plan.json'

        def trial(tails, code):
            plan.write_text(json.dumps(dict(prefix='41\n12\n', ready='READY', split='2 53',
                                            done='DONE', tails=tails)))
            result = subprocess.run([tera, 'vm-branch', kernel, image, plan], cwd=root,
                                    env=dict(os.environ, TMPDIR=tmp), capture_output=True, timeout=85)
            assert result.returncode == code, (result.returncode, result.stderr[-300:])
            assert not list(root.glob('tera-branch-*'))
            return json.loads(result.stdout) if code != 2 else None

        trial(['5\n'], 2)
        same = trial(['5\n', '5\n'], 0)
        diff = trial(['5\n', '-17\n', '5\n'], 1)
        for report, status, changes in [(same, 'same', [None, None]),
                                        (diff, 'different', [None, 1, None])]:
            assert report['status'] == status and report['common']['lines'] == 2
            rows = report['branches']
            assert [r['index'] for r in rows] == list(range(len(changes)))
            assert [r['first_difference'] for r in rows] == changes
            assert all(r['lines'] == 2 and len(r['sha256']) == 64 for r in rows)
            assert [(r['sha256'] == rows[0]['sha256']) for r in rows] == [c is None for c in changes]
        assert trial(['5\n', 'invalid\n'], 125) == {'status': 'incomplete'}
    print('tera vm-branch: PASS; same=0, different=1, invalid=2, incomplete=125, cleanup OK')


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('assertions required')
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kernel', default='/Applications/Docker.app/Contents/Resources/linuxkit/kernel')
    parser.add_argument('--tera', type=Path, help='also exercise the host CLI')
    options = parser.parse_args()
    verify(options.kernel)
    verify_bc(options.kernel)
    if options.tera:
        verify_cli(options.kernel, options.tera.resolve(strict=True))
