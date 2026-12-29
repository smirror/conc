use crate::Run;
use serde::Serialize;
use std::{
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

#[derive(Serialize)]
struct Observation {
    property: String,
    requested: String,
    observed: Option<String>,
    source: String,
    status: &'static str,
}

impl Observation {
    fn new(key: &str, requested: &str, result: io::Result<(String, PathBuf)>) -> Self {
        let (observed, source, status) = match result {
            Ok((value, source)) => {
                let status = if value == requested {
                    "match"
                } else {
                    "different"
                };
                (Some(value), source.display().to_string(), status)
            }
            Err(e) => (None, e.to_string(), "unknown"),
        };
        Self {
            property: key.into(),
            requested: requested.into(),
            observed,
            source,
            status,
        }
    }
}

fn read(file: &Path) -> io::Result<String> {
    fs::read_to_string(file).map_err(|e| io::Error::other(format!("{}: {e}", file.display())))
}

fn cgroup(proc: &Path) -> io::Result<PathBuf> {
    let contents = read(&proc.join("cgroup"))?;
    let relative = contents
        .lines()
        .find_map(|line| line.strip_prefix("0::/"))
        .ok_or_else(|| io::Error::other("no cgroup v2 entry"))?;
    let path = Path::new(relative);
    if path
        .components()
        .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return Err(io::Error::other("cgroup is outside visible hierarchy"));
    }
    Ok(Path::new("/sys/fs/cgroup").join(path))
}

// Express CPU quotas in microseconds per 100ms so limits with different
// periods are comparable. These are ceilings, not reserved resources.
pub(super) fn ceiling(group: &Path, root: &Path, key: &str) -> io::Result<(String, PathBuf)> {
    let mut best = None;
    let mut source = group.join(key);
    for dir in group.ancestors().take_while(|p| p.starts_with(root)) {
        let file = dir.join(key);
        // Only the real hierarchy root normally lacks control files. A
        // delegated subtree presented as the mount root can itself be capped.
        let raw = match fs::read_to_string(&file) {
            Err(e) if dir == root && e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(io::Error::other(format!("{}: {e}", file.display()))),
            Ok(raw) => raw,
        };
        let mut words = raw.split_whitespace();
        let invalid = || io::Error::other(format!("invalid limit: {}", file.display()));
        let first = words.next().ok_or_else(invalid)?;
        if first == "max" {
            continue;
        }
        let value = u128::from(first.parse::<u64>().map_err(|_| invalid())?);
        let period = if key == "cpu.max" {
            words
                .next()
                .and_then(|w| w.parse::<u64>().ok())
                .filter(|v| *v != 0)
                .map(u128::from)
                .ok_or_else(invalid)?
        } else {
            1
        };
        // Compare first, normalize last. Both cross-products fit in u128.
        if best.is_none_or(|(v, p)| value * p < v * period) {
            best = Some((value, period));
            source = file;
        }
    }
    let effective = best.map_or_else(
        || "max".into(),
        |(n, p)| {
            let scaled = if key == "cpu.max" { n * 100_000 } else { n };
            if scaled.is_multiple_of(p) {
                (scaled / p).to_string()
            } else {
                format!("{scaled}/{p}")
            }
        },
    );
    Ok((effective, source))
}

mod constraints;

fn observe(
    request: &Run,
    pid: u32,
    receipt: Option<&super::access::Receipt>,
    timeout: Option<std::time::Duration>,
) -> Vec<Observation> {
    let proc = PathBuf::from(format!("/proc/{pid}"));
    let mut rows = Vec::new();
    let mut namespaces = vec!["pid", "uts", "mnt", "ipc"];
    if request.config.service.is_some() || request.config.access.is_some() {
        namespaces.push("net");
    }
    if request.config.access.as_ref().is_some_and(|p| p.rootless) {
        namespaces.push("user");
    }
    for ns in namespaces {
        let target = proc.join("ns").join(ns);
        let result = (|| {
            let distinct =
                fs::read_link(&target)? != fs::read_link(Path::new("/proc/self/ns").join(ns))?;
            Ok((if distinct { "isolated" } else { "shared" }.into(), target))
        })();
        rows.push(Observation::new(ns, "isolated", result));
    }
    let result = (|| {
        let target = proc.join("root");
        let a = fs::metadata(&target)?;
        let b = fs::metadata(&request.rootfs)?;
        let same = (a.dev(), a.ino()) == (b.dev(), b.ino());
        Ok((if same { "selected" } else { "other" }.into(), target))
    })();
    rows.push(Observation::new("rootfs", "selected", result));
    let result = (|| {
        let file = proc.join("mountinfo");
        let has_proc = read(&file)?.lines().any(|line| {
            line.split_whitespace().nth(4) == Some("/proc") && line.contains(" - proc ")
        });
        Ok((has_proc.to_string(), file))
    })();
    rows.push(Observation::new("procfs", "true", result));
    if let Some(parent) = &request.config.limits.parent {
        let result = cgroup(&proc).and_then(|path| {
            let actual = path
                .parent()
                .ok_or_else(|| io::Error::other("no cgroup parent"))?;
            Ok((actual.display().to_string(), proc.join("cgroup")))
        });
        rows.push(Observation::new(
            "cgroup.parent",
            &parent.display().to_string(),
            result,
        ));
    }
    for (key, n) in request.config.limits.controls() {
        let result =
            cgroup(&proc).and_then(|path| ceiling(&path, Path::new("/sys/fs/cgroup"), key));
        rows.push(Observation::new(key, &n.to_string(), result));
    }
    constraints::append(&mut rows, &request.config, &proc, receipt, timeout);
    if request.config.access.is_some() {
        for (key, value) in [
            ("NoNewPrivs", "1"),
            ("Seccomp", "2"),
            ("CapBnd", "0000000000000000"),
            ("CapEff", "0000000000000000"),
            ("CapPrm", "0000000000000000"),
            ("CapInh", "0000000000000000"),
            ("CapAmb", "0000000000000000"),
        ] {
            let result = (|| {
                let file = proc.join("status");
                let status = read(&file)?;
                let raw = status
                    .lines()
                    .find_map(|s| s.strip_prefix(&format!("{key}:")))
                    .ok_or_else(|| io::Error::other(format!("missing {key}")))?;
                Ok((raw.trim().to_owned(), file))
            })();
            rows.push(Observation::new(key, value, result));
        }
    }
    rows
}

pub(super) fn audit(
    request: &Run,
    pid: u32,
    path: &Path,
    receipt: Option<&super::access::Receipt>,
    timeout: Option<std::time::Duration>,
) -> io::Result<fs::File> {
    let rows = observe(request, pid, receipt, timeout);
    let verified = rows.iter().all(|r| r.status == "match");
    let mut report = serde_json::json!({"verified":verified,"host_pid":pid,"checks":rows});
    if let Some(delay) = receipt
        .filter(|r| r.probe_error.is_none())
        .and_then(|r| r.http_delay.as_ref())
    {
        report["http_delay"] = serde_json::to_value(delay)?;
    }
    if let Some(bytes) = request.config.scratch_bytes {
        report["scratch_request"] = bytes.into();
    }
    let file = fs::File::create_new(path)?;
    serde_json::to_writer(&file, &report)?;
    if !verified {
        return Err(io::Error::other(format!(
            "trial verification failed: {report}"
        )));
    }
    Ok(file)
}

pub(crate) fn verify(request: &Run, pid: u32, json: bool) -> io::Result<u8> {
    let rows = observe(request, pid, None, None);
    let ok = rows.iter().all(|r| r.status == "match");
    if json {
        println!("{}", serde_json::to_string(&rows)?);
    } else {
        for row in rows {
            println!(
                "{}: {} requested={} observed={} source={}",
                row.property,
                row.status,
                row.requested,
                row.observed.as_deref().unwrap_or("?"),
                row.source
            );
        }
    }
    Ok(u8::from(!ok))
}
