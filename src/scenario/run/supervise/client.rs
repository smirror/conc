//! One synthetic exchange, advanced only by the supervisor's wait loop.
use crate::scenario::service::{Receipt, Stdio};
use std::{
    fs::File,
    io::{self, Write},
    os::{fd::AsRawFd, unix::fs::FileExt},
    path::Path,
    process::ChildStdin,
    time::Instant,
};

pub(in crate::scenario::run) struct Client {
    protocol: Stdio,
    stdout: File,
    receipt: Receipt,
    deadline: Instant,
    valid_exit: bool,
}

// The supervisor also holds a read end until it exits. A successful write
// proves only queuing. On Linux FIONREAD works on either end of a pipe and
// reports unread bytes even after the last reader has closed.
fn consumed(stdin: &ChildStdin) -> bool {
    let mut bytes: libc::c_int = -1;
    // SAFETY: live pipe fd; FIONREAD writes exactly one int.
    let result = unsafe { libc::ioctl(stdin.as_raw_fd(), libc::FIONREAD, &mut bytes) };
    result == 0 && bytes == 0
}

impl Client {
    pub(in crate::scenario::run) fn new(dir: &Path, protocol: Stdio) -> io::Result<Self> {
        let stdout = File::open(dir.join("stdout"))?;
        if !stdout.metadata()?.is_file() {
            return Err(io::Error::other("expected regular client output"));
        }
        Ok(Self {
            protocol,
            stdout,
            receipt: Receipt::default(),
            deadline: Instant::now(),
            valid_exit: false,
        })
    }

    pub(super) fn start(&mut self) {
        self.deadline = Instant::now() + self.protocol.ready_timeout;
    }

    // A partial line can span polls. Never read beyond the current stage,
    // and never move the writer's offset or include output in diagnostics.
    fn complete(&self, expected: &[u8]) -> io::Result<bool> {
        let mut buf = [0; 64];
        let n = self.stdout.read_at(&mut buf[..expected.len()], 0)?;
        if !self.protocol.valid_prefix(expected, &buf[..n])
            || self.stdout.metadata()?.len() > expected.len() as u64
        {
            return Err(io::Error::other("unexpected client transcript"));
        }
        Ok(n == expected.len())
    }

    pub(super) fn poll(&mut self, stdin: &mut ChildStdin) -> io::Result<()> {
        let r = &self.receipt;
        let expected = if r.stop_sent {
            self.protocol.response(true)
        } else if r.requested {
            self.protocol.response(false)
        } else {
            self.protocol.ready
        };
        let complete = self.complete(expected)?;
        let now = Instant::now();
        if complete && r.requested && !consumed(stdin) {
            return Err(io::Error::other("service did not consume its command"));
        }
        if r.response_valid && !r.stop_sent {
            if !complete {
                return Err(io::Error::other("lost client response"));
            }
            if now >= self.deadline {
                self.receipt.waited = true;
                stdin.write_all(self.protocol.stop)?;
                self.receipt.stop_sent = true;
                self.deadline = Instant::now() + self.protocol.stop_timeout;
            }
        } else if now >= self.deadline {
            return Err(io::ErrorKind::TimedOut.into());
        } else if complete && !r.requested {
            self.receipt.ready = true;
            // SAFETY: this is the parent's private pipe writer, live for
            // both calls. Both commands fit in a single atomic pipe write.
            let fd = stdin.as_raw_fd();
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
            {
                return Err(io::Error::last_os_error());
            }
            crate::trials::uninterrupted()?;
            stdin.write_all(self.protocol.request)?;
            self.receipt.requested = true;
            self.deadline = Instant::now() + self.protocol.response_timeout;
        } else if complete && !r.response_valid {
            self.receipt.response_valid = true;
            self.deadline = now + self.protocol.hold;
        }
        Ok(())
    }

    pub(super) fn exited(&mut self, stdin: Option<&ChildStdin>) {
        if !stdin.is_some_and(consumed) {
            return;
        }
        // The process can return between two polls. Preserve a response
        // already delivered, but never infer the hold or STOP handshake.
        if self.receipt.requested
            && !self.receipt.response_valid
            && Instant::now() < self.deadline
            && self
                .complete(self.protocol.response(false))
                .unwrap_or(false)
        {
            self.receipt.response_valid = true;
        }
        self.valid_exit = self.receipt.stop_sent
            && Instant::now() < self.deadline
            && self.complete(self.protocol.response(true)).unwrap_or(false);
    }

    pub(in crate::scenario::run) fn finish(mut self, exit_ok: bool) -> Receipt {
        self.receipt.stopped = exit_ok && self.valid_exit;
        self.receipt
    }
}
