//! Only deserialize fields for which the Linux backend can enforce the request.
use super::{capabilities::Capabilities, devices::Resources, mounts::Mount, seccomp::Seccomp};
use crate::Run;
use serde::Deserialize;
use std::{collections::BTreeMap, fs, io, path::PathBuf};

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Config {
    pub oci_version: String,
    root: Root,
    pub process: Process,
    pub linux: Linux,
    #[serde(default)]
    pub mounts: Vec<Mount>,
    #[serde(default)]
    pub hostname: String,
    #[serde(default)]
    pub annotations: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Root {
    path: PathBuf,
    #[serde(default)]
    readonly: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Process {
    user: User,
    args: Vec<String>,
    pub cwd: PathBuf,
    #[serde(default)]
    pub env: Vec<String>,
    #[serde(default)]
    terminal: bool,
    #[serde(default)]
    pub no_new_privileges: bool,
    #[serde(default, deserialize_with = "present")]
    pub capabilities: Option<Capabilities>,
    #[serde(default)]
    pub rlimits: Vec<Limit>,
}

// Omission is distinct from an explicitly malformed (null) security policy.
fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Limit {
    #[serde(rename = "type")]
    kind: String,
    pub soft: u64,
    pub hard: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct User {
    uid: u32,
    gid: u32,
    #[serde(default)]
    additional_gids: Vec<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Linux {
    namespaces: Vec<Namespace>,
    #[serde(default, deserialize_with = "present")]
    pub resources: Option<Resources>,
    #[serde(default, deserialize_with = "present")]
    pub seccomp: Option<Seccomp>,
}

impl Linux {
    pub fn network(&self) -> bool {
        self.namespaces.iter().any(|n| n.kind == "network")
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Namespace {
    #[serde(rename = "type")]
    kind: String,
}

impl Config {
    pub fn load(bundle: &std::path::Path) -> io::Result<(Self, Run)> {
        let mut config: Self = serde_json::from_slice(&fs::read(bundle.join("config.json"))?)
            .map_err(|e| io::Error::other(format!("unsupported or invalid config.json: {e}")))?;
        config.validate()?;
        let mut args = std::mem::take(&mut config.process.args).into_iter();
        let request = Run {
            rootfs: bundle.join(&config.root.path),
            command: PathBuf::from(args.next().unwrap()),
            args: args.map(Into::into).collect(),
            ..Default::default()
        };
        Ok((config, request))
    }

    fn validate(&self) -> io::Result<()> {
        if !matches!(
            self.oci_version.as_str(),
            "1.0.0" | "1.0.1" | "1.0.2" | "1.1.0" | "1.2.0" | "1.2.1" | "1.3.0" | "1.3.1"
        ) {
            return Err(io::Error::other("unsupported ociVersion"));
        }
        if self.root.readonly || self.root.path.as_os_str().is_empty() {
            return Err(io::Error::other("a writable root.path is required"));
        }
        let p = &self.process;
        if p.terminal || p.user.uid != 0 || p.user.gid != 0 || !p.user.additional_gids.is_empty() {
            return Err(io::Error::other(
                "only non-terminal uid:gid 0:0 without additional groups is supported",
            ));
        }
        if !p.cwd.is_absolute()
            || !p.args.first().is_some_and(|s| {
                !s.is_empty()
                    && (s.starts_with('/')
                        || (!s.contains('/')
                            && p.env.iter().filter(|s| s.starts_with("PATH=")).count() == 1))
            })
            || p.args.iter().chain(&p.env).any(|s| s.contains('\0'))
            || p.env
                .iter()
                .any(|s| !matches!(s.split_once('='), Some((k, _)) if !k.is_empty()))
            || self.hostname.contains('\0')
            || self.hostname.len() > 64
        {
            return Err(io::Error::other(
                "invalid hostname, process.env, process.cwd or process.args",
            ));
        }
        let mut ns: Vec<_> = self
            .linux
            .namespaces
            .iter()
            .map(|n| n.kind.as_str())
            .collect();
        ns.sort_unstable();
        if ns != ["ipc", "mount", "pid", "uts"] && ns != ["ipc", "mount", "network", "pid", "uts"] {
            return Err(io::Error::other(
                "expected new ipc, mount, pid, uts and optional network namespaces",
            ));
        }
        if p.rlimits.len() > 1
            || p.rlimits
                .iter()
                .any(|r| r.kind != "RLIMIT_NOFILE" || r.soft > r.hard)
        {
            return Err(io::Error::other(
                "only one valid RLIMIT_NOFILE is supported",
            ));
        }
        if let Some(resources) = &self.linux.resources {
            resources.validate()?;
        }
        Ok(())
    }
}
