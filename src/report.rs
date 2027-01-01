//! Common trial boundary. A summary row identifies one trial and its evidence;
//! `matched` is a verdict, never proof that the application ran.
use crate::{artifact::digest, provenance::Origin};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{io, path::Path};

/// Maximum sample count in the existing samples.json format.
pub(crate) const SAMPLE_CAP: usize = 512;

#[derive(Deserialize, Serialize)]
pub(crate) struct Trial {
    pub id: String,
    pub matched: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audit_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub samples_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
}

// Timing belongs to the execution, not the case identity. Old summaries may
// omit it and comparison deliberately does not interpret those fields.
#[cfg(target_os = "linux")]
#[derive(Serialize)]
pub(crate) struct TimedTrial {
    #[serde(flatten)]
    pub trial: Trial,
    pub start_us: u128,
    pub end_us: u128,
}

/// Facts available at supervisor exit, before audit, inspection and cleanup.
/// Keep result.json flat; phase-specific checks add their own fields later.
#[derive(Serialize)]
pub(crate) struct Execution {
    exit: i32,
    stdout_sha256: String,
    stderr_sha256: String,
}

impl Execution {
    // Verify each digest before opening the next stream. A missing stderr
    // must not hide a prior stdout mismatch or cause an unnecessary read.
    pub fn collect(dir: &Path, exit: i32, saved: Option<&Value>) -> io::Result<Self> {
        let stream = |name: &str| {
            let hash = digest(&dir.join(name))?;
            if saved.is_some_and(|result| result[format!("{name}_sha256")] != hash) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("{name} digest mismatch"),
                ));
            }
            Ok(hash)
        };
        Ok(Self {
            exit,
            stdout_sha256: stream("stdout")?,
            stderr_sha256: stream("stderr")?,
        })
    }

    pub fn reserved_status(&self) -> bool {
        matches!(self.exit, 125..=127)
    }

    // A successful signal submission can race a voluntary exit. Never
    // certify an ambiguous reserved status on capture or on readback.
    pub fn confirm_reserved_exit(observation: &Value) -> io::Result<()> {
        if observation.get("signal") != Some(&Value::Null)
            || observation["timed_out"] != false
            || observation["injected"] != false
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unconfirmed application exit",
            ));
        }
        Ok(())
    }

    // The marker disambiguates only a reserved application exit from a
    // supervisor failure. A failed branch inspection changes the verdict,
    // not this protocol. Older reports must not infer success from 125..127.
    pub fn verify_confirmation(
        &self,
        dir: &Path,
        case: &Value,
        result: &Value,
        blocked: bool,
    ) -> io::Result<()> {
        let invalid = |msg| io::Error::new(io::ErrorKind::InvalidInput, msg);
        if !blocked && case["record"].is_null() && self.reserved_status() {
            let name = if case["termination"].is_null() {
                "execution.json"
            } else {
                "observation.json"
            };
            if result["executed"] != true {
                return Err(invalid("unconfirmed application exit"));
            }
            Self::confirm_reserved_exit(&crate::artifact::read_json(&dir.join(name))?)?;
        } else if result.get("executed").is_some() {
            return Err(invalid("unexpected application exit marker"));
        }
        Ok(())
    }

    pub fn verify(dir: &Path, result: &Value) -> io::Result<Self> {
        let exit = result["exit"]
            .as_u64()
            .filter(|&n| n <= 255)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "incomplete or inconsistent case/result",
                )
            })?;
        Self::collect(dir, exit as i32, Some(result))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[cfg(target_os = "linux")]
    #[test]
    fn timing_stays_flat_and_is_not_required_for_comparison() {
        let row = json!({"id":"0001", "matched":true, "audit_sha256":"receipt"});
        let trial = serde_json::from_value(row.clone()).unwrap();
        let timed = json!(TimedTrial {
            trial,
            start_us: 2,
            end_us: 9
        });
        assert_eq!(
            timed,
            json!({"id":"0001", "matched":true, "audit_sha256":"receipt",
                                  "start_us":2, "end_us":9})
        );
        assert_eq!(json!(serde_json::from_value::<Trial>(timed).unwrap()), row);
    }

    #[test]
    fn missing_evidence_is_not_a_verdict_or_a_fabricated_origin() {
        let row = json!({"id":"0001", "matched":false});
        let trial: Trial = serde_json::from_value(row.clone()).unwrap();
        assert!(trial.origin.is_none() && trial.samples_sha256.is_none());
        assert_eq!(json!(trial), row);
        assert!(serde_json::from_value::<Trial>(json!({"id":"0001"})).is_err());
    }
}
