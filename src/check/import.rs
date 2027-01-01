//! External SRT capture adapter v1. The producer supplies run/trial bindings,
//! contiguous one-based capture ordinals and timestamps in Unix milliseconds.
//! These are source reports, not authenticated receipts or native monitoring.
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    io::{self, Read},
    path::Path,
};

const MAX_BYTES: u64 = 1024 * 1024;
const MAX_RECORDS: usize = 4096;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Capture {
    format_version: u8,
    source: String,
    run_id: String,
    records: Vec<Record>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    ordinal: usize,
    source: String,
    run_id: String,
    trial_id: String,
    event: Violation,
}

// Validate the SandboxViolationEvent shape but never interpret or emit its payload.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Violation {
    line: String,
    #[serde(rename = "timestamp")]
    _timestamp: u64,
    #[serde(default, rename = "command")]
    _command: String,
    #[serde(default, rename = "encodedCommand")]
    _encoded_command: String,
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid SRT capture")
}

pub(super) fn load(path: &Path, view: &Value) -> io::Result<Value> {
    let mut bytes = Vec::new();
    crate::artifact::input(path)?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_BYTES as usize {
        return Err(invalid());
    }
    // Serde's struct decoder also accepts positional arrays. Require named
    // records at every level, and keep the typed parse to reject duplicate keys.
    let raw: Value = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    let records = raw["records"].as_array().ok_or_else(invalid)?;
    if records.len() > MAX_RECORDS || records.iter().any(|r| !r["event"].is_object()) {
        return Err(invalid());
    }
    let capture: Capture = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    let run_id = view["run_id"].as_str().ok_or_else(invalid)?;
    if capture.format_version != 1 || capture.source != "srt" || capture.run_id != run_id {
        return Err(invalid());
    }
    let trials: BTreeSet<_> = view["events"]
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .filter_map(|row| row["trial_id"].as_str())
        .collect();
    let mut observations = Vec::new();
    for (index, record) in capture.records.iter().enumerate() {
        if record.ordinal != index + 1
            || record.source != capture.source
            || record.run_id != run_id
            || !trials.contains(record.trial_id.as_str())
            || record.event.line.trim().is_empty()
        {
            return Err(invalid());
        }
        observations.push(json!({
            "ordinal": index + 1, "trial_id": record.trial_id, "category": "reported_violation"
        }));
    }
    Ok(json!({
        "format_version": 1, "source": "srt", "run_id": run_id,
        "status": if observations.is_empty() { "UNKNOWN" } else { "FAIL" },
        "coverage": "external_violation_reports_only",
        "gaps": ["capture_completeness_unknown", "enforcement_unknown"],
        "observations": observations
    }))
}
