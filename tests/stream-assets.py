"""Cross-build /stream for the disconnected arm64 Linux VM (Apple Silicon)."""
from pathlib import Path
import runpy
import shutil
import subprocess
import sys
import tempfile

SOURCES = Path(__file__).resolve().parents[1] / 'fixtures/stream'
REPLAY = runpy.run_path(str(Path(__file__).with_name('replay-assets.py')))
LOADER = REPLAY['LOADER']


def stage(tmp, iso):
    unpack = REPLAY['unpack']
    unpack(tmp, 'musl', 'd616c430bcbe0bf452b7f6ea2669f2cad14e85644a7599f4f495115d021742ef')
    unpack(tmp, 'musl-dev', '9d100736f645f15c01da723c9bafd8a843ae847ef4334aa4c0f53405dcfa4dff')
    (tmp / 'lib/libc.so').symlink_to(Path(LOADER).name)
    sysroot = subprocess.check_output(['rustc', '--print', 'sysroot'], text=True).strip()
    lld = Path(sysroot) / 'lib/rustlib/aarch64-apple-darwin/bin/rust-lld'
    root = tmp / 'stream'
    for sub in ('bin', 'lib', 'proc', 'data'):
        (root / sub).mkdir(parents=True)
    shutil.copyfile(tmp / LOADER, root / LOADER)
    (root / LOADER).chmod(0o755)
    (root / 'lib/libc.musl-aarch64.so.1').symlink_to(Path(LOADER).name)
    for name, output, flags in [
        ('adapter', 'lib/tera-stream.so', ['-shared']),
        ('count', 'bin/count', ['--dynamic-linker', '/' + LOADER, 'usr/lib/crt1.o']),
    ]:
        subprocess.run(['clang', '--target=aarch64-linux-musl', f'--sysroot={tmp}', '-fPIC',
                        '-Wall', '-Wextra', '-Werror', '-O2', '-c', SOURCES / f'{name}.c',
                        '-o', f'{name}.o'], check=True, cwd=tmp)
        subprocess.run([lld, '-flavor', 'gnu', '-z', 'defs', *flags, f'{name}.o', '-Llib',
                        '-lc', '-o', root / output], check=True, cwd=tmp)
    REPLAY['delayed'](tmp, lld, 'count', iso / 'count-delayed')
    shutil.copytree(root, iso / 'stream', symlinks=True)


if __name__ == '__main__':
    with tempfile.TemporaryDirectory(prefix='tera-stream-') as directory:
        stage(Path(directory), Path(sys.argv[1]))
