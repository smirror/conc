//! The recorder owns scratch and must outlive the supervisor, even when the
//! latter can no longer enforce the workload deadline or reap its own child.
use super::{group::Group, launch, reap};
use crate::{children, replay::cancel, trials, Run, RUNTIME_ERROR};
use std::{
    fs, io,
    time::{Duration, Instant},
};

pub(crate) fn execute(request: Run) -> io::Result<u8> {
    let limit = request
        .config
        .timeout_ms
        .ok_or_else(|| io::Error::other("missing supervisor deadline"))?;
    fs::File::open(children::CHILDREN)?;
    // SAFETY: this single-threaded CLI owns one trial at a time. No other
    // child can be adopted while the recorder is recovering its supervisor.
    if unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) } < 0 {
        return Err(io::Error::last_os_error());
    }
    // Keep ownership here, not in a process that might have to be killed.
    let group = Group::create(&request.config.limits)?;
    // Allow for pre-clone setup and the supervisor's own bounded reap.
    let end = Instant::now() + Duration::from_millis(limit.into()) + Duration::from_secs(2);
    // SAFETY: the forked supervisor changes cwd and masks and never returns.
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return Err(io::Error::last_os_error());
    }
    if pid == 0 {
        let code = launch(request, None, group.as_ref()).unwrap_or_else(|e| {
            eprintln!("tera: {e}");
            RUNTIME_ERROR
        });
        // SAFETY: exit only this child, without flushing inherited streams.
        unsafe { libc::_exit(code.into()) }
    }
    match wait(pid, end) {
        Ok(code) => Ok(code),
        Err(err) => {
            let interrupted = io::Error::new(
                io::ErrorKind::Interrupted,
                format!("supervision interrupted: {err}"),
            );
            cancel::finish(
                Err(interrupted),
                children::terminate(Instant::now() + reap::BUDGET, |_| {}),
            )
        }
    }
}

fn wait(pid: libc::pid_t, end: Instant) -> io::Result<u8> {
    loop {
        trials::uninterrupted()?;
        let mut status = 0;
        // SAFETY: status is writable; pid is our unreaped supervisor.
        let result = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG | libc::WUNTRACED) };
        if result == pid {
            if libc::WIFSTOPPED(status) {
                return Err(io::Error::other("supervisor stopped"));
            }
            if !libc::WIFEXITED(status) {
                return Err(io::Error::other("supervisor terminated by signal"));
            }
            // A normal status is not proof that the supervisor reaped the
            // workload. Do not commit or race rollback with an adopted writer.
            // SAFETY: no status is needed for an unexpected remaining child.
            if unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) } == -1
                && io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD)
            {
                return Ok(libc::WEXITSTATUS(status) as u8);
            }
            return Err(io::Error::other("supervisor left a child"));
        }
        if result < 0 {
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        }
        let remaining = end.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "supervisor deadline exceeded",
            ));
        }
        std::thread::sleep(remaining.min(Duration::from_millis(5)));
    }
}

#[test]
fn independent_deadline_for_unresponsive_supervisor() -> io::Result<()> {
    use std::process::{Command, Stdio};
    // No stop notification or cancellation: an unresponsive supervisor must
    // still be detected by the outer clock. Use only our own test child.
    let mut child = Command::new("/bin/sh")
        .args(["-c", "read line"])
        .stdin(Stdio::piped())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_millis(25);
    let result = wait(child.id() as _, deadline);
    let finished = Instant::now();
    drop(child.stdin.take());
    child.wait()?;
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
    assert!(finished >= deadline && finished.duration_since(deadline) < reap::BUDGET);
    Ok(())
}
