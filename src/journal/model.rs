//! Canonical order is trial ID then lifecycle stage, not wall-clock order:
//! parallel trials can overlap. Never copy free-form fields from an artifact.
use super::roles::Role;
use crate::artifact::{present, read_json};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{io, path::Path};

pub(super) const VERSION: u8 = 1;

#[derive(Clone, Copy, Debug, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Outcome {
    Ok,
    Failed,
    Unknown,
    NotRequested,
    NotRun,
    Error,
    Blocked,
    Timeout,
    Killed,
}

#[derive(Clone, Copy, Serialize, PartialEq, Debug)]
#[serde(rename_all = "snake_case")]
enum Stage {
    Prepare,
    Enforce,
    Observe,
    Execute,
    Stop,
    Check,
    Record,
    Cleanup,
}

// The current producer does not attribute a supervisor's status to a target,
// or claim individual observations for descendants or a test client.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Subject {
    Supervisor,
    Target,
    Descendant,
    TestClient,
}

#[derive(Serialize, Debug)]
pub(super) struct Event {
    format_version: u8,
    run_id: Option<String>,
    seq: usize,
    trial_id: String,
    stage: Stage,
    source: Role,
    subject: Subject,
    outcome: Outcome,
    coverage: &'static str,
    missing: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    exit: Option<u8>,
}

#[derive(Default)]
struct Evidence {
    // Unlike the supervisor status, this file follows a successful exec.
    stop: Option<Value>,
    sample_gap: Option<&'static str>,
}

pub(super) fn events(
    dir: &Path,
    run: Option<&str>,
    index: usize,
    case: &Value,
    result: &Value,
    cleanup: Outcome,
) -> io::Result<Vec<Event>> {
    // Serde also accepts positional arrays for a struct, but the wire
    // contract here uses a named recording object. Never confuse the
    // recorder's status with the target's exit, even on checker failure.
    let recorded = !case["record"].is_null();
    let refused = case["audit"] == true
        && result.get("audit").is_some()
        && result["audit"]["outcome"] != "verified";
    if refused || result["preparation_failed"] == true {
        crate::scenario::verify_unlaunched(dir, result)?;
    }
    let failed = result.get("trial_error").is_some();
    if failed {
        // A partial receipt is possible after interruption, but never after a
        // completed check explicitly reported its absence.
        crate::scenario::verify_failed_attempt(dir, case, result)?;
    }
    if (recorded && !case["record"].is_object())
        || (case["monitor"] != true && present(&dir.join("samples.json"))?)
        || (!failed
            && (recorded || !case["termination"].is_null())
            && present(&dir.join("execution.json"))?)
    {
        return Err(super::invalid());
    }
    let mut evidence = Evidence::default();
    if case["monitor"] == true && result["preparation_failed"] != true {
        // A failed supervisor can still leave a usable prefix. Absence on
        // interruption is a gap, not a reason to discard the primary error.
        let sampled = present(&dir.join("samples.json"))?;
        if sampled
            || (!failed && (case["audit"] != true || result["audit"]["outcome"] == "verified"))
        {
            evidence.sample_gap = crate::compare::limits::journal_gap(dir, case)?;
        }
        if failed && evidence.sample_gap.is_none() {
            evidence.sample_gap = Some(
                if result["trial_error"]
                    .as_str()
                    .is_some_and(|msg| msg.contains("trials interrupted"))
                {
                    "interrupted"
                } else {
                    "observation_unconfirmed"
                },
            );
        }
    }
    if !failed && (case["audit"] != true || result["audit"]["outcome"] == "verified") {
        if !result["termination"].is_null() {
            evidence.stop = Some(result["termination"].clone());
        } else if case["record"].is_null() {
            let path = dir.join("execution.json");
            if run.is_some() || present(&path)? {
                let stop: Value = read_json(&path)?;
                crate::scenario::verify_stop(
                    case,
                    &stop,
                    serde_json::from_value(result["exit"].clone())?,
                )?;
                evidence.stop = Some(stop);
            }
        }
    }
    Ok(project(run, index, case, result, cleanup, evidence))
}

// Classify only known coordinator diagnostics. Never publish the message, a
// command or a path. Unknown launch state is not proof that nothing ran.
fn primary_error(result: &Value) -> Option<&'static str> {
    result.get("trial_error").map(|error| {
        let text = error.as_str().unwrap_or_default();
        if result["preparation_failed"] == true {
            "preparation_failed"
        } else if text.starts_with("supervisor stopped") {
            "supervisor_stopped"
        } else if text.contains("trials interrupted") {
            "interrupted"
        } else if text.starts_with(crate::scenario::UNCONFIRMED) {
            "execution_unconfirmed"
        } else {
            "trial_error"
        }
    })
}

fn project(
    run: Option<&str>,
    index: usize,
    case: &Value,
    result: &Value,
    cleanup: Outcome,
    evidence: Evidence,
) -> Vec<Event> {
    use Outcome::*;
    use Role::*;
    use Stage::*;
    use Subject::*;
    let legacy = run.is_none();
    let failure = primary_error(result);
    let inspection_error = result.get("inspection_error").is_some();
    let preparation_failed = result["preparation_failed"] == true;
    let enforcement = if preparation_failed {
        Environment.failure()
    } else if case["audit"] != true {
        NotRequested
    } else {
        match result["audit"]["outcome"].as_str() {
            Some("verified") => Ok,
            Some("different") => Blocked,
            _ => Unknown,
        }
    };
    let blocked = matches!(enforcement, Blocked | Unknown) && failure.is_none();
    let execution = if preparation_failed {
        Environment.failure()
    } else if blocked {
        Enforcement.failure()
    } else if failure.is_some() || (evidence.stop.is_none() && !result["application_exit"].is_u64())
    {
        Unknown
    } else {
        Ok
    };
    let observation = if preparation_failed || blocked {
        execution
    } else if case["monitor"] != true {
        NotRequested
    } else if failure.is_some() || evidence.sample_gap.is_some() {
        Observer.failure()
    } else {
        Ok
    };
    let stop = if execution != Ok {
        execution
    } else if let Some(reason) = &evidence.stop {
        if reason["timed_out"] == true {
            Timeout
        } else if reason["signal"].is_u64() {
            Killed
        } else {
            Ok
        }
    } else {
        Ok
    };
    let verdict = if failure.is_some() || blocked {
        NotRun
    } else if inspection_error {
        Checker.failure()
    } else if result["matched"] == true {
        Ok
    } else {
        Failed
    };
    let exit = if stop == Ok {
        let code = if case["record"].is_object() {
            &result["application_exit"]
        } else {
            &result["exit"]
        };
        code.as_u64().and_then(|n| n.try_into().ok())
    } else {
        None
    };
    let steps = [
        (
            Prepare,
            Environment,
            Supervisor,
            if preparation_failed {
                Error
            } else if legacy {
                Unknown
            } else {
                Ok
            },
            "trial",
        ),
        (
            Enforce,
            Enforcement,
            Supervisor,
            enforcement,
            "launch_audit",
        ),
        (Observe, Observer, Target, observation, "resource_samples"),
        (Execute, Scenario, Target, execution, "execution"),
        (Stop, Scenario, Target, stop, "termination"),
        (Check, Checker, Supervisor, verdict, "expectations"),
        (
            Record,
            Scenario,
            Supervisor,
            if failure.is_some() || inspection_error {
                Scenario.failure()
            } else {
                Ok
            },
            "trial_result",
        ),
        (Cleanup, Environment, Supervisor, cleanup, "trial_cleanup"),
    ];
    let first = index * steps.len() + 1;
    steps
        .into_iter()
        .enumerate()
        .map(|(i, (stage, source, subject, outcome, coverage))| Event {
            format_version: VERSION,
            run_id: run.map(str::to_owned),
            seq: first + i,
            trial_id: format!("{:04}", index + 1),
            stage,
            source,
            subject,
            outcome,
            coverage,
            missing: match outcome {
                NotRequested => Some("not_requested"),
                NotRun => Some("not_run"),
                Unknown if stage == Observe && evidence.sample_gap.is_some() => evidence.sample_gap,
                Unknown if failure.is_some() => failure,
                Unknown if legacy => Some("legacy_or_missing"),
                Unknown => Some("insufficient_evidence"),
                Error if stage == Cleanup => Some("cleanup_failed"),
                Error => failure.or(Some("inspection_error")),
                _ => None,
            },
            exit: if stage == Stop { exit } else { None },
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use Outcome::*;

    #[test]
    fn interrupted_observation_and_failed_cleanup_preserve_first_failure() {
        let failed = project(
            Some("run"),
            0,
            &json!({"monitor":true}),
            &json!({"trial_error":"supervisor stopped; trials interrupted", "exit":127}),
            Error,
            Evidence {
                stop: None,
                sample_gap: Some("interrupted"),
            },
        );
        assert_eq!(failed[2].missing, Some("interrupted"));
        assert_eq!(failed[3].outcome, Unknown);
        assert_eq!(failed[4].exit, None);
        assert_eq!(failed[5].outcome, NotRun);
        assert_eq!(failed[6].missing, Some("supervisor_stopped"));
        assert_eq!(failed[7].missing, Some("cleanup_failed"));
    }

    #[test]
    fn blocked_launch_is_not_voluntary_exit_or_checker_error() {
        let denied = project(
            Some("run"),
            0,
            &json!({"audit":true}),
            &json!({"audit":{"outcome":"different"},"exit":125}),
            Ok,
            Evidence::default(),
        );
        assert_eq!(denied[1].outcome, Blocked);
        assert_eq!(denied[3].outcome, NotRun);
        assert_eq!(denied[4].exit, None);
        let app = project(
            Some("run"),
            1,
            &json!({}),
            &json!({"exit":127,"matched":false,"inspection_error":"private"}),
            Ok,
            Evidence {
                stop: Some(json!({"signal":null})),
                sample_gap: None,
            },
        );
        assert_eq!(app[0].seq, 9);
        assert_eq!(app[3].outcome, Ok);
        assert_eq!(app[3].subject, Subject::Target);
        assert_ne!(app[3].subject, Subject::TestClient);
        assert_eq!(app[4].exit, Some(127));
        assert_eq!(app[5].outcome, Error);
        assert_eq!(app[7].outcome, Ok);
    }
}
