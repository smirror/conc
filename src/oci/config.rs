//! Only deserialize fields for which the Linux backend can enforce the request.
use crate::Run;
use serde::Deserialize;
use std::{collections::BTreeMap, fs, io, path::PathBuf};

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Config {
    pub oci_version: String,
    root: Root,
    pub process: Process,
    linux: Linux,
    #[serde(default)]
    mounts: Vec<Mount>,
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
struct Linux {
    namespaces: Vec<Namespace>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Namespace {
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Mount {
    destination: String,
    #[serde(rename = "type")]
    kind: String,
    source: String,
    #[serde(default)]
    options: Vec<String>,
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
            || !p.args.first().is_some_and(|s| s.starts_with('/'))
            || p.args.iter().chain(&p.env).any(|s| s.contains('\0'))
            || p.env
                .iter()
                .any(|s| !matches!(s.split_once('='), Some((k, _)) if !k.is_empty()))
            || self.hostname.contains('\0')
            || self.hostname.len() > 64
        {
            return Err(io::Error::other("invalid hostname, process.env, process.cwd or process.args (absolute paths required)"));
        }
        let mut ns: Vec<_> = self
            .linux
            .namespaces
            .iter()
            .map(|n| n.kind.as_str())
            .collect();
        ns.sort_unstable();
        if ns != ["ipc", "mount", "pid", "uts"] {
            return Err(io::Error::other(
                "exactly four new namespaces required: ipc, mount, pid, uts",
            ));
        }
        if self.mounts.len() > 1
            || self.mounts.iter().any(|m| {
                m.destination != "/proc"
                    || m.kind != "proc"
                    || m.source != "proc"
                    || m.options
                        .iter()
                        .any(|s| !matches!(s.as_str(), "nosuid" | "noexec" | "nodev"))
            })
        {
            return Err(io::Error::other(
                "only the built-in /proc mount is supported",
            ));
        }
        Ok(())
    }
}
