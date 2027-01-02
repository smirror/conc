//! Offline comparison of completed `scenario test` reports. Never run a command
//! from a report, or resolve any path described by the workload itself.
mod behavior;
mod formats;
pub(crate) mod limits;
pub(crate) mod scope;

use crate::artifact::{digest, present, read_json};
use crate::provenance::{InputEvidence, ReportBase};
use crate::report::{Execution, Trial};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::Path,
};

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
    let result = read_json(&dir.join("result.json"))?;
    validate_trial(dir, trial, base, result)
}

// Revalidate a finalized peer even when another trial prevented publication
// of summary.json. The journal supplies its pre-cleanup verdict, not an Origin.
pub(crate) fn journal_peer(dir: &Path, trial: &Trial, result: Value) -> io::Result<(Value, Value)> {
    let entry = validate_trial(dir, trial, &mut ReportBase::default(), result)?;
    Ok((entry.case, entry.result))
}

fn validate_trial(
    dir: &Path,
    trial: &Trial,
    base: &mut ReportBase,
    mut result: Value,
) -> io::Result<Entry> {
    let read = |name: &str| read_json::<Value>(&dir.join(name));
    let mut case = read("case.json")?;
    if !case["command"]
        .as_array()
        .is_some_and(|args| !args.is_empty() && args.iter().all(Value::is_string))
        || !case["config"].is_object()
        || case["config"] != read("config.json")?
        || !case["expect"]["exit"].as_u64().is_some_and(|n| n <= 255)
        || result["matched"] != trial.matched
    {
        return Err(invalid("incomplete or inconsistent case/result"));
    }
    let execution = Execution::verify(dir, &result)?;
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
    execution.verify_confirmation(dir, &case, &result, blocked)?;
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
    let summary = read_json(&root.join("summary.json"))?;
    let mut base = ReportBase::default();
    let entries = formats::normalize(summary, |trial| {
        load(&root.join(&trial.id), trial, &mut base)
    })?;
    Ok((entries, base.finish().map_err(invalid)?))
}

// Presentation uses the same validation as comparison, but preserves trial
// order rather than the comparison key (which can be a user-provided name).
pub(crate) fn journal_trials(root: &Path) -> io::Result<Vec<(Value, Value)>> {
    let (entries, _) = read_report(root)?;
    let mut entries: Vec<_> = entries.into_values().collect();
    entries.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(entries.into_iter().map(|e| (e.case, e.result)).collect())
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
    if let Some(field) = scope::meta::guard(&old.result, &new.result).filter(|field| {
        *field != "shared_history" || old.result["matched"] != new.result["matched"]
    }) {
        return Some(json!({"id":id,"kind":"environment_changed","fields":[field]}));
    }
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
    // The legacy gate deliberately compares changed application and input bytes.
    // A different platform or runtime is not an application regression.
    if a["matched"] != b["matched"]
        && old
            .origin
            .as_ref()
            .zip(new.origin.as_ref())
            .is_some_and(|(x, y)| {
                x.changes(y)
                    .iter()
                    .any(|field| matches!(*field, "platform" | "runtime"))
            })
    {
        return Some(json!({"id": id, "kind": "environment_changed", "fields": ["provenance"]}));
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

fn comparable(mut report: Report) -> Report {
    for e in report.values_mut() {
        if scope::meta::stamp(&e.result).is_none() {
            continue;
        }
        let meta = &e.result["container_execution"];
        let check = &e.result["audit"]["checks"]["cgroup.parent"];
        let parent = &e.case["config"]["limits"]["parent"];
        if !matches!(meta["role"].as_str(), Some("main" | "exec"))
            || meta["changes_scope"] != "shared_layer_snapshot"
            || !meta["generation"].as_u64().is_some_and(|n| n > 0)
            || !meta["selector"]
                .as_str()
                .and_then(|s| s.rsplit_once('@'))
                .is_some_and(|(_, d)| crate::artifact::valid_digest(d))
            || !meta["layer_dev"].is_u64()
            || !meta["layer_ino"].is_u64()
            || e.result["audit"]["outcome"] != "verified"
            || !parent
                .as_str()
                .and_then(|s| s.strip_prefix("/sys/fs/cgroup/conc-"))
                .and_then(|s| s.parse::<u32>().ok())
                .is_some_and(|n| n > 1)
            || check["requested"] != *parent
            || check["observed"] != *parent
        {
            continue;
        }
        e.case["config"]["limits"]["parent"] = "container-budget".into();
        for k in ["requested", "observed"] {
            e.result["audit"]["checks"]["cgroup.parent"][k] = "container-budget".into();
        }
        if let Some(meta) = e.result["container_execution"].as_object_mut() {
            meta.insert("layer_dev".into(), json!(0));
            meta.insert("layer_ino".into(), json!(1));
            meta.remove("layer_id");
        }
    }
    report
}

pub(super) fn cli(args: &[String]) -> io::Result<u8> {
    let (before, after, regressions_only, strict) = match args {
        [flag, a, b] if flag == "--scope" => return scope::cli(Path::new(a), Path::new(b)),
        [flag, a, b] if flag == "--behavior" => {
            return behavior::cli(Path::new(a), Path::new(b))
                .map_err(|_| invalid("invalid saved behavior comparison"));
        }
        [a, b] if !a.starts_with("--") => (a, b, false, false),
        [flag, a, b] if flag == "--regressions-only" => (a, b, true, false),
        [flag, gate, a, b] if flag == "--regressions-only" && gate == "--same-inputs" => {
            (a, b, true, true)
        }
        _ => return Err(invalid(
            "terra scenario compare [--behavior | --regressions-only [--same-inputs]] BEFORE AFTER",
        )),
    };
    let read =
        |root: &Path| read_report(root).map_err(|e| invalid(&format!("{}: {e}", root.display())));
    let (left, left_base) = read(Path::new(before))?;
    let (right, right_base) = read(Path::new(after))?;

    let left = comparable(left);
    let right = comparable(right);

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
