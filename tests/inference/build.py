"""Explicit staging only. Never run a guest binary or access a checkpoint."""
from contextlib import contextmanager
import hashlib
import io
import os
from pathlib import Path
import shutil
import struct
import subprocess
import sys
import tarfile
import tempfile

HERE = Path(__file__).resolve().parent
# karpathy/llama2.c: revision -> (run.c byte count, SHA-256).
PINS = {
    '38c58ac336544ba08a814dea89135b0d07fd7450': (
        38882, 'a634dd9f3396d44ce2e2f36473f9fc807f38666cce035a2c8c43456266ad1664'),
    '2fbf7059aab6f7e44047da1ff5c0ba53057a248e': (
        38545, '9c4f2d5c6ae01b71726d1cc37530d71e60bff0ec7cc012565f16a43c1ca658bd'),
}
MIT = (1063, 'e87b912002f04cdfa837eaf7f70548ab79b9cb62a285495edf575f3da875aec4')
MUSL = 'https://dl-cdn.alpinelinux.org/alpine/v3.22/main/aarch64/musl-dev-1.2.5-r14.apk'
MUSL_SHA = '05893b5ee0b24b77997a8e57e653d3215b3c466d2fda77dc4f7240dd0b102015'


def fetch(tmp, url, digest):
    data = subprocess.run(['curl', '-q', '-fsS', '--max-time', '30', url], cwd=tmp,
                          stdout=subprocess.PIPE, check=True).stdout
    if hashlib.sha256(data).hexdigest() != digest:
        raise ValueError(f'digest mismatch: {url}')
    return data


def source(tmp, revision, name, pin):
    size, digest = pin
    url = f'https://raw.githubusercontent.com/karpathy/llama2.c/{revision}/{name}'
    data = fetch(tmp, url, digest)
    if len(data) != size:
        raise ValueError(f'size mismatch: {url}')
    return data


def sysroot(tmp):
    data = fetch(tmp, MUSL, MUSL_SHA)
    with tarfile.open(fileobj=io.BytesIO(data), mode='r:gz', ignore_zeros=True) as apk:
        for member in apk:
            path = Path(member.name)
            if not member.isfile() or '..' in path.parts:
                continue
            if path.is_relative_to('usr/include') or member.name in ('usr/lib/crt1.o', 'usr/lib/libc.a'):
                dest = tmp / path
                dest.parent.mkdir(parents=True, exist_ok=True)
                dest.write_bytes(apk.extractfile(member).read())


def verify(path):
    data = path.read_bytes()
    if data[:7] != b'\x7fELF\x02\x01\x01' or struct.unpack_from('<HH', data, 16) != (2, 183):
        raise ValueError('expected little-endian ELF64 AArch64 ET_EXEC')
    offset, = struct.unpack_from('<Q', data, 32)
    size, count = struct.unpack_from('<HH', data, 54)
    types = {struct.unpack_from('<I', data, offset + i * size)[0] for i in range(count)}
    if size != 56 or 1 not in types or types & {2, 3}:  # LOAD required; no DYNAMIC or INTERP
        raise ValueError('not a static executable')


@contextmanager
def stage(work):
    """Download verified build inputs; yield {revision: (ELF, MIT notice)} Paths.

    Both paths expire on context exit. Install one ELF as /bin/infer in the guest.
    """
    with tempfile.TemporaryDirectory(dir=work) as directory:
        tmp = Path(directory)
        rust = subprocess.run(['rustc', '--print', 'sysroot'], cwd=tmp, check=True,
                              stdout=subprocess.PIPE, text=True).stdout.strip()
        lld = Path(rust) / 'lib/rustlib/aarch64-apple-darwin/bin/rust-lld'
        sysroot(tmp)
        staged = {}
        for revision, pin in PINS.items():
            notice = source(tmp, revision, 'LICENSE', MIT)
            if not notice.startswith(b'MIT License\n'):
                raise ValueError('unexpected license')
            run = source(tmp, revision, 'run.c', pin)
            core, marker, _ = run.partition(b'// The Byte Pair Encoding (BPE) Tokenizer')
            if not marker:
                raise ValueError('unexpected run.c layout')
            (tmp / 'transformer.h').write_bytes(core)
            out = tmp / revision
            out.mkdir(mode=0o700)
            exe = out / 'infer'
            license_path = out / 'LICENSE'
            license_path.write_bytes(notice)
            subprocess.run(['clang', '--target=aarch64-linux-musl', f'--sysroot={tmp}', '-I.',
                            '-O2', '-ffp-contract=off', '-c', HERE / 'infer.c', '-o', 'infer.o'],
                           cwd=tmp, check=True, env={**os.environ, 'TMPDIR': directory})
            subprocess.run([lld, '-flavor', 'gnu', '--threads=1', '-static', 'usr/lib/crt1.o',
                            'infer.o', 'usr/lib/libc.a', '-o', exe], cwd=tmp, check=True)
            verify(exe)
            staged[revision] = (exe, license_path)
        yield staged


# karpathy/tinyllamas, revision 0bd21da7698eaf29a0d7de3992de8a46ef624add.
# The upstream loader trusts the header. Only stage the two exact checkpoints.
MODELS = {
    'stories15M.bin': (60816028, 'cd590644d963867a2b6e5a1107f51fad663c41d79c149fbecbbb1f95fa81f49a'),
    'stories42M.bin': (167020572, '9f65a1000e17d0bc167dd6332e0ce5119a0222a3d920cead5bce413bfab2ee7b'),
}


def prepare(root, models):
    if not models.is_absolute() or models.resolve(strict=True) != models:
        raise ValueError('provide an absolute, trusted model directory without links')
    for label, (name, (size, digest)) in zip('ab', MODELS.items(), strict=True):
        src = models / name
        dest = root / f'model-{label}'
        if src.is_symlink() or not src.is_file() or src.stat().st_size != size:
            raise ValueError('unexpected checkpoint')
        with src.open('rb') as stream, dest.open('xb') as out:
            shutil.copyfileobj(stream, out)
        with dest.open('rb') as stream:
            if hashlib.file_digest(stream, 'sha256').hexdigest() != digest:
                raise ValueError('untrusted checkpoint')
        dest.chmod(0o444)
    with stage(root.parent) as engines:
        for label, (exe, notice) in zip('ab', engines.values(), strict=True):
            shutil.copy(exe, root / f'engine-{label}')
            shutil.copy(notice, root / f'LICENSE-{label}')
    if (root / 'engine-a').read_bytes() == (root / 'engine-b').read_bytes():
        raise ValueError('engine binaries must differ')


if __name__ == '__main__':
    prepare(Path(sys.argv[1]), Path(sys.argv[2]))
