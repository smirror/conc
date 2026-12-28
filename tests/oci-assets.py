"""Cross-build pinned upstream tools for the offline arm64 guest. No daemon runs here."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import zipfile

CONTAINERD = 'github.com/containerd/containerd/v2@v2.2.10'
RUNTIME_TOOLS = 'github.com/opencontainers/runtime-tools@v0.9.1-0.20261017090856-bd3b0bd00f44'


def busybox_profile(tmp, info):
    # The upstream lifecycle tests hard-code generate.New("linux"). Use their
    # NewFromFile API with the same template as ctr, not a runtime wrapper.
    # Never edit the module cache, validation programs, or their TAP assertions.
    with zipfile.ZipFile(info['Zip']) as archive:
        archive.extractall(tmp)
    src = tmp / RUNTIME_TOOLS
    generator = src / 'generate/generate.go'
    text = generator.read_text()
    for anchor, addition in [
        ('func New(os string) (generator Generator, err error) {',
         'if os == "linux" { return NewFromFile("config.json") }'),
        ('func (g *Generator) SetProcessArgs(args []string) {',
         'if len(args) > 0 && !strings.HasPrefix(args[0], "/") { args[0] = "/bin/" + args[0] }'),
    ]:
        if text.count(anchor) != 1:
            raise ValueError(f'unsupported runtime-tools generator: {anchor}')
        text = text.replace(anchor, anchor + '\n\t' + addition)
    generator.write_text(text)
    return src


def build(tmp, module, checksum, dest, *packages, profile=None):
    env = dict(os.environ, GOOS='linux', GOARCH='arm64', GOARM64='v8.0', CGO_ENABLED='0',
               GOFLAGS='', GOWORK='off', GOTOOLCHAIN='local')
    # The module archive includes the upstream go.mod and go.sum. Build against
    # those exact dependencies, without creating a module in the Rust project.
    result = subprocess.run(['go', 'mod', 'download', '-json', module], env=env, cwd=tmp,
                            stdout=subprocess.PIPE, text=True)
    if result.returncode:
        raise RuntimeError(f'cannot download {module}: {result.stdout}')
    info = json.loads(result.stdout)
    if info['Sum'] != checksum:
        raise ValueError(f'unexpected Go module checksum for {module}: {info["Sum"]}')
    src = profile(tmp, info) if profile else info['Dir']
    dest.mkdir(parents=True)
    subprocess.run(['go', 'build', '-mod=readonly', '-buildvcs=false', '-trimpath',
                    '-ldflags=-s -w', '-o', dest, *packages],
                   env=env, cwd=src, check=True)


def stage(root, upstream_defaults):
    tests = root / 'tests'
    script = Path(__file__).with_name('containerd.sh')
    with tempfile.TemporaryDirectory(prefix='conc-oci-') as directory:
        tmp = Path(directory)
        tools = tmp / 'oci'
        build(tmp, CONTAINERD, 'h1:sZ70S6CLnQHa9tu7xTRJAbJUBl57FqdYYRb7Fh4u73A=',
              tools / 'bin', '-tags=no_cri,no_devmapper,no_zfs,no_tracing',
              './cmd/containerd', './cmd/containerd-shim-runc-v2', './cmd/ctr')
        build(tmp, RUNTIME_TOOLS, 'h1:pExWCOhO+3C1xHVfAVHcVKdIgEgoBzLjdoJKlB6DUlU=',
              tools / 'validation', './validation/create', './validation/state',
              './validation/kill', './validation/kill_no_effect',
              profile=None if upstream_defaults else busybox_profile)
        (tools / 'profile').write_text('upstream defaults\n' if upstream_defaults else 'BusyBox subset\n')
        # vm.py may already have staged the guest script. Do not use a stale copy.
        guest = tests / script.name
        if guest.exists() and guest.read_bytes() != script.read_bytes():
            raise FileExistsError(guest)
        shutil.copytree(tools, tests / 'oci')
        if not guest.exists():
            shutil.copy(script, guest)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('iso_root', type=Path)
    parser.add_argument('--upstream-defaults', action='store_true',
                        help='build runtime-tools without the BusyBox input profile')
    args = parser.parse_args()
    stage(args.iso_root, args.upstream_defaults)
