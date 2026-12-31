//! Recorders own scratch outside the forked supervisor. Defer cancellation in
//! this single-threaded process until the supervisor has reaped the workload.
use std::{fs, io, path::Path};

// Keep failed recovery distinct from an ordinary cancellation through every
// layer that owns a workspace. A surviving writer must not race rollback.
#[derive(Debug)]
struct Unreaped(String);

impl std::fmt::Display for Unreaped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Unreaped {}

pub(crate) fn supervisor_failure(cause: io::Error, cleanup: io::Result<()>) -> io::Error {
    let message = format!("supervision interrupted: {cause}");
    match cleanup {
        Ok(()) => io::Error::new(io::ErrorKind::Interrupted, message),
        Err(err) => io::Error::new(
            io::ErrorKind::Interrupted,
            Unreaped(format!(
                "{message}; child cleanup unconfirmed: {err}; workspace retained"
            )),
        ),
    }
}

pub(crate) fn unreaped<T>(result: &io::Result<T>) -> bool {
    result
        .as_ref()
        .is_err_and(|err| err.get_ref().is_some_and(|e| e.is::<Unreaped>()))
}

pub(crate) fn prepare() -> io::Result<()> {
    crate::trials::defer_signals()?;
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
