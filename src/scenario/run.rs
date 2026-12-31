//! Each trial gets a fresh OverlayFS view. Never run the namespace supervisor
//! in this (possibly multithreaded) coordinator: it changes cwd and signals.
use super::{checks, invalid, Case, Suite};
use crate::artifact::digest;
use crate::trials::{branch, defer_signals, uninterrupted};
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

const USAGE: &str = "tera scenario check SPEC | test BASE SPEC NEW_REPORT | diff REPORT ID ID | compare [--regressions-only] BEFORE AFTER | replay BASE REPORT ID NEW_REPORT";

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
    Ok(serde_json::to_writer(File::create_new(path)?, v)?)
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
fn trial(base: &Path, dir: &Path, case: &Case, replay: Option<&Path>) -> io::Result<bool> {
    save(dir.join("case.json"), case)?;
    save(dir.join("config.json"), &case.config)?;
    let work = dir.join(".branch");
    branch("create", &[base, &work])?;
    let result = execute(&work, dir, case, replay);
    let cleanup = crate::branch::cli(vec!["discard".into(), work.into()]);
    let mut report = match result {
        Ok(report) => report,
        Err(err) => json!({"trial_error":err.to_string()}),
    };
    if report.get("inspection_error").is_some()
        || report.get("trial_error").is_some()
        || cleanup.is_err()
    {
        report["matched"] = false.into();
        report["cleanup_ok"] = cleanup.is_ok().into();
        let mut message = report["inspection_error"]
            .as_str()
            .or_else(|| report["trial_error"].as_str())
            .unwrap_or("trial completed")
            .to_owned();
        if let Err(err) = cleanup {
            report["cleanup_error"] = err.to_string().into();
            message.push_str(&format!("; branch discard: {err}"));
        } else {
            message.push_str("; branch discarded");
        }
        if let Err(err) = save(dir.join("result.json"), &report) {
            message.push_str(&format!("; saving result: {err}"));
        }
        return Err(io::Error::other(message));
    }
    save(dir.join("result.json"), &report)?;
    Ok(report["matched"] == true)
}

fn inspect(work: &Path, report: &mut Value) -> io::Result<()> {
    // Capture the diff diagnostic for the trial, not just the coordinator's stderr.
    let output = Command::new("/proc/self/exe")
        .args(["branch", "diff"])
        .arg(work)
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "branch diff failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    let changes: Value = serde_json::from_slice(&output.stdout)?;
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

fn execute(work: &Path, dir: &Path, case: &Case, replay: Option<&Path>) -> io::Result<Value> {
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
    let status = cmd
        .stdin(Stdio::null())
        .stdout(File::create_new(&stdout)?)
        .stderr(File::create_new(&stderr)?)
        .status()?;
    let code = status
        .code()
        .ok_or_else(|| io::Error::other("supervisor killed"))?;
    let mut matched = code == i32::from(case.expect.exit);
    let mut report =
        json!({"exit":code,"stdout_sha256":digest(&stdout)?,"stderr_sha256":digest(&stderr)?});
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
    if mode == "run" {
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
            report["trial_error"] =
                format!("execution not confirmed (supervisor exit {code})").into();
            return Ok(report);
        };
        let evidence: Value = serde_json::from_reader(file)?;
        if let Some(effect) = case.termination {
            matched &= effect.fired(&evidence, code as u8)?;
            report["termination"] = evidence;
        }
        if matches!(code, 125..=127) {
            report["executed"] = true.into();
        }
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
    } else if let Some(want) = &case.expect.stdout {
        matched &= fs::read(&stdout)? == want.as_bytes();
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

fn test(base: &Path, spec: &str, out: &str) -> io::Result<u8> {
    let suite = Suite::load(spec)?;
    let total = suite.count * suite.cases.len();
    let origins =
        crate::provenance::origins(base, suite.cases.iter().map(|c| c.command[0].as_str()))?;
    defer_signals()?;
    let out = new_report(base, out)?;
    let started = Instant::now();
    let mut results = Vec::new();
    let mut ok = true;
    for first in (0..total).step_by(suite.parallel) {
        uninterrupted()?;
        let batch = thread::scope(|scope| -> io::Result<Vec<_>> {
            let mut workers = Vec::new();
            for i in first..total.min(first + suite.parallel) {
                let id = format!("{:04}", i + 1);
                let case = &suite.cases[i % suite.cases.len()];
                let origin = &origins[i % suite.cases.len()];
                let dir = out.join(&id);
                let worker = move || -> io::Result<_> {
                    fs::create_dir(&dir)?;
                    let start = started.elapsed().as_micros();
                    let matched = trial(base, &dir, case, None)?;
                    let mut row = json!({"id":id,"matched":matched,"start_us":start,"end_us":started.elapsed().as_micros()});
                    row["origin"] = json!(origin);
                    if case.monitor
                        && !(case.audit && load(&dir)?["audit"]["outcome"] != "verified")
                    {
                        row["samples_sha256"] = digest(&dir.join("samples.json"))?.into();
                    }
                    if case.audit {
                        row["audit_sha256"] = digest(&dir.join("audit.json"))?.into();
                    }
                    Ok(row)
                };
                workers.push(thread::Builder::new().spawn_scoped(scope, worker)?);
            }
            workers
                .into_iter()
                .map(|w| {
                    w.join()
                        .map_err(|_| io::Error::other("trial worker panic"))?
                })
                .collect()
        })?;
        uninterrupted()?;
        ok &= batch.iter().all(|r| r["matched"] == true);
        results.extend(batch);
    }
    let summary = json!({"format_version":super::FORMAT_VERSION,"case_count":suite.cases.len(),"matched":ok,"trials":results});
    save(out.join("summary.json"), &summary)?;
    println!("{summary}");
    Ok(u8::from(!ok))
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
            let dest = new_report(&base, out)?;
            let matched = trial(&base, &dest, &case, Some(&from))?;
            uninterrupted()?;
            println!("{}", load(&dest)?);
            Ok(u8::from(!matched))
        }
        _ => Err(invalid(USAGE)),
    }
}
