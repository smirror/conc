//! Linux application side of `terra checkpoint`. Include in the native application,
//! not in the supervisor. The protocol carries only synchronization, PIDs and status.
use std::{
    env,
    io::{self, Read, Write},
    os::{fd::FromRawFd, unix::net::UnixStream},
};

unsafe extern "C" {
    fn fork() -> i32;
    fn waitpid(pid: i32, status: *mut i32, flags: i32) -> i32;
    fn _exit(code: i32) -> !;
}

/// Returns once in the original and once per restore, in separate writable roots.
///
/// # Safety
/// Call once in a single-threaded, fork-safe application launched by `terra checkpoint`.
/// Reserve stdin exclusively for this protocol. Close application files and flush
/// writes before calling. No shared mappings, subprocesses or concurrent writers.
pub unsafe fn checkpoint() -> io::Result<&'static str> {
    // SAFETY: the launcher passes ownership of its connected socket on fd 0.
    let mut control = unsafe { UnixStream::from_raw_fd(0) };
    control.write_all(b"!")?;
    // Files captured while the application was blocked.
    expect(&mut control, b'F')?;
    // SAFETY: the caller guarantees single-threaded, fork-safe execution.
    let (name, root) = match unsafe { fork() } {
        -1 => return Err(io::Error::last_os_error()),
        0 => match serve(&mut control) {
            Ok(branch) => branch,
            // Never unwind through application code in the keeper.
            Err(_) => unsafe { _exit(125) },
        },
        _ => ("original", "."),
    };
    drop(control);
    std::os::unix::fs::chroot(root)?;
    env::set_current_dir("/")?;
    Ok(name)
}

fn expect(control: &mut UnixStream, command: u8) -> io::Result<()> {
    let mut byte = [0];
    control.read_exact(&mut byte)?;
    if byte != [command] {
        return Err(io::Error::other("unexpected checkpoint command"));
    }
    Ok(())
}

// Only a new child returns. The in-memory template never runs the continuation.
fn serve(control: &mut UnixStream) -> io::Result<(&'static str, &'static str)> {
    control.write_all(&std::process::id().to_ne_bytes())?;
    for (name, root) in [("a", "../a"), ("b", "../b")] {
        expect(control, name.as_bytes()[0])?;
        // SAFETY: still single-threaded; wait only for the child just forked.
        let pid = unsafe { fork() };
        if pid == 0 {
            return Ok((name, root));
        }
        let mut status = 0i32;
        if pid < 0 || unsafe { waitpid(pid, &mut status, 0) } != pid {
            return Err(io::Error::last_os_error());
        }
        control.write_all(&pid.to_ne_bytes())?;
        control.write_all(&status.to_ne_bytes())?;
    }
    // SAFETY: terminate just the template without running application destructors.
    unsafe { _exit(0) }
}
