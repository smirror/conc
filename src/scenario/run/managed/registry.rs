use super::{artifact, invalid, trusted, Settings};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    env,
    io::{self, Read},
    path::PathBuf,
};

const MAX_REGISTRY: u64 = 65536;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ceiling {
    cpu_quota_us: u64,
    memory_bytes: u64,
    pids: u64,
    timeout_ms: u64,
    scratch_bytes: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    name: String,
    current: bool,
    path: PathBuf,
    sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Registry {
    format_version: u8,
    ceilings: Ceiling,
    environments: Vec<Entry>,
}

pub(super) struct Selection {
    pub(super) path: PathBuf,
    pub(super) name: String,
    pub(super) sha256: String,
    registry_path: PathBuf,
    ceilings: Ceiling,
}

fn valid_name(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && b[0].is_ascii_alphanumeric()
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(c) || *c == b'.')
}

pub(super) fn select(selector: &str) -> io::Result<Selection> {
    let (sel_name, sel_sha) = if let Some((n, h)) = selector.split_once('@') {
        if h.len() != 64 || !artifact::valid_digest(h) {
            return Err(invalid());
        }
        (n, Some(h))
    } else {
        (selector, None)
    };
    if !valid_name(sel_name) {
        return Err(invalid());
    }

    let registry_path = PathBuf::from(env::var_os("TERA_ENVIRONMENTS").ok_or_else(invalid)?);
    let mut bytes = Vec::new();
    trusted::file(&registry_path)?
        .take(MAX_REGISTRY + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_REGISTRY as usize {
        return Err(invalid());
    }

    let raw: Value = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    if !raw.is_object() || !raw["ceilings"].is_object() || !raw["environments"].is_array() {
        return Err(invalid());
    }
    for entry in raw["environments"].as_array().unwrap() {
        if !entry.is_object() {
            return Err(invalid());
        }
    }

    let reg: Registry = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    if reg.format_version != 1 {
        return Err(invalid());
    }
    let c = &reg.ceilings;
    if c.cpu_quota_us == 0
        || c.memory_bytes == 0
        || c.pids == 0
        || c.timeout_ms == 0
        || c.scratch_bytes == 0
    {
        return Err(invalid());
    }
    let n = reg.environments.len();
    if !(1..=64).contains(&n) {
        return Err(invalid());
    }

    let mut seen_pairs: BTreeSet<(&str, &str)> = BTreeSet::new();
    let mut current_names: BTreeSet<&str> = BTreeSet::new();
    for e in &reg.environments {
        if !valid_name(&e.name) || !e.path.is_absolute() || !artifact::valid_digest(&e.sha256) {
            return Err(invalid());
        }
        if !seen_pairs.insert((e.name.as_str(), e.sha256.as_str())) {
            return Err(invalid());
        }
        if e.current && !current_names.insert(e.name.as_str()) {
            return Err(invalid());
        }
    }
    let chosen = match sel_sha {
        Some(sha) => reg
            .environments
            .iter()
            .find(|e| e.name == sel_name && e.sha256 == sha),
        None => reg
            .environments
            .iter()
            .find(|e| e.name == sel_name && e.current),
    }
    .ok_or_else(invalid)?;

    Ok(Selection {
        path: chosen.path.clone(),
        name: chosen.name.clone(),
        sha256: chosen.sha256.clone(),
        registry_path,
        ceilings: reg.ceilings,
    })
}

impl Selection {
    pub(super) fn verify_bytes(&self, bytes: &[u8]) -> io::Result<()> {
        if artifact::hex(&Sha256::digest(bytes)) != self.sha256 {
            return Err(invalid());
        }
        Ok(())
    }

    pub(super) fn check(&self, settings: &Settings) -> io::Result<()> {
        let base = &settings.base;
        let reports = &settings.reports;
        if self.registry_path.starts_with(base)
            || self.registry_path.starts_with(reports)
            || self.registry_path == self.path
        {
            return Err(invalid());
        }

        if settings.programs.is_empty() || settings.pins.is_none() {
            return Err(invalid());
        }
        for program in settings.programs.values() {
            settings.executable(program)?;
        }

        let lim = &settings.config.limits;
        let c = &self.ceilings;

        if settings.network.external {
            return Err(invalid());
        }

        if settings.config.service.is_some() {
            return Err(invalid());
        }

        let timeout = settings.config.timeout_ms.ok_or_else(invalid)?;
        if timeout == 0 || u64::from(timeout) > c.timeout_ms {
            return Err(invalid());
        }

        if let Some(scratch) = settings.config.scratch_bytes {
            if scratch == 0 || scratch > c.scratch_bytes {
                return Err(invalid());
            }
        }

        let cpu = lim.cpu_quota_us.filter(|&v| v > 0).ok_or_else(invalid)?;
        let mem = lim.memory_bytes.filter(|&v| v > 0).ok_or_else(invalid)?;
        let pid = lim.pids.filter(|&v| v > 0).ok_or_else(invalid)?;
        if cpu > c.cpu_quota_us || mem > c.memory_bytes || pid > c.pids {
            return Err(invalid());
        }

        Ok(())
    }
}
