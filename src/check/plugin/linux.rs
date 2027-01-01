use crate::{
    artifact, audit, children,
    plan::{Access, Config, Limits},
    trials,
};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{self, Read, Write},
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, PermissionsExt},
        process::CommandExt,
    },
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const OUTPUT: u64 = 16 * 1024;
const TIMEOUT_MS: u32 = 1500;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Spec {
    version: u16,
    program: String,
    sha256: String,
    // Only for a pinned script with a separately pinned sibling `busybox`.
    #[serde(default, deserialize_with = "optional_pin")]
    busybox_sha256: Option<String>,
}

// Absence selects a static executable. An explicit null or empty pin is invalid.
fn optional_pin<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Verdict {
    version: u16,
    run_id: String,
    status: String,
    evidence: Vec<u64>,
}

fn invalid() -> io::Error {
    io::Error::other("checker rejected")
}

fn object<T: DeserializeOwned>(file: File) -> io::Result<T> {
    let mut buf = Vec::new();
    file.take(OUTPUT + 1).read_to_end(&mut buf)?;
    // Derived structs also accept positional arrays. Require named fields
    // and deserialize directly, so duplicate names cannot be overwritten.
    if buf.len() as u64 > OUTPUT || buf.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return Err(invalid());
    }
    Ok(serde_json::from_slice(&buf)?)
}

fn trusted(path: &Path, report: &Path) -> io::Result<File> {
    if path.starts_with(report) {
        return Err(invalid());
    }
    crate::trusted::file(path)
}

// Copy from the checked descriptor and verify the actual private copy. No
// host directory, dynamic loader or report-controlled file is mounted.
fn stage(source: &Path, report: &Path, dest: &Path, hash: &str, header: &[u8]) -> io::Result<()> {
    let file = trusted(source, report)?;
    if !artifact::valid_digest(hash) || file.metadata()?.mode() & 0o100 == 0 {
        return Err(invalid());
    }
    const MAX: u64 = 32 << 20;
    if io::copy(&mut file.take(MAX + 1), &mut File::create_new(dest)?)? > MAX
        || artifact::digest(dest)? != hash
    {
        return Err(invalid());
    }
    let mut magic = vec![0; header.len()];
    File::open(dest)?.read_exact(&mut magic)?;
    if magic != header {
        return Err(invalid());
    }
    fs::set_permissions(dest, fs::Permissions::from_mode(0o500))
}

fn execute(dir: &Path, parent: &Path) -> io::Result<()> {
    let config = Config {
        timeout_ms: Some(TIMEOUT_MS),
        limits: Limits {
            parent: Some(parent.into()),
            cpu_quota_us: Some(50000),
            memory_bytes: Some(64 << 20),
            pids: Some(8),
        },
        access: Some(Access {
            execute: vec!["/bin".into()],
            ..Access::default()
        }),
        ..Config::default()
    };
    fs::write(dir.join("config"), serde_json::to_vec(&config)?)?;
    let mut cmd = Command::new("/proc/self/exe");
    cmd.env_clear()
        .arg("run")
        .arg(dir.join("root"))
        .arg("--config")
        .arg(dir.join("config"))
        .arg("--audit")
        .arg(dir.join("audit.json"))
        .arg("--observe")
        .arg(dir.join("stop"))
        .args(["--", "/bin/checker"])
        .stdin(File::open(dir.join("input"))?)
        .stdout(File::create_new(dir.join("output"))?)
        .stderr(Stdio::null());
    // SAFETY: only async-signal-safe setrlimit and errno access after fork.
    // Leave one sentinel byte so a truncated response cannot be accepted.
    unsafe {
        cmd.pre_exec(|| {
            let limit = libc::rlimit {
                rlim_cur: OUTPUT + 1,
                rlim_max: OUTPUT + 1,
            };
            if libc::setrlimit(libc::RLIMIT_FSIZE, &limit) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    trials::uninterrupted()?;
    let mut child = cmd.spawn()?;
    let end = Instant::now() + Duration::from_millis(u64::from(TIMEOUT_MS) + 2000);
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= end {
            return Err(invalid());
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    if !status.success()
        || !fs::read_to_string(children::CHILDREN)?.trim().is_empty()
        || audit::snapshot(dir, &config)?["outcome"] != "verified"
    {
        return Err(invalid());
    }
    let stop: Value = artifact::read_json(&dir.join("stop"))?;
    if stop != json!({"signal":null,"timed_out":false,"injected":false,"oom_kill":0}) {
        return Err(invalid());
    }
    Ok(())
}

fn check(dir: &Path, parent: &Path, spec: Spec, report: &Path, view: &Value) -> io::Result<Value> {
    let run_id = view["run_id"].as_str().ok_or_else(invalid)?;
    let mut ids = BTreeSet::new();
    let mut events = Vec::new();
    for row in view["events"].as_array().ok_or_else(invalid)? {
        let seq = row["seq"].as_u64().ok_or_else(invalid)?;
        ids.insert(seq);
        events.push(json!({"seq":seq,"trial_id":row["trial_id"],"stage":row["stage"],"outcome":row["outcome"]}));
    }
    let input =
        json!({"version":spec.version,"run_id":run_id,"complete":view["complete"],"events":events});
    fs::write(dir.join("input"), format!("{input}\n"))?;
    let bin = dir.join("root/bin");
    fs::create_dir_all(&bin)?;
    fs::create_dir(dir.join("root/proc"))?;
    let source = Path::new(&spec.program);
    let checker = bin.join("checker");
    if let Some(hash) = spec.busybox_sha256 {
        stage(
            source,
            report,
            &checker,
            &spec.sha256,
            b"#!/bin/busybox sh\n",
        )?;
        stage(
            &source.with_file_name("busybox"),
            report,
            &bin.join("busybox"),
            &hash,
            b"\x7fELF",
        )?;
    } else {
        stage(source, report, &checker, &spec.sha256, b"\x7fELF")?;
    }
    File::options()
        .write(true)
        .open(parent.join("cgroup.subtree_control"))?
        .write_all(b"+cpu +memory +pids")?;
    execute(dir, parent)?;
    let v: Verdict = object(File::open(dir.join("output"))?)?;
    if v.version != spec.version
        || v.run_id != run_id
        || !matches!(v.status.as_str(), "PASS" | "FAIL" | "UNKNOWN")
        || v.evidence.is_empty()
        || v.evidence.len() > 256
        || !v.evidence.iter().all(|n| ids.remove(n))
    {
        return Err(invalid());
    }
    Ok(json!({"version":v.version,"status":v.status,"evidence":v.evidence}))
}

// A failed reap must not suppress attempts to remove every owned leaf.
// Retry transient teardown failures once; never follow a link or recurse
// into a foreign subtree. A failed first pass still invalidates the verdict.
fn recover(
    parent: &Path,
    mut reap: impl FnMut() -> io::Result<()>,
    mut remove: impl FnMut(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let mut failed = false;
    let mut removed = false;
    for _ in 0..2 {
        let reaped = reap().is_ok();
        if !removed {
            if let Ok(entries) = fs::read_dir(parent) {
                for leaf in entries.flatten() {
                    if leaf.file_type().is_ok_and(|kind| kind.is_dir())
                        && remove(&leaf.path()).is_err()
                    {
                        failed = true;
                    }
                }
            }
            removed = remove(parent).is_ok();
        }
        if reaped && removed {
            break;
        }
        failed = true;
    }
    if failed {
        Err(invalid())
    } else {
        Ok(())
    }
}

#[test]
fn partial_recovery_still_sweeps_all_leaves() -> io::Result<()> {
    let parent = std::env::temp_dir().join(format!("tera-cleanup-{}", std::process::id()));
    fs::create_dir(&parent)?;
    fs::create_dir(parent.join("one"))?;
    fs::create_dir(parent.join("two"))?;
    let mut reaps = 0;
    let mut removals = 0;
    let result = recover(
        &parent,
        || {
            reaps += 1;
            if reaps == 1 {
                Err(invalid())
            } else {
                Ok(())
            }
        },
        |path| {
            removals += 1;
            if removals == 1 {
                Err(invalid())
            } else {
                fs::remove_dir(path)
            }
        },
    );
    assert!(result.is_err());
    assert_eq!(reaps, 2);
    assert!(!parent.try_exists()?);
    Ok(())
}

pub(super) fn run(path: &Path, report: &Path, view: &Value) -> io::Result<Value> {
    let report = report.canonicalize()?;
    let spec: Spec = object(trusted(path, &report)?)?;
    let tmp = Path::new("/tmp");
    let cgroups = Path::new("/sys/fs/cgroup");
    if spec.version == 0
        || tmp.canonicalize()?.starts_with(&report)
        || cgroups.canonicalize()?.starts_with(&report)
    {
        return Err(invalid());
    }
    crate::trusted::directory(tmp)?;
    if !fs::read_to_string(children::CHILDREN)?.trim().is_empty() {
        return Err(invalid());
    }
    trials::defer_signals()?;
    // SAFETY: the single-threaded coordinator owns just this one supervisor.
    if unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut nonce = [0; 16];
    File::open("/dev/urandom")?.read_exact(&mut nonce)?;
    let name = format!("tera-check-{}", artifact::hex(&nonce));
    let dir = tmp.join(&name);
    let parent = cgroups.join(&name);
    fs::DirBuilder::new().mode(0o700).create(&dir)?;
    let mut cleanup_failed = false;
    let result = (|| {
        fs::create_dir(&parent)?;
        let result = check(&dir, &parent, spec, &report, view);
        cleanup_failed = recover(
            &parent,
            || children::terminate(Instant::now() + Duration::from_secs(1), |_| {}),
            |path| fs::remove_dir(path),
        )
        .is_err();
        trials::uninterrupted()?;
        result
    })();
    if fs::remove_dir_all(dir).is_err() || cleanup_failed {
        // Only a generated, non-path handle is exposed, never a diagnostic.
        return Ok(json!({"status":"ERROR", "recovery_unconfirmed":name}));
    }
    result
}
