//! Wait for setup and exec without forwarding cancellation to an unready PID 1.
use super::{access, check, expired, reap, supervise::Clock, verify};
use crate::Run;
use std::{
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    time::Instant,
};

// Linux /proc/PID/stat field 9 exposes PF_FORKNOEXEC. A CLOEXEC socket
// also closes when the child dies; require the flag transition as well. The
// caller owns this PID until waitpid, even for an already exited program.
fn fork_only(stat: &[u8]) -> io::Result<bool> {
    const PF_FORKNOEXEC: u32 = 0x40;
    // comm can contain spaces, non-UTF-8 and closing parentheses.
    let flags = stat
        .iter()
        .rposition(|&b| b == b')')
        .and_then(|end| {
            stat[end + 1..]
                .split(|&b| b == b' ')
                .filter(|s| !s.is_empty())
                .nth(6)
        })
        .and_then(|word| std::str::from_utf8(word).ok())
        .and_then(|word| word.parse::<u32>().ok())
        .ok_or_else(|| io::Error::other("missing task flags at exec boundary"))?;
    Ok(flags & PF_FORKNOEXEC != 0)
}

fn verify_phase(pid: libc::pid_t, before: bool) -> io::Result<()> {
    let stat = std::fs::read(format!("/proc/{pid}/stat"))?;
    if fork_only(&stat)? != before {
        return Err(io::Error::other("cannot confirm exec transition"));
    }
    Ok(())
}

pub(super) enum Handoff {
    Executed,
    ExecFailed,
    Stopped(u8),
}

pub(super) struct Startup {
    signals: OwnedFd,
    cancelled: Option<i32>,
}

impl Startup {
    pub fn new(mut mask: libc::sigset_t) -> io::Result<Self> {
        // The supervisor already blocked this set before clone. Leave SIGCHLD
        // pending for the normal wait loop, including a very short-lived app.
        // SAFETY: mask is initialized and private, and signalfd creates a new fd.
        unsafe {
            libc::sigdelset(&mut mask, libc::SIGCHLD);
            let fd = libc::signalfd(-1, &mask, libc::SFD_CLOEXEC | libc::SFD_NONBLOCK);
            check(fd as _, "startup signalfd")?;
            Ok(Self {
                signals: OwnedFd::from_raw_fd(fd),
                cancelled: None,
            })
        }
    }

    // Own the gate and any verified receipt until exec status is resolved.
    // On failure close the gate before stopping the child and revoking evidence.
    pub(super) fn confirm(
        mut self,
        mut parent: UnixStream,
        request: &Run,
        pid: libc::pid_t,
        clock: &Clock,
        watch: Option<&super::watch::Watch>,
    ) -> io::Result<Handoff> {
        let deadline = clock.deadline;
        let mut evidence = None;
        let mut released = false;
        let result = (|| {
            let setup_end = clock.setup_end(request.audit.is_some());
            let lifecycle = match watch {
                None => None,
                Some(w) => Some((
                    w,
                    request
                        .control
                        .as_deref()
                        .and_then(std::path::Path::parent)
                        .ok_or_else(|| io::Error::other("missing container"))?,
                )),
            };
            let receipt = read_receipt(&mut parent, &mut self, setup_end, lifecycle)?;
            verify_phase(pid, true)?;
            if let Some(path) = &request.audit {
                evidence = Some(verify::audit(
                    request,
                    pid as u32,
                    path,
                    receipt.as_ref(),
                    clock.budget,
                )?);
            }
            self.check_cancel()?;
            // The only eligible task is our own child at the release gate.
            // Trusted setup and its fixture workers precede the observation.
            if request.behavior.is_some() {
                super::activity::arm(pid)?;
            }
            if let Some(watch) = watch {
                let extra = request
                    .control
                    .as_deref()
                    .ok_or_else(|| io::Error::other("missing control"))?;
                let control = extra
                    .parent()
                    .ok_or_else(|| io::Error::other("missing parent"))?;
                if control.join("stop").try_exists()? || watch.ended() {
                    return Err(io::Error::other("container stopping"));
                }
                self.check_cancel()?;
            }
            released = true;
            authorize(&mut parent, deadline)?;
            self.executed(&mut parent, pid, deadline)
        })();
        match self.resolve(result) {
            Ok(true) => Ok(Handoff::Executed),
            Ok(false) => Ok(Handoff::ExecFailed),
            Err(err) => {
                let timed_out = expired(deadline);
                drop(parent);
                let phase = if request.audit.is_some() {
                    "audit"
                } else {
                    "startup"
                };
                let reaped = reap::stop(pid);
                let confirmed = reaped.is_ok();
                let (code, diagnostic) = reap::startup_failure(
                    err,
                    self.cancelled,
                    timed_out.then_some(phase),
                    pid,
                    reaped,
                    evidence,
                );
                if !released && confirmed && watch.is_some() {
                    if let Some(extra) = &request.control {
                        super::watch::aborted(extra)?;
                    }
                }
                if let Some(code) = code {
                    eprintln!("terra: {diagnostic}");
                    return Ok(Handoff::Stopped(code));
                }
                Err(diagnostic)
            }
        }
    }

    fn wait(
        &mut self,
        gate: &UnixStream,
        deadline: Option<Instant>,
        lifecycle: Option<(&super::watch::Watch, &std::path::Path)>,
    ) -> io::Result<()> {
        let poll = |fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let mut fds = [poll(self.signals.as_raw_fd()), poll(gate.as_raw_fd())];
        loop {
            // Drain a queued handoff even if the supervisor was descheduled
            // across the deadline. Authorization still checks the deadline.
            let ms = deadline.map_or(-1, |end| {
                let left = end.saturating_duration_since(Instant::now());
                left.as_micros().div_ceil(1000).min(i32::MAX as u128) as i32
            });
            let ms = if let Some((watch, control)) = lifecycle {
                if watch.ended() || control.join("stop").try_exists()? {
                    return Err(io::Error::other("container stopping"));
                }
                if ms < 0 {
                    20
                } else {
                    ms.min(20)
                }
            } else {
                ms
            };
            // SAFETY: both polled fds remain open and the array has two entries.
            let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, ms) };
            if n == 0 && expired(deadline) {
                return Err(io::ErrorKind::TimedOut.into());
            }
            if n < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            check(n as _, "poll startup")?;
            if fds[1].revents != 0 {
                // Give a queued exec a chance to prove itself. Gate readiness
                // alone is not success; resolve pending signals on failure.
                return Ok(());
            }
            if fds[0].revents != 0 {
                self.check_cancel()?;
            }
        }
    }

    fn resolve(&mut self, result: io::Result<bool>) -> io::Result<bool> {
        // Only confirmed exec transfers pending signals to supervision. For a
        // returning execve, preserve 126/127 unless cancellation is pending.
        if matches!(result, Ok(true)) || self.cancelled.is_some() {
            return result;
        }
        let pending = self.check_cancel();
        // Keep the original setup error even if reading the signal failed.
        // startup_failure uses the recorded signal before checking the deadline.
        result.and_then(|executed| pending.map(|()| executed))
    }

    fn check_cancel(&mut self) -> io::Result<()> {
        // SAFETY: info is a writable record of exactly the size signalfd returns.
        let mut info: libc::signalfd_siginfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of_val(&info);
        let n = unsafe {
            libc::read(
                self.signals.as_raw_fd(),
                std::ptr::from_mut(&mut info).cast(),
                size,
            )
        };
        if n < 0 && io::Error::last_os_error().kind() == io::ErrorKind::WouldBlock {
            return Ok(());
        }
        if n != size as isize {
            return Err(io::Error::other("cannot read startup signal"));
        }
        self.cancelled = Some(info.ssi_signo as i32);
        Err(io::Error::other("startup cancelled"))
    }

    // A release acknowledgement alone is not exec. The child keeps this
    // socket CLOEXEC and explicitly reports a returning (failed) execve.
    fn executed(
        &mut self,
        gate: &mut UnixStream,
        pid: libc::pid_t,
        deadline: Option<Instant>,
    ) -> io::Result<bool> {
        self.wait(gate, deadline, None)?;
        let mut ack = [0];
        gate.read_exact(&mut ack)?;
        if ack != *b"+" {
            return Err(io::Error::other("missing launch acknowledgement"));
        }
        self.wait(gate, deadline, None)?;
        match gate.read(&mut ack)? {
            0 => verify_phase(pid, false).map(|()| true),
            1 if ack == *b"!" => Ok(false),
            _ => Err(io::Error::other("invalid exec status")),
        }
    }
}

fn authorize(parent: &mut UnixStream, deadline: Option<Instant>) -> io::Result<()> {
    if expired(deadline) {
        return Err(io::ErrorKind::TimedOut.into());
    }
    parent.write_all(b"+")
}

pub(super) fn release(
    child: &mut UnixStream,
    request: &Run,
    mut receipt: Option<access::Receipt>,
    deadline: Option<Instant>,
) -> io::Result<bool> {
    if request.audit.is_none() {
        receipt = None;
    }
    if let Some(receipt) = &mut receipt {
        if let Err(err) = receipt.probe(&request.command) {
            receipt.probe_error = Some(err.to_string());
        }
    }
    serde_json::to_writer(&*child, &receipt)?;
    child.write_all(b"\n")?;
    accept_release(child, deadline)
}

fn accept_release(child: &mut UnixStream, deadline: Option<Instant>) -> io::Result<bool> {
    let mut token = [0];
    child.read_exact(&mut token)?;
    if token != *b"+" || expired(deadline) {
        return Ok(false);
    }
    child.write_all(b"+")?;
    Ok(true)
}

#[test]
fn expired_after_audit_cannot_leave_a_passing_receipt() -> io::Result<()> {
    let (mut parent, mut child) = UnixStream::pair()?;
    let error = authorize(&mut parent, Some(Instant::now())).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    drop(parent);
    assert_eq!(child.read(&mut [0])?, 0);
    // Model a token written on time but consumed after expiry, without sleeps.
    let (mut parent, mut child) = UnixStream::pair()?;
    authorize(&mut parent, None)?;
    assert!(!accept_release(&mut child, Some(Instant::now()))?);
    drop(child);
    assert_eq!(parent.read(&mut [0])?, 0);
    Ok(())
}

fn read_receipt(
    stream: &mut UnixStream,
    startup: &mut Startup,
    deadline: Option<Instant>,
    lifecycle: Option<(&super::watch::Watch, &std::path::Path)>,
) -> io::Result<Option<access::Receipt>> {
    let mut data = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        startup.wait(stream, deadline, lifecycle)?;
        match stream.read(&mut chunk) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => {
                // Compact JSON has no literal newlines. Reserve the following
                // byte for the acknowledgement, sent only after our reply.
                data.extend_from_slice(&chunk[..n]);
                if data.ends_with(b"\n") {
                    break;
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::Interrupted
                        | io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                ) =>
            {
                continue
            }
            Err(e) => return Err(e),
        }
    }
    Ok(serde_json::from_slice(&data)?)
}

#[test]
fn distinguish_exec_from_child_death() -> io::Result<()> {
    assert!(fork_only(b"2 (abc) \xff) Z 1 2 3 4 5 65 0")?);
    assert!(!fork_only(b"2 (terra) Z 1 2 3 4 5 1 0")?);
    assert!(fork_only(b"2 (terra) Z 1 2").is_err());
    Ok(())
}

#[test]
fn resolve_queued_gate_before_startup_failure() -> io::Result<()> {
    struct Restore(libc::sigset_t, libc::sigset_t);
    impl Drop for Restore {
        fn drop(&mut self) {
            // SAFETY: drain the single thread-directed test signal even on panic
            // before restoring this thread's original mask. Never wait for one.
            unsafe {
                let zero = std::mem::zeroed();
                libc::sigtimedwait(&self.0, std::ptr::null_mut(), &zero);
                libc::pthread_sigmask(libc::SIG_SETMASK, &self.1, std::ptr::null_mut());
            }
        }
    }
    // SAFETY: initialize both masks and only block on this test thread.
    let masks = unsafe {
        let mut set = std::mem::zeroed();
        let mut old = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGTERM);
        libc::sigaddset(&mut set, libc::SIGINT);
        assert_eq!(libc::pthread_sigmask(libc::SIG_BLOCK, &set, &mut old), 0);
        Restore(set, old)
    };
    let pid = std::process::id() as libc::pid_t;
    for (signal, expected) in [
        (libc::SIGTERM, Some(143)),
        (libc::SIGINT, Some(130)),
        (0, None),
    ] {
        for (bytes, task, expired) in [
            (&b""[..], pid, false), // setup EOF
            (b"", pid, true),
            (b"?", pid, false), // invalid release acknowledgement
            (b"+", -1, true),   // EOF without a verifiable exec transition
            (b"+?", pid, false),
            (b"+!", pid, false),
            (b"+", pid, true), // confirmed exec, even after the deadline
        ] {
            let mut startup = Startup::new(masks.0)?;
            let (mut parent, mut child) = UnixStream::pair()?;
            child.write_all(bytes)?;
            drop(child);
            if signal != 0 {
                // SAFETY: raise targets this thread, where the signal is blocked.
                assert_eq!(unsafe { libc::raise(signal) }, 0);
            }
            let deadline = expired.then(Instant::now);
            let result = if bytes.is_empty() {
                read_receipt(&mut parent, &mut startup, deadline, None).map(|_| false)
            } else {
                startup.executed(&mut parent, task, deadline)
            };
            let result = startup.resolve(result);
            if bytes == b"+" && task == pid {
                assert!(result?);
                assert_eq!(startup.cancelled, None);
                // The normal supervisor must still be able to consume it.
                assert_eq!(startup.check_cancel().is_err(), signal != 0);
                assert_eq!(startup.cancelled, (signal != 0).then_some(signal));
            } else if bytes == b"+!" && signal == 0 {
                assert!(!result?);
            } else {
                let primary = result.unwrap_err();
                if bytes.is_empty() {
                    assert_eq!(primary.kind(), io::ErrorKind::UnexpectedEof);
                }
                let (code, diagnostic) = reap::startup_failure(
                    primary,
                    startup.cancelled,
                    expired.then_some("startup"),
                    task,
                    Ok(0),
                    None,
                );
                assert_eq!(code, expected.or(expired.then_some(124)));
                let message = diagnostic.to_string();
                assert!(message.contains("reaped child"));
                if signal != 0 {
                    assert!(message.contains(&format!("cancelled by signal {signal}")));
                } else if expired {
                    assert!(message.contains("deadline exceeded during startup"));
                } else if bytes == b"?" {
                    assert!(message.contains("missing launch acknowledgement"));
                } else if bytes == b"+?" {
                    assert!(message.contains("invalid exec status"));
                }
            }
        }
    }
    Ok(())
}
