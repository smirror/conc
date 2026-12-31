//! An independently versioned companion to scenario reports. Never print a
//! stored JSON object directly. Only the fixed event projection is public.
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
    case_sha256: String,
    result_sha256: String,
    matched: bool,
    cleanup_ok: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct End {
    format_version: u8,
    run_id: String,
    complete: bool,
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
            || (end.complete && end.trials.len() != self.trial_count)
        {
            return Err(invalid());
        }
        for (index, receipt) in end.trials.iter().enumerate() {
            if receipt.trial_id != format!("{:04}", index + 1)
                || (end.complete && !receipt.cleanup_ok)
            {
                return Err(invalid());
            }
        }
        Ok(())
    }
}

// A legacy summary can prove its own verdict, not journal identity or cleanup.
fn legacy(root: &Path) -> io::Result<View> {
    let mut rows = Vec::new();
    for (index, (case, result)) in crate::compare::journal_trials(root)?
        .into_iter()
        .enumerate()
    {
        if present(&root.join(format!("{:04}", index + 1)).join("events.json"))? {
            return Err(invalid());
        }
        let dir = root.join(format!("{:04}", index + 1));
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
    if !root.symlink_metadata()?.is_dir() {
        return Err(invalid());
    }
    if !present(&root.join("run.json"))? && !present(&root.join("run-end.json"))? {
        return legacy(root);
    }
    let header: Header = store::load(&root.join("run.json"))?;
    let end: End = store::load(&root.join("run-end.json"))?;
    header.validate(&end)?;
    if present(&root.join("summary.json"))? != end.complete {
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
            || receipt.result_sha256 != digest(&dir.join("result.json"))?
        {
            return Err(invalid());
        }
        let (case, mut result) = if let Some(iter) = &mut completed {
            iter.next().ok_or_else(invalid)?
        } else {
            // Failed batches have no comparable summary. They may still
            // contain a finalized prefix, including earlier successful peers.
            let case: Value = read_json(&dir.join("case.json"))?;
            let result: Value = read_json(&dir.join("result.json"))?;
            if !case.is_object()
                || !result.is_object()
                || !result["matched"].is_boolean()
                || result
                    .get("cleanup_ok")
                    .is_some_and(|ok| *ok != receipt.cleanup_ok)
                || (!receipt.cleanup_ok && result["cleanup_ok"] != false)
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
            || (end.complete && result.get("cleanup_ok").is_some())
        {
            return Err(invalid());
        }
        result["matched"] = receipt.matched.into();
        let cleanup = if receipt.cleanup_ok {
            Outcome::Ok
        } else {
            Outcome::Error
        };
        let expected = events(&dir, Some(&header.run_id), index, &case, &result, cleanup)?;
        if saved != serde_json::to_value(&expected[..expected.len() - 1])? {
            return Err(invalid());
        }
        rows.extend(expected);
    }
    Ok(View {
        format_version: VERSION,
        run_id: Some(header.run_id),
        complete: end.complete,
        events: rows,
    })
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
            case_sha256: "0".repeat(64),
            result_sha256: "0".repeat(64),
            matched: true,
            cleanup_ok: true,
        };
        let mut end = End {
            format_version: VERSION,
            run_id: header.run_id.clone(),
            complete: true,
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
