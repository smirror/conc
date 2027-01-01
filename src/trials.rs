//! M7: fixed, trusted save fixtures, not a general-purpose agent runner.
use crate::{
    plan::{Access, Config, Limits},
    replay, Run,
};
use serde_json::{json, Value};
use std::{
    ffi::OsString,
    fs, io,
    os::unix::fs::{chown, DirBuilderExt, MetadataExt, PermissionsExt},
    path::Path,
    time::Instant,
};

const USAGE: &str = "Usage: terra trials BASE REPORT_DIR";
const SLEEP_TIMEOUT_MS: u32 = 1000;
const SIGNALS: [i32; 4] = [libc::SIGHUP, libc::SIGINT, libc::SIGQUIT, libc::SIGTERM];

pub fn cli(args: Vec<OsString>) -> io::Result<u8> {
    let [base, out] = args.as_slice() else {
        if matches!(args.as_slice(), [flag] if flag == "--help" || flag == "-h") {
            println!("{}", include_str!("../docs/trials.md"));
            return Ok(0);
        }
        return Err(io::Error::new(io::ErrorKind::InvalidInput, USAGE));
    };
    let base = fs::canonicalize(base)?;
    let out = Path::new(out);
    let name = out.file_name().ok_or_else(|| io::Error::other(USAGE))?;
    let parent = out.parent().unwrap();
    let parent = if parent == Path::new("") {
        Path::new(".")
    } else {
        parent
    };
    let out = parent.canonicalize()?.join(name);
    if out.starts_with(&base) {
        return Err(io::Error::other("use a new report directory outside BASE"));
    }

    defer_signals()?;
    fs::DirBuilder::new().mode(0o700).create(&out)?;
    let result = suite(&base, &out).and_then(|_| uninterrupted());
    // Never recursively delete a possibly mounted workspace if discard failed.
    if result.is_err() && !out.join(".work").try_exists()? {
        fs::remove_dir_all(&out)?;
    }
    result.map(|_| 0)
}

pub(super) fn defer_signals() -> io::Result<()> {
    // SAFETY: the single-threaded CLI initializes the set before blocking.
    // Defer shutdown until the bounded supervisor reaps its child and we
    // discard the mount. The runtime unblocks signals before workload exec.
    unsafe {
        let mut mask = std::mem::zeroed();
        libc::sigemptyset(&mut mask);
        for signal in SIGNALS {
            libc::sigaddset(&mut mask, signal);
        }
        if libc::sigprocmask(libc::SIG_BLOCK, &mask, std::ptr::null_mut()) == -1 {
            return Err(io::Error::last_os_error());
        }
        // Background jobs may inherit ignored INT/QUIT. Reset dispositions
        // while blocked, before starting any coordinator worker threads.
        for signal in SIGNALS {
            if libc::signal(signal, libc::SIG_DFL) == libc::SIG_ERR {
                return Err(io::Error::last_os_error());
            }
        }
    }
    Ok(())
}

pub(super) fn uninterrupted() -> io::Result<()> {
    // SAFETY: sigpending initializes the set before it is read.
    unsafe {
        let mut pending = std::mem::zeroed();
        if libc::sigpending(&mut pending) == -1 {
            return Err(io::Error::last_os_error());
        }
        if SIGNALS.iter().any(|&s| libc::sigismember(&pending, s) == 1) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "trials interrupted",
            ));
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
enum Task {
    Save,
    Fail,
    Replay,
    Sleep,
}

fn finish_trial<T>(result: io::Result<T>, work: &Path) -> io::Result<T> {
    if replay::cancel::unreaped(&result) {
        return result;
    }
    // Discard has no output and must not depend on spawning another process.
    replay::cancel::finish(
        result,
        crate::branch::cli(vec!["discard".into(), work.into()]).map(|_| ()),
    )
}

#[test]
fn retain_work_when_trial_reaping_fails() -> io::Result<()> {
    let work = std::env::temp_dir().join(format!("tera-unreaped-{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&work)?;
    // A discard attempt on this unmarked workspace would add a cleanup error.
    for recovered in [false, true] {
        let cleanup = if recovered {
            Ok(())
        } else {
            Err(io::Error::other("reap deadline exceeded"))
        };
        let err =
            replay::cancel::supervisor_failure(io::Error::other("supervisor stopped"), cleanup);
        let result = finish_trial::<()>(Err(err), &work);
        assert_eq!(replay::cancel::unreaped(&result), !recovered);
        let diagnostic = result.unwrap_err().to_string();
        assert!(diagnostic.contains("supervisor stopped"));
        assert_eq!(diagnostic.contains("; cleanup:"), recovered);
        assert_eq!(diagnostic.contains("workspace retained"), !recovered);
        assert!(work.is_dir());
    }
    fs::remove_dir(work)
}

fn suite(base: &Path, out: &Path) -> io::Result<()> {
    let trial = |task| {
        uninterrupted()?;
        let work = out.join(".work");
        crate::branch::create_overlay(base, &work)?;
        finish_trial(run(task, &work, out), &work)
    };
    let mut failure = trial(Task::Fail)?;
    failure["replay"] = trial(Task::Replay)?;
    let timeout = trial(Task::Sleep)?;
    let success = trial(Task::Save)?;
    for (name, report) in [
        ("success", success),
        ("failure", failure),
        ("timeout", timeout),
    ] {
        fs::write(
            out.join(format!("{name}.json")),
            serde_json::to_vec(&report)?,
        )?;
    }
    Ok(())
}

fn config(sleep: bool) -> Config {
    let mut access = Access {
        execute: vec!["/bin".into()],
        ..Access::default()
    };
    if !sleep {
        access.execute.push("/lib".into());
        access.write.push("/data".into());
    }
    Config {
        limits: Limits {
            cpu_quota_us: Some(50_000),
            memory_bytes: Some(64 * 1024 * 1024),
            pids: Some(8),
            ..Limits::default()
        },
        timeout_ms: Some(if sleep { SLEEP_TIMEOUT_MS } else { 5000 }),
        access: Some(access),
        ..Config::default()
    }
}

fn verified_result(
    verification: &Value,
    code: u8,
    expected: u8,
    sleep: bool,
    elapsed_ms: u128,
) -> bool {
    verification["verified"] == true
        && code == expected
        && (!sleep || elapsed_ms >= u128::from(SLEEP_TIMEOUT_MS))
}

fn run(task: Task, work: &Path, out: &Path) -> io::Result<Value> {
    let root = work.join("merged");
    let data = root.join("data");
    let meta = fs::symlink_metadata(&data)?;
    if !meta.is_dir() {
        return Err(io::Error::other("expected a real /data directory"));
    }
    let sleep = task == Task::Sleep;
    let config = config(sleep);
    let audit = out.join(".audit.json");
    let request = Run {
        rootfs: root,
        command: if sleep { "/bin/busybox" } else { "/bin/save" }.into(),
        args: if sleep {
            vec!["sleep".into(), "30".into()]
        } else {
            vec![]
        },
        config: config.clone(),
        audit: Some(audit.clone()),
        ..Run::default()
    };
    // ISO copies may retain a foreign uid or read-only mode. After losing
    // capabilities the fixture runs as uid 0 without a DAC override.
    if !sleep {
        chown(&data, Some(0), None)?;
        fs::set_permissions(&data, fs::Permissions::from_mode(0o700))?;
    }
    let (outcome, expected, trace) = match task {
        Task::Save => ("success", 0, Some("success.trace.json")),
        Task::Fail | Task::Replay => ("test_failed", 28, Some("failure.trace.json")),
        Task::Sleep => ("timeout", 124, None),
    };
    let start = Instant::now();
    let code = match trace {
        None => crate::execute(request)?,
        Some(file) if task == Task::Replay => replay::replay(request, &out.join(file))?,
        Some(file) => replay::record(
            request,
            &out.join(file),
            1700000000,
            42,
            (task == Task::Fail).then_some(2),
        )?,
    };
    let elapsed_ms = start.elapsed().as_millis();
    uninterrupted()?;
    if !sleep {
        // Compare the application's changes, not the temporary write grant.
        chown(&data, Some(meta.uid()), None)?;
        fs::set_permissions(&data, meta.permissions())?;
    }
    let verification: Value = serde_json::from_slice(&fs::read(&audit)?)?;
    fs::remove_file(audit)?;
    if !verified_result(&verification, code, expected, sleep, elapsed_ms) {
        return Err(io::Error::other(format!(
            "unverified or unexpected {outcome} result (exit {code})"
        )));
    }
    let diff = crate::branch::changes(work)?;
    let want = match task {
        Task::Save => json!({"data/attempt":"added", "data/value":"modified"}),
        Task::Fail | Task::Replay => json!({"data/attempt":"added"}),
        Task::Sleep => json!({}),
    };
    if diff != want {
        return Err(io::Error::other(format!(
            "unexpected {outcome} diff: {diff}"
        )));
    }
    let mut report = json!({
        "outcome": outcome, "code": code, "elapsed_ms": elapsed_ms,
        "diff": diff, "trace": trace, "config": config, "verification": verification,
    });
    if task == Task::Replay {
        // replay returns 4 on the first mismatch, not the recorded exit 28.
        report["matched"] = json!(true);
    }
    if task == Task::Save {
        let value = data.join("value");
        if !fs::symlink_metadata(&value)?.is_file() {
            return Err(io::Error::other("expected a regular /data/value"));
        }
        let bytes = fs::read(value)?;
        if bytes != b"saved 1700000000 sample=2a\n" {
            return Err(io::Error::other("unexpected save contents"));
        }
        fs::create_dir_all(out.join("review/data"))?;
        fs::write(out.join("review/data/value"), bytes)?;
        report["review"] = json!("review/data/value");
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeout_exit_requires_the_full_sleep_budget() {
        let audit = json!({"verified": true});
        let limit = u128::from(SLEEP_TIMEOUT_MS);
        assert!(!verified_result(&audit, 124, 124, true, limit - 1));
        assert!(verified_result(&audit, 124, 124, true, limit));
        assert!(!verified_result(&audit, 125, 124, true, limit + 1));
    }

    #[test]
    fn expected_failure_requires_positive_audit_and_matching_exit() {
        let audit = json!({"verified": true});
        assert!(verified_result(&audit, 28, 28, false, 0));
        assert!(!verified_result(&audit, 4, 28, false, 0));
        for bad in [
            json!({}),
            json!({"verified": false}),
            json!({"verified": "true"}),
        ] {
            assert!(!verified_result(&bad, 28, 28, false, 0));
        }
    }
}
