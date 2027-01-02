"""Stage pinned Alpine aarch64 engines offline, without installing or running them."""

import hashlib
import io
import json
from pathlib import Path
import re
import shutil
import sys
import subprocess
import tarfile


READELF = "llvm-readelf"
SERVER = Path("bin/llama-server")
LOADER = Path("lib/ld-musl-aarch64.so.1")


def _entries(apk, pin):
    if apk.is_symlink() or not apk.is_file() or apk.stat().st_size != pin["size"]:
        raise ValueError(f"missing, non-regular or wrong size: {apk.name}")
    data = apk.read_bytes()
    if hashlib.sha256(data).hexdigest() != pin["sha256"]:
        raise ValueError(f"SHA256 mismatch: {apk.name}")

    # APK signature, control and data archives are concatenated gzip streams.
    remaining = set(pin["files"])
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz", ignore_zeros=True) as archive:
        for member in archive:
            if member.name not in pin["files"]:
                continue
            if not member.isfile() or member.name not in remaining:
                raise ValueError(f"{apk.name}: non-regular or duplicate {member.name}")
            remaining.remove(member.name)
            with archive.extractfile(member) as source:
                yield Path(member.name), source.read()
    if remaining:
        raise ValueError(f"{apk.name}: missing {sorted(remaining)}")


def _inspect(path, data):
    if data[:6] != b"\x7fELF\x02\x01" or data[18:20] != b"\xb7\x00":
        raise ValueError(f"not a little-endian ELF64 AArch64 file: {path}")
    dynamic = subprocess.check_output([READELF, "-d", "-"], input=data).decode()
    needed = set(re.findall(r"\(NEEDED\).*?\[([^]]+)\]", dynamic))
    name = re.search(r"\(SONAME\).*?\[([^]]+)\]", dynamic)
    soname = name[1] if name else None
    if path == Path("usr/bin/llama-server"):
        path = SERVER
    elif path != LOADER:
        if path.parent not in (Path("usr/lib"), Path("usr/lib/llama.cpp")):
            raise ValueError(f"unexpected library path: {path}")
        # The dynamically loaded CPU backend has no SONAME.
        if soname:
            path = path.with_name(soname)
    return path, soname, needed


def _collect(packages, pins):
    for filename, pin in pins.items():
        for source, data in _entries(packages / filename, pin):
            path, soname, needed = _inspect(source, data)
            yield path, soname, needed, data


def prepare(root: Path, packages: Path):
    """Create engine-a and engine-b and their sibling .pins files in the ISO root."""
    if not packages.is_absolute() or packages.resolve(strict=True) != packages:
        raise ValueError("expected a trusted absolute package directory without links")
    manifest = json.loads(Path(__file__).with_name("packages.json").read_text())
    common = list(_collect(packages, manifest["common"]))
    engines = {}
    for label in ("a", "b"):
        engine = root / f"engine-{label}"
        for output in (engine, engine.with_suffix(".pins")):
            if output.exists() or output.is_symlink():
                raise FileExistsError(output)
        files = {}
        provided = set()
        needed = set()
        for path, soname, deps, data in [*common, *_collect(packages, manifest[label])]:
            if path in files:
                raise ValueError(f"{engine.name}: duplicate destination {path}")
            files[path] = data
            # musl's interpreter itself provides libc, without a filesystem alias.
            if soname:
                provided.add(soname)
            needed.update(deps)
        if needed - provided:
            raise ValueError(f"{engine.name}: unresolved NEEDED: {sorted(needed - provided)}")
        engines[engine] = files

    for engine, files in engines.items():
        engine.mkdir(parents=True)
        pins = []
        for path in sorted(files, key=str):
            dest = engine / path
            dest.parent.mkdir(parents=True, exist_ok=True)
            with dest.open("xb") as output:
                output.write(files[path])
            dest.chmod(0o755 if path in (SERVER, LOADER) else 0o644)
            pins.append({"path": f"/{path}", "sha256": hashlib.sha256(files[path]).hexdigest()})
        with engine.with_suffix(".pins").open("x") as output:
            json.dump(pins, output, indent=2)
            output.write("\n")


MODELS = {
    'SmolLM2-135M-Instruct-Q4_K_M.gguf': (105454432, '2e8040ceae7815abe0dcb3540b9995eaa1fa0d2ca9e797d0a635ae4433c68c2d'),
    'smollm-135m-instruct-add-basics-q8_0.gguf': (144811552, 'a98d3857b95b96c156d954780d28f39dcb35b642e72892ee08ddff70719e6220'),
}


def models(root, source):
    if not source.is_absolute() or source.resolve(strict=True) != source:
        raise ValueError('expected an absolute trusted model directory without links')
    for label, (name, (size, sha)) in zip('ab', MODELS.items(), strict=True):
        src, dst = source / name, root / f'gguf-{label}'
        if src.is_symlink() or not src.is_file() or src.stat().st_size != size:
            raise ValueError('missing or unexpected model')
        with src.open('rb') as f, dst.open('xb') as out:
            shutil.copyfileobj(f, out)
        with dst.open('rb') as f:
            if hashlib.file_digest(f, 'sha256').hexdigest() != sha:
                raise ValueError('model digest mismatch')
        dst.chmod(0o444)


if __name__ == '__main__':
    root, packages, source = map(Path, sys.argv[1:])
    prepare(root, packages)
    models(root, source)
