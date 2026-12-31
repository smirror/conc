use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs, io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    path::{Path, PathBuf},
};

#[derive(Deserialize, Serialize)]
pub(super) struct State {
    pub version: String,
    pub bundle: PathBuf,
    pub annotations: BTreeMap<String, String>,
    pub pid: libc::pid_t,
    start_ticks: u64,
    boot_id: String,
}

pub(super) fn boot_id() -> io::Result<String> {
    fs::read_to_string("/proc/sys/kernel/random/boot_id")
}

fn start_ticks(pid: libc::pid_t) -> io::Result<u64> {
    // Field 2 (comm) can contain whitespace, ')' and non-UTF8 bytes.
    let stat = fs::read(format!("/proc/{pid}/stat"))?;
    stat.rsplitn(2, |&b| b == b')')
        .next()
        .and_then(|tail| {
            tail.split(|b| b.is_ascii_whitespace())
                .filter(|s| !s.is_empty())
                .nth(22 - 3)
        })
        .and_then(|n| std::str::from_utf8(n).ok()?.parse().ok())
        .ok_or_else(|| io::Error::other("invalid /proc stat"))
}

impl State {
    pub fn save(
        dir: &Path,
        bundle: &Path,
        config: &super::config::Config,
        pid: libc::pid_t,
    ) -> io::Result<()> {
        let state = Self {
            version: config.oci_version.clone(),
            bundle: bundle.to_owned(),
            annotations: config.annotations.clone(),
            pid,
            start_ticks: start_ticks(pid)?,
            boot_id: boot_id()?,
        };
        fs::write(dir.join("conc.json"), serde_json::to_vec(&state)?)
    }

    pub fn load(dir: &Path) -> io::Result<Self> {
        Ok(serde_json::from_slice(&fs::read(dir.join("conc.json"))?)?)
    }

    pub fn live(&self) -> io::Result<Option<Process>> {
        if self.boot_id != boot_id()? {
            return Ok(None);
        }
        // Pin first, then compare the saved identity. No later signal uses the numeric PID.
        // SAFETY: pidfd_open has no pointer arguments and returns a new fd on success.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, self.pid, 0u32) };
        if fd == -1 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::ESRCH) {
                return Ok(None);
            }
            return Err(err);
        }
        // SAFETY: this is the unique descriptor returned by pidfd_open above.
        let process = Process(unsafe { OwnedFd::from_raw_fd(fd as _) });
        match start_ticks(self.pid) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
            Ok(ticks) if ticks != self.start_ticks || process.exited(0)? => Ok(None),
            Ok(_) => Ok(Some(process)),
        }
    }
}

pub(super) struct Process(OwnedFd);

impl Process {
    // A pidfd also becomes readable for a zombie, before its new parent reaps it.
    fn exited(&self, timeout_ms: i32) -> io::Result<bool> {
        let mut fd = libc::pollfd {
            fd: self.0.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: fd points to one initialized pollfd.
        match unsafe { libc::poll(&mut fd, 1, timeout_ms) } {
            -1 => Err(io::Error::last_os_error()),
            0 => Ok(false),
            _ if fd.revents & (libc::POLLIN | libc::POLLHUP) != 0 => Ok(true),
            _ => Err(io::Error::other("unexpected pidfd event")),
        }
    }

    pub fn signal(&self, signal: i32) -> io::Result<()> {
        // SAFETY: the pidfd stays open and there is no custom siginfo.
        let sent = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                self.0.as_raw_fd(),
                signal,
                std::ptr::null::<libc::siginfo_t>(),
                0u32,
            )
        };
        if sent == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn terminate(&self) -> io::Result<()> {
        if let Err(e) = self.signal(libc::SIGKILL) {
            if e.raw_os_error() != Some(libc::ESRCH) {
                return Err(e);
            }
        }
        if !self.exited(5000)? {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "init has not exited",
            ));
        }
        Ok(())
    }
}
