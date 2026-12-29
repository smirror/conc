//! Stable identifiers, independent of trial directories, clocks and host PIDs.
use crate::save_trace::Hashes;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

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
        use crate::artifact::valid_digest;
        ![&self.os, &self.kernel, &self.architecture, &self.runtime]
            .iter()
            .any(|s| s.is_empty())
            && valid_digest(&self.runtime_sha256)
            && valid_digest(&self.inputs_sha256)
            && self.application_sha256.as_deref().is_none_or(valid_digest)
    }

    fn same_platform(&self, next: &Self) -> bool {
        self.os == next.os && self.kernel == next.kernel && self.architecture == next.architecture
    }

    fn same_runtime(&self, next: &Self) -> bool {
        self.runtime == next.runtime && self.runtime_sha256 == next.runtime_sha256
    }

    pub fn changes(&self, next: &Self) -> Vec<&'static str> {
        let mut changes = Vec::new();
        if !self.same_platform(next) {
            changes.push("platform");
        }
        if !self.same_runtime(next) {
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

// One scenario test invocation uses one immutable base. The input hash
// excludes the executable, so only compare entire origins for the same path.
#[derive(Default)]
pub(crate) struct ReportBase {
    commands: BTreeMap<PathBuf, Origin>,
    initial: Option<Hashes>,
}

impl ReportBase {
    pub fn observe(&mut self, program: &str, origin: &Origin) -> bool {
        let path = Path::new(program);
        if let Some(previous) = self.commands.get(path) {
            return previous == origin;
        }
        if let Some(first) = self.commands.values().next() {
            if !first.same_platform(origin) || !first.same_runtime(origin) {
                return false;
            }
        }
        self.commands.insert(path.to_owned(), origin.clone());
        true
    }

    // Even old reports without origins have the same initial hashes in
    // every save trace, regardless of repetition, fault or assertion.
    pub fn recording(&mut self, initial: Hashes) -> bool {
        if let Some(first) = &self.initial {
            return *first == initial;
        }
        self.initial = Some(initial);
        true
    }

    // Collect the evidence once, independent of trial order and case names.
    pub fn finish(self) -> Result<InputEvidence, &'static str> {
        let mut files = BTreeMap::new();
        let mut exclusions = BTreeMap::new();
        let mut full_tree = None;
        for (path, origin) in self.commands {
            // Capture omits just the regular executable. All commands
            // without one hash the same complete tree instead.
            let excluded = origin.application_sha256.as_ref().map(|_| path.clone());
            let id = origin.inputs_sha256;
            if excluded.is_none() && full_tree.get_or_insert_with(|| id.clone()) != &id {
                return Err("inconsistent input identities");
            }
            if exclusions.entry(id).or_insert_with(|| excluded.clone()) != &excluded {
                return Err("inconsistent input identities");
            }
            files.insert(path, origin.application_sha256);
        }
        for (path, hash) in self.initial.unwrap_or_default() {
            if files
                .entry(PathBuf::from(path))
                .or_insert_with(|| hash.clone())
                != &hash
            {
                return Err("inconsistent recording and application origin");
            }
        }
        Ok(InputEvidence { files, exclusions })
    }
}

pub(crate) struct InputEvidence {
    // A missing key is unknown; a present None means no regular file.
    files: BTreeMap<PathBuf, Option<String>>,
    exclusions: BTreeMap<String, Option<PathBuf>>,
}

impl InputEvidence {
    // Equal input IDs commit to equal included bytes, even if the cases
    // were renamed, reordered or removed. This is an integrity check, not
    // the optional --same-inputs policy. Legacy reports make no such claim.
    pub fn compatible(&self, other: &Self) -> bool {
        for (id, excluded) in &self.exclusions {
            let Some(peer) = other.exclusions.get(id) else {
                continue;
            };
            for (path, before) in &self.files {
                let Some(after) = other.files.get(path) else {
                    continue;
                };
                // A program is itself an input to every other command.
                let a = before.as_ref().filter(|_| excluded.as_ref() != Some(path));
                let b = after.as_ref().filter(|_| peer.as_ref() != Some(path));
                if a != b {
                    return false;
                }
            }
        }
        true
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
