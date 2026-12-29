use super::{read, Observation};
use crate::{linux::access::Receipt, plan::Config};
use std::{
    io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    time::Duration,
};

fn scratch(proc: &Path) -> io::Result<(String, PathBuf)> {
    let info = proc.join("mountinfo");
    if !read(&info)?
        .lines()
        .any(|l| l.split_whitespace().nth(4) == Some("/scratch") && l.contains(" - tmpfs "))
    {
        return Ok(("no tmpfs".into(), info));
    }
    let path = proc.join("root/scratch");
    let name = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: the path is terminated; statvfs fills the structure on success.
    let stats = unsafe {
        crate::linux::check(
            libc::statvfs(name.as_ptr(), stats.as_mut_ptr()) as _,
            "statvfs /scratch",
        )?;
        stats.assume_init()
    };
    let bytes = u128::from(stats.f_blocks) * u128::from(stats.f_frsize);
    Ok((bytes.to_string(), path))
}

fn listeners(proc: &Path) -> io::Result<(String, PathBuf)> {
    let file = proc.join("net/tcp");
    let mut ports = Vec::new();
    for line in read(&file)?.lines().skip(1) {
        let mut cols = line.split_whitespace();
        let addr = cols
            .nth(1)
            .ok_or_else(|| io::Error::other("missing TCP endpoint"))?;
        if cols.nth(1) != Some("0A") {
            continue;
        }
        let (ip, port) = addr
            .split_once(':')
            .ok_or_else(|| io::Error::other("invalid TCP endpoint"))?;
        let port = u16::from_str_radix(port, 16).map_err(io::Error::other)?;
        let ip = if ip == "0100007F" { "127.0.0.1" } else { ip };
        ports.push(format!("{ip}:{port}"));
    }
    ports.sort();
    Ok((ports.join(","), file))
}

pub(super) fn append(
    rows: &mut Vec<Observation>,
    config: &Config,
    proc: &Path,
    receipt: Option<&Receipt>,
    timeout: Option<Duration>,
) {
    if let Some(bytes) = config.scratch_bytes {
        // tmpfs rounds the requested capacity up to whole pages.
        // SAFETY: querying the page size has no preconditions.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u128;
        let rounded = u128::from(bytes).div_ceil(page) * page;
        rows.push(Observation::new(
            "scratch_bytes",
            &rounded.to_string(),
            scratch(proc),
        ));
    }
    if let Some(ms) = config.timeout_ms {
        let measured = timeout
            .map(|d| {
                (
                    d.as_millis().to_string(),
                    PathBuf::from("supervisor deadline"),
                )
            })
            .ok_or_else(|| io::Error::other("supervisor deadline not visible via procfs"));
        rows.push(Observation::new("timeout_ms", &ms.to_string(), measured));
    }
    let failure = receipt.and_then(|r| r.probe_error.as_deref());
    let receipt = receipt.filter(|r| r.probe_error.is_none());
    if let Some(service) = &config.service {
        rows.push(Observation::new(
            "tcp.listener",
            &format!("127.0.0.1:{}", service.port),
            listeners(proc),
        ));
        // Default response is a claim too. LISTEN is not evidence of HTTP
        // behavior; an external verifier never connects to caller-supplied PIDs.
        let response = (|| {
            let ok = receipt.and_then(|r| r.http_response).ok_or_else(|| {
                io::Error::other(
                    failure
                        .unwrap_or("response behavior requires a separate client test")
                        .to_owned(),
                )
            })?;
            let behavior = if ok { "HTTP 200" } else { "disconnect" };
            Ok((behavior.into(), PathBuf::from("restricted HTTP client")))
        })();
        if let Some(expected) = service.dns_expect {
            let answer = receipt
                .and_then(|r| r.dns_answer)
                .map(|ip| {
                    (
                        ip.to_string(),
                        PathBuf::from("pre-restriction conc.test A fixture probe"),
                    )
                })
                .ok_or_else(|| {
                    io::Error::other(
                        failure
                            .unwrap_or("missing valid DNS fixture receipt")
                            .to_owned(),
                    )
                });
            rows.push(Observation::new(
                "service.dns",
                &expected.to_string(),
                answer,
            ));
        }
        let expected = if service.dns && service.dns_expect.is_none() {
            serde_json::json!(service).to_string()
        } else if service.disconnect {
            "disconnect".into()
        } else {
            "HTTP 200".into()
        };
        rows.push(Observation::new("service.behavior", &expected, response));
        if service.delay_ms != 0 {
            let delay = receipt
                .and_then(|r| r.http_delay.as_ref())
                .map(|d| {
                    (
                        d.observed(service.delay_ms),
                        PathBuf::from("HTTP worker and restricted client"),
                    )
                })
                .ok_or_else(|| io::Error::other("missing HTTP fixture delay receipt"));
            rows.push(Observation::new(
                "service.delay_ms",
                &service.delay_ms.to_string(),
                delay,
            ));
        }
    }
    if let Some(profile) = &config.access {
        // /proc/PID/status exposes neither the Landlock rules nor the filter
        // program. A listener or Seccomp=2 alone cannot prove permission.
        let unknown = || {
            io::Error::other(
                failure
                    .unwrap_or("no pre-exec grant receipt; policy not readable from procfs")
                    .to_owned(),
            )
        };
        let installed = Path::new("Landlock grants + restricted child probes");
        for (key, paths, actual) in [
            ("access.read", &profile.read, receipt.map(|r| &r.read)),
            ("access.write", &profile.write, receipt.map(|r| &r.write)),
            (
                "access.execute",
                &profile.execute,
                receipt.map(|r| &r.execute),
            ),
        ] {
            let result = actual
                .map(|paths| (serde_json::json!(paths).to_string(), installed.to_owned()))
                .ok_or_else(unknown);
            rows.push(Observation::new(
                key,
                &serde_json::json!(paths).to_string(),
                result,
            ));
        }
        let endpoint = |port: Option<u16>| {
            port.map_or_else(|| "denied".to_owned(), |n| format!("127.0.0.1:{n}"))
        };
        let result = receipt
            .map(|r| (endpoint(r.tcp), installed.to_owned()))
            .ok_or_else(unknown);
        rows.push(Observation::new(
            "access.tcp",
            &endpoint(config.service.as_ref().map(|s| s.port)),
            result,
        ));
    }
}
