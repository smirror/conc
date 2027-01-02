"""Run selected Linux tests in a throwaway, disconnected Apple Silicon VM."""
import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import plistlib
import shutil
import subprocess
import sys
import tarfile
import tempfile

REPO = Path(__file__).resolve().parents[1]
TESTS = REPO / 'tests'
TARGET = 'aarch64-unknown-linux-musl'
BUSYBOX = 'https://dl-cdn.alpinelinux.org/alpine/v3.22/main/aarch64/busybox-static-1.37.0-r24.apk'
DIGEST = '109b73f1c6cddcc7b4f16daf95fa2c2b907c80fe19287978a30f84c5efdc336c'


def run(*args, **kwargs):
    return subprocess.run(args, check=True, **kwargs)


def stage_executables(root, messages):
    # Cargo may report tests before binaries, in unrelated directories.
    artifacts = {}
    for line in messages:
        item = json.loads(line)
        if item.get('reason') == 'compiler-artifact' and item.get('executable'):
            key = (item['target']['name'], item['profile']['test'])
            artifacts[key] = Path(item['executable'])
    targets = {'terra': ('terra', False), 'unit': ('terra', True), 'cli': ('cli', True)}
    for name, key in targets.items():
        path = artifacts.get(key)
        if not path or not path.is_absolute() or '..' in path.parts or not path.is_file():
            raise RuntimeError(f'missing or invalid Cargo executable: {name}')
    for name, key in targets.items():
        shutil.copy(artifacts[key], root / name)
    # The integration test embeds the absolute CARGO_BIN_EXE_terra path.
    link = root / artifacts[targets['terra']].relative_to('/')
    link.parent.mkdir(parents=True, exist_ok=True)
    link.symlink_to('/terra')


def stage_http(root):
    # The VM's Alpine build omits httpd. Extract only Debian's unmodified
    # static binary, never a maintainer script or an archive-supplied path.
    url = 'https://deb.debian.org/debian/pool/main/b/busybox/busybox-static_1.37.0-6+b9_arm64.deb'
    digest = 'c833be48abfa16bc19c4966ec93e289ff1ce5d2f1476cad3a57bd105378cd15c'
    data = run('curl', '-q', '-fsS', '--max-time', '30', '--max-filesize', '2000000', url,
               stdout=subprocess.PIPE).stdout
    if hashlib.sha256(data).hexdigest() != digest:
        raise ValueError('unexpected HTTP server package')
    with tempfile.TemporaryDirectory(dir=root.parent) as tmp:
        path = Path(tmp) / 'server.deb'
        path.write_bytes(data)
        payload = run('ar', 'p', path, 'data.tar.xz', stdout=subprocess.PIPE).stdout
    with tarfile.open(fileobj=io.BytesIO(payload), mode='r:xz') as tar:
        binary = tar.extractfile('./usr/bin/busybox').read()
        notice = tar.extractfile('./usr/share/doc/busybox-static/copyright').read()
    if hashlib.sha256(binary).hexdigest() != '7d93682be37cf6ed46699f6fff546b80bf133cf8ec342c2d04bc23387f78bc34':
        raise ValueError('unexpected HTTP server')
    (root / 'http-busybox').write_bytes(binary)
    (root / 'http-busybox').chmod(0o555)
    (root / 'http-copyright').write_bytes(notice)


def stage_resident(root):
    # Local disposable VM only. Never install APKs or run package scripts.
    url = 'https://dl-cdn.alpinelinux.org/alpine/v3.22/main/aarch64/'
    packages = [
        ('darkhttpd-1.16-r0.apk',  # ISC
         '79c397c0e915502041a321ac924c1c9e6ca9e90482e4ad3279f77d056e778086',
         'usr/bin/darkhttpd', 'c4bd6c796c6311de20405aa586460a5207e49e2365e05a2def23cce58a9c1e6c'),
        ('musl-1.2.5-r14.apk',  # MIT
         'de806fea5ac826f4afbdb66419b089bf449027efa11df442359d90d0f846df59',
         'lib/ld-musl-aarch64.so.1', 'd7b76cb7dee8fc3cd0a92aeb4cbb1349bbe328ba6818f9ce12b3e3c7b3cfa0fc'),
    ]
    for name, digest, entry, expected in packages:
        data = run('curl', '-q', '-fsS', '--max-time', '30', '--max-filesize', '2000000',
                   url + name, stdout=subprocess.PIPE).stdout
        if hashlib.sha256(data).hexdigest() != digest:
            raise ValueError(f'unexpected package: {name}')
        with tarfile.open(fileobj=io.BytesIO(data), mode='r:gz', ignore_zeros=True) as apk:
            member = apk.getmember(entry)
            if not member.isfile():
                raise ValueError(f'expected regular file: {entry}')
            binary = apk.extractfile(member).read()
        if hashlib.sha256(binary).hexdigest() != expected:
            raise ValueError(f'unexpected binary: {entry}')
        dest = root / Path(entry).name
        dest.write_bytes(binary)
        dest.chmod(0o555)


def stage(root, suites, upstream):
    for directory in ['bin', 'proc', 'tmp', 'run', 'var', 'sys', 'dev', 'etc', 'tests', 'root']:
        (root / directory).mkdir(parents=True)
    package = run('curl', '-fsSL', '--max-time', '30', BUSYBOX, stdout=subprocess.PIPE).stdout
    if hashlib.sha256(package).hexdigest() != DIGEST:
        raise ValueError('unexpected BusyBox package digest')
    with tarfile.open(fileobj=io.BytesIO(package), mode='r:gz', ignore_zeros=True) as apk:
        (root / 'bin/busybox').write_bytes(apk.extractfile('bin/busybox.static').read())
    (root / 'bin/busybox').chmod(0o755)
    (root / 'bin/sh').symlink_to('busybox')
    (root / 'etc/passwd').write_text('root:x:0:0::/root:/bin/sh\nnobody:x:65534:65534::/tmp:/bin/sh\n')
    (root / 'etc/group').write_text('root:x:0:\nnobody:x:65534:\n')
    result = run('cargo', 'test', '--locked', '--target', TARGET, '--no-run', '--message-format=json',
                 cwd=REPO, env=dict(os.environ, CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER='rust-lld'),
                 stdout=subprocess.PIPE)
    stage_executables(root, result.stdout.splitlines())
    for suite in suites:
        shutil.copy(TESTS / f'{suite}.sh', root / 'tests')
    if 'gguf' in suites:
        run('rustc', '--edition=2021', '--target', TARGET, '-Clinker=rust-lld',
            REPO / 'fixtures/resident_control.rs', '-o', root / 'control')
    if {'stream', 'replay'}.intersection(suites):
        shutil.copy(TESTS / 'stop-supervisor.inc', root / 'tests')
    if 'activity' in suites:
        run('rustc', '--edition=2021', '--target', TARGET, '-Clinker=rust-lld',
            REPO / 'fixtures/activity_probe.rs', '-o', root / 'probe')
    if 'http' in suites:
        stage_http(root)
    if {'resident', 'verification'}.intersection(suites):
        stage_resident(root)
    if 'service' in suites:
        run('rustc', '--edition=2021', '--target', TARGET, '-Clinker=rust-lld',
            REPO / 'fixtures/service_probe.rs', '-o', root / 'server')
    if 'termination' in suites:
        shutil.copy(REPO / 'examples/termination.json', root / 'tests')
    if 'audit' in suites:
        shutil.copy(REPO / 'examples/scratch.json', root / 'tests')
    for suite in ('apps', 'stream', 'checkpoint'):
        if suite in suites:
            run(sys.executable, TESTS / f'{suite}-assets.py', root, cwd=REPO)
    for suite, helper in [('containerd', 'oci'), ('replay', 'replay')]:
        if suite in suites or (suite == 'replay' and {'trials', 'scenario'}.intersection(suites)):
            flags = ['--upstream-defaults'] if upstream and helper == 'oci' else []
            run(sys.executable, TESTS / f'{helper}-assets.py', root, *flags, cwd=REPO)
    (root / 'stage').write_text('SUITES="' + ' '.join(suites) + '"\n' + (TESTS / 'guest.sh').read_text())


def stage_srt(root, fixture):
    """Only an explicitly supplied, dedicated offline package tree, no links."""
    if not fixture.is_absolute() or fixture.is_symlink() or not fixture.is_dir():
        raise ValueError('expected absolute SRT fixture directory')
    if {item.name for item in fixture.iterdir()} != {'lib', 'opt', 'usr', 'bin'}:
        raise ValueError('expected only SRT fixture bin, usr, lib and opt')
    size = 0
    for item in fixture.rglob('*'):
        if item.is_symlink() or not (item.is_file() or item.is_dir()):
            raise ValueError('invalid SRT fixture entry')
        size += item.stat().st_size
        if size > 160 * 1024 * 1024:
            raise ValueError('oversize SRT fixture')
    shutil.copytree(fixture, root / 'srt', symlinks=True)


def boot(d, kernel):
    """Boot one read-only ISO. Return only once the VM process has exited."""
    run('tar', '--format', 'iso9660', '-cf', 'disk.iso', '-C', 'iso', '.',
        cwd=d, env=dict(os.environ, COPYFILE_DISABLE='1'))
    (d / 'vm.plist').write_bytes(plistlib.dumps({'com.apple.security.virtualization': True}))
    run('swiftc', TESTS / 'vm.swift', '-o', 'vm', cwd=d)
    run('codesign', '-s', '-', '-f', '--entitlements', 'vm.plist', 'vm', cwd=d)
    result = run('./vm', str(Path(kernel).resolve()), cwd=d, stdout=subprocess.PIPE, timeout=180)
    return result.stdout.decode(errors='replace')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--upstream-defaults', action='store_true', help='use the upstream runtime-tools bundle defaults instead of the BusyBox profile')
    parser.add_argument('--srt-root', type=Path, help='trusted offline Linux SRT files for managed-srt only')
    parser.add_argument('--llm-models', type=Path, help='trusted pinned weights for the dedicated llm VM only')
    parser.add_argument('--gguf-inputs', type=Path, nargs=2, metavar=('PACKAGES', 'MODELS'),
                        help='trusted local package and GGUF directories for the gguf VM only')
    parser.add_argument('--kernel', default='/Applications/Docker.app/Contents/Resources/linuxkit/kernel')
    parser.add_argument('--skip-branch-benchmark', action='store_true',
                        help='run functional branches checks without the copy/overlay benchmark')
    parser.add_argument('suites', nargs='+', choices=sorted(p.stem for p in TESTS.glob('*.sh') if p.stem != 'guest'))
    args = parser.parse_args()
    if ('managed-srt' in args.suites) != (args.srt_root is not None):
        parser.error('managed-srt requires --srt-root; no automatic installation')
    if ('llm' in args.suites) != (args.llm_models is not None) or ('llm' in args.suites and args.suites != ['llm']):
        parser.error('use llm alone with --llm-models')
    if ('gguf' in args.suites) != (args.gguf_inputs is not None) or ('gguf' in args.suites and args.suites != ['gguf']):
        parser.error('use gguf alone with --gguf-inputs PACKAGES MODELS')
    with tempfile.TemporaryDirectory(prefix='conc-vm-') as tmp:
        d = Path(tmp)
        stage(d / 'iso', args.suites, args.upstream_defaults)
        if args.gguf_inputs is not None:
            run(sys.executable, '-B', TESTS / 'gguf/stage.py', d / 'iso', *args.gguf_inputs, cwd=REPO)
        if args.llm_models is not None:
            run(sys.executable, TESTS / 'inference/build.py', d / 'iso', args.llm_models, cwd=REPO)
        if args.srt_root is not None:
            stage_srt(d / 'iso', args.srt_root)
        skip = args.skip_branch_benchmark and 'branches' in args.suites
        if skip:
            (d / 'iso/tests/skip-branch-benchmark').touch()
            # A successful early exit would also produce VM-TEST-PASS. Probe
            # fallthrough after all checks, even those added after the benchmark.
            end = 'branches: end of functional checks'
            with (d / 'iso/tests/branches.sh').open('r+') as script:
                script.seek(0, os.SEEK_END)
                script.write(f"\necho '{end}'\n")
        try:
            output = boot(d, args.kernel)
        except (subprocess.TimeoutExpired, subprocess.CalledProcessError) as error:
            print((error.stdout or b'')[-3000:].decode(errors='replace'))
            raise
        print(output)
        lines = output.splitlines()
        if 'VM-TEST-PASS' not in lines:
            raise SystemExit('guest verification failed')
        if skip:
            if 'branches: benchmark skipped' not in lines:
                raise SystemExit('branches did not confirm benchmark skip')
            if end not in lines:
                raise SystemExit('branches exited before the end of functional checks')
    if d.exists():
        raise RuntimeError('temporary VM directory still present')


if __name__ == '__main__':
    main()
