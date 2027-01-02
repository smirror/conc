//! Portable suite format. Nothing here probes a rootfs or starts a process.
use crate::{fault::Scenario, plan::Config};
use serde::{Deserialize, Serialize};
use std::{fs, io, path::Path};

mod checks;
#[cfg(target_os = "linux")]
mod run;
pub(crate) mod service;
#[cfg(target_os = "linux")]
pub use run::cli;
#[cfg(target_os = "linux")]
pub(crate) use run::{container, exec, managed};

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
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    monitor: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    behavior: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lifecycle: Option<service::Protocol>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "checks::parse"
    )]
    termination: Option<Termination>,
    command: Vec<String>,
    config: Config,
    fault: Option<Scenario>,
    record: Option<Inputs>,
    expect: Expect,
}
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Termination {
    Oom {},
    Kill { after_ms: u32 },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Observation {
    // A null signal/counter is meaningful; a missing field is not.
    #[serde(deserialize_with = "Option::deserialize")]
    signal: Option<u8>,
    #[serde(deserialize_with = "Option::deserialize")]
    oom_kill: Option<u64>,
    injected: bool,
    timed_out: bool,
}

pub(crate) fn verify_stop(
    case: &serde_json::Value,
    evidence: &serde_json::Value,
    exit: u8,
) -> io::Result<()> {
    // Ordinary and injected stops retain their original closed schema.
    // Only the HTTP lifecycle carries an additional supervisor receipt.
    let mut ordinary;
    let stop = if service::Protocol::deserialize(&case["lifecycle"])
        .is_ok_and(|p| p.socket() && !p.live())
    {
        ordinary = evidence.clone();
        let receipt = ordinary
            .as_object_mut()
            .and_then(|fields| fields.remove("http"))
            .ok_or_else(|| invalid("missing HTTP receipt"))?;
        service::Receipt::deserialize(receipt)?;
        &ordinary
    } else {
        evidence
    };
    if Observation::verified(stop, exit)?.injected {
        return Err(invalid("unexpected injection on an ordinary command"));
    }
    Ok(())
}

impl Observation {
    fn verified(evidence: &serde_json::Value, exit: u8) -> io::Result<Self> {
        let observed = Observation::deserialize(evidence)?;
        // Match linux::supervise: a deadline overrides the final wait status.
        // Without a signal a process may voluntarily return any byte, even 137.
        if !evidence.is_object()
            || observed.signal.is_some_and(|sig| !(1..=64).contains(&sig))
            // The supervisor sends SIGKILL for either a deadline or a
            // scheduled injection and immediately leaves its wait loop.
            || (observed.timed_out && (exit != 124 || observed.injected))
            || (!observed.timed_out && observed.signal.is_some_and(|sig| exit != 128 + sig))
        {
            return Err(invalid("inconsistent termination evidence"));
        }
        Ok(observed)
    }
}

#[test]
fn stop_readback_requires_the_selected_transport() {
    use serde_json::json;
    let mut stop = json!({"signal":9,"injected":false,"timed_out":false,"oom_kill":0});
    let http = json!({"lifecycle":"offline-http"});
    assert!(verify_stop(&http, &stop, 137).is_err());
    stop["http"] = json!(service::Receipt::default());
    assert!(verify_stop(&http, &stop, 137).is_ok());
    for case in [
        json!({}),
        json!({"lifecycle":"offline-service"}),
        json!({"lifecycle":"offline-llm"}),
    ] {
        assert!(verify_stop(&case, &stop, 137).is_err());
    }
    stop["injected"] = true.into();
    assert!(Termination::Kill { after_ms: 1 }.fired(&stop, 137).is_err());
}

impl Termination {
    fn fired(self, evidence: &serde_json::Value, exit: u8) -> io::Result<bool> {
        let observed = Observation::verified(evidence, exit)?;
        if matches!(self, Self::Oom {}) && (observed.injected || observed.oom_kill.is_none()) {
            return Err(invalid("inconsistent termination evidence"));
        }
        Ok(observed.signal == Some(9)
            && !observed.timed_out
            && match self {
                Self::Oom {} => observed.oom_kill.is_some_and(|n| n > 0),
                Self::Kill { .. } => observed.injected && observed.oom_kill.unwrap_or(0) == 0,
            })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Inputs {
    seconds: u32,
    byte: u8,
}
// Older case.json files serialized absent stdout and fired_count as null.
// Preserve that distinction until we know whether we're loading a new suite
// (reject null) or reading a saved case for comparison or replay.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedExpect {
    exit: u8,
    #[serde(default, deserialize_with = "checks::parse")]
    stdout: Option<Option<String>>,
    #[serde(default, deserialize_with = "checks::parse")]
    fired_count: Option<Option<usize>>,
    #[serde(default, deserialize_with = "checks::parse")]
    changes: Option<Vec<checks::Change>>,
}

#[derive(Serialize, Deserialize)]
#[serde(from = "SavedExpect")]
struct Expect {
    exit: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    stdout: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fired_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    changes: Option<Vec<checks::Change>>,
    #[serde(skip)]
    null_field: Option<&'static str>,
}

impl Expect {
    // Both the live and offline paths call this after confirming execution.
    // An exit mismatch must not mask unreadable evidence for an asserted stream.
    fn matches_command(&self, exit: i32, stdout: &Path) -> io::Result<bool> {
        let output_matches = match &self.stdout {
            Some(want) => fs::read(stdout)? == want.as_bytes(),
            None => true,
        };
        Ok(exit == i32::from(self.exit) && output_matches)
    }
}

impl From<SavedExpect> for Expect {
    fn from(raw: SavedExpect) -> Self {
        let null_field = if raw.stdout == Some(None) {
            Some("stdout")
        } else if raw.fired_count == Some(None) {
            Some("fired_count")
        } else {
            None
        };
        Self {
            exit: raw.exit,
            stdout: raw.stdout.flatten(),
            fired_count: raw.fired_count.flatten(),
            changes: raw.changes,
            null_field,
        }
    }
}
#[cfg(target_os = "linux")]
const FORMAT_VERSION: usize = 3;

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
        if let Some(contract) = self.lifecycle {
            contract.validate(self)?;
        }
        let http = self.lifecycle.is_some_and(service::Protocol::socket);
        if http != self.config.listen().is_some() {
            return Err(invalid(
                "offline-http requires an explicit private listen port",
            ));
        }
        if self.lifecycle.is_some()
            && (!self.audit
                || !self.behavior
                || !self.monitor
                || self.termination.is_some()
                || self
                    .lifecycle
                    .is_some_and(|p| self.expect.exit != p.expected_exit())
                || self.expect.stdout.is_some()
                || self.config.timeout_ms.is_none_or(|ms| ms > 10000)
                || self.config.access.as_ref().is_none_or(|a| a.synthetic_peer)
                || self.config.service.is_some()
                || self.config.limits.controls().count() != 3)
        {
            return Err(invalid("offline service requires bounded, audited, monitored execution without outbound grants"));
        }
        if self.behavior
            && (self.record.is_some()
                || (self.config.access.is_none() && self.config.service.is_none()))
        {
            return Err(invalid(
                "behavior requires a regular command with isolated network",
            ));
        }
        if self.monitor && self.record.is_some() {
            return Err(invalid("monitor requires a regular command"));
        }
        if let Some(effect) = self.termination {
            if self.record.is_some() || self.expect.exit != 137 {
                return Err(invalid(
                    "termination requires a regular command and expect.exit 137",
                ));
            }
            match effect {
                Termination::Oom {} if self.config.limits.memory_bytes.is_none() => {
                    return Err(invalid("termination.oom requires limits.memory_bytes"))
                }
                Termination::Kill { after_ms }
                    if after_ms == 0 || after_ms >= self.config.timeout_ms.unwrap() =>
                {
                    return Err(invalid(
                        "termination.after_ms must be positive and below timeout_ms",
                    ))
                }
                _ => (),
            }
        }
        self.config.validate_audit(self.audit)?;
        if self.audit && self.config.service.is_some() && self.config.access.is_none() {
            return Err(invalid("audit with service requires access"));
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

    fn verify_rule(&self, dir: &Path) -> io::Result<()> {
        let rule = dir.join("rule.json");
        if crate::artifact::present(&rule)?
            .then(|| Scenario::load(&rule))
            .transpose()?
            != self.fault
        {
            return Err(invalid("inconsistent recording rule"));
        }
        Ok(())
    }

    // Inspection failures can still have a complete capture, but no branch diff.
    fn verify_capture(
        &self,
        dir: &Path,
        result: &serde_json::Value,
        inputs: &Inputs,
    ) -> io::Result<crate::save_trace::Trace> {
        use crate::artifact::input;
        use serde_json::Value;
        let event: Value = serde_json::from_reader(input(&dir.join("stdout"))?)?;
        let trace: Value = serde_json::from_reader(input(&dir.join("trace.json"))?)?;
        let recorded: crate::save_trace::Trace = serde_json::from_value(trace.clone())?;
        let fired = result["fired_count"]
            .as_u64()
            .ok_or_else(|| invalid("missing fired_count"))?;
        let not_fired = self.fault.is_some() && fired == 0;
        let status = if not_fired { 3 } else { recorded.code };
        if !recorded.matches_capture(inputs.seconds, inputs.byte, self.fault, fired)
            || recorded.output.len() != crate::save_trace::FILES.len()
            || result["exit"] != status
            || trace != event["trace"]
            || trace != serde_json::to_value(&recorded)?
            || event["injection"] != recorded.injection(fired)
            || event["preserved"] != recorded.preserved()
            || event.get("replay_match") != Some(&Value::Null)
            || result["application_exit"] != trace["code"]
            || result["files"] != trace["output"]
            || result["fired_count"] != event["fired_count"]
            // Inspection errors may omit both maps. If present, the diff
            // must agree with the recording regardless of the verdict.
            || (result.get("changes").is_some() && !recorded.matches_diff(result))
        {
            return Err(invalid("inconsistent recording"));
        }
        Ok(recorded)
    }
}

fn claims_recording(result: &serde_json::Value) -> bool {
    ["files", "application_exit", "fired_count", "trace_sha256"]
        .iter()
        .any(|key| result.get(*key).is_some())
}

/// A refusal is evidence of *no target*, not just permission to skip the
/// normal checks. Neither a failed inspection nor a fresh digest can make
/// target evidence consistent with that state. Check before projecting it.
pub(crate) fn verify_unlaunched(dir: &Path, result: &serde_json::Value) -> io::Result<()> {
    use crate::artifact::present;
    if claims_recording(result)
        || ["termination", "executed", "change_mismatches", "service"]
            .iter()
            .any(|k| result.get(*k).is_some())
        || ["changes", "contents"].iter().any(|k| {
            result
                .get(*k)
                .is_some_and(|v| !v.as_object().is_some_and(|m| m.is_empty()))
        })
    {
        return Err(invalid("target results without a launch"));
    }
    for name in [
        "execution.json",
        "observation.json",
        "samples.json",
        "trace.json",
    ] {
        if present(&dir.join(name))? {
            return Err(invalid("target evidence without a launch"));
        }
    }
    Ok(())
}

impl Case {
    // Completed and diagnostic trials must agree about the launch boundary.
    // A stopped supervisor may have produced no audit snapshot at all. That
    // is an unconfirmed launch, never evidence of an audit refusal.
    fn audit_refused(&self, dir: &Path, result: &serde_json::Value) -> io::Result<bool> {
        use crate::artifact::{input, present};
        if !self.audit {
            if result.get("audit").is_some() || present(&dir.join("audit.json"))? {
                return Err(invalid("unexpected audit"));
            }
            return Ok(false);
        }
        let Some(snapshot) = result.get("audit") else {
            if result.get("trial_error").is_some() && result.get("exit").is_none() {
                return Ok(false);
            }
            return Err(invalid("missing audit result"));
        };
        if *snapshot != crate::audit::snapshot(dir, &self.config)? {
            return Err(invalid("inconsistent audit result"));
        }
        if snapshot["outcome"] == "verified" {
            return Ok(false);
        }
        verify_unlaunched(dir, result)?;
        // startup::resolve may observe cancellation after verify has already
        // written the refusal. reap::startup_failure then returns 128 + the
        // Linux signal (HUP, INT, QUIT, TERM), not a target exit.
        if result["matched"] != false
            || result.get("trial_error").is_some()
            || !matches!(result["exit"].as_u64(), Some(124 | 125 | 129..=131 | 143))
            || input(&dir.join("stdout"))?.metadata()?.len() != 0
        {
            return Err(invalid("inconsistent blocked execution"));
        }
        Ok(true)
    }

    // Return whether the requested effect fired. Evidence must agree even
    // when checking the branch diff itself failed and no verdict is usable.
    fn verify_termination(&self, dir: &Path, result: &serde_json::Value) -> io::Result<bool> {
        let observation = dir.join("observation.json");
        match (self.termination, result.get("termination")) {
            (None, None) if !crate::artifact::present(&observation)? => Ok(true),
            (Some(effect), Some(evidence))
                if *evidence == crate::artifact::read_json::<serde_json::Value>(&observation)? =>
            {
                effect.fired(evidence, u8::deserialize(&result["exit"])?)
            }
            _ => Err(invalid("missing or inconsistent termination evidence")),
        }
    }
}

pub(crate) const UNCONFIRMED: &str = "execution not confirmed";

fn unconfirmed_exit(code: i32) -> String {
    format!("{UNCONFIRMED} (supervisor exit {code})")
}

/// `inspect_result` preserves the supervisor status in exactly one trial
/// error: it finished checking for a stop receipt and found none. Other
/// errors discard the collected result; a supervisor can leave partial files
/// in that case. Check the same boundary on capture and on readback.
pub(crate) fn verify_failed_attempt(
    dir: &Path,
    spec: &serde_json::Value,
    result: &serde_json::Value,
) -> io::Result<()> {
    use crate::artifact::present;
    let error = result["trial_error"]
        .as_str()
        .ok_or_else(|| invalid("invalid trial error"))?;
    let recording = !spec["record"].is_null();
    let termination = !spec["termination"].is_null();
    if claims_recording(result)
        || ["termination", "executed", "change_mismatches", "service"]
            .iter()
            .any(|key| result.get(*key).is_some())
        || result
            .get("inspection_error")
            .is_some_and(|v| !v.is_string())
        || (!recording && present(&dir.join("trace.json"))?)
    {
        return Err(invalid("target results without execution confirmation"));
    }
    if let Some(exit) = result.get("exit") {
        let code = u8::deserialize(exit)?;
        if recording
            || result.get("preparation_failed").is_some()
            || error != unconfirmed_exit(i32::from(code))
            || present(&dir.join("execution.json"))?
            || present(&dir.join("observation.json"))?
        {
            return Err(invalid("inconsistent missing execution receipt"));
        }
    } else if error.starts_with(UNCONFIRMED)
        || [
            "audit",
            "inspection_error",
            "stdout_sha256",
            "stderr_sha256",
            "changes",
            "contents",
        ]
        .iter()
        .any(|key| result.get(*key).is_some())
        || (!termination && present(&dir.join("observation.json"))?)
        || ((termination || recording) && present(&dir.join("execution.json"))?)
    {
        return Err(invalid("inconsistent interrupted trial"));
    }
    Ok(())
}

/// Failed trials do not have a comparable verdict. Recheck the evidence
/// they did collect without requiring streams from an unstarted supervisor.
pub(crate) fn verify_diagnostic(
    dir: &Path,
    spec: &serde_json::Value,
    result: &serde_json::Value,
) -> io::Result<()> {
    use crate::artifact::{digest, read_json};
    use serde_json::Value;
    let case = Case::deserialize(spec)?;
    case.validate()?;
    if spec["config"] != read_json::<Value>(&dir.join("config.json"))? {
        return Err(invalid("inconsistent diagnostic config"));
    }
    // Inspection publishes both maps together or neither, and returns
    // before evaluating change assertions. Validate any evidence it kept.
    if result.get("changes").is_some() || result.get("contents").is_some() {
        checks::verify_diff(result)?;
    }
    if result.get("change_mismatches").is_some() {
        return Err(invalid("unexpected diagnostic verdict"));
    }
    let blocked = case.audit_refused(dir, result)?;
    if result.get("trial_error").is_some() {
        if result.get("exit").is_some() {
            crate::report::Execution::verify(dir, result)?;
        }
        return verify_failed_attempt(dir, spec, result);
    }
    // Only inspection failed: the same launch and recording evidence is
    // required as for a completed trial, even without a comparable verdict.
    let execution = crate::report::Execution::verify(dir, result)?;
    execution.verify_confirmation(dir, spec, result, blocked)?;
    service::verify(dir, result, case.lifecycle.filter(|_| !blocked))?;
    case.verify_rule(dir)?;
    if blocked {
        return Ok(());
    }
    case.verify_termination(dir, result)?;
    if let Some(inputs) = &case.record {
        if result["trace_sha256"] != digest(&dir.join("trace.json"))? {
            return Err(invalid("inconsistent diagnostic trace"));
        }
        case.verify_capture(dir, result, inputs)?;
    } else if claims_recording(result) || crate::artifact::present(&dir.join("trace.json"))? {
        return Err(invalid("unexpected recording"));
    }
    Ok(())
}

/// Recheck the verdict from the artifacts, not just the two stored booleans.
/// Normalize only unordered assertions, never argv or event lists.
pub(crate) fn verify_result(
    dir: &Path,
    spec: &mut serde_json::Value,
    result: &mut serde_json::Value,
    origin: Option<&crate::provenance::Origin>,
    base: &mut crate::provenance::ReportBase,
) -> io::Result<()> {
    use crate::artifact::present;
    use serde_json::Value;
    let case: Case = serde_json::from_value(spec.clone())?;
    case.validate()?;
    // Historical records without a model partition remain readable. A
    // supplied model digest must agree with the same scenario pins as at launch.
    if let (Some(contract), Some(origin)) = (
        case.lifecycle,
        origin.filter(|o| o.model_digest().is_some()),
    ) {
        contract.validate_origin(origin)?;
    }
    if origin.is_some_and(|origin| !base.observe(&case.command[0], origin)) {
        return Err(invalid("inconsistent origin within report"));
    }
    checks::verify_diff(result)?;
    // The recorder writes its rule before the audit can block execution.
    case.verify_rule(dir)?;
    let expect = &case.expect;
    // Legacy null placeholders and omission describe the same case.
    if let Some(fields) = spec["expect"].as_object_mut() {
        fields.retain(|key, value| {
            !value.is_null() || !matches!(key.as_str(), "stdout" | "fired_count")
        });
    }
    // The case identity is independent of whether the application ran.
    if let Some(changes) = spec["expect"]
        .get_mut("changes")
        .and_then(Value::as_array_mut)
    {
        changes.sort_by_key(Value::to_string);
    }
    let refused = case.audit_refused(dir, result)?;
    let served = service::verify(dir, result, case.lifecycle.filter(|_| !refused))?;
    if refused {
        return Ok(());
    }
    let mut matched = case.verify_termination(dir, result)? && served;
    if let (Some(inputs), Some(n)) = (&case.record, expect.fired_count) {
        let recorded = case.verify_capture(dir, result, inputs)?;
        if !base.recording(recorded.initial) {
            return Err(invalid("inconsistent recording"));
        }
        matched &= result["fired_count"] == n && result["application_exit"] == expect.exit;
    } else {
        if claims_recording(result) || present(&dir.join("trace.json"))? {
            return Err(invalid("unexpected recording"));
        }
        matched &=
            expect.matches_command(i32::deserialize(&result["exit"])?, &dir.join("stdout"))?;
    }
    if let Some(changes) = &expect.changes {
        let mut failures = checks::compare(changes, result)?;
        matched &= failures.is_empty();
        let stored = result["change_mismatches"]
            .as_array_mut()
            .ok_or_else(|| invalid("missing change_mismatches"))?;
        stored.sort_by_key(Value::to_string);
        failures.sort_by_key(Value::to_string);
        if *stored != failures {
            return Err(invalid("inconsistent change_mismatches"));
        }
    } else if result.get("change_mismatches").is_some() {
        return Err(invalid("unexpected change_mismatches"));
    }
    if result["matched"] != matched {
        return Err(invalid("verdict contradicts observed result"));
    }
    Ok(())
}

impl Suite {
    fn load(spec: &str) -> io::Result<Self> {
        let bytes = fs::read(spec).map_err(|e| invalid(&format!("{spec}: {e}")))?;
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
            if let Some(field) = case.expect.null_field {
                return Err(invalid(&format!(
                    "cases[{i}].expect.{field}: omit instead of null"
                )));
            }
            case.validate()
                .map_err(|e| invalid(&format!("cases[{i}].{e}")))?;
            // Standalone specs cannot supply the operator's file manifest.
            // This restriction is shared by check and test, not saved readers.
            if case.config.exchange.as_ref().is_some_and(|e| e.is_post()) {
                return Err(invalid(&format!(
                    "cases[{i}].POST requires a managed input manifest"
                )));
            }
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
