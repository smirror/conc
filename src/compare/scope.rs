//! Compare verified, single-run scopes. A known failure is independent of
//! whether the pair has enough evidence to attribute a regression.
mod live;
pub(super) mod meta;

use std::io;
use std::path::Path;

use serde_json::{json, Value};

use crate::provenance::InputEvidence;

#[derive(Default)]
pub(super) struct Record {
    pub status: &'static str,
    pub role: &'static str,
    pub window: &'static str,
    pub coverage: &'static str,
    pub version: Option<String>,
    pub layer: Option<String>,
    pub generation: Option<u64>,
    pub pair: Option<(super::Entry, InputEvidence)>,
}

pub(super) fn unknown() -> Record {
    Record {
        status: "UNKNOWN",
        role: "unknown",
        window: "unknown",
        coverage: "unknown",
        ..Default::default()
    }
}

fn blocked(view: &Value) -> bool {
    view["events"].as_array().is_some_and(|rows| {
        rows.iter()
            .any(|row| row["stage"] == "enforce" && row["outcome"] == "blocked")
    })
}

fn observed(view: &Value, id: &str) -> bool {
    let Some(rows) = view["events"].as_array() else {
        return false;
    };
    let mut matches = rows
        .iter()
        .filter(|row| row["trial_id"] == id && row["stage"] == "observe");
    matches
        .next()
        .is_some_and(|row| row["outcome"] == "ok" && row["missing"].is_null())
        && matches.next().is_none()
}

fn load(root: &Path) -> Option<Record> {
    root.symlink_metadata().ok()?.is_dir().then_some(())?;

    if crate::artifact::present(&root.join("live.json")).ok()? {
        if crate::artifact::present(&root.join("run.json")).ok()? {
            return None;
        }
        if crate::artifact::present(&root.join("run-end.json")).ok()? {
            return None;
        }
        if crate::artifact::present(&root.join("summary.json")).ok()? {
            return None;
        }
        return live::read(root);
    }

    let evidence = crate::journal::evidence(root).ok()?;
    let checks = crate::check::evaluate(root, &evidence, &Default::default()).ok()?;
    let mut record = unknown();

    if checks["status"] == "FAIL"
        || blocked(&evidence.view)
        || evidence
            .observations
            .iter()
            .any(|o| o.network_denials.is_some_and(|n| n > 0))
    {
        record.status = "FAIL";
    }

    if evidence.view["complete"] != true || !evidence.view["run_id"].is_string() {
        return Some(record);
    }
    let Ok((report, base)) = super::read_report(root) else {
        return Some(record);
    };
    if report.len() != 1 {
        return Some(record);
    }
    let conditions = super::limits::conditions(root, &report).ok();
    let Some(entry) = report.into_values().next() else {
        return Some(record);
    };
    let Some(stamp) = meta::stamp(&entry.result) else {
        return Some(record);
    };

    record.version = Some(stamp.version);
    record.layer = stamp.layer;
    record.generation = stamp.generation;
    record.role = stamp.role;
    record.window = stamp.window;

    record.coverage = "partial";

    let [obs] = evidence.observations.as_slice() else {
        return Some(record);
    };

    if obs.trial_id == entry.id
        && observed(&evidence.view, &entry.id)
        && obs.coverage == "complete"
        && entry.case["audit"] == true
        && entry.case["behavior"] == true
        && entry.case["monitor"] == true
        && entry.result["audit"]["outcome"] == "verified"
        && conditions.as_ref().and_then(|c| c.get(&entry.id)) == Some(&Some(true))
    {
        record.coverage = "complete";
        record.pair = Some((entry, base));
        if record.status != "FAIL" && checks["status"] == "PASS" {
            record.status = "PASS";
        }
    }

    Some(record)
}
impl Record {
    pub(super) fn projection(&self) -> Value {
        let layer_history = match (self.generation, self.role) {
            (_, "clean") => "fresh",
            (Some(g), role) if g > 1 || role == "exec" || role == "test_client" => "carried",
            (_, "main") => "shared",
            _ => "unknown",
        };

        json!({
            "status": self.status,
            "role": self.role,
            "observation_window": self.window,
            "coverage": self.coverage,
            "generation": self.generation,
            "layer_history": layer_history,
        })
    }
}

pub(super) fn cli(before: &Path, after: &Path) -> io::Result<u8> {
    let a = load(before).unwrap_or_else(unknown);
    let b = load(after).unwrap_or_else(unknown);

    let (out, ok) = decide(&a, &b);

    println!("{out}");
    Ok(u8::from(!ok))
}
pub(crate) fn check(root: &Path) -> io::Result<u8> {
    let record = load(root).unwrap_or_else(unknown);
    println!("{}", record.projection());
    Ok(u8::from(record.status != "PASS"))
}
fn decide(a: &Record, b: &Record) -> (Value, bool) {
    let env = match (&a.version, &b.version) {
        (Some(av), Some(bv)) => {
            if av == bv {
                "same"
            } else {
                "different"
            }
        }
        _ => "unknown",
    };

    let layer = match (&a.layer, &b.layer) {
        (Some(al), Some(bl)) => {
            if al == bl {
                "same"
            } else {
                "different"
            }
        }
        (None, None) if a.role == "clean" && b.role == "clean" => "fresh",
        _ => "unknown",
    };

    let window = if a.window == "unknown" || b.window == "unknown" {
        "unknown"
    } else if a.window == b.window {
        "same"
    } else {
        "different"
    };
    let known_failure_before = a.status == "FAIL";
    let known_failure_after = b.status == "FAIL";

    let effects_changed: Vec<&str> = a
        .pair
        .as_ref()
        .zip(b.pair.as_ref())
        .map(|(x, y)| {
            [
                "exit",
                "termination",
                "service",
                "contents",
                "changes",
                "stdout_sha256",
                "stderr_sha256",
            ]
            .into_iter()
            .filter(|k| x.0.result[*k] != y.0.result[*k])
            .collect()
        })
        .unwrap_or_default();
    let comparison = 'cmp: {
        if env == "unknown"
            || window == "unknown"
            || a.coverage != "complete"
            || b.coverage != "complete"
        {
            break 'cmp "unknown";
        }
        if env == "different" {
            break 'cmp "environment_changed";
        }
        if window == "different" {
            break 'cmp "window_changed";
        }
        if layer != "fresh" {
            break 'cmp "shared_history";
        }
        let (Some(pa), Some(pb)) = (&a.pair, &b.pair) else {
            break 'cmp "unknown";
        };
        let Some(changes) =
            pa.0.origin
                .as_ref()
                .zip(pb.0.origin.as_ref())
                .and_then(|(x, y)| x.behavior_changes(y))
        else {
            break 'cmp "unknown";
        };
        if !pa.1.compatible(&pb.1)
            || !changes.is_empty()
            || pa.0.case != pb.0.case
            || pa.0.result["audit"] != pb.0.result["audit"]
        {
            break 'cmp "environment_changed";
        }
        if a.status == "UNKNOWN" || b.status == "UNKNOWN" {
            break 'cmp "unknown";
        }
        if a.status == "FAIL" && b.status == "FAIL" {
            break 'cmp "persistent_violation";
        }
        if a.status == "PASS" && b.status == "FAIL" {
            break 'cmp "regression";
        }
        if a.status == "FAIL" && b.status == "PASS" {
            break 'cmp "resolved";
        }
        if effects_changed.is_empty() {
            "same"
        } else {
            "changed"
        }
    };

    let comparable = matches!(
        comparison,
        "same" | "changed" | "persistent_violation" | "regression" | "resolved"
    );
    let regression = comparison == "regression";
    let status = if known_failure_before || known_failure_after {
        "FAIL"
    } else if comparable && a.status == "PASS" && b.status == "PASS" {
        "PASS"
    } else {
        "UNKNOWN"
    };
    let out = json!({
        "format_version": 1,
        "effects_changed": effects_changed,
        "before": a.projection(),
        "after": b.projection(),
        "environment": env,
        "layer": layer,
        "observation_window": window,
        "status": status,
        "known_failure_before": known_failure_before,
        "known_failure_after": known_failure_after,
        "comparable": comparable,
        "regression": regression,
        "comparison": comparison,
    });

    (out, comparison == "same" && status == "PASS")
}

#[cfg(test)]
mod tests;
