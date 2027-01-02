//! Each trial gets a fresh OverlayFS view. Never run the namespace supervisor
//! in this (possibly multithreaded) coordinator: it changes cwd and signals.
use super::{checks, invalid, service, Case, Suite};
use crate::artifact::digest;
use crate::journal::Journal;
use crate::report::{Execution, TimedTrial, Trial};
use crate::trials::{defer_signals, uninterrupted};
#[cfg(test)]
mod confirmation;
mod managed;
pub(crate) use managed::{container, exec, managed};
mod supervise;
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    fs::{self, File},
    io,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::Instant,
};

const USAGE: &str = "terra scenario check SPEC | test BASE SPEC NEW_REPORT | diff REPORT ID ID | compare [--regressions-only] BEFORE AFTER | replay BASE REPORT ID NEW_REPORT";

fn new_report(base: &Path, out: &str) -> io::Result<PathBuf> {
    let path = std::path::absolute(out)?;
    let parent = path
        .parent()
        .ok_or_else(|| invalid(USAGE))?
        .canonicalize()?;
    if !base.is_dir() || parent.starts_with(base) {
        return Err(invalid("report must be outside base"));
    }
    let dest = parent.join(path.file_name().ok_or_else(|| invalid(USAGE))?);
    fs::DirBuilder::new().mode(0o700).create(&dest)?;
    Ok(dest)
}
fn save(path: PathBuf, v: &impl Serialize) -> io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    Ok(serde_json::to_writer(
        File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?,
        v,
    )?)
}
fn report_dir(report: &str, id: &str) -> io::Result<PathBuf> {
    if id.len() != 4 || !id.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid("expected four-digit trial id"));
    }
    let dir = Path::new(report).join(id);
    if !dir.symlink_metadata()?.is_dir() {
        return Err(invalid("expected real trial directory"));
    }
    Ok(dir)
}
fn load(dir: &Path) -> io::Result<Value> {
    Ok(serde_json::from_reader(File::open(
        dir.join("result.json"),
    )?)?)
}
type Attempt = (supervise::Outcome, Option<service::Receipt>);

enum Pending {
    PreparationFailed(io::Error),
    Prepared(io::Result<Attempt>),
}

impl Pending {
    fn failed(&self) -> bool {
        !matches!(self, Self::Prepared(Ok((o,_))) if o.status.is_ok())
    }
}

#[derive(Clone, Copy)]
struct Layer<'a> {
    layer: &'a Path,
    extra: bool,
    generation: u64,
    selector: &'a str,
    layer_id: Option<&'a str>,
    layer_dev: u64,
    layer_ino: u64,
}

fn launch(
    base: &Path,
    dir: &Path,
    case: &Case,
    replay: Option<&Path>,
    retained: Option<Layer<'_>>,
) -> io::Result<Pending> {
    save(dir.join("case.json"), case)?;
    save(dir.join("config.json"), &case.config)?;
    let work = retained
        .map(|r| r.layer.to_path_buf())
        .unwrap_or_else(|| dir.join(".branch"));
    if retained.is_some() {
        crate::branch::verify_overlay(base, &work)?;
    } else if let Err(err) = crate::branch::create_overlay(base, &work) {
        // The overlay creator owns rollback. Keep replay's existing error
        // path, but finalize the failed trial in a journaled batch.
        if replay.is_some() {
            return Err(err);
        }
        return Ok(Pending::PreparationFailed(err));
    }
    // After creation even a launch error must pass through finish().
    Ok(Pending::Prepared(execute(
        &work, dir, case, replay, retained,
    )))
}

// Keep generated recovery data separate from private diagnostics. Managed
// callers must never parse error text or echo paths from the report.
#[derive(Debug)]
struct CleanupFailure {
    message: String,
    cgroup: Option<Value>,
    branch: bool,
    children: bool,
}

impl std::fmt::Display for CleanupFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CleanupFailure {}

fn finish(
    pending: Pending,
    dir: &Path,
    case: &Case,
    replay: Option<&Path>,
    sweep: &io::Result<bool>,
    journal: Option<&mut Journal>,
    retained: Option<Layer<'_>>,
) -> io::Result<bool> {
    let work = retained
        .map(|r| r.layer.to_path_buf())
        .unwrap_or_else(|| dir.join(".branch"));
    let mut cleanup_errors = Vec::new();
    let mut cgroup = None;
    if let Err(err) = sweep {
        cleanup_errors.push(format!("batch recovery: {err}"));
    }
    let prepared = matches!(pending, Pending::Prepared(_));
    let outcome = match pending {
        Pending::PreparationFailed(err) => Err(err),
        Pending::Prepared(outcome) => outcome,
    };
    let result = outcome.and_then(|(outcome, receipt)| {
        if let Err(retained) = outcome
            .recovery
            .and_then(|g| g.map_or(Ok(()), |g| g.remove()))
        {
            cleanup_errors.push(format!("supervisor cgroup: {}", retained.error));
            cgroup = Some(retained.locator);
        }
        let code = outcome.status.map_err(io::Error::other)?;
        if !cleanup_errors.is_empty() {
            return Err(io::Error::other("cannot confirm trial cleanup"));
        }
        if matches!(sweep, Ok(true)) {
            return Err(io::Error::other("supervisor left an unexpected child"));
        }
        inspect_result(&work, dir, case, replay, code, receipt)
    });
    let mut report = match result {
        Ok(report) => report,
        Err(err) => json!({"trial_error":err.to_string()}),
    };
    if let Some(layer) = retained {
        report["container_execution"] = json!({"role": if layer.extra {"exec"} else {"main"}, "generation": layer.generation, "selector": layer.selector, "layer_dev": layer.layer_dev, "layer_ino": layer.layer_ino, "changes_scope": "shared_layer_snapshot", "layer_id": layer.layer_id});
    } else if let Some(version) = journal.as_deref().and_then(|j| j.clean_version.as_deref()) {
        report["clean_environment_sha256"] = json!(version);
    }
    if !prepared {
        report["preparation_failed"] = true.into();
    }
    // Do not propagate an I/O error until after the mandatory cleanup.
    let snapshot = journal.map(|j| {
        let captured = j.capture(dir, &json!(case), &report);
        (j, captured)
    });
    let before_branch = cleanup_errors.len();
    if !prepared {
        // Never discard a path we could not exclusively acquire. The only
        // confirmation of rollback is absence, including no dangling link.
        if !matches!(crate::artifact::present(&work), Ok(false)) {
            cleanup_errors.push("branch rollback unconfirmed".into());
        }
    } else if sweep.is_err() {
        // A child may still be using its own view of this mount. Neither an
        // unmount in our namespace nor a supervisor exit proves quiescence.
        cleanup_errors.push("branch retained: child exit unconfirmed".into());
    } else if retained.is_none() {
        if let Err(err) = crate::branch::cli(vec!["discard".into(), work.into()]) {
            cleanup_errors.push(format!("branch discard: {err}"));
        }
    }
    let journal_error = match snapshot {
        Some((j, Ok(hash))) => {
            j.recovered(hash, cleanup_errors.is_empty(), report["matched"] == true);
            None
        }
        Some((_, Err(err))) => Some(err),
        None => None,
    };
    if report.get("inspection_error").is_some()
        || report.get("trial_error").is_some()
        || !cleanup_errors.is_empty()
    {
        report["matched"] = false.into();
        report["cleanup_ok"] = cleanup_errors.is_empty().into();
        let mut message = report["inspection_error"]
            .as_str()
            .or_else(|| report["trial_error"].as_str())
            .unwrap_or("trial completed")
            .to_owned();
        if !cleanup_errors.is_empty() {
            let detail = cleanup_errors.join("; ");
            message.push_str(&format!("; {detail}"));
            report["cleanup_error"] = detail.into();
            if let Some(locator) = &cgroup {
                report["cgroup_recovery"] = locator.clone();
            }
        } else if prepared {
            if retained.is_none() {
                message.push_str("; branch discarded");
            }
        } else {
            message.push_str("; no branch retained");
        }
        if let Some(err) = journal_error {
            message.push_str(&format!("; saving events: {err}"));
        }
        if let Err(err) = save(dir.join("result.json"), &report) {
            message.push_str(&format!("; saving result: {err}"));
        }
        if !cleanup_errors.is_empty() {
            return Err(io::Error::other(CleanupFailure {
                message,
                cgroup,
                branch: cleanup_errors.len() != before_branch,
                children: sweep.is_err(),
            }));
        }
        return Err(io::Error::other(message));
    }
    save(dir.join("result.json"), &report)?;
    if let Some(err) = journal_error {
        return Err(err);
    }
    Ok(report["matched"] == true)
}

#[test]
fn failed_batch_recovery_retains_workspace() -> io::Result<()> {
    for gap in ["interrupted", "truncated"] {
        let root = std::env::temp_dir().join(format!("tera-retain-{gap}-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&root)?;
        let dir = root.join("0001");
        fs::create_dir(&dir)?;
        let mut journal = Journal::start(&root, 1)?;
        let work = dir.join(".branch");
        fs::create_dir(&work)?;
        let case: Case = serde_json::from_str(
            r#"{"monitor":true,"command":["/test"],"config":{"timeout_ms":100},"expect":{"exit":0}}"#,
        )?;
        save(dir.join("case.json"), &case)?;
        save(dir.join("config.json"), &case.config)?;
        // A real partial observation survives even when the supervisor fails.
        if gap == "truncated" {
            save(
                dir.join("samples.json"),
                &json!({"truncated":true,"samples":[{"elapsed_us":0}]}),
            )?;
        }
        let pending = Pending::Prepared(Ok((
            supervise::Outcome {
                status: Err("supervisor stopped; trials interrupted".into()),
                recovery: Ok(None),
            },
            None,
        )));
        let sweep = Err(io::Error::other("reap deadline exceeded"));
        let err = finish(pending, &dir, &case, None, &sweep, Some(&mut journal), None).unwrap_err();
        journal.finish(&root, None)?;
        assert!(err.to_string().contains("branch retained"));
        let report = load(&dir)?;
        assert_eq!(
            report["trial_error"],
            "supervisor stopped; trials interrupted"
        );
        assert_eq!(report["cleanup_ok"], false);
        assert_eq!(report["matched"], false);
        let detail = report["cleanup_error"].as_str().unwrap();
        assert!(detail.contains("reap deadline") && !detail.contains("branch discard"));
        assert!(work.is_dir() && !dir.join("summary.json").exists());
        let view = crate::journal::test_view(&root)?;
        assert_eq!(view["complete"], false);
        let rows = &view["events"];
        assert_eq!(rows[2]["outcome"], "unknown");
        assert_eq!(rows[2]["missing"], gap);
        assert_eq!(rows[3]["outcome"], "unknown");
        assert_eq!(rows[5]["outcome"], "not_run");
        assert_eq!(rows[6]["outcome"], "error");
        assert_eq!(rows[6]["missing"], "supervisor_stopped");
        assert_eq!(rows[7]["missing"], "cleanup_failed");
        fs::remove_dir_all(root)?;
    }
    Ok(())
}

#[test]
fn failed_inspection_is_not_an_application_mismatch() -> io::Result<()> {
    let root = std::env::temp_dir().join(format!("tera-checker-{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&root)?;
    let dir = root.join("0001");
    fs::create_dir(&dir)?;
    let mut journal = Journal::start(&root, 1)?;
    let case: Case = serde_json::from_str(
        r#"{"command":["/test"],"config":{"timeout_ms":100},"expect":{"exit":0}}"#,
    )?;
    save(dir.join("case.json"), &case)?;
    save(dir.join("config.json"), &case.config)?;
    save(
        dir.join("execution.json"),
        &json!({"signal":null,"injected":false,"timed_out":false,"oom_kill":null}),
    )?;
    File::create_new(dir.join("stdout"))?;
    File::create_new(dir.join("stderr"))?;
    // No branch descriptor: the diff checker must fail, even with a matching
    // command status. No real mount, process or cgroup is created here.
    let pending = Pending::Prepared(Ok((
        supervise::Outcome {
            status: Ok(0),
            recovery: Ok(None),
        },
        None,
    )));
    let err = finish(
        pending,
        &dir,
        &case,
        None,
        &Ok(false),
        Some(&mut journal),
        None,
    )
    .unwrap_err();
    assert!(err.to_string().contains("branch diff failed"));
    journal.finish(&root, None)?;
    let rows = &crate::journal::test_view(&root)?["events"];
    assert_eq!(rows[4]["exit"], 0);
    assert_eq!(rows[5]["outcome"], "error");
    assert_eq!(rows[5]["missing"], "inspection_error");
    assert_eq!(rows[7]["missing"], "cleanup_failed");
    fs::remove_dir_all(root)
}

fn inspect(work: &Path, report: &mut Value) -> io::Result<()> {
    // Capture the diff diagnostic for the trial, not just the coordinator's stderr.
    let changes = crate::branch::changes(work)
        .map_err(|err| io::Error::other(format!("branch diff failed: {err}")))?;
    // The same path may have changed in two branches but contain different bytes.
    let mut files = serde_json::Map::new();
    for (name, kind) in changes
        .as_object()
        .ok_or_else(|| invalid("invalid branch diff"))?
    {
        if !matches!(kind.as_str(), Some("added" | "modified")) {
            continue;
        }
        let path = work.join("merged").join(name);
        let file_type = path.symlink_metadata()?.file_type();
        if file_type.is_file() {
            files.insert(name.clone(), digest(&path)?.into());
        } else if file_type.is_symlink() {
            let target = fs::read_link(path)?;
            let link = target.to_str().ok_or_else(|| {
                io::Error::other(format!("non-UTF-8 symlink target for {name:?}"))
            })?;
            files.insert(name.clone(), json!({"link":link}));
        }
    }
    report["changes"] = changes;
    report["contents"] = Value::Object(files);
    Ok(())
}

fn execute(
    work: &Path,
    dir: &Path,
    case: &Case,
    replay: Option<&Path>,
    retained: Option<Layer<'_>>,
) -> io::Result<Attempt> {
    let mut cmd = Command::new("/proc/self/exe");
    let mode = match (case.record.is_some(), replay) {
        (_, Some(_)) => "replay",
        (true, None) => "record",
        _ => "run",
    };
    cmd.arg(mode)
        .arg(work.join("merged"))
        .arg("--config")
        .arg(dir.join("config.json"));
    if case.audit {
        cmd.arg("--audit").arg(dir.join("audit.json"));
    }
    if case.lifecycle.is_some() || retained.is_some() {
        cmd.arg("--client-stop");
    }
    if case.lifecycle.is_some_and(service::Protocol::live) {
        if retained.is_none_or(|r| r.extra) {
            return Err(invalid("live-http requires managed container main"));
        }
        cmd.arg("--live-main");
    }
    if let Some(layer) = retained {
        let mut control = work
            .parent()
            .ok_or_else(|| invalid("missing container"))?
            .join("control");
        if layer.extra {
            control.push("extra");
        }
        cmd.arg("--container-control").arg(control);
    }
    if case.behavior {
        cmd.arg("--behavior").arg(dir.join("behavior.json"));
    }
    if case.monitor {
        cmd.arg("--samples").arg(dir.join("samples.json"));
    }
    if let Some(effect) = case.termination {
        cmd.arg("--observe").arg(dir.join("observation.json"));
        if let super::Termination::Kill { after_ms } = effect {
            cmd.arg("--kill-after-ms").arg(after_ms.to_string());
        }
    } else if mode == "run" {
        cmd.arg("--observe").arg(dir.join("execution.json"));
    }
    if let Some(input) = &case.record {
        if let Some(from) = replay {
            cmd.arg(from.join("trace.json"));
        } else {
            cmd.arg(dir.join("trace.json"))
                .arg("--time")
                .arg(input.seconds.to_string())
                .arg("--random")
                .arg(input.byte.to_string());
        }
        if let Some(rule) = case.fault {
            save(dir.join("rule.json"), &rule)?;
            cmd.arg("--scenario").arg(dir.join("rule.json"));
        }
    } else {
        cmd.arg("--").args(&case.command);
    }
    let stdout = dir.join("stdout");
    let stderr = dir.join("stderr");
    // A JSON service may echo the request or response to either stream.
    // Keep the sealed artifact layout but never spool those streams to disk.
    let capture = |path: &Path| -> io::Result<Stdio> {
        let file = File::create_new(path)?;
        Ok(
            if case.lifecycle.is_some_and(service::Protocol::live)
                || case.config.exchange.as_ref().is_some_and(|e| e.is_post())
            {
                Stdio::null()
            } else {
                file.into()
            },
        )
    };
    cmd.stdin(Stdio::null())
        .stdout(capture(&stdout)?)
        .stderr(capture(&stderr)?);
    // The socket client runs inside the launch supervisor's private netns.
    let mut client = if let Some(service::Transport::Stdio(protocol)) =
        case.lifecycle.map(service::Protocol::transport)
    {
        cmd.stdin(Stdio::piped());
        Some(supervise::Client::new(dir, protocol)?)
    } else {
        None
    };
    let outcome = supervise::execute(&mut cmd, &case.config, mode != "run", client.as_mut())?;
    let receipt = client.map(|c| c.finish(matches!(&outcome.status, Ok(0))));
    Ok((outcome, receipt))
}

fn inspect_result(
    work: &Path,
    dir: &Path,
    case: &Case,
    replay: Option<&Path>,
    code: i32,
    receipt: Option<service::Receipt>,
) -> io::Result<Value> {
    let stdout = dir.join("stdout");
    let mut matched = true;
    let execution = Execution::collect(dir, code, None)?;
    let mut report = json!(execution);
    if let Err(err) = inspect(work, &mut report) {
        report["inspection_error"] = err.to_string().into();
    }
    if case.audit {
        // A missing receipt is an incomplete run, never a passing timeout.
        let snapshot = crate::audit::snapshot(dir, &case.config)?;
        let denied = snapshot["outcome"] != "verified";
        report["audit"] = snapshot;
        if denied {
            // No application ran; there can be no recording or injected exit.
            report["matched"] = false.into();
            return Ok(report);
        }
    }
    if case.record.is_none() && replay.is_none() {
        // A supervisor status alone is ambiguous, especially 125..127. Only a
        // successful exec and subsequent reap produce the observation file.
        let path = if case.termination.is_some() {
            "observation.json"
        } else {
            "execution.json"
        };
        let Some(file) = File::open(dir.join(path)).map(Some).or_else(|err| {
            if err.kind() == io::ErrorKind::NotFound {
                Ok(None)
            } else {
                Err(err)
            }
        })?
        else {
            report["trial_error"] = super::unconfirmed_exit(code).into();
            return Ok(report);
        };
        let evidence: Value = serde_json::from_reader(file)?;
        if execution.reserved_status() {
            Execution::confirm_reserved_exit(&evidence)?;
            report["executed"] = true.into();
        }
        if case.config.listen().is_some() && !case.lifecycle.is_some_and(service::Protocol::live) {
            report["service"] = evidence["http"].clone();
            matched &= service::verify(dir, &report, case.lifecycle)?;
        }
        if let Some(effect) = case.termination {
            matched &= effect.fired(&evidence, code as u8)?;
            report["termination"] = evidence;
        }
    }
    if let Some(receipt) = receipt {
        report["service"] = json!(receipt);
        matched &= service::verify(dir, &report, case.lifecycle)?;
    }
    if let Some(n) = case.expect.fired_count {
        // A failed recorder or a mismatch is not a valid application exit.
        let event: Value = serde_json::from_reader(File::open(&stdout)?)?;
        // The recorder returns 3 for a rule that did not fire. Keep this
        // separate from the actual exit code of the program under test.
        let expected_status = if case.fault.is_some() && n == 0 {
            3
        } else {
            i32::from(case.expect.exit)
        };
        matched = code == expected_status
            && event["fired_count"] == n
            && event["trace"]["code"] == case.expect.exit;
        report["application_exit"] = event["trace"]["code"].clone();
        if replay.is_some() {
            matched &= event["replay_match"] == true;
        }
        report["fired_count"] = event["fired_count"].clone();
        report["files"] = event["trace"]["output"].clone();
        if replay.is_none() {
            report["trace_sha256"] = digest(&dir.join("trace.json"))?.into();
        }
    } else {
        matched &= case.expect.matches_command(code, &stdout)?;
    }
    if report.get("inspection_error").is_some() {
        report["matched"] = false.into();
        return Ok(report);
    }
    if let Some(expected) = &case.expect.changes {
        let failures = checks::compare(expected, &report)?;
        matched &= failures.is_empty();
        report["change_mismatches"] = Value::Array(failures);
    }
    report["matched"] = matched.into();
    Ok(report)
}

// A stopped supervisor normally leaves waitable children. If every worker
// instead claimed success, an adopted child contradicts that evidence. Fail
// the batch even after a successful sweep; don't misreport a cleanup error.
fn sweep(failed: bool) -> io::Result<bool> {
    Ok(supervise::finish_batch()? && !failed)
}

fn test(base: &Path, spec: &str, out: &str) -> io::Result<u8> {
    let suite = Suite::load(spec)?;
    let (summary, ok) = run_report(base, &suite, out, &mut None, None, None)?;
    println!("{summary}");
    Ok(u8::from(!ok))
}

// Remember ownership immediately after exclusive creation. Only then may a
// failed managed run read a finalized prefix or point at retained resources.
fn run_report(
    base: &Path,
    suite: &Suite,
    destination: &str,
    owned: &mut Option<PathBuf>,
    retained: Option<Layer<'_>>,
    clean_version: Option<&str>,
) -> io::Result<(Value, bool)> {
    let total = suite.count * suite.cases.len();
    if retained.is_some() && total != 1 {
        return Err(invalid("retained layer requires one trial"));
    }
    let origins = crate::provenance::origins(
        base,
        suite.cases.iter().map(|c| c.command[0].as_str()),
        suite.cases.iter().any(|c| c.behavior),
    )?;
    // The trusted, immutable base must contain a known tensor layout. Apply
    // the same preflight to scenario suites and managed runs, before launch.
    for (case, origin) in suite.cases.iter().zip(&origins) {
        if let Some(contract) = case.lifecycle {
            contract.validate_files(base)?;
            contract.validate_origin(origin)?;
        }
    }
    defer_signals()?;
    supervise::prepare()?;
    let out = owned.insert(new_report(base, destination)?);
    let mut journal = Journal::start(out, total)?;
    journal.clean_version = clean_version.map(str::to_owned);
    let result = run_suite(base, suite, out, &origins, &mut journal, retained);
    let sealed = journal.finish(out, result.as_ref().ok().map(|(summary, _)| summary));
    let (summary, ok) = match (result, sealed) {
        (Ok(summary), Ok(())) => summary,
        (Err(mut primary), Err(extra)) => {
            // A missing seal makes disk evidence unusable. Keep the original
            // in-memory resource identity available to the managed caller.
            let detail = format!("; saving run end: {extra}");
            if let Some(failure) = primary
                .get_mut()
                .and_then(|e| e.downcast_mut::<CleanupFailure>())
            {
                failure.message.push_str(&detail);
                return Err(primary);
            }
            return Err(io::Error::other(format!("{primary}{detail}")));
        }
        (Err(err), _) | (_, Err(err)) => return Err(err),
    };
    // Preserve summary.json as the final completion marker for existing readers.
    save(out.join("summary.json"), &summary)?;
    Ok((summary, ok))
}

fn run_suite(
    base: &Path,
    suite: &Suite,
    out: &Path,
    origins: &[crate::provenance::Origin],
    journal: &mut Journal,
    retained: Option<Layer<'_>>,
) -> io::Result<(Value, bool)> {
    let total = suite.count * suite.cases.len();
    let started = Instant::now();
    let mut results = Vec::new();
    let mut ok = true;
    for first in (0..total).step_by(suite.parallel) {
        uninterrupted()?;
        let pending = thread::scope(|scope| {
            let mut workers = Vec::new();
            for i in first..total.min(first + suite.parallel) {
                let id = format!("{:04}", i + 1);
                let case = &suite.cases[i % suite.cases.len()];
                let dir = out.join(&id);
                let worker = move || -> io::Result<_> {
                    if retained.is_some() {
                        fs::DirBuilder::new().mode(0o700).create(&dir)?
                    } else {
                        fs::create_dir(&dir)?
                    };
                    let start = started.elapsed().as_micros();
                    if let Some(layer) = retained.filter(|layer| layer.extra) {
                        uninterrupted()?;
                        managed::reserve(layer.layer)?;
                    }
                    let trial = launch(base, &dir, case, None, retained)?;
                    Ok((trial, dir, id, i, start, started.elapsed().as_micros()))
                };
                workers.push(thread::Builder::new().spawn_scoped(scope, worker));
            }
            workers
                .into_iter()
                .map(|w| {
                    w?.join()
                        .map_err(|_| io::Error::other("trial worker panic"))?
                })
                .collect::<Vec<_>>()
        });
        let failed = pending.iter().any(|item| match item {
            Ok((trial, ..)) => trial.failed(),
            Err(_) => true,
        });
        let sweep = sweep(failed);
        // Finish every owned branch even if a peer failed or could not start.
        let mut batch = Vec::new();
        for item in pending {
            batch.push(item.and_then(|(trial, dir, id, i, start, end)| {
                let case = &suite.cases[i % suite.cases.len()];
                let matched = finish(trial, &dir, case, None, &sweep, Some(journal), retained)?;
                let sampled =
                    case.monitor && !(case.audit && load(&dir)?["audit"]["outcome"] != "verified");
                let trial = Trial {
                    id,
                    matched,
                    origin: Some(origins[i % suite.cases.len()].clone()),
                    samples_sha256: sampled
                        .then(|| digest(&dir.join("samples.json")))
                        .transpose()?,
                    audit_sha256: case
                        .audit
                        .then(|| digest(&dir.join("audit.json")))
                        .transpose()?,
                };
                Ok(TimedTrial {
                    trial,
                    start_us: start,
                    end_us: end,
                })
            }));
        }
        let batch = batch.into_iter().collect::<io::Result<Vec<_>>>()?;
        if !retained.is_some_and(|r| r.extra) {
            uninterrupted()?;
        }
        ok &= batch.iter().all(|row| row.trial.matched);
        results.extend(batch);
    }
    let summary = json!({"format_version":super::FORMAT_VERSION,"case_count":suite.cases.len(),"matched":ok,"trials":results});
    Ok((summary, ok))
}

pub fn cli(args: &[String]) -> io::Result<u8> {
    match args {
        [op, base, spec, out] if op == "test" => test(&fs::canonicalize(base)?, spec, out),
        [op, report, a, b] if op == "diff" => {
            let left = load(&report_dir(report, a)?)?;
            let right = load(&report_dir(report, b)?)?;
            let diff = json!({"equal":left==right,"left":left,"right":right});
            println!("{diff}");
            Ok(0)
        }
        [op, base, report, id, out] if op == "replay" => {
            let from = report_dir(report, id)?;
            crate::compare::validate_recording(Path::new(report), id)?;
            let case: Case = serde_json::from_reader(File::open(from.join("case.json"))?)?;
            case.validate()?;
            if case.record.is_none()
                || load(&from)?["trace_sha256"] != digest(&from.join("trace.json"))?
            {
                return Err(invalid("missing or changed recording"));
            }
            let base = fs::canonicalize(base)?;
            defer_signals()?;
            supervise::prepare()?;
            let dest = new_report(&base, out)?;
            let pending = launch(&base, &dest, &case, Some(&from), None)?;
            let sweep = sweep(pending.failed());
            let matched = finish(pending, &dest, &case, Some(&from), &sweep, None, None)?;
            uninterrupted()?;
            println!("{}", load(&dest)?);
            Ok(u8::from(!matched))
        }
        _ => Err(invalid(USAGE)),
    }
}
