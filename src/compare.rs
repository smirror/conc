//! Offline comparison of completed `scenario test` reports. Never run a command
//! from a report, or resolve any path described by the workload itself.
pub(crate) mod limits;

use crate::artifact::{digest, input, present};
use crate::provenance::{InputEvidence, ReportBase};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::Path,
};

#[derive(Deserialize)]
struct Summary {
    #[serde(default = "legacy_version")]
    format_version: usize,
    #[serde(default)]
    case_count: usize,
    matched: bool,
    trials: Vec<Trial>,
}

#[derive(Deserialize)]
struct Trial {
    id: String,
    matched: bool,
    audit_sha256: Option<String>,
    samples_sha256: Option<String>,
    origin: Option<crate::provenance::Origin>,
}

fn legacy_version() -> usize {
    1
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    Position(String),
    Named(String, usize),
}

struct Entry {
    origin: Option<crate::provenance::Origin>,
    id: String,
    case: Value,
    result: Value,
}

type Report = BTreeMap<Key, Entry>;

fn invalid(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, reason)
}

fn load(dir: &Path, trial: &Trial, base: &mut ReportBase) -> io::Result<Entry> {
    if !dir.symlink_metadata()?.is_dir() {
        return Err(invalid("expected a real trial directory"));
    }
    let read =
        |name: &str| -> io::Result<Value> { Ok(serde_json::from_reader(input(&dir.join(name))?)?) };
    let mut case = read("case.json")?;
    let mut result = read("result.json")?;
    if !case["command"]
        .as_array()
        .is_some_and(|args| !args.is_empty() && args.iter().all(Value::is_string))
        || !case["config"].is_object()
        || case["config"] != read("config.json")?
        || !case["expect"]["exit"].as_u64().is_some_and(|n| n <= 255)
        || !result["exit"].as_u64().is_some_and(|n| n <= 255)
        || result["matched"] != trial.matched
    {
        return Err(invalid("incomplete or inconsistent case/result"));
    }
    for name in ["stdout", "stderr"] {
        if result[format!("{name}_sha256")] != digest(&dir.join(name))? {
            return Err(invalid(&format!("{name} digest mismatch")));
        }
    }
    match case.get("audit") {
        Some(Value::Bool(true)) => {
            if trial.audit_sha256.as_ref() != Some(&digest(&dir.join("audit.json"))?) {
                return Err(invalid("missing or inconsistent audit"));
            }
            if result["audit"]["outcome"] != "verified" {
                if trial.matched {
                    return Err(invalid("unverified audit marked as passing"));
                }
                // A blocked exec has supervisor diagnostics (including PID),
                // not application stderr. Its digest was checked above.
                result.as_object_mut().unwrap().remove("stderr_sha256");
            }
        }
        None if trial.audit_sha256.is_none()
            && result.get("audit").is_none()
            && !present(&dir.join("audit.json"))? => {}
        _ => return Err(invalid("inconsistent audit request")),
    }
    let blocked = case["audit"] == true && result["audit"]["outcome"] != "verified";
    // Older reports with a reserved status do not distinguish application
    // exit from setup failure. Do not infer equal behavior from two failures.
    if !blocked && case["record"].is_null() && matches!(result["exit"].as_u64(), Some(125..=127)) {
        let name = if case["termination"].is_null() {
            "execution.json"
        } else {
            "observation.json"
        };
        let observation = read(name)?;
        if result["executed"] != true
            || observation.get("signal") != Some(&Value::Null)
            || observation["timed_out"] != false
            || observation["injected"] != false
        {
            return Err(invalid("unconfirmed application exit"));
        }
    } else if result.get("executed").is_some() {
        return Err(invalid("unexpected application exit marker"));
    }
    if !blocked && case["monitor"] == true {
        if trial.samples_sha256.as_ref() != Some(&digest(&dir.join("samples.json"))?) {
            return Err(invalid("missing or inconsistent resource samples"));
        }
    } else if trial.samples_sha256.is_some() || present(&dir.join("samples.json"))? {
        return Err(invalid("unexpected samples"));
    }
    let recorded = (!blocked && !case["record"].is_null()) || result.get("trace_sha256").is_some();
    if recorded
        && (!case["record"].is_object()
            || result["trace_sha256"] != digest(&dir.join("trace.json"))?
            || !result["fired_count"].is_u64()
            || !result["application_exit"].is_u64()
            || !result["files"].is_object())
    {
        return Err(invalid("missing or inconsistent recording"));
    }
    crate::scenario::verify_result(dir, &mut case, &mut result, trial.origin.as_ref(), base)?;
    Ok(Entry {
        origin: trial.origin.clone(),
        id: trial.id.clone(),
        case,
        result,
    })
}

fn read_report(root: &Path) -> io::Result<(Report, InputEvidence)> {
    let mut summary: Summary = serde_json::from_reader(input(&root.join("summary.json"))?)?;
    let count = summary.trials.len();
    if !(1..=256).contains(&count) || summary.matched != summary.trials.iter().all(|t| t.matched) {
        return Err(invalid("inconsistent scenario summary"));
    }
    use crate::scenario::{valid_name, FORMAT_VERSION};
    let width = match (summary.format_version, summary.case_count) {
        (1, 0) => count,
        (2 | FORMAT_VERSION, n) if n > 0 && count.is_multiple_of(n) => n,
        _ => return Err(invalid("unsupported format_version or invalid case_count")),
    };
    // Trial directories always use the numeric id, never a user-provided name.
    summary.trials.sort_by(|a, b| a.id.cmp(&b.id));
    let mut entries = Report::new();
    let mut base = ReportBase::default();
    let mut first = Vec::new();
    let mut named = None;
    for (i, trial) in summary.trials.into_iter().enumerate() {
        if (summary.format_version == FORMAT_VERSION) != trial.origin.is_some()
            || trial.origin.as_ref().is_some_and(|o| !o.validate())
        {
            return Err(invalid("missing or invalid origin"));
        }
        let id = &trial.id;
        if *id != format!("{:04}", i + 1) {
            return Err(invalid("expected unique consecutive four-digit trial IDs"));
        }
        let entry = load(&root.join(id), &trial, &mut base)
            .map_err(|e| invalid(&format!("trial {id}: {e}")))?;
        let name = entry.case.get("name");
        if named
            .replace(name.is_some())
            .is_some_and(|prev| prev != name.is_some())
        {
            return Err(invalid("mixed named and unnamed cases"));
        }
        let key = match name {
            None => Key::Position(id.clone()),
            Some(Value::String(s)) if summary.format_version >= 2 && valid_name(s) => {
                Key::Named(s.clone(), i / width + 1)
            }
            _ => return Err(invalid("invalid or unversioned case name")),
        };
        if i < width {
            first.push(entry.case.clone());
        } else if first[i % width] != entry.case {
            return Err(invalid("inconsistent repeated case"));
        }
        if entries.insert(key, entry).is_some() {
            return Err(invalid("duplicate case name and repetition"));
        }
    }
    Ok((entries, base.finish().map_err(invalid)?))
}

#[cfg(target_os = "linux")]
pub(crate) fn validate_recording(root: &Path, id: &str) -> io::Result<()> {
    let (entries, _) =
        read_report(root).map_err(|e| invalid(&format!("invalid replay source: {e}")))?;
    if !entries
        .values()
        .any(|entry| entry.id == id && entry.result["trace_sha256"].is_string())
    {
        return Err(invalid("not a completed recording"));
    }
    Ok(())
}

fn changed_keys<'a>(before: &'a Value, after: &'a Value) -> BTreeSet<&'a str> {
    [before, after]
        .into_iter()
        .filter_map(Value::as_object)
        .flat_map(|o| o.keys())
        .map(String::as_str)
        .filter(|k| before.get(*k) != after.get(*k))
        .collect()
}

fn difference(id: &str, old: &Entry, new: &Entry) -> Option<Value> {
    if old.case != new.case {
        // A changed invocation or expectation isn't evidence of a regression.
        return Some(
            json!({"id":id,"kind":"case_changed","fields":changed_keys(&old.case,&new.case)}),
        );
    }
    let (a, b) = (&old.result, &new.result);
    if a == b {
        return None;
    }
    if a["audit"] != b["audit"] {
        let kind = if [a, b].iter().any(|r| r["audit"]["outcome"] == "unknown") {
            "audit_unknown"
        } else {
            "environment_changed"
        };
        let (from, to) = (&a["audit"]["checks"], &b["audit"]["checks"]);
        let checks = changed_keys(from, to)
            .into_iter()
            .map(|key| {
                json!({
                    "property":key,"before":from[key],"after":to[key]
                })
            })
            .collect::<Vec<_>>();
        return Some(json!({"id":id,"kind":kind,"checks":checks}));
    }
    let kind = match (a["matched"].as_bool(), b["matched"].as_bool()) {
        (Some(true), Some(false)) => "regression",
        (Some(false), Some(true)) => "fixed",
        _ => "changed",
    };
    let mut paths = BTreeSet::new();
    for key in ["changes", "contents", "files"] {
        paths.extend(changed_keys(&a[key], &b[key]));
    }
    Some(
        json!({"id":id,"kind":kind,"fields":changed_keys(a,b),"paths":paths,
        "before_exit":a["exit"],"after_exit":b["exit"]}),
    )
}

pub(super) fn cli(args: &[String]) -> io::Result<u8> {
    let (before, after, regressions_only, strict) = match args {
        [a, b] if !a.starts_with("--") => (a, b, false, false),
        [flag, a, b] if flag == "--regressions-only" => (a, b, true, false),
        [flag, gate, a, b] if flag == "--regressions-only" && gate == "--same-inputs" => {
            (a, b, true, true)
        }
        _ => {
            return Err(invalid(
                "tera scenario compare [--regressions-only [--same-inputs]] BEFORE AFTER",
            ))
        }
    };
    let read =
        |root: &Path| read_report(root).map_err(|e| invalid(&format!("{}: {e}", root.display())));
    let (left, left_base) = read(Path::new(before))?;
    let (right, right_base) = read(Path::new(after))?;
    if !left_base.compatible(&right_base) {
        return Err(invalid("inconsistent file evidence for identical inputs"));
    }
    let named = |r: &Report| matches!(r.keys().next(), Some(Key::Named(..)));
    if named(&left) != named(&right) {
        return Err(invalid("cannot match named and unnamed reports"));
    }
    if regressions_only
        && left
            .values()
            .chain(right.values())
            .any(|e| e.case["audit"] == true && e.result["audit"]["outcome"] != "verified")
    {
        return Err(invalid(
            "required audit failed or unknown; compare without --regressions-only for details",
        ));
    }
    if strict {
        limits::require_consistent(Path::new(before), &left)?;
        limits::require_consistent(Path::new(after), &right)?;
    }
    let mut differences = Vec::new();
    let mut provenance = Vec::new();
    let mut origin_changed = false;
    for key in left.keys().chain(right.keys()).collect::<BTreeSet<_>>() {
        let (before, after) = (left.get(key), right.get(key));
        if let (Some(a), Some(b)) = (before, after) {
            let changes = match (&a.origin, &b.origin) {
                (Some(x), Some(y)) => {
                    let mut changes = x.changes(y);
                    origin_changed |= !changes.is_empty();
                    if x.application_sha256.is_none() || y.application_sha256.is_none() {
                        changes.push("application_unknown");
                    }
                    changes
                }
                _ => vec!["unknown"],
            };
            if strict && changes.iter().any(|s| *s != "application") {
                return Err(invalid("input or environment changed or unknown"));
            }
            if !changes.is_empty() {
                provenance.push(json!({"before_id":a.id,"after_id":b.id,"fields":changes}));
            }
        }
        let mut diff = match (before, after) {
            (Some(a), Some(b)) => match difference(&a.id, a, b) {
                Some(d) => d,
                None => continue,
            },
            (Some(a), None) => json!({"id":a.id,"kind":"removed"}),
            (None, Some(b)) => json!({"id":b.id,"kind":"added"}),
            (None, None) => unreachable!(),
        };
        if let Key::Named(name, repetition) = key {
            diff["name"] = json!(name);
            diff["repetition"] = json!(repetition);
            diff["before_id"] = json!(before.map(|e| &e.id));
            diff["after_id"] = json!(after.map(|e| &e.id));
        }
        differences.push(diff);
    }
    // Do not let an omitted or redefined case hide a regression in CI.
    // Plain comparison still reports these as ordinary differences.
    if regressions_only
        && differences.iter().any(|d| {
            matches!(
                d["kind"].as_str(),
                Some(
                    "case_changed" | "added" | "removed" | "environment_changed" | "audit_unknown"
                )
            )
        })
    {
        return Err(invalid("different trial sets or case definitions; compare without --regressions-only for details"));
    }
    let equal = differences.is_empty() && !origin_changed;
    let regressions = differences
        .iter()
        .filter(|d| d["kind"] == "regression")
        .count();
    println!(
        "{}",
        json!({
            "equal": equal, "before_count": left.len(), "after_count": right.len(),
            "regressions": regressions, "differences": differences, "provenance":provenance
        })
    );
    Ok(u8::from(if regressions_only {
        regressions != 0
    } else {
        !equal
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(case: Value, result: Value) -> Entry {
        Entry {
            origin: None,
            id: "0001".into(),
            case,
            result,
        }
    }

    #[test]
    fn changed_definition_precedes_a_changed_verdict() {
        let old = entry(
            json!({"command":["/demo"],"expect":{"exit":0}}),
            json!({"matched":true}),
        );
        let new = entry(
            json!({"command":["/demo","arg"],"expect":{"exit":1}}),
            json!({"matched":false}),
        );
        assert_eq!(
            difference("0001", &old, &new),
            Some(json!({
                "id":"0001","kind":"case_changed","fields":["command","expect"]
            }))
        );
    }

    #[test]
    fn audit_only_change_between_blocked_trials_is_not_an_application_change() {
        let blocked = |outcome: &str, observed: Value| {
            entry(
                json!({"audit":true}),
                json!({
                    "matched":false,"exit":125,"audit":{"outcome":outcome,"checks":{
                        "pid":{"status":"match"},"memory.max":{"observed":observed}
                    }}
                }),
            )
        };
        let first = blocked("different", json!("32"));
        for (outcome, observed, kind) in [
            ("different", json!("16"), "environment_changed"),
            ("unknown", Value::Null, "audit_unknown"),
        ] {
            let other = blocked(outcome, observed.clone());
            assert_eq!(
                difference("0001", &other, &first),
                Some(json!({
                    "id":"0001","kind":kind,"checks":[{"property":"memory.max",
                    "before":{"observed":observed},"after":{"observed":"32"}}]
                }))
            );
        }
    }
}
