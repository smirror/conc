//! Portable suite format. Nothing here probes a rootfs or starts a process.
use crate::{fault::Scenario, plan::Config};
use serde::{Deserialize, Serialize};
use std::{fs, io, path::Path};

mod checks;
#[cfg(target_os = "linux")]
mod run;
#[cfg(target_os = "linux")]
pub use run::cli;

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg.to_owned())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Suite {
    count: usize,
    parallel: usize,
    cases: Vec<Case>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "checks::parse"
    )]
    name: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    audit: bool,
    command: Vec<String>,
    config: Config,
    fault: Option<Scenario>,
    record: Option<Inputs>,
    expect: Expect,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Inputs {
    seconds: u32,
    byte: u8,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Expect {
    exit: u8,
    stdout: Option<String>,
    fired_count: Option<usize>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "checks::parse"
    )]
    changes: Option<Vec<checks::Change>>,
}
pub(crate) const FORMAT_VERSION: usize = 2;

pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.trim() == name && !name.chars().any(char::is_control)
}

impl Case {
    fn validate(&self) -> io::Result<()> {
        self.config
            .clone()
            .validated()
            .map_err(|e| invalid(&format!("config: {e}")))?;
        if let Some(changes) = &self.expect.changes {
            checks::validate(changes)?;
        }
        if !self
            .command
            .first()
            .is_some_and(|s| Path::new(s).is_absolute())
            || self.command.iter().any(|s| s.contains('\0'))
        {
            return Err(invalid(
                "command: require absolute executable and no NUL bytes",
            ));
        }
        if self.config.timeout_ms.is_none() {
            return Err(invalid("config.timeout_ms is required"));
        }
        if matches!(self.expect.exit, 125..=127) {
            return Err(invalid(
                "expect.exit: 125..127 are reserved for runtime errors",
            ));
        }
        if self.audit {
            if self.record.is_some() {
                return Err(invalid("audit is not supported with record or replay"));
            }
            if self
                .config
                .service
                .as_ref()
                .is_some_and(|s| self.config.access.is_none() || s.delay_ms != 0 || s.dns)
            {
                return Err(invalid(
                    "audit with service requires access and cannot verify delay_ms or dns",
                ));
            }
        }
        if self.record.is_some() {
            if self.command != ["/bin/save"]
                || self.fault.is_some_and(|f| !f.valid())
                || self.expect.stdout.is_some()
                || self.expect.fired_count.is_none()
            {
                return Err(invalid("record requires /bin/save, valid fault write range, fired_count and no stdout expectation"));
            }
        } else if self.fault.is_some() || self.expect.fired_count.is_some() {
            return Err(invalid("write fault and fired_count require record"));
        }
        Ok(())
    }
}

impl Suite {
    fn load(spec: &str) -> io::Result<Self> {
        let bytes = fs::read(spec)?;
        let mut input = serde_json::Deserializer::from_slice(&bytes);
        let suite: Self =
            serde_path_to_error::deserialize(&mut input).map_err(|e| invalid(&e.to_string()))?;
        input.end().map_err(|e| invalid(&e.to_string()))?;
        if !(1..=256).contains(&suite.count.saturating_mul(suite.cases.len())) {
            return Err(invalid("count × cases must be in 1..256"));
        }
        if !(1..=16).contains(&suite.parallel) {
            return Err(invalid("parallel must be in 1..16"));
        }
        let mut names = std::collections::BTreeSet::new();
        let named = suite.cases[0].name.is_some();
        for (i, case) in suite.cases.iter().enumerate() {
            if case.name.is_some() != named
                || case
                    .name
                    .as_ref()
                    .is_some_and(|s| !valid_name(s) || !names.insert(s))
            {
                return Err(invalid(&format!("cases[{i}].name: use unique nonempty names without surrounding whitespace or control characters for all cases or none")));
            }
            case.validate()
                .map_err(|e| invalid(&format!("cases[{i}].{e}")))?;
        }
        Ok(suite)
    }
}

pub fn check(spec: &str) -> io::Result<u8> {
    let suite = Suite::load(spec)?;
    println!(
        "{}",
        serde_json::json!({"scope":"spec_only","runtime_checked":false,
        "trials":suite.count*suite.cases.len(),"parallel":suite.parallel})
    );
    Ok(0)
}
