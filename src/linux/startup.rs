//! Wait for setup and exec without forwarding cancellation to an unready PID 1.
use super::{check, expired};
use std::{
    io::{self, Read},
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

pub fn verify_phase(pid: libc::pid_t, before: bool) -> io::Result<()> {
    let stat = std::fs::read(format!("/proc/{pid}/stat"))?;
    if fork_only(&stat)? != before {
        return Err(io::Error::other("cannot confirm exec transition"));
    }
    Ok(())
}

pub(super) struct Startup {
    signals: OwnedFd,
    pub cancelled: Option<i32>,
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

    pub fn wait(&mut self, gate: &UnixStream, deadline: Option<Instant>) -> io::Result<()> {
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
                // Once exec has closed the fd, leave concurrent signals pending
                // for normal application supervision instead of aborting setup.
                return Ok(());
            }
            if fds[0].revents != 0 {
                self.check_cancel()?;
            }
        }
    }

    pub fn check_cancel(&mut self) -> io::Result<()> {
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
    pub fn executed(
        &mut self,
        gate: &mut UnixStream,
        pid: libc::pid_t,
        deadline: Option<Instant>,
    ) -> io::Result<bool> {
        self.wait(gate, deadline)?;
        let mut ack = [0];
        gate.read_exact(&mut ack)?;
        if ack != *b"+" {
            return Err(io::Error::other("missing launch acknowledgement"));
        }
        self.wait(gate, deadline)?;
        match gate.read(&mut ack)? {
            0 => verify_phase(pid, false).map(|()| true),
            1 if ack == *b"!" => Ok(false),
            _ => Err(io::Error::other("invalid exec status")),
        }
    }
}

#[test]
fn distinguish_exec_from_child_death() -> io::Result<()> {
    assert!(fork_only(b"2 (abc) \xff) Z 1 2 3 4 5 65 0")?);
    assert!(!fork_only(b"2 (tera) Z 1 2 3 4 5 1 0")?);
    assert!(fork_only(b"2 (tera) Z 1 2").is_err());
    Ok(())
}

#[test]
fn consume_queued_exec_before_cancellation_or_deadline() -> io::Result<()> {
    use std::io::Write;
    let (signal, mut sender) = UnixStream::pair()?;
    let mut wait = Startup {
        signals: signal.into(),
        cancelled: None,
    };
    let (mut parent, mut child) = UnixStream::pair()?;
    child.write_all(b"+")?;
    drop(child);
    sender.write_all(b"pending")?;
    assert!(wait.executed(&mut parent, std::process::id() as _, Some(Instant::now()))?);
    assert!(wait.cancelled.is_none());
    Ok(())
}
