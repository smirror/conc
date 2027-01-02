//! Stable view of run --audit. Keep host PIDs and evidence paths in audit.json only.
use crate::{artifact::input, decision::Decision, plan::Config};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::BTreeMap, io, path::Path};

pub(crate) fn endpoint(port: Option<u16>, peer: bool) -> String {
    let local = port.map(|n| format!("127.0.0.1:{n}"));
    match (local, peer) {
        (Some(addr), true) => format!("{addr},192.0.2.2:9001"),
        (None, true) => "192.0.2.2:9001".to_owned(),
        (Some(addr), false) => addr,
        (None, false) => "denied".to_owned(),
    }
}

#[derive(Deserialize)]
struct Report {
    verified: bool,
    checks: Vec<Check>,
    // Older receipts describe only the rounded tmpfs capacity.
    scratch_request: Option<u64>,
    http_delay: Option<HttpDelay>,
}

// Only the requested minimum and its verdict enter the stable snapshot. The
// raw measurements remain available for offline verification of that verdict.
#[derive(serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HttpDelay {
    pub sleep_ms: u64,
    pub worker_us: u64,
    pub client_us: u64,
}

impl HttpDelay {
    pub(crate) fn observed(&self, requested: u32) -> String {
        let ms = u64::from(requested);
        if self.sleep_ms != ms {
            return format!("wrong fixture delay: {}", self.sleep_ms);
        }
        if self.worker_us.min(self.client_us) < ms * 1000 {
            return "delay below minimum".into();
        }
        ms.to_string()
    }
}

#[derive(Deserialize)]
struct Check {
    property: String,
    requested: String,
    observed: Option<String>,
    status: String,
    source: String,
}

// Check the entire set, not just requests that happen to be present. A
// non-matching or unreadable observation is valid evidence only for the
// original request. This also runs offline, without probing the reader's OS.
fn verify_requests(config: &Config, audit: &Report) -> io::Result<()> {
    let invalid = || io::Error::other("inconsistent audit request");
    let mut expected = BTreeMap::from([
        ("pid", "isolated".to_owned()),
        ("uts", "isolated".into()),
        ("mnt", "isolated".into()),
        ("ipc", "isolated".into()),
        ("rootfs", "selected".into()),
        ("procfs", "true".into()),
        (
            "timeout_ms",
            config.timeout_ms.ok_or_else(invalid)?.to_string(),
        ),
    ]);
    if let Some(parent) = &config.limits.parent {
        expected.insert("cgroup.parent", parent.display().to_string());
    }
    for (key, value) in config.limits.controls() {
        expected.insert(key, value.to_string());
    }
    if audit.scratch_request.is_some() && audit.scratch_request != config.scratch_bytes {
        return Err(invalid());
    }
    if let Some(bytes) = config.scratch_bytes {
        // Linux page size may differ from the machine doing the comparison.
        let rounded = audit
            .checks
            .iter()
            .find(|c| c.property == "scratch_bytes")
            .ok_or_else(invalid)?
            .requested
            .as_str();
        if !(12..=16).any(|bits| {
            let page = 1u128 << bits;
            (u128::from(bytes).div_ceil(page) * page).to_string() == rounded
        }) {
            return Err(invalid());
        }
        expected.insert("scratch_bytes", rounded.into());
    }
    if config.service.is_some() || config.access.is_some() {
        expected.insert("net", "isolated".into());
    }
    let delay = config.service.as_ref().map_or(0, |s| s.delay_ms);
    if delay > 0 {
        expected.insert("service.delay_ms", delay.to_string());
    } else if audit.http_delay.is_some() {
        return Err(invalid());
    }
    if let Some(service) = &config.service {
        if let Some(ip) = service.dns_expect {
            expected.insert("service.dns", ip.to_string());
        }
        expected.insert("tcp.listener", format!("127.0.0.1:{}", service.port));
        expected.insert(
            "service.behavior",
            if service.disconnect {
                "disconnect"
            } else {
                "HTTP 200"
            }
            .into(),
        );
    }
    if let Some(profile) = &config.access {
        if profile.rootless {
            expected.insert("user", "isolated".into());
        }
        expected.insert("access.read", json!(profile.read).to_string());
        expected.insert("access.write", json!(profile.write).to_string());
        expected.insert("access.execute", json!(profile.execute).to_string());
        if let Some(port) = profile.listen {
            expected.insert("access.listen", port.to_string());
        }
        if profile.synthetic_peer {
            expected.insert("access.peer", "HTTP 200 peer".into());
        }
        expected.insert(
            "access.tcp",
            endpoint(
                config.service.as_ref().map(|s| s.port),
                profile.synthetic_peer,
            ),
        );
        expected.insert("NoNewPrivs", "1".into());
        expected.insert("Seccomp", "2".into());
        for key in ["CapBnd", "CapEff", "CapPrm", "CapInh", "CapAmb"] {
            expected.insert(key, "0000000000000000".into());
        }
    }
    for check in &audit.checks {
        if expected.remove(check.property.as_str()).as_ref() != Some(&check.requested) {
            return Err(invalid());
        }
        if check.property == "service.dns"
            && check
                .observed
                .as_ref()
                .is_some_and(|ip| ip.parse::<std::net::Ipv4Addr>().is_err())
        {
            return Err(io::Error::other("invalid DNS fixture observation"));
        }
        if check.property == "service.delay_ms"
            && check.observed != audit.http_delay.as_ref().map(|d| d.observed(delay))
        {
            return Err(io::Error::other("inconsistent HTTP delay evidence"));
        }
    }
    if !expected.is_empty() {
        return Err(invalid());
    }
    Ok(())
}

pub(crate) fn snapshot(dir: &Path, config: &Config) -> io::Result<Value> {
    let audit: Report = serde_json::from_reader(input(&dir.join("audit.json"))?)?;
    verify_requests(config, &audit)?;
    let mut properties = serde_json::Map::new();
    let mut outcome = "verified";
    for check in audit.checks {
        let decision = Decision::compare(&check.requested, check.observed.as_deref());
        // Unlike sampled limits, unreadable audit evidence takes precedence.
        match decision {
            Decision::MissingEvidence => outcome = "unknown",
            Decision::ValueMismatch if outcome == "verified" => outcome = "different",
            Decision::Match | Decision::ValueMismatch => {}
        }
        let status = decision.audit_status();
        if check.status != status
            || check.source.is_empty()
            || properties.contains_key(&check.property)
        {
            return Err(io::Error::other("inconsistent audit observation"));
        }
        properties.insert(
            check.property,
            json!({"requested":check.requested,"observed":check.observed,"status":status}),
        );
    }
    if audit.verified != (outcome == "verified") || !properties.contains_key("timeout_ms") {
        return Err(io::Error::other(
            "incomplete or inconsistent scenario audit",
        ));
    }
    Ok(json!({"outcome":outcome,"checks":properties}))
}

#[cfg(test)]
mod tests;
