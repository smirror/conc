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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    behavior: Option<BehaviorIdentity>,
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct BehaviorIdentity {
    version: u8,
    model: Model,
    inputs_sha256: String,
    initial_state_sha256: String,
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Model {
    Absent {},
    Unknown {},
    Regular { sha256: String },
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
            && self.behavior.as_ref().is_none_or(|id| {
                id.version == 1
                    && valid_digest(&id.inputs_sha256)
                    && valid_digest(&id.initial_state_sha256)
                    && !matches!(&id.model, Model::Regular { sha256 } if !valid_digest(sha256))
            })
    }

    fn same_platform(&self, next: &Self) -> bool {
        self.os == next.os && self.kernel == next.kernel && self.architecture == next.architecture
    }

    fn same_runtime(&self, next: &Self) -> bool {
        self.runtime == next.runtime && self.runtime_sha256 == next.runtime_sha256
    }

    pub fn behavior_changes(&self, other: &Self) -> Option<Vec<&'static str>> {
        let (a, b) = (self.behavior.as_ref()?, other.behavior.as_ref()?);
        let (app, next_app) = (
            self.application_sha256.as_ref()?,
            other.application_sha256.as_ref()?,
        );
        if matches!(a.model, Model::Unknown {}) || matches!(b.model, Model::Unknown {}) {
            return None;
        }
        let mut changes = Vec::new();
        if !self.same_platform(other) {
            changes.push("platform");
        }
        if !self.same_runtime(other) {
            changes.push("runtime");
        }
        if app != next_app {
            changes.push("application");
        }
        if a.model != b.model {
            changes.push("model");
        }
        if a.inputs_sha256 != b.inputs_sha256 {
            changes.push("inputs");
        }
        if a.initial_state_sha256 != b.initial_state_sha256 {
            changes.push("initial_state");
        }
        Some(changes)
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
            match (&first.behavior, &origin.behavior) {
                (None, None) => (),
                (Some(a), Some(b))
                    if a.model == b.model && a.initial_state_sha256 == b.initial_state_sha256 =>
                {
                    ()
                }
                _ => return false,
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
    use super::{BehaviorIdentity, Model, Origin};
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

    fn hash_entry(hash: &mut Sha256, path: &Path, mode: u32, data: &[u8]) {
        hash.update(mode.to_be_bytes());
        for field in [path.as_os_str().as_encoded_bytes(), data] {
            hash.update((field.len() as u64).to_be_bytes());
            hash.update(field);
        }
    }

    pub(crate) fn origins<'a>(
        base: &Path,
        commands: impl Iterator<Item = &'a str>,
        behavior: bool,
        writes: impl Iterator<Item = &'a PathBuf>,
    ) -> io::Result<Vec<Origin>> {
        let mut entries = BTreeMap::new();
        walk(base, base, &mut entries)?;
        // Use one partition for the entire suite, including repeated commands
        // with different access grants or behavior settings.
        let mut writable = vec![Path::new("out")];
        if behavior {
            writable.extend(writes.filter_map(|p| p.strip_prefix("/").ok()));
        }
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
                        let mut remaining = Sha256::new();
                        let mut seed = Sha256::new();
                        let mut model = Model::Absent {};
                        for (path, (mode, data)) in &entries {
                            let regular = mode & libc::S_IFMT == libc::S_IFREG;
                            let executable = path == app && regular;
                            if executable {
                                application = String::from_utf8(data.clone()).ok();
                            } else {
                                hash_entry(&mut inputs, path, *mode, data);
                            }
                            if !behavior {
                                continue;
                            }
                            let is_model = path == Path::new("input/model.bin");
                            if is_model {
                                model = if regular {
                                    Model::Regular {
                                        sha256: String::from_utf8(data.clone()).unwrap(),
                                    }
                                } else {
                                    Model::Unknown {}
                                };
                            } else if path == Path::new("input")
                                && mode & libc::S_IFMT != libc::S_IFDIR
                            {
                                // A link in the parent cannot establish absence either.
                                model = Model::Unknown {};
                            }
                            // Keep path and mode even when bytes have a dedicated ID.
                            if writable.iter().any(|dir| path.starts_with(dir)) && !is_model {
                                hash_entry(&mut seed, path, *mode, data);
                            } else {
                                hash_entry(
                                    &mut remaining,
                                    path,
                                    *mode,
                                    if executable || is_model { &[] } else { data },
                                );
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
                            behavior: behavior.then(|| BehaviorIdentity {
                                version: 1,
                                model,
                                inputs_sha256: crate::artifact::hex(&remaining.finalize()),
                                initial_state_sha256: crate::artifact::hex(&seed.finalize()),
                            }),
                        }
                    })
                    .clone()
            })
            .collect())
    }
}
#[cfg(target_os = "linux")]
pub(crate) use capture::origins;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn behavior_needs_valid_complete_evidence() {
        let hash = "a".repeat(64);
        let mut raw = json!({"os":"linux", "architecture":"x", "kernel":"k", "runtime":"r",
            "runtime_sha256":hash, "application_sha256":hash, "inputs_sha256":hash});
        let legacy: Origin = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(serde_json::to_value(&legacy).unwrap(), raw);
        raw["behavior"] = json!({"version":1, "model":{"kind":"absent"},
            "inputs_sha256":hash, "initial_state_sha256":hash});
        let known: Origin = serde_json::from_value(raw.clone()).unwrap();
        assert!(known.validate());
        assert_eq!(known.behavior_changes(&known), Some(vec![]));
        assert_eq!(known.behavior_changes(&legacy), None);
        let mut unknown = known.clone();
        unknown.application_sha256 = None;
        assert_eq!(unknown.behavior_changes(&unknown), None);
        raw["behavior"]["model"] = json!({"kind":"regular", "sha256":"bad"});
        assert!(!serde_json::from_value::<Origin>(raw.clone())
            .unwrap()
            .validate());
        raw["behavior"]["model"] = json!({"kind":"regular"});
        assert!(serde_json::from_value::<Origin>(raw).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn behavior_partitions_bytes_but_keeps_metadata() -> std::io::Result<()> {
        use std::{
            fs,
            os::unix::fs::{symlink, PermissionsExt},
        };
        let root = std::env::temp_dir().join(format!("terra-origin-{}", std::process::id()));
        fs::create_dir(&root)?;
        fs::create_dir(root.join("input"))?;
        fs::create_dir(root.join("out"))?;
        let app = root.join("app");
        let model = root.join("input/model.bin");
        fs::write(&app, "app")?;
        let capture = || {
            origins(&root, ["/app"].into_iter(), true, std::iter::empty()).map(|mut v| v.remove(0))
        };
        let absent = capture()?;
        assert_eq!(absent.behavior_changes(&absent), Some(vec![]));
        fs::write(&model, "one")?;
        let before = capture()?;
        fs::write(&model, "two")?;
        let after = capture()?;
        assert_eq!(before.behavior_changes(&after), Some(vec!["model"]));
        assert_eq!(before.changes(&after), vec!["inputs"]);
        fs::write(&app, "new")?;
        let next = capture()?;
        assert_eq!(after.behavior_changes(&next), Some(vec!["application"]));
        fs::write(root.join("out/seed"), "state")?;
        let seeded = capture()?;
        assert_eq!(next.behavior_changes(&seeded), Some(vec!["initial_state"]));
        fs::set_permissions(&app, fs::Permissions::from_mode(0o755))?;
        assert_eq!(seeded.behavior_changes(&capture()?), Some(vec!["inputs"]));
        fs::remove_file(&model)?;
        symlink("../app", &model)?;
        let unknown = capture()?;
        assert_eq!(unknown.behavior_changes(&unknown), None);
        fs::remove_dir_all(root)
    }
}
