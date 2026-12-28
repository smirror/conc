//! Each trial gets a fresh OverlayFS view. Never run the namespace supervisor
//! in this (possibly multithreaded) coordinator: it changes cwd and signals.
use crate::{
    plan::Config,
    replay::Scenario,
    trials::{branch, defer_signals, uninterrupted},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::Instant,
};

mod checks;

const USAGE: &str = "tera scenario test BASE SPEC NEW_REPORT | diff REPORT ID ID | replay BASE REPORT ID NEW_REPORT";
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
impl Case {
    fn validate(&self) -> io::Result<()> {
        self.config.clone().validated()?;
        if let Some(changes) = &self.expect.changes {
            checks::validate(changes)?;
        }
        if !self
            .command
            .first()
            .is_some_and(|s| Path::new(s).is_absolute())
            || self.command.iter().any(|s| s.contains('\0'))
            || self.config.timeout_ms.is_none()
            || matches!(self.expect.exit, 125..=127)
        {
            return Err(invalid(
                "require absolute command, positive timeout_ms and non-runtime expected exit",
            ));
        }
        if self.record.is_some() {
            if self.command != ["/bin/save"]
                || self.fault.is_some_and(|f| !f.valid())
                || self.expect.stdout.is_some()
                || self.expect.fired_count.is_none()
            {
                return Err(invalid("record requires /bin/save, valid write range, fired_count and no stdout expectation"));
            }
        } else if self.fault.is_some() || self.expect.fired_count.is_some() {
            return Err(invalid("write fault and fired_count require record"));
        }
        Ok(())
    }
}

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
fn digest(path: &Path) -> io::Result<String> {
    let mut h = Sha256::new();
    io::copy(&mut File::open(path)?, &mut h)?;
    Ok(format!("{:x}", h.finalize()))
}

fn trial(base: &Path, dir: &Path, case: &Case, replay: Option<&Path>) -> io::Result<bool> {
    save(dir.join("case.json"), case)?;
    save(dir.join("config.json"), &case.config)?;
    let work = dir.join(".branch");
    branch("create", &[base, &work])?;
    let result = execute(&work, dir, case, replay);
    crate::branch::cli(vec!["discard".into(), work.into()])?;
    let report = result?;
    save(dir.join("result.json"), &report)?;
    Ok(report["matched"] == true)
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
    let changes: Value = serde_json::from_slice(&branch("diff", &[work])?)?;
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
            files.insert(name.clone(), json!({"link":fs::read_link(path)?}));
        }
    }
    let mut report = json!({"exit":code,"changes":changes,"contents":files,"stdout_sha256":digest(&stdout)?,"stderr_sha256":digest(&stderr)?});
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
    if let Some(expected) = &case.expect.changes {
        let failures = checks::compare(expected, &report)?;
        matched &= failures.is_empty();
        report["change_mismatches"] = Value::Array(failures);
    }
    report["matched"] = matched.into();
    Ok(report)
}

fn test(base: &Path, spec: &str, out: &str) -> io::Result<u8> {
    let suite: Suite =
        serde_json::from_slice(&fs::read(spec)?).map_err(|e| invalid(&e.to_string()))?;
    let total = suite.count.saturating_mul(suite.cases.len());
    if !(1..=256).contains(&total) || !(1..=16).contains(&suite.parallel) {
        return Err(invalid("need 1..256 trials, parallel 1..16"));
    }
    for case in &suite.cases {
        case.validate()?;
    }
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
                let dir = out.join(&id);
                workers.push(thread::Builder::new().spawn_scoped(scope,move ||->io::Result<_>{
                    fs::create_dir(&dir)?;
                    let start=started.elapsed().as_micros();
                    let matched=trial(base,&dir,case,None)?;
                    Ok(json!({"id":id,"matched":matched,"start_us":start,"end_us":started.elapsed().as_micros()}))
                })?);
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
    let summary = json!({"matched":ok,"trials":results});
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
