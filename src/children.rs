//! Bounded recovery for single-threaded CLI subreapers. Each owns exactly
//! one active session, including any descendants orphaned during teardown.
use std::{
    fs, io,
    time::{Duration, Instant},
};

pub(crate) const CHILDREN: &str = "/proc/thread-self/children";

pub(crate) fn terminate(deadline: Instant, mut inspect: impl FnMut(i32)) -> io::Result<()> {
    // An original process group can miss adopted workers. Signal only verified
    // direct children, then rescan as their descendants are adopted.
    loop {
        // SAFETY: no status is needed on rollback. Never block, even after KILL.
        let reaped = unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) };
        if reaped == -1 {
            let error = io::Error::last_os_error();
            match error.raw_os_error() {
                Some(libc::ECHILD) => return Ok(()),
                Some(libc::EINTR) => (),
                _ => return Err(error),
            }
        }
        if reaped == 0 {
            let children = fs::read_to_string(CHILDREN)?;
            for child in children.split_whitespace() {
                let pid = child.parse::<i32>().map_err(io::Error::other)?;
                // SAFETY: only a positive, live, waitable child. No other
                // thread can reap it and allow PID reuse before the signal.
                if pid <= 0
                    || unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) } != 0
                {
                    continue;
                }
                inspect(pid);
                // SAFETY: the PID remains pinned even if the child exits.
                if unsafe { libc::kill(pid, libc::SIGKILL) } == -1 {
                    let error = io::Error::last_os_error();
                    if error.raw_os_error() != Some(libc::ESRCH) {
                        return Err(error);
                    }
                }
            }
        }
        if Instant::now() >= deadline {
            return Err(io::Error::other("reap deadline exceeded"));
        }
        if reaped == 0 {
            std::thread::sleep(
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(5)),
            );
        }
    }
}
