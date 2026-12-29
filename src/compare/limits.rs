//! Check effective cgroup ceilings in a completed report. Sampling is evidence
//! at discrete instants, not a guarantee about the intervals between them.
use super::{input, invalid, read_report, Report};
use crate::plan::Config;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io, path::Path};

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reading {
    pub effective: String,
    pub ancestor: bool,
}

#[derive(Deserialize)]
struct Sample {
    elapsed_us: u64,
    // Older reports contain usage only. Never infer the limit from usage.
    #[serde(default)]
    ceilings: Option<BTreeMap<String, Option<Reading>>>,
}

#[derive(Deserialize)]
struct History {
    samples: Vec<Sample>,
    truncated: bool,
}

#[derive(Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Matched,
    Different,
    Unknown,
}

#[derive(Serialize)]
struct Check {
    id: String,
    property: &'static str,
    requested: u64,
    outcome: Outcome,
    samples: usize,
    missing: usize,
    truncated: bool,
    first_difference: Option<Difference>,
}

#[derive(Serialize)]
struct Difference {
    elapsed_us: u64,
    #[serde(flatten)]
    reading: Reading,
}

fn valid_value(key: &str, raw: &str) -> bool {
    let canonical = |text: &str| text.parse::<u128>().ok().filter(|v| v.to_string() == text);
    if let Some((n, p)) = raw.split_once('/') {
        return key == "cpu.max"
            && matches!((canonical(n), canonical(p)),
            (Some(n), Some(p)) if p > 0 && !n.is_multiple_of(p));
    }
    raw == "max" || canonical(raw).is_some()
}

impl History {
    fn check(&self, key: &'static str, requested: u64, id: &str) -> io::Result<Check> {
        let expected = requested.to_string();
        let mut missing = 0;
        let mut first = None;
        for sample in &self.samples {
            let Some(value) = sample
                .ceilings
                .as_ref()
                .and_then(|row| row.get(key))
                .and_then(Option::as_ref)
            else {
                missing += 1;
                continue;
            };
            if !valid_value(key, &value.effective) {
                return Err(invalid("invalid sampled ceiling"));
            }
            if value.effective != expected && first.is_none() {
                first = Some(Difference {
                    elapsed_us: sample.elapsed_us,
                    reading: value.clone(),
                });
            }
        }
        let outcome = if first.is_some() {
            Outcome::Different
        } else if missing > 0 || self.truncated || self.samples.len() < 2 {
            Outcome::Unknown
        } else {
            Outcome::Matched
        };
        Ok(Check {
            id: id.to_owned(),
            property: key,
            requested,
            outcome,
            samples: self.samples.len(),
            missing,
            truncated: self.truncated,
            first_difference: first,
        })
    }
}

fn inspect(root: &Path, report: &Report) -> io::Result<Vec<Check>> {
    let mut checks = Vec::new();
    for trial in report.values().filter(|e| e.case["monitor"] == true) {
        let config: Config = serde_json::from_value(trial.case["config"].clone())?;
        if config.limits.controls().next().is_none() {
            continue;
        }
        // read_report already validated the numeric id and samples digest.
        let history: History =
            if trial.case["audit"] == true && trial.result["audit"]["outcome"] != "verified" {
                History {
                    samples: Vec::new(),
                    truncated: false,
                }
            } else {
                serde_json::from_reader(input(&root.join(&trial.id).join("samples.json"))?)?
            };
        if history.samples.len() > 512
            || history
                .samples
                .windows(2)
                .any(|w| w[0].elapsed_us >= w[1].elapsed_us)
        {
            return Err(invalid("invalid resource sample history"));
        }
        for (key, n) in config.limits.controls() {
            checks.push(history.check(key, n, &trial.id)?);
        }
    }
    Ok(checks)
}

pub(super) fn require_consistent(root: &Path, report: &Report) -> io::Result<()> {
    if inspect(root, report)
        .map_err(|e| invalid(&e.to_string()))?
        .iter()
        .any(|c| c.outcome != Outcome::Matched)
    {
        return Err(invalid(
            "sampled limits differ or are unknown; run scenario limits for details",
        ));
    }
    Ok(())
}

pub(crate) fn cli(path: &str) -> io::Result<u8> {
    let root = Path::new(path);
    let (report, _) = read_report(root).map_err(|e| invalid(&e.to_string()))?;
    let checks = inspect(root, &report).map_err(|e| invalid(&e.to_string()))?;
    let (outcome, code) = if checks.iter().any(|c| c.outcome == Outcome::Different) {
        (Outcome::Different, 1)
    } else if checks.is_empty() || checks.iter().any(|c| c.outcome == Outcome::Unknown) {
        (Outcome::Unknown, 2)
    } else {
        (Outcome::Matched, 0)
    };
    println!("{}", serde_json::json!({"outcome":outcome,"checks":checks}));
    Ok(code)
}
