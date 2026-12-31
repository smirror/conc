"""Cross-build the offline /replay rootfs for tests/vm.py (Apple Silicon)."""
import hashlib
import io
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile

SOURCES = Path(__file__).resolve().parents[1] / 'fixtures/replay'
ALPINE = 'https://dl-cdn.alpinelinux.org/alpine/v3.22/main/aarch64/'
LOADER = 'lib/ld-musl-aarch64.so.1'


def unpack(directory, package, digest):
    url = f'{ALPINE}{package}-1.2.5-r13.apk'
    data = subprocess.check_output(['curl', '-fsSL', '--max-time', '30', url])
    if hashlib.sha256(data).hexdigest() != digest:
        raise ValueError(f'unexpected {package} package digest')
    with tarfile.open(fileobj=io.BytesIO(data), mode='r:gz', ignore_zeros=True) as apk:
        for member in apk:
            name = member.name
            if member.isfile() and (name.startswith('usr/include/') or name in (LOADER, 'usr/lib/crt1.o')):
                dest = directory / name
                dest.parent.mkdir(parents=True, exist_ok=True)
                dest.write_bytes(apk.extractfile(member).read())


def delayed(tmp, lld, source, output):
    # A separate guest-only executable keeps the real adapter active long
    # enough to signal the recorder after main has produced its output.
    (tmp / 'delay.c').write_text('#include <unistd.h>\n'
                                 '__attribute__((destructor)) static void delay(void) '
                                 '{ usleep(500000); }\n')
    subprocess.run(['clang', '--target=aarch64-linux-musl', f'--sysroot={tmp}', '-fPIC',
                    '-Wall', '-Wextra', '-Werror', '-O2', '-c', 'delay.c'], check=True, cwd=tmp)
    subprocess.run([lld, '-flavor', 'gnu', '-z', 'defs', '--dynamic-linker', '/' + LOADER,
                    'usr/lib/crt1.o', f'{source}.o', 'delay.o', '-Llib', '-lc', '-o', output.resolve()],
                   check=True, cwd=tmp)


def build(tmp, iso):
    unpack(tmp, 'musl', 'd616c430bcbe0bf452b7f6ea2669f2cad14e85644a7599f4f495115d021742ef')
    unpack(tmp, 'musl-dev', '9d100736f645f15c01da723c9bafd8a843ae847ef4334aa4c0f53405dcfa4dff')
    (tmp / 'lib/libc.so').symlink_to(Path(LOADER).name)
    sysroot = subprocess.check_output(['rustc', '--print', 'sysroot'], text=True).strip()
    lld = Path(sysroot) / 'lib/rustlib/aarch64-apple-darwin/bin/rust-lld'
    root = tmp / 'replay'
    for sub in ('bin', 'lib', 'proc', 'data'):
        (root / sub).mkdir(parents=True)
    shutil.copyfile(tmp / LOADER, root / LOADER)
    (root / LOADER).chmod(0o755)
    (root / 'lib/libc.musl-aarch64.so.1').symlink_to(Path(LOADER).name)
    (root / 'data/value').write_text('original\n')
    for name, output, flags in [
        ('adapter', 'lib/conc-test.so', ['-shared']),
        ('save', 'bin/save', ['--dynamic-linker', '/' + LOADER, 'usr/lib/crt1.o']),
    ]:
        subprocess.run(['clang', '--target=aarch64-linux-musl', f'--sysroot={tmp}', '-fPIC',
                        '-Wall', '-Wextra', '-Werror', '-O2', '-c', SOURCES / f'{name}.c',
                        '-o', f'{name}.o'], check=True, cwd=tmp)
        subprocess.run([lld, '-flavor', 'gnu', '-z', 'defs', *flags, f'{name}.o', '-Llib',
                        '-lc', '-o', root / output], check=True, cwd=tmp)
    delayed(tmp, lld, 'save', iso / 'save-delayed')
    shutil.copytree(root, iso / 'replay', symlinks=True)


if __name__ == '__main__':
    with tempfile.TemporaryDirectory(prefix='conc-replay-') as directory:
        build(Path(directory), Path(sys.argv[1]))
