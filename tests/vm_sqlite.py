"""Restore an unmodified SQLite CLI with an open in-memory transaction."""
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
import time
from unittest.mock import patch

from vm import BUSYBOX, DIGEST, REPO

sys.path.insert(0, str(REPO))
from tools.console_image import INIT
from tools.vm_branch import Channel, ChannelClosed, _command, _machine, branch, handle_cancellation


# Alpine v3.22/main/aarch64. Copy regular payloads under the loader's lookup
# names, not the APK symlinks. The CLI includes the SQLite engine.
PACKAGES = [
    (BUSYBOX.rsplit('/', 1)[1], DIGEST, 'bin/busybox.static', 'bin/busybox'),
    ('sqlite-3.49.2-r2.apk', 'fa8720a459a2d177c91ea2db890bc6a4b9126aec7107a067e819d737481ad36d',
     'usr/bin/sqlite3', 'bin/sqlite3'),
    ('musl-1.2.5-r13.apk', 'd616c430bcbe0bf452b7f6ea2669f2cad14e85644a7599f4f495115d021742ef',
     'lib/ld-musl-aarch64.so.1', 'lib/ld-musl-aarch64.so.1'),
    ('readline-8.2.13-r1.apk', '334af29dbf6b5a71a87af4d6a58e2967a8f711a51d00093de0e1498daf83ceb2',
     'usr/lib/libreadline.so.8.2', 'lib/libreadline.so.8'),
    ('libncursesw-6.5_p20250503-r0.apk', '419b375e8a4345e7172b1f0f3a3c57db61374f5408cdb875d9e860bd4c243aca',
     'usr/lib/libncursesw.so.6.5', 'lib/libncursesw.so.6'),
]
LIMIT = 4 * 1024 * 1024
PROGRAM = '/bin/sqlite3 -batch -bail -list -noheader :memory: || exec /bin/busybox poweroff -f'
PREFIX = b'''CREATE TABLE stock(id INTEGER PRIMARY KEY, qty INTEGER);
INSERT INTO stock VALUES(1,20),(2,10);
BEGIN;
UPDATE stock SET qty=qty-3 WHERE id=1;
SELECT 'pending',sum(qty) FROM stock;
'''
SPLIT = b'pending|27'
QUERY = b'SELECT id,qty FROM stock ORDER BY id;\n.quit\n'
COMMIT = b'COMMIT;\n' + QUERY
ROLLBACK = b'ROLLBACK;\n' + QUERY
INVALID = b'INSERT INTO stock VALUES(1,99);\n'


def payload(name, digest, member, apk_dir):
    source = os.environ.get('TERA_BUSYBOX_APK') if digest == DIGEST else None
    if source or apk_dir:
        path = Path(source) if source else apk_dir / name
        if path.is_symlink() or not path.is_file():
            raise ValueError(f'expected regular file: {path}')
        with path.open('rb') as f:
            data = f.read(LIMIT + 1)
    else:
        url = BUSYBOX.rsplit('/', 1)[0] + '/' + name
        with tempfile.TemporaryFile() as f:
            subprocess.run(['curl', '-q', '-fsS', '--max-time', '30', '--max-filesize', str(LIMIT), url],
                           stdout=f, check=True, timeout=35)
            f.seek(0)
            data = f.read(LIMIT + 1)
    if len(data) > LIMIT or hashlib.sha256(data).hexdigest() != digest:
        raise ValueError(f'unexpected APK size or digest: {name}')
    with tarfile.open(fileobj=io.BytesIO(data), mode='r:gz', ignore_zeros=True) as apk:
        entry = apk.getmember(member)
        if not entry.isfile() or not 0 < entry.size <= LIMIT:
            raise ValueError(f'unexpected APK member: {member}')
        return apk.extractfile(entry).read(entry.size)


def make_image(root, apk_dir):
    for directory in ['bin', 'lib', 'dev', 'proc']:
        (root / directory).mkdir()
    for name, digest, member, dest in PACKAGES:
        (root / dest).write_bytes(payload(name, digest, member, apk_dir))
        (root / dest).chmod(0o755)
    (root / 'init').write_text(INIT.replace('@PROGRAM@', PROGRAM))
    (root / 'init').chmod(0o755)
    subprocess.run(['tar', '--format', 'iso9660', '-cf', 'guest.iso', 'bin', 'lib', 'dev', 'proc', 'init'],
                   cwd=root, env=dict(os.environ, COPYFILE_DISABLE='1'), check=True, timeout=30)
    return root / 'guest.iso'


def trial(kernel, image, tails, fail=False):
    children, sent, errors = [], [], []
    launch, send, line = subprocess.Popen, Channel.send, Channel.line

    def observe_launch(args, **kwargs):
        if children:
            assert children[0].returncode == 0 and '-incoming' in args
        else:
            assert '-incoming' not in args
        child = launch(args, **kwargs)
        children.append(child)
        return child

    def observe_send(channel, data):
        if not data.startswith(b'{'):  # exclude QMP commands
            sent.append((len(children), data))
        send(channel, data)

    def observe_line(channel):
        output = line(channel)
        if b'UNIQUE constraint failed: stock.id' in output:
            errors.append(len(children))
        return output

    with (patch.object(tempfile, 'tempdir', str(image.parent)),
          patch.object(subprocess, 'Popen', observe_launch),
          patch.object(Channel, 'send', observe_send),
          patch.object(Channel, 'line', observe_line)):
        try:
            result = branch(kernel, image, PREFIX, tails, ready=b'READY', split=SPLIT, done=b'DONE')
        except ChannelClosed:
            if not fail:
                raise
            result = None
        else:
            assert not fail, 'accepted incomplete SQLite run'
    expected = tails[:2] if fail else tails
    assert sent == list(enumerate([PREFIX, *expected], 1))
    assert len(children) == len(sent) and all(c.returncode == 0 for c in children[:-1])
    assert children[-1].returncode is not None
    assert fail or children[-1].returncode == 0
    assert errors == ([3] if fail else [])
    assert not list(image.parent.glob('tera-branch-*'))
    return result


def verify(kernel, apk_dir):
    with tempfile.TemporaryDirectory(prefix='tera-sqlite-') as tmp:
        image = make_image(Path(tmp), apk_dir)
        controls = {}
        for tail in [COMMIT, ROLLBACK]:
            with _machine(_command(kernel, image), tmp, time.monotonic() + 30, False) as (_, console):
                console.through(b'READY')
                console.send(PREFIX + tail)
                boot, pending, *rows, end = console.through(b'DONE')
                assert boot == end and pending == SPLIT
                controls[tail] = rows
        assert controls == {COMMIT: [b'1|17', b'2|10'], ROLLBACK: [b'1|20', b'2|10']}
        tails = [COMMIT, ROLLBACK, COMMIT]
        (boot,), after = trial(kernel, image, tails)
        assert re.fullmatch(b'[0-9a-f-]{36}', boot)
        assert after == [[*controls[tail], boot] for tail in tails]
        trial(kernel, image, [COMMIT, INVALID, ROLLBACK], fail=True)
    print('SQLite: PASS; prefix once, source exited, same boot, commit/rollback/commit match controls, cleanup OK')


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('assertions required')
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kernel', default='/Applications/Docker.app/Contents/Resources/linuxkit/kernel')
    parser.add_argument('--apk-dir', type=Path, help='read pinned APKs locally; never download')
    options = parser.parse_args()
    handle_cancellation()
    verify(options.kernel, options.apk_dir)
