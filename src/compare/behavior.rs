//! Compare saved trials only. Use the same pairing as ordinary comparisons,
//! but never export names, arguments, stdout, file contents or raw case keys.
mod events;

use super::{invalid, limits, read_report, Entry, Report};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::Path,
};

struct Side {
    activity: BTreeMap<String, Value>,
    limits: BTreeMap<String, Option<bool>>,
}

impl Side {
    fn load(root: &Path, report: &Report) -> io::Result<Self> {
        let mut view = crate::journal::activity(root)?;
        let mut activity = BTreeMap::new();
        for trial in view["trials"]
            .as_array_mut()
            .ok_or_else(|| invalid("missing trials"))?
            .drain(..)
        {
            let id = trial["trial_id"]
                .as_str()
                .ok_or_else(|| invalid("missing trial id"))?
                .to_owned();
            if activity.insert(id, trial).is_some() {
                return Err(invalid("duplicate trial"));
            }
        }
        if report.len() != activity.len() || report.values().any(|e| !activity.contains_key(&e.id))
        {
            return Err(invalid("inconsistent trial set"));
        }
        Ok(Self {
            activity,
            limits: limits::conditions(root, report)?,
        })
    }

    fn verified(&self, entry: &Entry) -> bool {
        let evidence = &self.activity[&entry.id];
        evidence["coverage"] == "complete"
            && evidence["behavior"]["format_version"] == 2
            && evidence["final_changes"].is_array()
            && entry.case["audit"] == true
            && entry.result["audit"]["outcome"] == "verified"
            && entry.case["monitor"] == true
            && self.limits.get(&entry.id).is_some_and(Option::is_some)
    }
}

fn denials(trial: &Value) -> Option<usize> {
    Some(
        trial["behavior"]["events"]
            .as_array()?
            .iter()
            .filter(|e| e["outcome"] == "denied")
            .count(),
    )
}

fn compare(a: &Entry, b: &Entry, left: &Side, right: &Side) -> Value {
    let before = &left.activity[&a.id];
    let after = &right.activity[&b.id];
    let mut output = json!({
        "before_id":a.id,"after_id":b.id,"status":"unknown",
        "before_coverage":before["coverage"],"after_coverage":after["coverage"],
        "observed_denials_before":denials(before),"observed_denials_after":denials(after),
        "passed_before":a.result["matched"],"passed_after":b.result["matched"]
    });
    let Some(mut fields) = a
        .origin
        .as_ref()
        .zip(b.origin.as_ref())
        .and_then(|(x, y)| x.behavior_changes(y))
    else {
        return output;
    };
    if a.case["command"] != b.case["command"] {
        fields.push("argv");
    }
    if a.case["config"] != b.case["config"] {
        fields.push("config");
    }
    if super::changed_keys(&a.case, &b.case)
        .iter()
        .any(|key| !matches!(*key, "command" | "config"))
    {
        fields.push("case");
    }
    if a.result["audit"] != b.result["audit"] {
        fields.push("audit");
    }
    if left.limits.get(&a.id) == Some(&Some(false)) || right.limits.get(&b.id) == Some(&Some(false))
    {
        fields.push("effective_limits");
    }
    output["fields"] = json!(fields);
    if let Some(reason) = super::scope::meta::guard(&a.result, &b.result) {
        output["scope_reason"] = json!(reason);
        if reason == "environment_version" {
            output["status"] = json!("environment_changed");
        }
        return output;
    }
    if !left.verified(a) || !right.verified(b) {
        return output;
    }
    // Changes under a different model / engine are still useful to inspect.
    // Do not attribute those changes to a regression under identical inputs.
    let delta = events::compare(before, after);
    let has = |k: &str| delta[k].as_array().is_some_and(|v| !v.is_empty());
    let failed_before = a.result["matched"] == false;
    let failed_after = b.result["matched"] == false;
    let effects_changed = [
        "exit",
        "termination",
        "service",
        "contents",
        "stdout_sha256",
        "stderr_sha256",
    ]
    .into_iter()
    .filter(|k| a.result[*k] != b.result[*k])
    .collect::<Vec<_>>();
    let status = if !fields.is_empty() {
        "environment_changed"
    } else if has("new_violations") || (!failed_before && failed_after) {
        "regression"
    } else if has("persistent_violations") || (failed_before && failed_after) {
        "persistent_violation"
    } else if delta["changed"] == true
        || !effects_changed.is_empty()
        || failed_before != failed_after
    {
        "changed"
    } else {
        "same"
    };
    output["status"] = status.into();
    output["effects_changed"] = json!(effects_changed);
    output["events"] = delta;
    output["resources"] =
        json!({"before":before["behavior"]["resources"],"after":after["behavior"]["resources"]});
    output
}

pub(super) fn cli(before: &Path, after: &Path) -> io::Result<u8> {
    let (left, lbase) = read_report(before)?;
    let (right, rbase) = read_report(after)?;
    if !lbase.compatible(&rbase) {
        return Err(invalid("inconsistent base"));
    }
    let a = Side::load(before, &left)?;
    let b = Side::load(after, &right)?;
    let mut trials = Vec::new();
    for key in left.keys().chain(right.keys()).collect::<BTreeSet<_>>() {
        let row = match (left.get(key), right.get(key)) {
            (Some(x), Some(y)) => compare(x, y, &a, &b),
            (x, y) => {
                json!({"before_id":x.map(|e|&e.id),"after_id":y.map(|e|&e.id),"status":"unknown","fields":["trial_set"]})
            }
        };
        trials.push(row);
    }
    let unchanged = !trials.is_empty() && trials.iter().all(|t| t["status"] == "same");
    let regressions = trials
        .iter()
        .filter(|t| t["status"] == "regression")
        .count();
    println!(
        "{}",
        json!({"format_version":1,"unchanged_and_clear":unchanged,"regressions":regressions,"trials":trials})
    );
    Ok(u8::from(!unchanged))
}
