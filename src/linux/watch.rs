use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use libc::{pollfd, POLLIN};
use serde::Deserialize;

use crate::trusted;

pub(super) struct Watch([OwnedFd; 2]);

#[derive(Deserialize)]
struct Owner {
    pid: u32,
}

fn open_pidfd(pid: u32) -> io::Result<OwnedFd> {
    if pid <= 1 {
        return Err(io::Error::other("invalid pid"));
    }
    let pid_i32 = i32::try_from(pid).map_err(io::Error::other)?;
    if pid_i32 < 0 {
        return Err(io::Error::other("invalid pid"));
    }
    // SAFETY: SYS_pidfd_open is a stable Linux syscall; the raw fd is
    // immediately wrapped in OwnedFd so it cannot leak on early return.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid_i32, 0i32) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let raw = fd as std::os::fd::RawFd;
    // SAFETY: fd is a valid newly-opened file descriptor owned by us.
    Ok(unsafe { OwnedFd::from_raw_fd(raw) })
}

impl Watch {
    pub(super) fn leader(&self) -> &OwnedFd {
        &self.0[0]
    }
    pub(super) fn live(control: &Path) -> io::Result<Self> {
        Self::from_control(control)
    }
    pub(super) fn open(control: Option<&Path>) -> io::Result<Option<Self>> {
        let path = match control {
            Some(p) => p,
            None => return Ok(None),
        };
        if !path.ends_with("extra") {
            return Ok(None);
        }
        let control = path
            .parent()
            .ok_or_else(|| io::Error::other("missing control parent"))?;

        Self::from_control(control).map(Some)
    }

    fn from_control(control: &Path) -> io::Result<Self> {
        let mut ready = String::new();
        trusted::file(&control.join("ready"))?
            .take(32)
            .read_to_string(&mut ready)?;
        let main_pid: u32 = ready.trim().parse().map_err(io::Error::other)?;
        if main_pid <= 1 {
            return Err(io::Error::other("invalid pid"));
        }

        let owner: Owner = {
            let mut buf = String::new();
            trusted::file(&control.join("budget"))?
                .take(1024)
                .read_to_string(&mut buf)?;
            serde_json::from_str(&buf).map_err(io::Error::other)?
        };
        if owner.pid <= 1 {
            return Err(io::Error::other("invalid owner pid"));
        }

        let main_fd = open_pidfd(main_pid)?;
        let owner_fd = open_pidfd(owner.pid)?;

        let cgroup = std::fs::read_to_string(format!("/proc/{main_pid}/cgroup"))?;
        let prefix = format!("0::/conc-{}/conc-", owner.pid);
        let leaf: u32 = cgroup
            .strip_suffix('\n')
            .and_then(|line| line.strip_prefix(&prefix))
            .ok_or_else(|| io::Error::other("membership mismatch"))?
            .parse()
            .map_err(io::Error::other)?;
        if leaf == 0 {
            return Err(io::Error::other("missing leaf"));
        }
        if control.join("stop").try_exists()? {
            return Err(io::Error::other("container stopping"));
        }
        // SAFETY: AsRawFd gives us the raw fd for poll; no ownership transfer.
        for fd in [main_fd.as_raw_fd(), owner_fd.as_raw_fd()] {
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
            if flags < 0 || (flags & libc::FD_CLOEXEC) == 0 {
                return Err(io::Error::other("pidfd not CLOEXEC"));
            }
            let mut pfd = pollfd {
                fd,
                events: POLLIN,
                revents: 0,
            };
            // SAFETY: pfd is a valid pollfd; we check for terminal state now.
            let r = unsafe { libc::poll(&mut pfd, 1, 0) };
            if r != 0 {
                return Err(io::Error::other("pid already ended at open"));
            }
        }

        Ok(Watch([main_fd, owner_fd]))
    }

    pub(super) fn ended(&self) -> bool {
        // SAFETY: AsRawFd gives borrowed fd values valid for the poll call;
        // no ownership is transferred and the fds remain open after poll.
        let mut pfds = [
            pollfd {
                fd: self.0[0].as_raw_fd(),
                events: POLLIN,
                revents: 0,
            },
            pollfd {
                fd: self.0[1].as_raw_fd(),
                events: POLLIN,
                revents: 0,
            },
        ];
        let r = unsafe { libc::poll(pfds.as_mut_ptr(), 2, 0) };
        r != 0
    }
}

pub(super) fn aborted(extra: &Path) -> io::Result<()> {
    if !extra.ends_with("extra") {
        return Err(io::Error::other("invalid extra path"));
    }
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(extra.join("aborted"))?;
    Ok(())
}
