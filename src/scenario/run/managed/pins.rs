//! Operator manifest for an immutable base. Never include it in the case.
use super::{artifact, invalid, trusted, Settings};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::Path,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Pin {
    path: String,
    sha256: String,
}

// Check the spelling before Path comparisons can normalize aliases.
fn guest(path: &str) -> io::Result<&Path> {
    let relative = path.strip_prefix('/').ok_or_else(invalid)?;
    if relative
        .split('/')
        .any(|part| matches!(part, "" | "." | ".."))
        || relative.chars().any(char::is_control)
    {
        return Err(invalid());
    }
    Ok(Path::new(path))
}

pub(super) fn verify(settings: &Settings, pins: &[Pin]) -> io::Result<()> {
    verify_at(settings, pins, &settings.base, false)
}

pub(super) fn retained(settings: &Settings, base: &Path) -> io::Result<()> {
    verify_at(
        settings,
        settings.pins.as_deref().ok_or_else(invalid)?,
        base,
        true,
    )
}

fn verify_at(settings: &Settings, pins: &[Pin], base: &Path, merged: bool) -> io::Result<()> {
    let access = settings.config.access.as_ref().ok_or_else(invalid)?;
    if access.read.len() != 1
        || access.read[0].as_os_str() != "/input"
        || access.write.len() > 1
        || access.write.iter().any(|p| p.as_os_str() != "/out")
    {
        return Err(invalid());
    }
    let mut execute = BTreeSet::new();
    for dir in &access.execute {
        let path = guest(dir.to_str().ok_or_else(invalid)?)?;
        if path.starts_with("/input") || path.starts_with("/out") || !execute.insert(path) {
            return Err(invalid());
        }
    }
    let mut expected = BTreeMap::new();
    for pin in pins {
        let path = guest(&pin.path)?;
        if path.starts_with("/out")
            || !artifact::valid_digest(&pin.sha256)
            || expected.insert(path, &pin.sha256).is_some()
        {
            return Err(invalid());
        }
    }
    let exchange = settings.config.exchange.as_ref().filter(|e| e.is_post());
    if let Some(exchange) = exchange {
        if !expected.contains_key(Path::new("/input/request.json"))
            || !expected.contains_key(Path::new(exchange.required_file().ok_or_else(invalid)?))
        {
            return Err(invalid());
        }
    }
    for program in settings.programs.values() {
        let path = guest(program)?;
        if !expected.contains_key(path) || !execute.iter().any(|dir| path.starts_with(dir)) {
            return Err(invalid());
        }
    }

    // Bound empty directory trees as well as total hashing work. Avoid recursion
    // and hash the checked descriptor, not a second open by name.
    let mut pending = vec![base.to_path_buf()];
    let mut required: BTreeSet<_> = access
        .read
        .iter()
        .chain(&access.write)
        .chain(&access.execute)
        .map(|p| p.as_path())
        .collect();
    let mut seen = BTreeSet::new();
    let mut remaining = 2_u64 << 30;
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            let meta = path.symlink_metadata()?;
            if seen.len() >= 256 || !seen.insert((meta.dev(), meta.ino())) {
                return Err(invalid());
            }
            let name = Path::new("/").join(path.strip_prefix(base).map_err(|_| invalid())?);
            if meta.is_dir() {
                required.remove(name.as_path());
                trusted::directory(&path)?;
                if meta.mode() & 0o022 != 0 {
                    return Err(invalid());
                }
                if merged && name == Path::new("/out") {
                    continue;
                }
                pending.push(path);
                continue;
            }
            let digest = expected.remove(name.as_path()).ok_or_else(invalid)?;
            let mut file = trusted::file(&path)?;
            let size = file.metadata()?.len();
            remaining = remaining.checked_sub(size).ok_or_else(invalid)?;
            let mut hash = Sha256::new();
            let mut left = size;
            let mut buffer = [0u8; 65536];
            loop {
                let n = file.read(&mut buffer)?;
                if n == 0 {
                    break;
                }
                left = left.checked_sub(n as u64).ok_or_else(invalid)?;
                hash.update(&buffer[..n]);
            }
            if left != 0 || artifact::hex(&hash.finalize()) != *digest {
                return Err(invalid());
            }
        }
    }
    if !expected.is_empty() || !required.is_empty() {
        return Err(invalid());
    }
    if let Some(exchange) = exchange {
        if !exchange.valid() {
            return Err(invalid());
        }
        exchange.request(base).map_err(|_| invalid())?;
    }
    Ok(())
}
