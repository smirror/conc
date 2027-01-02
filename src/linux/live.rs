use super::watch::Watch;
use crate::scenario::service::http::Exchange;
use std::{
    io::{ErrorKind, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    os::fd::AsRawFd,
    path::Path,
    thread::sleep,
    time::{Duration, Instant},
};

pub(crate) fn probe(
    control: &Path,
    port: u16,
    exchange: &Exchange,
    request: &[u8],
    count: u8,
    deadline: Instant,
) -> serde_json::Value {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .spawn_scoped(scope, move || probe_in_thread(control, port, exchange, request, count, deadline))
            .ok()
            .and_then(|worker| worker.join().ok())
    })
    .unwrap_or_else(|| serde_json::json!({"attempted":0,"sent":0,"accepted":0,"outcome":"worker_failed","joined":false,"socket_closed":true}))
}

fn probe_in_thread(
    control: &Path,
    port: u16,
    exchange: &Exchange,
    request: &[u8],
    count: u8,
    deadline: Instant,
) -> serde_json::Value {
    let mut attempted: u8 = 0;
    let mut sent: u8 = 0;
    let mut accepted: u8 = 0;
    let mut joined: bool = false;
    let result = (|| -> Result<(), &'static str> {
        let watch = Watch::live(control).map_err(|_| "watch_failed")?;
        let guard = || -> Result<(), &'static str> {
            if crate::trials::uninterrupted().is_err() {
                return Err("interrupted");
            }
            if watch.ended() || control.join("stop").try_exists().unwrap_or(true) {
                return Err("stopping");
            }
            if Instant::now() >= deadline {
                return Err("timeout");
            }
            Ok(())
        };
        guard()?;
        let pre = std::fs::metadata("/proc/thread-self/ns/net")
            .map(|m| std::os::unix::fs::MetadataExt::ino(&m))
            .unwrap_or(0);
        // SAFETY: scoped worker only enters retained leader namespace, sends no signals,
        // all sockets dropped and thread joined before release.
        let rc = unsafe { libc::setns(watch.leader().as_raw_fd(), libc::CLONE_NEWNET) };
        if rc != 0 {
            return Err("setns_failed");
        }
        let post = std::fs::metadata("/proc/thread-self/ns/net")
            .map(|m| std::os::unix::fs::MetadataExt::ino(&m))
            .unwrap_or(0);
        if pre == 0 || pre == post || post == 0 {
            return Err("isolation_unconfirmed");
        }
        joined = true;
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let ready = exchange.readiness();
        for (bytes, probe) in ready
            .as_deref()
            .map(|b| (b, true))
            .into_iter()
            .chain(std::iter::repeat_n((request, false), usize::from(count)))
        {
            guard()?;
            let mut stream = loop {
                guard()?;
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err("timeout");
                }
                match TcpStream::connect_timeout(&addr, Duration::from_millis(5).min(remaining)) {
                    Ok(s) => break s,
                    Err(e)
                        if e.kind() == ErrorKind::ConnectionRefused
                            || e.kind() == ErrorKind::TimedOut =>
                    {
                        sleep(
                            Duration::from_millis(2)
                                .min(deadline.saturating_duration_since(Instant::now())),
                        );
                        continue;
                    }
                    Err(_) => return Err("connect_failed"),
                }
            };
            stream
                .set_nonblocking(true)
                .map_err(|_| "nonblocking_failed")?;
            if !probe {
                attempted += 1;
            }
            let mut pos = 0usize;
            loop {
                guard()?;
                match stream.write(&bytes[pos..]) {
                    Ok(0) => return Err("write_failed"),
                    Ok(n) => {
                        pos += n;
                        if pos >= bytes.len() {
                            break;
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        sleep(
                            Duration::from_millis(2)
                                .min(deadline.saturating_duration_since(Instant::now())),
                        );
                    }
                    Err(_) => return Err("write_failed"),
                }
            }
            if !probe {
                sent += 1;
            }
            let cap = if exchange.is_post() { 65536 } else { 4096 };
            let mut reply = Vec::with_capacity(cap);
            loop {
                guard()?;
                let mut buf = [0u8; 4096];
                match stream.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) if reply.len() + n <= cap => reply.extend_from_slice(&buf[..n]),
                    Ok(_) => return Err("oversize"),
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        sleep(
                            Duration::from_millis(2)
                                .min(deadline.saturating_duration_since(Instant::now())),
                        );
                    }
                    Err(_) => return Err("read_failed"),
                }
            }
            guard()?;
            if reply.is_empty() {
                return Err("incomplete");
            }
            if !super::http::valid(exchange, &reply, probe) {
                return Err(if probe {
                    "readiness_failed"
                } else {
                    "mismatch"
                });
            }
            if !probe {
                accepted += 1;
            }
            drop(stream);
        }
        guard()?;
        Ok(())
    })();
    let outcome = match result {
        Ok(()) => "verified",
        Err(v) => v,
    };
    serde_json::json!({"attempted":attempted,"sent":sent,"accepted":accepted,"outcome":outcome,"joined":joined,"socket_closed":true})
}
