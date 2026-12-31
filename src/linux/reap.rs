//! A forced stop gets its own finite cleanup budget, even when the launch
//! deadline is already spent. Never advertise a reap without a wait status.
use std::{
    fmt,
    fs::File,
    io,
    time::{Duration, Instant},
};

pub(super) const BUDGET: Duration = Duration::from_secs(1);

fn wait(pid: libc::pid_t, until: Instant) -> io::Result<i32> {
    loop {
        let mut status = 0;
        // SAFETY: only the supervisor waits on this child; status is writable.
        let result = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        if result == pid && (libc::WIFEXITED(status) || libc::WIFSIGNALED(status)) {
            return Ok(status);
        }
        if result < 0 {
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        }
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "reap deadline exceeded",
            ));
        }
        std::thread::sleep(remaining.min(Duration::from_millis(2)));
    }
}

// Supervision has already sent SIGKILL by pidfd. Do not send a second
// signal or start another cleanup budget if this wait fails.
pub(super) fn after_kill(pid: libc::pid_t, timed_out: bool) -> io::Result<i32> {
    let cause = if timed_out {
        "deadline exceeded"
    } else {
        "SIGKILL"
    };
    wait(pid, Instant::now() + BUDGET)
        .map_err(|err| io::Error::other(format!("{cause}; child {pid} cleanup failed: {err}")))
}

pub(super) fn stop(pid: libc::pid_t) -> io::Result<i32> {
    let until = Instant::now() + BUDGET;
    // SAFETY: this is our unreaped child; the PID cannot be reused yet.
    if unsafe { libc::kill(pid, libc::SIGKILL) } < 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::ESRCH) {
            return Err(err);
        }
    }
    wait(pid, until)
}

// Cancellation or expiry can take precedence in the CLI diagnostic without
// replacing the original error or conflating either recovery operation with it.
#[derive(Debug)]
struct StartupFailure {
    primary: io::Error,
    reason: Option<String>,
    pid: libc::pid_t,
    reap_error: Option<io::Error>,
    invalidation_error: Option<io::Error>,
}

impl fmt::Display for StartupFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.reason {
            Some(reason) => write!(f, "{reason}")?,
            None => write!(f, "{}", self.primary)?,
        }
        match &self.reap_error {
            Some(err) => write!(f, "; child {} cleanup failed: {err}", self.pid)?,
            None => write!(f, "; reaped child {}", self.pid)?,
        }
        if let Some(err) = &self.invalidation_error {
            write!(f, "; audit invalidation failed: {err}")?;
        }
        Ok(())
    }
}

impl std::error::Error for StartupFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.primary)
    }
}

// Keep the primary exit decision independent of both cleanup results. In
// particular, a failed wait must not skip invalidation of a verified receipt.
pub(super) fn startup_failure(
    primary: io::Error,
    cancelled: Option<i32>,
    timeout_phase: Option<&str>,
    pid: libc::pid_t,
    reaped: io::Result<i32>,
    evidence: Option<File>,
) -> (Option<u8>, io::Error) {
    let (code, reason) = if let Some(signal) = cancelled {
        (
            Some(128 + signal as u8),
            Some(format!("startup cancelled by signal {signal}")),
        )
    } else if let Some(phase) = timeout_phase {
        (Some(124), Some(format!("deadline exceeded during {phase}")))
    } else {
        (None, None)
    };
    let failure = StartupFailure {
        primary,
        reason,
        pid,
        reap_error: reaped.err(),
        invalidation_error: evidence.and_then(|file| file.set_len(0).err()),
    };
    (code, io::Error::new(failure.primary.kind(), failure))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    #[test]
    fn delayed_child_exhausts_budget_then_can_be_reaped() -> io::Result<()> {
        // Keep stdin open so the child cannot finish before the first wait.
        let mut child = Command::new("/bin/sh")
            .args(["-c", "read line"])
            .stdin(Stdio::piped())
            .spawn()?;
        let pid = child.id() as libc::pid_t;
        let until = Instant::now() + Duration::from_millis(20);
        let delayed = wait(pid, until);
        let finished = Instant::now();
        drop(child.stdin.take());
        child.wait()?;
        assert_eq!(delayed.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert!(finished >= until && finished.duration_since(until) < BUDGET);
        Ok(())
    }

    #[test]
    fn cleanup_failures_preserve_startup_reason() -> io::Result<()> {
        let path = std::env::temp_dir().join(format!("tera-invalidate-{}", std::process::id()));
        let writable = File::create_new(&path)?;
        let readonly = File::open(&path)?;
        std::fs::remove_file(path)?;
        for (signal, phase, expected, reason) in [
            (None, None, None, "original setup error"),
            (
                Some(libc::SIGTERM),
                None,
                Some(143),
                "cancelled by signal 15",
            ),
            (
                Some(libc::SIGINT),
                Some("audit"),
                Some(130),
                "cancelled by signal 2",
            ),
            (
                None,
                Some("audit"),
                Some(124),
                "deadline exceeded during audit",
            ),
        ] {
            let (code, err) = startup_failure(
                io::Error::other("original setup error"),
                signal,
                phase,
                42,
                Err(io::Error::other("reap deadline exceeded")),
                Some(readonly.try_clone()?),
            );
            assert_eq!(code, expected);
            let failure = err
                .get_ref()
                .unwrap()
                .downcast_ref::<StartupFailure>()
                .unwrap();
            assert_eq!(failure.primary.to_string(), "original setup error");
            assert!(failure.reap_error.is_some() && failure.invalidation_error.is_some());
            let message = err.to_string();
            assert!(message.contains(reason) && message.contains("reap deadline exceeded"));
            assert!(
                message.contains("audit invalidation failed") && !message.contains("reaped child")
            );
        }
        writable.set_len(4)?;
        let _ = startup_failure(
            io::Error::other("setup"),
            None,
            None,
            42,
            Err(io::ErrorKind::TimedOut.into()),
            Some(writable),
        );
        assert_eq!(readonly.metadata()?.len(), 0);
        Ok(())
    }
}
