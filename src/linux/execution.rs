//! Owner of the cloned child's PID and pidfd for the duration of supervision.
//! The numeric PID is valid only until the direct child is reaped; the pidfd
//! guards kernel-level signal delivery but does not pin PID reuse after reap.
use std::{io, os::fd::OwnedFd};

pub(super) struct Execution {
    pid: libc::pid_t,
    /// Owned pidfd from clone3 CLONE_PIDFD; closed when this value is dropped.
    pidfd: OwnedFd,
}

impl Execution {
    /// Internal constructor. Caller invariant: pid and pidfd come from the
    /// same clone3 call in the parent; pid is positive and unreaped.
    pub(super) fn new(pid: libc::pid_t, pidfd: OwnedFd) -> Self {
        assert!(pid > 0, "Execution requires a positive pid");
        Self { pid, pidfd }
    }

    pub(super) fn pid(&self) -> libc::pid_t {
        self.pid
    }

    pub(super) fn pidfd(&self) -> &OwnedFd {
        &self.pidfd
    }

    /// Send a signal via pidfd_send_signal.
    /// Returns `true` if delivered (return value 0), `false` for ESRCH
    /// (process already gone; caller must not mark injected or stop_sent).
    /// All other errors propagate.
    pub(super) fn signal(&self, signal: i32) -> io::Result<bool> {
        use std::os::fd::AsRawFd;
        // SAFETY: pidfd is owned and valid; null siginfo selects default info.
        let ret = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                self.pidfd.as_raw_fd(),
                signal,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        };
        if ret == 0 {
            return Ok(true);
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ESRCH) {
            return Ok(false);
        }
        Err(io::Error::new(
            err.kind(),
            format!("pidfd_send_signal: {err}"),
        ))
    }

    /// Consume the Execution and wait for the child after SIGKILL has been
    /// sent. Delegates to reap::after_kill; PID is safe here because the
    /// child has not yet been reaped.
    pub(super) fn after_kill(self, timed_out: bool) -> io::Result<i32> {
        super::reap::after_kill(self.pid, timed_out)
    }
}

#[cfg(test)]
mod tests;
