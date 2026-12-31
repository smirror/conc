//! Recorders own scratch outside the forked supervisor. Defer cancellation in
//! this single-threaded process until the supervisor has reaped the workload.
use std::{fs, io, path::Path};

pub(crate) fn prepare() -> io::Result<()> {
    crate::trials::defer_signals()?;
    // A non-interactive shell may start background jobs with INT/QUIT ignored.
    // SAFETY: the signals are blocked and the CLI owns their dispositions.
    for signal in [libc::SIGINT, libc::SIGQUIT, libc::SIGTERM, libc::SIGHUP] {
        if unsafe { libc::signal(signal, libc::SIG_DFL) } == libc::SIG_ERR {
            return Err(io::Error::last_os_error());
        }
    }
    check()
}

pub(crate) fn check() -> io::Result<()> {
    crate::trials::uninterrupted().map_err(|err| {
        if err.kind() == io::ErrorKind::Interrupted {
            io::Error::new(err.kind(), "recording or replay interrupted")
        } else {
            err
        }
    })
}

pub(crate) fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

// Run all cleanup even on failure and retain the primary diagnostic.
pub(crate) fn finish<T>(result: io::Result<T>, cleanup: io::Result<()>) -> io::Result<T> {
    match (result, cleanup) {
        (result, Ok(())) => result,
        (Ok(_), Err(err)) => Err(err),
        (Err(err), Err(cleanup)) => Err(io::Error::new(
            err.kind(),
            format!("{err}; cleanup: {cleanup}"),
        )),
    }
}
