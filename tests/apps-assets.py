"""Stage Linux arm64 runtimes and local applications on the offline VM disk."""
from concurrent.futures import ThreadPoolExecutor
import hashlib
import io
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile

SOURCES = Path(__file__).resolve().parents[1] / 'fixtures/apps'
ALPINE = 'https://dl-cdn.alpinelinux.org/alpine/v3.22/main/aarch64/'
PACKAGES = {
    'musl-1.2.5-r13': 'd616c430bcbe0bf452b7f6ea2669f2cad14e85644a7599f4f495115d021742ef',
    'python3-3.12.16-r0': 'd21dd05b578d14c84a735d66d8623e9454bdc18a1b3841815b37948ce3e2aa92',
    'nodejs-22.24.0-r0': '8964b07e17cb5ff49a5f95f1f582cccd02b085ef2f760949dcb543d4c2cb1e4d',
    'ada-libs-2.9.2-r4': '58147891c4ae32752fd81792dfec19c71b8d88661c4aa30db3f26600df33bb28',
    'brotli-libs-1.1.1-r0': 'c4ecb26f02ab93c7e41c019c98bf024bd6d90593be308a003bc516806732500e',
    'c-ares-1.34.9-r0': '9ff2336ef422f2278e0f854ab914c5115747e5621205f85b4d1290c755923e05',
    'icu-data-en-76.1-r1': '2c2d36d47c82d0f6cff1b549044fe3562f327f944971ef367b9c40eeb35aa6e8',
    'icu-libs-76.1-r1': '6c9dd2e6b0ddc6e7d5fd2a21b427799d7ca4f7e8b5aad72d17e84520db3cd249',
    'libcrypto3-3.5.10-r0': 'a22ab2d4e0413ea6ac2d2050b84c7ac609b581d1ecdb3abbc86a350c5fc37c64',
    'libgcc-14.2.0-r6': 'ba1835eec3ad8a120efd3d5020e561d53553a0513763a08f509e3ce6d4baa9ca',
    'libssl3-3.5.10-r0': '2a45d4a4023329815c6fc1c4a18ad59584f00b9cd82a8d64b90519b1034ab399',
    'libstdc++-14.2.0-r6': '0d2f054057a4f932e985a129eccb79908b40964185139a0a609aed3032aba064',
    'nghttp2-libs-1.69.0-r0': '19db967a36f1e041e96240484d94063354f5c837e36d50daa017c2e96393a5e7',
    'simdjson-3.12.0-r0': '5605c691ab62e5a0071d065b5afdd5c3740d763821d689a6bf54e46c95916974',
    'simdutf-7.2.1-r0': 'b20688ad72d096ba903bc77ea92165153427dcf5d25b5b9dcf27e7b4ca7046b9',
    'sqlite-libs-3.49.2-r2': '46eb6bb0fd2aeef5190c5ad78bb82b7acb52475aef6f64b9a87cd118c677a2eb',
    'zlib-1.4-r0': '279972bab4f817182d9617984880bc29471f1d3016f92265be10d71e6f95ca74',
    'zstd-libs-1.6.0-r1': '0d614fab1cf67b1a1258c979a6d3e9875084731ada7bfd499090f083ca506bed',
}


def download(package):
    data = subprocess.check_output(['curl', '-q', '-fsS', '--proto', '=https', '--max-time', '60',
                                    f'{ALPINE}{package}.apk'])
    if hashlib.sha256(data).hexdigest() != PACKAGES[package]:
        raise ValueError(f'unexpected {package} package digest')
    return data


def unpack(root, data):
    # APK v2 concatenates gzip streams. Never install packages or run their hooks.
    with tarfile.open(fileobj=io.BytesIO(data), mode='r:gz', ignore_zeros=True) as apk:
        for member in apk:
            name = member.name
            if not (name in ('usr/bin/python3.12', 'usr/bin/node') or
                    name.startswith(('lib/', 'usr/lib/', 'usr/share/icu/'))):
                continue
            if member.isdir():
                continue
            if '..' in Path(name).parts:
                raise ValueError(f'unsafe archive path: {name}')
            dest = root / name
            dest.parent.mkdir(parents=True, exist_ok=True)
            if member.isfile():
                with dest.open('xb') as output:
                    shutil.copyfileobj(apk.extractfile(member), output)
                if member.mode & 0o111:
                    dest.chmod(0o755)
            elif member.issym():
                # Only relative, same-directory SONAME aliases are needed.
                if '/' in member.linkname or member.linkname in ('', '.', '..'):
                    raise ValueError(f'unsafe archive link: {name}')
                dest.symlink_to(member.linkname)


def stage(iso):
    root = iso / 'apps'
    root.mkdir()
    with ThreadPoolExecutor(max_workers=4) as pool:
        for data in pool.map(download, PACKAGES):
            unpack(root, data)
    for script in ('unpack.py', 'mirror.mjs'):
        shutil.copyfile(SOURCES / script, root / 'usr/bin' / script)
    subprocess.run(['rustc', '--edition=2021', '--target=aarch64-unknown-linux-musl',
                    '-C', 'linker=rust-lld', '-O', SOURCES / 'wordcount.rs',
                    '-o', root / 'usr/bin/wordcount'], check=True)


if __name__ == '__main__':
    stage(Path(sys.argv[1]))
