//! An independently versioned companion to scenario reports. Never print a
//! stored JSON object directly. Expose only validated, typed projections.
mod activity;
pub(crate) use activity::{activity, Observation};
mod model;
mod roles;
mod store;
#[cfg(target_os = "linux")]
mod writer;
#[cfg(target_os = "linux")]
pub(crate) use writer::Journal;

use crate::artifact::{digest, present, read_json};
use model::{events, Event, Outcome, VERSION};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    io::{self, Write},
    path::Path,
};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    format_version: u8,
    run_id: String,
    trial_count: usize,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    trial_id: String,
    events_sha256: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "activity::digest_field"
    )]
    behavior_sha256: Option<String>,
    case_sha256: String,
    result_sha256: String,
    // Failed batches cannot use the usual summary digests for these files.
    audit_sha256: Option<String>,
    samples_sha256: Option<String>,
    matched: bool,
    cleanup_ok: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct End {
    format_version: u8,
    run_id: String,
    complete: bool,
    #[serde(deserialize_with = "Option::deserialize")]
    summary_sha256: Option<String>,
    trials: Vec<Receipt>,
}

#[derive(Serialize)]
struct View {
    format_version: u8,
    run_id: Option<String>,
    complete: bool,
    events: Vec<Event>,
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "invalid or incomplete execution record",
    )
}

fn optional_digest(path: &Path) -> io::Result<Option<String>> {
    present(path)?.then(|| digest(path)).transpose()
}

fn failure_marker(result: &Value) -> bool {
    [
        "trial_error",
        "preparation_failed",
        "inspection_error",
        "cleanup_error",
        "cleanup_ok",
    ]
    .iter()
    .any(|key| result.get(*key).is_some())
}

impl Header {
    fn validate(&self, end: &End) -> io::Result<()> {
        if self.format_version != VERSION
            || end.format_version != VERSION
            || self.run_id.len() != 32
            || !self
                .run_id
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            || self.run_id != end.run_id
            || !(1..=256).contains(&self.trial_count)
            || end.trials.len() > self.trial_count
            || end.trials.is_empty()
            || end.complete != end.summary_sha256.is_some()
            || (end.complete && end.trials.len() != self.trial_count)
        {
            return Err(invalid());
        }
        for (index, receipt) in end.trials.iter().enumerate() {
            if receipt.trial_id != format!("{:04}", index + 1)
                || (end.complete
                    && (!receipt.cleanup_ok
                        || receipt.samples_sha256.is_some()
                        || receipt.audit_sha256.is_some()))
            {
                return Err(invalid());
            }
        }
        Ok(())
    }
}

// A legacy summary can prove its own verdict, not journal identity or cleanup.
fn legacy(
    root: &Path,
    collect: &mut impl FnMut(&str, &Value, Option<crate::behavior::Report>, &Value),
) -> io::Result<View> {
    let mut rows = Vec::new();
    for (index, (case, result)) in crate::compare::journal_trials(root)?
        .into_iter()
        .enumerate()
    {
        let id = format!("{:04}", index + 1);
        let dir = root.join(&id);
        if failure_marker(&result)
            || present(&dir.join("events.json"))?
            || case["behavior"] == true
            || present(&dir.join("behavior.json"))?
        {
            return Err(invalid());
        }
        collect(&id, &case, None, &result);
        rows.extend(events(&dir, None, index, &case, &result, Outcome::Unknown)?);
    }
    Ok(View {
        format_version: VERSION,
        run_id: None,
        complete: true,
        events: rows,
    })
}

fn read(root: &Path) -> io::Result<View> {
    read_with_activity(root, |_, _, _, _| {})
}

// Hash exactly the input consumed by serde, including trailing whitespace.
fn sealed_result<T: serde::de::DeserializeOwned>(path: &Path, expected: &str) -> io::Result<T> {
    use sha2::{Digest, Sha256};
    struct Reader(std::fs::File, Sha256);
    impl io::Read for Reader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.0.read(buf)?;
            self.1.update(&buf[..n]);
            Ok(n)
        }
    }
    let mut reader = Reader(crate::artifact::input(path)?, Sha256::new());
    let result = serde_json::from_reader(io::BufReader::new(&mut reader))?;
    if crate::artifact::hex(&reader.1.finalize()) != expected {
        return Err(invalid());
    }
    Ok(result)
}

fn read_with_activity(
    root: &Path,
    mut collect: impl FnMut(&str, &Value, Option<crate::behavior::Report>, &Value),
) -> io::Result<View> {
    if !root.symlink_metadata()?.is_dir() {
        return Err(invalid());
    }
    if !present(&root.join("run.json"))? && !present(&root.join("run-end.json"))? {
        return legacy(root, &mut collect);
    }
    let header: Header = store::load(&root.join("run.json"))?;
    let end: End = store::load(&root.join("run-end.json"))?;
    header.validate(&end)?;
    if optional_digest(&root.join("summary.json"))? != end.summary_sha256 {
        return Err(invalid());
    }
    let mut completed = if end.complete {
        let trials = crate::compare::journal_trials(root)?;
        if trials.len() != header.trial_count {
            return Err(invalid());
        }
        Some(trials.into_iter())
    } else {
        None
    };
    let mut rows = Vec::new();
    for (index, receipt) in end.trials.iter().enumerate() {
        // Do not use a stored path to locate a trial.
        let dir = root.join(format!("{:04}", index + 1));
        if !dir.symlink_metadata()?.is_dir() {
            return Err(invalid());
        }
        let path = dir.join("events.json");
        let saved: Value = store::load(&path)?;
        if receipt.events_sha256 != digest(&path)?
            || receipt.case_sha256 != digest(&dir.join("case.json"))?
        {
            return Err(invalid());
        }
        let result_path = dir.join("result.json");
        let (mut case, mut result) = if let Some(iter) = &mut completed {
            let pair = iter.next().ok_or_else(invalid)?;
            if receipt.behavior_sha256.is_some() {
                // Comparison validated the diff in a separate pass. Bind that
                // exact map to the bytes hashed for this receipt as well.
                #[derive(Deserialize)]
                struct Diff {
                    #[serde(default)]
                    changes: Value,
                    #[serde(default)]
                    service: Value,
                    #[serde(default)]
                    container_execution: Value,
                }
                let sealed: Diff = sealed_result(&result_path, &receipt.result_sha256)?;
                if sealed.changes != pair.1["changes"]
                    || sealed.service != pair.1["service"]
                    || sealed.container_execution != pair.1["container_execution"]
                {
                    return Err(invalid());
                }
            } else if receipt.result_sha256 != digest(&result_path)? {
                return Err(invalid());
            }
            pair
        } else {
            // Failed batches have no comparable summary. They may still
            // contain a finalized prefix, including earlier successful peers.
            let case: Value = read_json(&dir.join("case.json"))?;
            let result: Value = sealed_result(&result_path, &receipt.result_sha256)?;
            let diagnostic = result
                .get("trial_error")
                .or_else(|| result.get("inspection_error"));
            if result.get("preparation_failed").is_some()
                && (result["preparation_failed"] != true
                    || !result["trial_error"].is_string()
                    || result.get("inspection_error").is_some()
                    || result.get("exit").is_some()
                    || receipt.samples_sha256.is_some()
                    || receipt.audit_sha256.is_some()
                    || present(&dir.join("execution.json"))?
                    || present(&dir.join("observation.json"))?)
            {
                return Err(invalid());
            }
            if !case.is_object()
                || !result["matched"].is_boolean()
                || optional_digest(&dir.join("samples.json"))? != receipt.samples_sha256
                || optional_digest(&dir.join("audit.json"))? != receipt.audit_sha256
                || diagnostic.is_some_and(|e| !e.is_string())
                || (diagnostic.is_some() || !receipt.cleanup_ok)
                    != result.get("cleanup_ok").is_some()
                || result
                    .get("cleanup_ok")
                    .is_some_and(|ok| *ok != receipt.cleanup_ok)
                || result.get("cleanup_error").is_some() == receipt.cleanup_ok
                || (!receipt.cleanup_ok && !result["cleanup_error"].is_string())
            {
                return Err(invalid());
            }
            (case, result)
        };
        // Cleanup failure forces the legacy matched flag to false. Preserve
        // the separate verdict made before cleanup, without copying any text.
        let failed =
            result.get("trial_error").is_some() || result.get("inspection_error").is_some();
        if result["matched"] != (receipt.matched && receipt.cleanup_ok)
            || (failed && (receipt.matched || end.complete))
            || (end.complete && failure_marker(&result))
        {
            return Err(invalid());
        }
        result["matched"] = receipt.matched.into();
        if failed {
            crate::scenario::verify_diagnostic(&dir, &case, &result)?;
        } else if !end.complete {
            let trial = crate::report::Trial {
                id: receipt.trial_id.clone(),
                matched: receipt.matched,
                origin: None,
                audit_sha256: receipt.audit_sha256.clone(),
                samples_sha256: receipt.samples_sha256.clone(),
            };
            (case, result) = crate::compare::journal_peer(&dir, &trial, result)?;
        }
        let cleanup = if receipt.cleanup_ok {
            Outcome::Ok
        } else {
            Outcome::Error
        };
        let expected = events(&dir, Some(&header.run_id), index, &case, &result, cleanup)?;
        if saved != serde_json::to_value(&expected[..expected.len() - 1])? {
            return Err(invalid());
        }
        let (hash, report) = activity::load(&dir, &case, &result)?;
        if hash != receipt.behavior_sha256 {
            return Err(invalid());
        }
        collect(&receipt.trial_id, &case, report, &result);
        rows.extend(expected);
    }
    Ok(View {
        format_version: VERSION,
        run_id: Some(header.run_id),
        complete: end.complete,
        events: rows,
    })
}

// Keep the allowlisted inspect view separate from the internal requirements.
// Both come from one verified read; plugins never see the activity stream.
pub(crate) struct Evidence {
    pub view: Value,
    pub observations: Vec<Observation>,
}

pub(crate) fn evidence(root: &Path) -> io::Result<Evidence> {
    let mut observations = Vec::new();
    let view = read_with_activity(root, |id, case, report, result| {
        if case["behavior"] == true {
            observations.push(Observation::new(id, case, report.as_ref(), result));
        }
    })
    .map_err(|_| invalid())?;
    Ok(Evidence {
        view: serde_json::to_value(view).map_err(|_| invalid())?,
        observations,
    })
}

#[cfg(all(test, target_os = "linux"))]
pub(crate) fn test_view(root: &Path) -> io::Result<Value> {
    Ok(evidence(root)?.view)
}

pub(crate) fn cli(root: &Path, jsonl: bool) -> io::Result<u8> {
    // Validate the whole report before emitting even the first JSONL line.
    // Reader errors can include private paths, values and parser excerpts.
    let view = read(root).map_err(|_| invalid())?;
    let mut out = io::stdout().lock();
    if jsonl {
        for event in &view.events {
            serde_json::to_writer(&mut out, event)?;
            writeln!(out)?;
        }
    } else {
        serde_json::to_writer(&mut out, &view)?;
        writeln!(out)?;
    }
    out.flush()?;
    Ok(u8::from(!view.complete))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_repeated_or_out_of_order_receipts_and_mixed_runs() {
        let header = Header {
            format_version: VERSION,
            run_id: "a".repeat(32),
            trial_count: 2,
        };
        let receipt = |n| Receipt {
            trial_id: format!("{n:04}"),
            events_sha256: "0".repeat(64),
            behavior_sha256: None,
            case_sha256: "0".repeat(64),
            result_sha256: "0".repeat(64),
            matched: true,
            audit_sha256: None,
            samples_sha256: None,
            cleanup_ok: true,
        };
        let mut end = End {
            format_version: VERSION,
            run_id: header.run_id.clone(),
            complete: true,
            summary_sha256: Some("0".repeat(64)),
            trials: vec![receipt(1), receipt(2)],
        };
        header.validate(&end).unwrap();
        end.trials.reverse();
        assert!(header.validate(&end).is_err());
        end.trials[0] = receipt(1);
        assert!(header.validate(&end).is_err());
        end.trials[1] = receipt(2);
        end.run_id = "b".repeat(32);
        assert!(header.validate(&end).is_err());
    }
}
