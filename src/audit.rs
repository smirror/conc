//! Stable view of run --audit. Keep host PIDs and evidence paths in audit.json only.
use crate::artifact::input;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{io, path::Path};

#[derive(Deserialize)]
struct Report {
    verified: bool,
    checks: Vec<Check>,
}

#[derive(Deserialize)]
struct Check {
    property: String,
    requested: String,
    observed: Option<String>,
    status: String,
    source: String,
}

pub(crate) fn snapshot(dir: &Path) -> io::Result<Value> {
    let audit: Report = serde_json::from_reader(input(&dir.join("audit.json"))?)?;
    let mut properties = serde_json::Map::new();
    let mut outcome = "verified";
    for check in audit.checks {
        let status = match check.observed.as_ref() {
            None => {
                outcome = "unknown";
                "unknown"
            }
            Some(value) if value == &check.requested => "match",
            Some(_) => {
                if outcome == "verified" {
                    outcome = "different";
                }
                "different"
            }
        };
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
