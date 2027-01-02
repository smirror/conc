use std::fs;
use std::io;
use std::io::Read;
use std::os::fd::FromRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::thread::sleep;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::state::{self, State};
use crate::{artifact, linux::Budget, trusted};

#[derive(Serialize, Deserialize)]
#[serde(rename = "Parent")]
struct Parent {
    pid: u32,
    dev: u64,
    ino: u64,
    generation: u64,
}

pub(super) fn publish(control: &Path, budget: &Budget, s: &State) -> io::Result<()> {
    let (dev, ino) = budget.identity()?;
    let marker = Parent {
        pid: std::process::id(),
        dev,
        ino,
        generation: s.generation,
    };
    let bytes = serde_json::to_vec(&marker).map_err(io::Error::other)?;
    let path = control.join("budget");
    fs::File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .and_then(|mut f| {
            use std::io::Write;
            f.write_all(&bytes)
        })
}

pub(super) fn parent(control: &Path, s: &State) -> io::Result<PathBuf> {
    let path = control.join("budget");
    let marker: Parent = serde_json::from_reader(trusted::file(&path)?.take(1024))?;
    if marker.generation != s.generation {
        return Err(io::Error::other("generation mismatch"));
    }
    if marker.pid <= 1 {
        return Err(io::Error::other("invalid pid"));
    }

    let cgroup_path = PathBuf::from(format!("/sys/fs/cgroup/conc-{}", marker.pid));
    let meta = fs::symlink_metadata(&cgroup_path)?;
    use std::os::unix::fs::MetadataExt;
    if meta.dev() != marker.dev || meta.ino() != marker.ino {
        return Err(io::Error::other("cgroup identity mismatch"));
    }
    if !meta.is_dir() {
        return Err(io::Error::other("cgroup path is not a directory"));
    }

    let mut ready = String::new();
    trusted::file(&control.join("ready"))?
        .take(32)
        .read_to_string(&mut ready)?;
    let main_pid: u32 = ready.trim().parse().map_err(io::Error::other)?;
    if main_pid <= 1 {
        return Err(io::Error::other("invalid pid"));
    }
    // SAFETY: SYS_pidfd_open is a stable Linux syscall; raw fd is immediately
    // wrapped in OwnedFd so it cannot leak on early return.
    let pidfd: std::os::fd::OwnedFd = {
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, main_pid as libc::pid_t, 0i32) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        unsafe { std::os::fd::OwnedFd::from_raw_fd(fd as std::os::fd::RawFd) }
    };
    let cgroup = fs::read_to_string(format!("/proc/{}/cgroup", main_pid))?;
    let status = fs::read_to_string(format!("/proc/{}/status", main_pid))?;
    let prefix = format!("0::/conc-{}/conc-", marker.pid);
    let _child_pid: u32 = cgroup
        .strip_suffix('\n')
        .and_then(|line| line.strip_prefix(&prefix))
        .ok_or_else(|| io::Error::other("cgroup mismatch"))?
        .parse::<u32>()
        .map_err(io::Error::other)?;
    let state_val = status
        .lines()
        .find_map(|l| {
            l.strip_prefix("State:")
                .map(|s| s.split_whitespace().next().unwrap_or("").to_string())
        })
        .ok_or_else(|| io::Error::other("missing State"))?;
    if matches!(state_val.as_str(), "Z" | "X" | "x") {
        return Err(io::Error::other("process in terminal state"));
    }
    // SAFETY: poll is async-signal-safe and only reads the fd state; no signals
    // are sent and the fd remains valid for the duration of this call.
    {
        use std::os::fd::AsRawFd;
        let mut pfd = libc::pollfd {
            fd: pidfd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ret = unsafe { libc::poll(&mut pfd as *mut libc::pollfd, 1, 0) };
        if ret != 0 {
            return Err(io::Error::other("process exited before gate completed"));
        }
    }
    Ok(cgroup_path)
}

pub(super) fn transition(dir: &Path, s: &State) -> io::Result<fs::File> {
    use std::os::unix::fs::MetadataExt;
    state::verify_layer(dir, s)?;
    let layer_path = dir.join("layer");
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&layer_path)?;
    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    loop {
        match file.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) => {
                if std::time::Instant::now() >= deadline {
                    return Err(io::Error::other("transition lock timed out"));
                }
                sleep(Duration::from_millis(5));
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(e),
        }
    }
    let m = file.metadata()?;
    if m.dev() != s.layer_dev || m.ino() != s.layer_ino {
        return Err(io::Error::other("layer identity mismatch after lock"));
    }
    let current = state::load(dir)?;
    if current.phase != "starting"
        || current.generation != s.generation
        || current.layer_dev != s.layer_dev
        || current.layer_ino != s.layer_ino
    {
        return Err(io::Error::other("state mismatch in transition"));
    }
    Ok(file)
}

pub(super) fn drain(dir: &Path, s: &State, control: &Path) -> io::Result<()> {
    let transition = transition(dir, s)?;
    let stop = control.join("stop");
    match fs::File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&stop)
    {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    drop(transition);

    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        if std::time::Instant::now() >= deadline {
            return Err(io::Error::other("drain timed out waiting for lock"));
        }
        if let Some(_guard) = state::lock(control)? {
            if artifact::present(&control.join("extra"))? {
                return Err(io::Error::other("exec recovery required"));
            }
            let budget = crate::trusted::file(&control.join("budget"))?;
            match budget.try_lock() {
                Ok(()) => return Ok(()),
                Err(std::fs::TryLockError::WouldBlock) => (),
                Err(std::fs::TryLockError::Error(e)) => return Err(e),
            }
        }
        sleep(Duration::from_millis(10));
    }
}
