//! Stable identifiers, independent of trial directories, clocks and host PIDs.
use serde::{Deserialize, Serialize};

#[derive(Clone, Deserialize, Serialize, PartialEq)]
pub(crate) struct Origin {
    os: String,
    kernel: String,
    architecture: String,
    runtime: String,
    runtime_sha256: String,
    pub(crate) application_sha256: Option<String>,
    inputs_sha256: String,
}

impl Origin {
    pub fn validate(&self) -> bool {
        let hash =
            |s: &str| s.len() == 64 && s.bytes().all(|b| matches!(b,b'0'..=b'9'|b'a'..=b'f'));
        ![&self.os, &self.kernel, &self.architecture, &self.runtime]
            .iter()
            .any(|s| s.is_empty())
            && hash(&self.runtime_sha256)
            && hash(&self.inputs_sha256)
            && self.application_sha256.as_deref().is_none_or(hash)
    }

    pub fn changes(&self, next: &Self) -> Vec<&'static str> {
        let mut changes = Vec::new();
        if self.os != next.os
            || self.kernel != next.kernel
            || self.architecture != next.architecture
        {
            changes.push("platform");
        }
        if self.runtime != next.runtime || self.runtime_sha256 != next.runtime_sha256 {
            changes.push("runtime");
        }
        if self.application_sha256 != next.application_sha256 {
            changes.push("application");
        }
        if self.inputs_sha256 != next.inputs_sha256 {
            changes.push("inputs");
        }
        changes
    }
}

#[cfg(target_os = "linux")]
mod capture {
    use super::Origin;
    use crate::artifact::digest;
    use sha2::{Digest, Sha256};
    use std::{
        collections::BTreeMap,
        fs, io,
        os::unix::fs::MetadataExt,
        path::{Path, PathBuf},
    };

    // The caller supplies a trusted, immutable base. Never dereference links
    // from that tree or read a device, socket or FIFO as file content.
    fn walk(
        root: &Path,
        dir: &Path,
        entries: &mut BTreeMap<PathBuf, (u32, Vec<u8>)>,
    ) -> io::Result<()> {
        for child in fs::read_dir(dir)? {
            let path = child?.path();
            let meta = path.symlink_metadata()?;
            let data = if meta.is_file() {
                digest(&path)?.into_bytes()
            } else if meta.is_symlink() {
                fs::read_link(&path)?.into_os_string().into_encoded_bytes()
            } else {
                Vec::new()
            };
            entries.insert(
                path.strip_prefix(root).unwrap().to_owned(),
                (meta.mode(), data),
            );
            if meta.is_dir() {
                walk(root, &path, entries)?;
            }
        }
        Ok(())
    }

    pub(crate) fn origins<'a>(
        base: &Path,
        commands: impl Iterator<Item = &'a str>,
    ) -> io::Result<Vec<Origin>> {
        let mut entries = BTreeMap::new();
        walk(base, base, &mut entries)?;
        let runtime = digest(&std::env::current_exe()?)?;
        let kernel = fs::read_to_string("/proc/sys/kernel/osrelease")?;
        let mut cache = BTreeMap::new();
        Ok(commands
            .map(|cmd| {
                cache
                    .entry(cmd)
                    .or_insert_with(|| {
                        let app = Path::new(cmd).strip_prefix("/").unwrap();
                        let mut inputs = Sha256::new();
                        let mut application = None;
                        for (path, (mode, data)) in &entries {
                            if path == app && mode & libc::S_IFMT == libc::S_IFREG {
                                application = String::from_utf8(data.clone()).ok();
                                continue;
                            }
                            inputs.update(mode.to_be_bytes());
                            for field in [path.as_os_str().as_encoded_bytes(), data.as_slice()] {
                                inputs.update((field.len() as u64).to_be_bytes());
                                inputs.update(field);
                            }
                        }
                        Origin {
                            os: std::env::consts::OS.into(),
                            kernel: kernel.trim().into(),
                            architecture: std::env::consts::ARCH.into(),
                            runtime: env!("CARGO_PKG_VERSION").into(),
                            runtime_sha256: runtime.clone(),
                            application_sha256: application,
                            inputs_sha256: crate::artifact::hex(&inputs.finalize()),
                        }
                    })
                    .clone()
            })
            .collect())
    }
}
#[cfg(target_os = "linux")]
pub(crate) use capture::origins;
