use crate::{artifact, trusted};
use serde::{Deserialize, Serialize};
use std::os::unix::fs::DirBuilderExt;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct State {
    pub(super) version: u8,
    pub(super) name: String,
    pub(super) selector: String,
    pub(super) options: Vec<String>,
    pub(super) argv: Vec<String>,
    pub(super) rm: bool,
    pub(super) phase: String,
    pub(super) generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) layer_id: Option<String>,
    pub(super) layer_dev: u64,
    pub(super) layer_ino: u64,
    pub(super) report: PathBuf,
    pub(super) exit: Option<u8>,
}

pub(super) fn valid(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && b[0].is_ascii_alphanumeric()
        && b[1..]
            .iter()
            .all(|&c| c.is_ascii_alphanumeric() || c == b'_' || c == b'.' || c == b'-')
}

pub(super) fn root() -> io::Result<PathBuf> {
    let reg = std::env::var("TERA_ENVIRONMENTS").map_err(io::Error::other)?;
    let reg = PathBuf::from(reg);
    if !reg.is_absolute() {
        return Err(io::Error::other("TERA_ENVIRONMENTS not absolute"));
    }
    trusted::file(&reg)?;
    let parent = reg.parent().ok_or_else(|| io::Error::other("no parent"))?;
    trusted::directory(parent)?;
    let dir = reg.with_extension("").with_file_name({
        let mut n = reg
            .file_name()
            .ok_or_else(|| io::Error::other("no filename"))?
            .to_os_string();
        n.push(".containers");
        n
    });
    if !dir.exists() {
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
    } else {
        private(&dir)?;
    }
    Ok(dir)
}

pub(super) fn private(path: &Path) -> io::Result<()> {
    trusted::parents(path)?;
    trusted::directory(path)?;
    let m = path.symlink_metadata()?;
    if m.mode() & 0o777 != 0o700
        || m.uid()
            != unsafe {
                /* SAFETY: geteuid is always safe to call and has no preconditions */
                libc::geteuid()
            }
    {
        return Err(io::Error::other("directory not private"));
    }
    Ok(())
}

pub(super) fn lock(dir: &Path) -> io::Result<Option<File>> {
    private(dir)?;
    let file = File::open(dir)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

pub(super) fn save(dir: &Path, s: &State) -> io::Result<()> {
    let bytes = serde_json::to_vec(s).map_err(io::Error::other)?;
    if bytes.len() > 65536 {
        return Err(io::Error::other("state too large"));
    }
    let next = dir.join("state.next");
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&next)?;
    f.write_all(&bytes)?;
    f.sync_all()?;
    drop(f);
    fs::rename(&next, dir.join("state.json"))?;
    Ok(())
}

pub(super) fn load(dir: &Path) -> io::Result<State> {
    private(dir)?;
    let state_path = dir.join("state.json");
    let mut f = trusted::file(&state_path)?;
    let mut buf = Vec::new();
    std::io::Read::by_ref(&mut f)
        .take(65537)
        .read_to_end(&mut buf)?;
    if buf.len() > 65536 {
        return Err(io::Error::other("state too large"));
    }
    let s: State = serde_json::from_slice(&buf).map_err(io::Error::other)?;
    if s.version != 1 {
        return Err(io::Error::other("bad version"));
    }
    let dir_name = dir
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| io::Error::other("bad dir name"))?;
    if s.name != dir_name || !valid(&s.name) {
        return Err(io::Error::other("name mismatch"));
    }
    if s.argv.is_empty() {
        return Err(io::Error::other("empty argv"));
    }
    let at = s
        .selector
        .rfind('@')
        .ok_or_else(|| io::Error::other("no @ in selector"))?;
    if !artifact::valid_digest(&s.selector[at + 1..]) {
        return Err(io::Error::other("invalid digest"));
    }
    const PHASES: &[&str] = &["created", "starting", "stopped", "recovery"];
    if !PHASES.contains(&s.phase.as_str()) {
        return Err(io::Error::other("invalid phase"));
    }
    if !s.report.is_absolute() {
        return Err(io::Error::other("report not absolute"));
    }
    verify_layer(dir, &s)?;
    Ok(s)
}

pub(super) fn verify_layer(dir: &Path, s: &State) -> io::Result<()> {
    let layer = dir.join("layer");
    private(&layer)?;
    let m = layer.symlink_metadata()?;
    if m.dev() != s.layer_dev || m.ino() != s.layer_ino {
        return Err(io::Error::other("layer identity mismatch"));
    }
    Ok(())
}
