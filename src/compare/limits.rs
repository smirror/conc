//! Check effective cgroup ceilings in a completed report. Sampling is evidence
//! at discrete instants, not a guarantee about the intervals between them.
use super::{invalid, read_report, Report};
use crate::{artifact::read_json, decision::Decision, plan::Config};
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
struct History<S = Sample> {
    samples: Vec<S>,
    truncated: bool,
}

// Only journal readers validate usage. The sampler records pids.max as a
// requested ceiling, not as a process-count usage counter.
#[derive(Deserialize)]
struct JournalSample {
    #[serde(flatten)]
    sample: Sample,
    cpu_usage_us: Option<u64>,
    memory_bytes: Option<u64>,
    rchar_bytes: Option<u64>,
    wchar_bytes: Option<u64>,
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

// Time between actual observations, not the lifetime of the process. Older
// reports do not say why supervision ended, only whether the cap cut us off.
#[derive(Debug, PartialEq)]
struct Coverage {
    span_us: Option<std::ops::RangeInclusive<u64>>,
    truncated: bool,
}

impl Coverage {
    fn sufficient(&self) -> bool {
        !self.truncated && self.span_us.as_ref().is_some_and(|s| s.start() < s.end())
    }
}

impl History {
    fn coverage(&self) -> io::Result<Coverage> {
        if self.samples.len() > crate::report::SAMPLE_CAP
            || self
                .samples
                .windows(2)
                .any(|w| w[0].elapsed_us >= w[1].elapsed_us)
        {
            return Err(invalid("invalid resource sample history"));
        }
        Ok(Coverage {
            span_us: self
                .samples
                .first()
                .zip(self.samples.last())
                .map(|(a, b)| a.elapsed_us..=b.elapsed_us),
            truncated: self.truncated,
        })
    }

    fn check(&self, key: &'static str, requested: u64, id: &str) -> io::Result<Check> {
        let coverage = self.coverage()?;
        let expected = requested.to_string();
        let mut missing = 0;
        let mut first = None;
        for sample in &self.samples {
            let reading = sample
                .ceilings
                .as_ref()
                .and_then(|row| row.get(key))
                .and_then(Option::as_ref);
            let effective = reading.map(|r| r.effective.as_str());
            // A contradiction outweighs missing samples, but never malformed data.
            if effective.is_some_and(|value| !valid_value(key, value)) {
                return Err(invalid("invalid sampled ceiling"));
            }
            match Decision::compare(&expected, effective) {
                Decision::MissingEvidence => missing += 1,
                Decision::ValueMismatch if first.is_none() => {
                    first = reading.cloned().map(|reading| Difference {
                        elapsed_us: sample.elapsed_us,
                        reading,
                    });
                }
                Decision::Match | Decision::ValueMismatch => {}
            }
        }
        let outcome = if first.is_some() {
            Outcome::Different
        } else if missing > 0 || !coverage.sufficient() {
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
            truncated: coverage.truncated,
            first_difference: first,
        })
    }
}

/// The caller establishes that the target ran. Report only coverage, not
/// observed values or whether they agreed with the requested policy.
pub(crate) fn journal_gap(
    dir: &Path,
    case: &serde_json::Value,
) -> io::Result<Option<&'static str>> {
    if case["monitor"] != true {
        return Ok(None);
    }
    let config: Config = serde_json::from_value(case["config"].clone())
        .map_err(|_| invalid("invalid monitor configuration"))?;
    let saved: History<JournalSample> = read_json(&dir.join("samples.json"))
        .map_err(|_| invalid("invalid resource sample history"))?;
    let missing_usage = saved.samples.iter().any(|s| {
        s.cpu_usage_us.is_none()
            || s.memory_bytes.is_none()
            || s.rchar_bytes.is_none()
            || s.wchar_bytes.is_none()
    });
    let history = History {
        samples: saved.samples.into_iter().map(|s| s.sample).collect(),
        truncated: saved.truncated,
    };
    let coverage = history.coverage()?;
    let mut missing = false;
    // Validate every requested ceiling even if a gap is already known.
    for (key, requested) in config.limits.controls() {
        missing |= history.check(key, requested, "")?.missing > 0;
    }
    Ok(if coverage.truncated {
        Some("truncated")
    } else if !coverage.sufficient() {
        Some("insufficient_samples")
    } else if missing {
        Some("missing_readings")
    } else if missing_usage {
        Some("missing_usage")
    } else {
        None
    })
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
                read_json(&root.join(&trial.id).join("samples.json"))?
            };
        for (key, n) in config.limits.controls() {
            checks.push(history.check(key, n, &trial.id)?);
        }
    }
    Ok(checks)
}

// Per-trial companion to the existing all-or-nothing strict gate. None
// denotes insufficient evidence, not agreement with the requested limits.
pub(super) fn conditions(
    root: &Path,
    report: &Report,
) -> io::Result<BTreeMap<String, Option<bool>>> {
    let mut conditions = BTreeMap::new();
    for check in inspect(root, report)? {
        let entry = conditions.entry(check.id).or_insert(Some(true));
        match check.outcome {
            Outcome::Different => *entry = Some(false),
            Outcome::Unknown if *entry == Some(true) => *entry = None,
            _ => (),
        }
    }
    Ok(conditions)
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn journal_reports_coverage_independently_of_policy() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!("tera-journal-gap-{}", std::process::id()));
        std::fs::create_dir(&dir)?;
        let case = json!({"monitor":true,"config":{"limits":{"pids":4}}});
        let usage = json!({"monitor":true,"config":{}});
        let check = |case: &serde_json::Value, history: &serde_json::Value| {
            std::fs::write(dir.join("samples.json"), history.to_string())?;
            journal_gap(&dir, case)
        };
        let mut history = json!({"truncated":false,"samples":[
            {"elapsed_us":0,"ceilings":{"pids.max":{"effective":"3","ancestor":true}}},
            {"elapsed_us":1,"ceilings":{"pids.max":{"effective":"4","ancestor":false}}}
        ]});
        assert_eq!(check(&usage, &history)?, Some("missing_usage"));
        for field in ["cpu_usage_us", "memory_bytes", "rchar_bytes", "wchar_bytes"] {
            for sample in history["samples"].as_array_mut().unwrap() {
                sample[field] = json!(0);
            }
        }
        assert_eq!(check(&case, &history)?, None);
        assert_eq!(check(&usage, &history)?, None);
        history["samples"][1]["wchar_bytes"] = json!("0");
        assert!(check(&usage, &history).is_err());
        // Comparison-only readers still ignore usage fields.
        serde_json::from_value::<History>(history.clone())?;
        history["samples"][1]["wchar_bytes"] = json!(null);
        assert_eq!(check(&usage, &history)?, Some("missing_usage"));
        history["samples"][1]["ceilings"] = json!(null);
        assert_eq!(check(&case, &history)?, Some("missing_readings"));
        history["samples"][1]["elapsed_us"] = json!(0);
        assert!(check(&usage, &history).is_err());
        history["samples"].as_array_mut().unwrap().pop();
        assert_eq!(check(&usage, &history)?, Some("insufficient_samples"));
        history["truncated"] = json!(true);
        assert_eq!(check(&case, &history)?, Some("truncated"));
        history["samples"][0]["ceilings"]["pids.max"]["effective"] = json!("03");
        assert!(check(&case, &history).is_err());
        std::fs::remove_dir_all(dir)
    }

    #[test]
    fn contradiction_survives_missing_samples_and_truncation_but_not_malformed_data() {
        let mut history: History = serde_json::from_value(json!({
            "truncated": true,
            "samples": [
                {"elapsed_us": 0},
                {"elapsed_us": 1, "ceilings": {"pids.max": null}},
                {"elapsed_us": 2, "ceilings": {"pids.max": {"effective": "3", "ancestor": true}}},
                {"elapsed_us": 3, "ceilings": {}},
                {"elapsed_us": 4, "ceilings": {"pids.max": {"effective": "max", "ancestor": false}}}
            ]
        }))
        .unwrap();
        let check = history.check("pids.max", 4, "1").unwrap();
        assert!(check.outcome == Outcome::Different);
        assert_eq!(check.missing, 3);
        let first = check.first_difference.unwrap();
        assert_eq!(first.elapsed_us, 2);
        assert!(first.reading.ancestor);

        history.samples.push(
            serde_json::from_value(json!({
                "elapsed_us": 5, "ceilings": {"pids.max": {"effective": "04", "ancestor": false}}
            }))
            .unwrap(),
        );
        let error = history.check("pids.max", 4, "1").err().unwrap();
        assert_eq!(error.to_string(), "invalid sampled ceiling");
    }

    #[test]
    fn coverage_uses_observed_times_and_retains_the_cutoff() {
        let mut history: History = serde_json::from_value(json!({
            "truncated":true,"samples":[{"elapsed_us":31},{"elapsed_us":22222}]
        }))
        .unwrap();
        assert_eq!(
            history.coverage().unwrap(),
            Coverage {
                span_us: Some(31..=22222),
                truncated: true
            }
        );
        history.samples.reverse();
        assert!(history.coverage().is_err());
        history.samples.clear();
        assert!(history.coverage().unwrap().span_us.is_none());
    }

    #[test]
    fn agreement_requires_two_samples_and_complete_evidence() {
        let mut history: History = serde_json::from_value(json!({
            "truncated": false,
            "samples": [
                {"elapsed_us": 0, "ceilings": {"pids.max": {"effective": "4", "ancestor": false}}},
                {"elapsed_us": 1, "ceilings": {"pids.max": {"effective": "4", "ancestor": true}}},
                {"elapsed_us": 2, "ceilings": null}
            ]
        }))
        .unwrap();
        let outcome = |history: &History| history.check("pids.max", 4, "1").unwrap().outcome;
        assert!(outcome(&history) == Outcome::Unknown);
        history.samples.pop();
        assert!(outcome(&history) == Outcome::Matched);
        history.truncated = true;
        assert!(outcome(&history) == Outcome::Unknown);
        history.truncated = false;
        history.samples.pop();
        assert!(outcome(&history) == Outcome::Unknown);
    }
}
