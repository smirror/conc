//! Regular runs have one PID-1 supervisor. It blocks signals before clone,
//! forwards only after startup hands off, and owns waitpid through forced stop.
//! The recorder, when present, independently guards against supervisor failure.
use super::{check, execution::Execution, expired, group, reap, sampling};
use crate::Run;
use std::{
    fs, io, ptr,
    time::{Duration, Instant},
};

pub(super) struct Clock {
    started: Instant,
    pub(super) budget: Option<Duration>,
    pub(super) deadline: Option<Instant>,
}

impl Clock {
    pub(super) fn start(timeout_ms: Option<u32>) -> Self {
        let started = Instant::now();
        let budget = timeout_ms.map(|ms| Duration::from_millis(ms.into()));
        Self {
            started,
            budget,
            deadline: budget.map(|duration| started + duration),
        }
    }

    // The fallback bounds receipt collection only, never the application.
    pub(super) fn setup_end(&self, audited: bool) -> Option<Instant> {
        self.deadline
            .or_else(|| audited.then(|| self.started + Duration::from_secs(5)))
    }
}

pub(super) fn block_signals() -> io::Result<libc::sigset_t> {
    // Block before cloning so an early exit cannot race the parent's sigwait.
    // SAFETY: the mask is initialized before use. This supervisor exits after one run.
    unsafe {
        let mut signals = std::mem::zeroed();
        libc::sigemptyset(&mut signals);
        for signal in [
            libc::SIGCHLD,
            libc::SIGTERM,
            libc::SIGINT,
            libc::SIGHUP,
            libc::SIGQUIT,
        ] {
            libc::sigaddset(&mut signals, signal);
        }
        check(
            libc::sigprocmask(libc::SIG_BLOCK, &signals, ptr::null_mut()) as _,
            "block signals",
        )?;
        libc::signal(libc::SIGCHLD, libc::SIG_DFL);
        Ok(signals)
    }
}

pub(super) struct Observation<'a> {
    samples: Option<sampling::Sampler<'a>>,
    collector: Option<super::activity::Collector<'a>>,
    client_stop: bool,
    pub(super) watch: Option<super::watch::Watch>,
    pub(super) control: Option<&'a std::path::Path>,
    pub(super) http: Option<super::http::Client<'a>>,
    kill_at: Option<Instant>,
    injected: bool,
    timed_out: bool,
    signal: Option<i32>,
}

impl<'a> Observation<'a> {
    pub(super) fn start(
        request: &'a Run,
        group: Option<&'a group::Group>,
        executed: bool,
        pid: i32,
    ) -> Self {
        Self {
            watch: None,
            client_stop: executed && request.client_stop,
            control: if executed {
                request.control.as_deref()
            } else {
                None
            },
            http: None,
            collector: (executed && request.behavior.is_some())
                .then(|| super::activity::Collector::new(pid, &request.config)),
            kill_at: request
                .kill_after_ms
                .filter(|_| executed)
                .map(|ms| Instant::now() + Duration::from_millis(ms.into())),
            samples: request.samples.as_ref().map(|_| {
                sampling::Sampler::new(group, &request.config.limits, request.behavior.is_some())
            }),
            injected: false,
            timed_out: false,
            signal: None,
        }
    }

    // Only a confirmed exec and a terminal wait status permit publication.
    pub(super) fn finish(self, request: &Run, group: Option<&group::Group>) -> io::Result<()> {
        if let (Some(collector), Some(path)) = (self.collector, &request.behavior) {
            let resources = sampling::resources(group, self.samples.as_ref());
            collector.finish(path, resources)?;
        }
        if let (Some(samples), Some(path)) = (self.samples, &request.samples) {
            samples.save(path)?;
        }
        if let Some(path) = &request.observe {
            // Read counters before the per-run cgroup guard is dropped.
            let mut evidence = serde_json::json!({"signal":self.signal,"injected":self.injected,
            "timed_out":self.timed_out,"oom_kill":group.and_then(group::Group::oom_kills)});
            if let Some(mut client) = self.http {
                client.receipt.stopped = client.receipt.stop_sent
                    && self.signal == Some(libc::SIGKILL)
                    && !self.timed_out
                    && evidence["oom_kill"] == 0;
                evidence["http"] = serde_json::to_value(client.receipt)?;
            }
            let file = if self.control.is_some() {
                use std::os::unix::fs::OpenOptionsExt;
                fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(path)?
            } else {
                fs::File::create_new(path)?
            };
            serde_json::to_writer(file, &evidence)?;
        }
        Ok(())
    }
}

fn publish_ready(control: &std::path::Path, pid: i32) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let starting = control.join("starting");
    let ready = control.join("ready");
    {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&starting)?;
        writeln!(f, "{pid}")?;
        f.flush()?;
    }
    // SAFETY: renameat2 with RENAME_NOREPLACE is atomic and never overwrites an
    // existing destination, avoiding the hard-link/nlink race of the previous
    // hard_link + remove_file approach.
    let starting_c = std::ffi::CString::new(starting.as_os_str().as_encoded_bytes())
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let ready_c = std::ffi::CString::new(ready.as_os_str().as_encoded_bytes())
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    // SAFETY: AT_FDCWD is a valid sentinel, the CString pointers are valid for
    // the duration of the call, and RENAME_NOREPLACE is a documented flag.
    let ret = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            starting_c.as_ptr(),
            libc::AT_FDCWD,
            ready_c.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if ret != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(super) fn wait(
    exec: Execution,
    signals: &libc::sigset_t,
    deadline: Option<Instant>,
    observation: &mut Observation<'_>,
) -> io::Result<u8> {
    let pid = exec.pid();
    let mut control_error: Option<io::Error> = observation
        .control
        .and_then(|p| publish_ready(p, pid).err());

    let mut killing = None;
    let status = loop {
        let mut more = false;
        if let Some(collector) = &mut observation.collector {
            let (status, pending) = collector.poll(pid)?;
            if let Some(status) = status {
                break status;
            }
            more = pending;
        } else {
            let mut status = 0;
            // SAFETY: pid identifies our only child and status is writable.
            let result = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
            check(result as _, "waitpid")?;
            if result == pid && (libc::WIFEXITED(status) || libc::WIFSIGNALED(status)) {
                break status;
            }
        }
        if expired(killing) {
            return Err(io::Error::other("workload reap deadline exceeded"));
        }
        let sample_at = observation.samples.as_mut().and_then(|s| s.tick(pid));
        let control_stop = {
            let mut stop = observation
                .control
                .is_some_and(|p| match p.join("stop").try_exists() {
                    Ok(exists) => exists,
                    Err(e) => {
                        control_error = Some(e);
                        false
                    }
                });
            if !stop {
                if let Some(p) = observation.control {
                    if p.ends_with("extra") {
                        let parent_stop = p
                            .parent()
                            .ok_or_else(|| io::Error::other("missing control parent"))?
                            .join("stop");
                        match parent_stop.try_exists() {
                            Ok(exists) => stop = exists,
                            Err(e) => {
                                control_error = Some(e);
                                stop = true;
                            }
                        }
                    }
                }
            }
            stop
        };
        let client_stop = killing.is_none()
            && !expired(deadline)
            && (control_error.is_some()
                || observation
                    .watch
                    .as_ref()
                    .is_some_and(super::watch::Watch::ended)
                || control_stop
                || observation
                    .http
                    .as_mut()
                    .is_some_and(|client| client.poll(exec.pid()).unwrap_or(true)));
        let wake = killing
            .or(deadline)
            .into_iter()
            .chain(more.then(Instant::now))
            .chain(observation.kill_at)
            .chain(sample_at)
            .chain(
                observation
                    .control
                    .filter(|_| killing.is_none())
                    .map(|_| Instant::now() + std::time::Duration::from_millis(20)),
            )
            .chain(
                observation
                    .http
                    .as_ref()
                    .filter(|_| killing.is_none())
                    .map(|c| c.next),
            )
            .min();
        let remaining = wake
            .map(|at| at.saturating_duration_since(Instant::now()))
            .map(|duration| libc::timespec {
                tv_sec: duration.as_secs() as _,
                tv_nsec: duration.subsec_nanos() as _,
            });
        // A pending SIGCHLD wins even when sigtimedwait's timeout is zero.
        // Check both clocks before every wait, including under a flood of stops.
        let mut injecting = false;
        let signal = if killing.is_none()
            && (expired(deadline) || expired(observation.kill_at) || client_stop)
        {
            observation.timed_out = expired(deadline);
            injecting = !observation.timed_out && !client_stop;
            observation.kill_at = None;
            libc::SIGKILL
        } else {
            // SAFETY: signals is blocked, and the optional timeout remains live.
            let signal = unsafe {
                libc::sigtimedwait(
                    signals,
                    ptr::null_mut(),
                    remaining.as_ref().map_or(ptr::null(), ptr::from_ref),
                )
            };
            if signal == libc::SIGCHLD {
                continue;
            }
            if signal == -1 {
                let err = io::Error::last_os_error();
                match err.raw_os_error() {
                    Some(libc::EINTR) => continue,
                    Some(libc::EAGAIN) if wake.is_some() => continue,
                    _ => return Err(err),
                }
            }
            signal
        };
        // Service protocol failure: SIGTERM from the outer verifier requests
        // a bounded teardown, even for a namespace init without a handler.
        // An ordinary run retains its signal forwarding semantics.
        let signal = if signal == libc::SIGTERM && observation.client_stop {
            libc::SIGKILL
        } else {
            signal
        };
        let sent = exec.signal(signal)?;
        if client_stop && sent && !observation.timed_out {
            if let Some(client) = &mut observation.http {
                client.receipt.stop_sent = client.receipt.waited;
            }
        }
        if injecting && sent {
            observation.injected = true;
        }
        if signal == libc::SIGKILL {
            if observation.collector.is_some() {
                // Reap ptrace stops of descendants as well as the leader.
                killing = Some(Instant::now() + reap::BUDGET);
                continue;
            }
            break exec.after_kill(observation.timed_out)?;
        }
    };
    if let Some(e) = control_error {
        return Err(e);
    }
    Ok(exit_code(status, observation))
}

fn exit_code(status: i32, observation: &mut Observation<'_>) -> u8 {
    if libc::WIFSIGNALED(status) {
        observation.signal = Some(libc::WTERMSIG(status));
    }
    if observation.timed_out {
        eprintln!("terra: deadline exceeded");
        return 124;
    }
    if libc::WIFEXITED(status) {
        libc::WEXITSTATUS(status) as u8
    } else {
        128 + libc::WTERMSIG(status) as u8
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audit_fallback_never_replaces_or_extends_the_run_deadline() {
        let unlimited = Clock::start(None);
        assert_eq!(unlimited.setup_end(false), None);
        assert_eq!(
            unlimited.setup_end(true),
            Some(unlimited.started + Duration::from_secs(5))
        );
        assert_eq!(unlimited.deadline, None);
        for ms in [1, 6000] {
            let clock = Clock::start(Some(ms));
            assert_eq!(
                clock.deadline,
                Some(clock.started + Duration::from_millis(ms.into()))
            );
            assert_eq!(clock.setup_end(true), clock.deadline);
            assert_eq!(clock.setup_end(false), clock.deadline);
        }
    }

    #[test]
    fn failed_exec_cannot_arm_injection_and_status_is_not_evidence() {
        let run = Run {
            kill_after_ms: Some(1),
            ..Run::default()
        };
        let mut failed = Observation::start(&run, None, false, 1);
        assert!(failed.kill_at.is_none());
        assert_eq!(exit_code(126 << 8, &mut failed), 126);
        let mut app = Observation::start(&run, None, true, 1);
        assert!(app.kill_at.is_some());
        assert_eq!(exit_code(137 << 8, &mut app), 137);
        assert_eq!(app.signal, None);
        assert_eq!(exit_code(libc::SIGKILL, &mut app), 137);
        assert_eq!(app.signal, Some(libc::SIGKILL));
        assert!(!app.injected && !app.timed_out);
        app.timed_out = true;
        assert_eq!(exit_code(libc::SIGKILL, &mut app), 124);
    }
}
