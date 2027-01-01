//! While workers overlap, each may signal only its own process group. Once
//! all supervisors have finished or been stopped, also reap adopted children
//! that changed group before inspecting or discarding any workspace.
use crate::{children, plan::Config, trials::uninterrupted};
use std::{
    fs::{self, File},
    io,
    os::unix::{fs::MetadataExt, process::CommandExt},
    path::PathBuf,
    process::Command,
    time::{Duration, Instant},
};

const GRACE: Duration = Duration::from_secs(1);

pub(super) fn prepare() -> io::Result<()> {
    // SAFETY: called before spawning workers. If a supervisor dies, its
    // children become waitable here rather than being left to the host init.
    if unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

// Do not remove a cgroup merely because its name resembles the supervisor's.
// The trusted launcher holds the exact directory fd across clone and wait.
pub(super) struct Recovery(PathBuf, File);

impl Recovery {
    fn pin(parent: &std::path::Path, pid: i32, recording: bool) -> io::Result<Option<Self>> {
        let path = parent.join(format!("conc-{pid}"));
        let dir = match File::open(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            other => other?,
        };
        let id = dir.metadata()?;
        let mut owners = vec![pid];
        if recording {
            let children = fs::read_to_string(format!("/proc/{pid}/task/{pid}/children"))?;
            owners.extend(
                children
                    .split_whitespace()
                    .filter_map(|n| n.parse::<i32>().ok()),
            );
        }
        for owner in owners {
            for entry in fs::read_dir(format!("/proc/{owner}/fd"))? {
                if fs::metadata(entry?.path())
                    .is_ok_and(|m| (m.dev(), m.ino()) == (id.dev(), id.ino()))
                {
                    return Ok(Some(Self(path, dir)));
                }
            }
        }
        Err(io::Error::other(
            "cannot verify supervisor cgroup ownership",
        ))
    }

    pub(super) fn remove(self) -> io::Result<()> {
        let id = self.1.metadata()?;
        let current = match fs::symlink_metadata(&self.0) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            other => other?,
        };
        if (current.dev(), current.ino()) != (id.dev(), id.ino()) {
            return Err(io::Error::other("supervisor cgroup replaced"));
        }
        fs::remove_dir(self.0)
    }
}

pub(super) struct Outcome {
    pub status: Result<i32, String>,
    pub recovery: io::Result<Option<Recovery>>,
}

// Call only after every worker has joined. The coordinator has no unrelated
// children, and no subsequent batch can start until this sweep succeeds.
pub(super) fn finish_batch() -> io::Result<bool> {
    // SAFETY: a nonblocking check for unexpected workers, including zombies.
    if unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) } == -1
        && io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD)
    {
        return Ok(false);
    }
    children::terminate(Instant::now() + GRACE, |_| {})?;
    Ok(true)
}

pub(super) fn execute(cmd: &mut Command, config: &Config, recording: bool) -> io::Result<Outcome> {
    let ms = config
        .timeout_ms
        .ok_or_else(|| io::Error::other("missing scenario deadline"))?;
    let parent = if config.limits.controls().next().is_some() {
        Some(config.limits.parent().canonicalize()?)
    } else {
        None
    };
    // Include bounded setup and recovery of the inner supervisor(s).
    let end = Instant::now()
        + Duration::from_millis(ms.into())
        + Duration::from_secs(if recording { 4 } else { 2 });
    wait(cmd, parent, recording, end)
}

fn wait(
    cmd: &mut Command,
    parent: Option<PathBuf>,
    recording: bool,
    end: Instant,
) -> io::Result<Outcome> {
    let mut child = cmd.process_group(0).spawn()?;
    let pid = child.id() as i32;
    let mut cancel_at = None;
    let mut pinned = None;
    let mut message = loop {
        // Keep even a killed supervisor waitable until its group is signalled:
        // the group leader's PID must not be reused during recovery.
        // SAFETY: waitid writes a siginfo record for this worker's child only.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let flags = libc::WNOHANG | libc::WNOWAIT | libc::WEXITED | libc::WSTOPPED;
        if unsafe { libc::waitid(libc::P_PID, pid as _, &mut info, flags) } < 0 {
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Ok(Outcome {
                    status: Err(format!("supervisor wait: {err}")),
                    recovery: Ok(pinned),
                });
            }
        }
        // SAFETY: a nonzero si_pid identifies the child event returned above.
        if unsafe { info.si_pid() } == pid {
            if info.si_code == libc::CLD_EXITED {
                // WNOWAIT still reserves the PID. A very short trial may
                // finish before the first pin. Only absence proves cleanup
                // then; a matching name is never authority to remove it.
                let recovery = match (pinned, parent.as_deref()) {
                    (None, Some(dir)) => {
                        match crate::artifact::present(&dir.join(format!("conc-{pid}"))) {
                            Ok(false) => Ok(None),
                            Ok(true) => {
                                Err(io::Error::other("unverified supervisor cgroup remains"))
                            }
                            Err(e) => Err(e),
                        }
                    }
                    (proof, _) => Ok(proof),
                };
                let code = child
                    .try_wait()?
                    .and_then(|s| s.code())
                    .ok_or_else(|| io::Error::other("missing supervisor exit"))?;
                return Ok(Outcome {
                    status: Ok(code),
                    recovery,
                });
            }
            if info.si_code == libc::CLD_STOPPED || info.si_code == libc::CLD_TRAPPED {
                break "supervisor stopped".to_string();
            }
            // SAFETY: this is an exit-by-signal event, not an empty siginfo.
            break format!("supervisor killed by signal {}", unsafe {
                info.si_status()
            });
        }
        if let (None, Some(parent)) = (&pinned, parent.as_deref()) {
            // The group may not yet exist. Retry ownership verification at
            // teardown, but retain proof now in case the supervisor dies.
            pinned = Recovery::pin(parent, pid, recording).ok().flatten();
        }
        if uninterrupted().is_err() {
            // Preserve the active batch's short audit/sample results, but
            // cancellation cannot be deferred for an arbitrary user timeout.
            cancel_at.get_or_insert_with(|| Instant::now() + GRACE);
        }
        let remaining = cancel_at
            .unwrap_or(end)
            .min(end)
            .saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break "supervisor deadline exceeded".to_string();
        }
        std::thread::sleep(remaining.min(Duration::from_millis(5)));
    };
    if cancel_at.is_some() || uninterrupted().is_err() {
        message.push_str("; trials interrupted");
    }
    let recovery = match (pinned, parent) {
        (None, Some(parent)) => Recovery::pin(&parent, pid, recording),
        (pinned, _) => Ok(pinned),
    };
    // Do not rely on group membership alone: finish_batch also waits for
    // processes outside this group, once there are no active peers.
    // SAFETY: process_group(0) created a new group. Its unreaped leader
    // pins the ID; other parallel workers and the coordinator are not in it.
    if unsafe { libc::kill(-pid, libc::SIGKILL) } < 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::ESRCH) {
            message.push_str(&format!("; stopping trial group: {err}"));
        }
    }
    Ok(Outcome {
        status: Err(message),
        recovery,
    })
}

#[test]
fn isolated_batch_recovery() -> io::Result<()> {
    use std::process::Stdio;
    // Even in a parallel test run never sweep another test's children.
    let name = "scenario::run::supervise::isolated_batch_recovery";
    if !std::env::args().skip(1).eq(["--exact", name]) {
        let output = Command::new(std::env::current_exe()?)
            .args(["--exact", name])
            .output()?;
        assert!(output.status.success(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        return Ok(());
    }
    prepare()?;
    // A child is still waitable after an apparently successful supervisor.
    // Model the post-adoption state without depending on process group IDs.
    let mut extra = Command::new("/bin/sh")
        .args(["-c", "read line"])
        .stdin(Stdio::piped())
        .spawn()?;
    assert!(super::sweep(false)?);
    assert_eq!(
        extra.try_wait().unwrap_err().raw_os_error(),
        Some(libc::ECHILD)
    );
    assert!(!super::sweep(false)?);
    // Simulate a very short successful supervisor leaving a directory it
    // never held open. Its name is not authority for us to delete it.
    let parent = std::env::temp_dir().join(format!("tera-unpinned-{}", std::process::id()));
    fs::create_dir(&parent)?;
    let mut short = Command::new("/bin/sh");
    short
        .args(["-c", "mkdir \"$1/conc-$$\"", "test"])
        .arg(&parent);
    let outcome = wait(
        &mut short,
        Some(parent.clone()),
        false,
        Instant::now() + Duration::from_secs(3),
    )?;
    assert_eq!(outcome.status.unwrap(), 0);
    assert!(outcome.recovery.is_err());
    let mut entries = fs::read_dir(&parent)?;
    let entry = entries.next().unwrap()?;
    assert!(entry.file_name().to_string_lossy().starts_with("conc-"));
    assert!(entries.next().is_none());
    fs::remove_dir(entry.path())?;
    fs::remove_dir(parent)?;
    // Neither STOP nor cancellation is needed to enforce the outer clock.
    let mut command = Command::new("/bin/sh");
    command.args(["-c", "read line"]).stdin(Stdio::piped());
    let end = Instant::now() + Duration::from_millis(25);
    let outcome = wait(&mut command, None, false, end)?;
    assert_eq!(outcome.status.unwrap_err(), "supervisor deadline exceeded");
    assert!(!super::sweep(true)?);
    assert!(Instant::now() >= end && end.elapsed() < GRACE);
    assert!(!super::sweep(false)?);
    Ok(())
}
