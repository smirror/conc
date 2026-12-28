use std::{fs, io, ptr};

// Probe with invalid operands: do not create a process, send a signal or close fds.
// A seccomp filter may also reject the real operation; never skip its error check.
pub(super) fn check_host(rootless: bool) -> io::Result<()> {
    for ns in ["pid", "mnt", "ipc", "uts"] {
        fs::read_link(format!("/proc/self/ns/{ns}"))
            .map_err(|e| io::Error::other(format!("cannot inspect {ns} namespace: {e}")))?;
    }
    let status = fs::read_to_string("/proc/self/status")?;
    let caps = status
        .lines()
        .find_map(|s| s.strip_prefix("CapEff:"))
        .and_then(|s| u64::from_str_radix(s.trim(), 16).ok())
        .ok_or_else(|| io::Error::other("cannot inspect effective capabilities"))?;
    const CAP_SYS_ADMIN: u64 = 1 << 21;
    if !rootless && caps & CAP_SYS_ADMIN == 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "namespace creation needs CAP_SYS_ADMIN",
        ));
    }
    // SAFETY: clone3 uses size zero, pidfd is invalid and the close range is empty.
    unsafe {
        probe(
            "clone3",
            libc::syscall(libc::SYS_clone3, ptr::null::<libc::clone_args>(), 0usize),
            libc::EINVAL,
        )?;
        probe(
            "pidfd_send_signal",
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                -1,
                0,
                ptr::null::<libc::siginfo_t>(),
                0,
            ),
            libc::EBADF,
        )?;
        probe(
            "close_range",
            libc::syscall(libc::SYS_close_range, 1u32, 0u32, 0u32),
            libc::EINVAL,
        )?;
    }
    Ok(())
}

fn probe(name: &str, result: libc::c_long, expected: i32) -> io::Result<()> {
    let err = io::Error::last_os_error();
    if result == -1 && err.raw_os_error() == Some(expected) {
        return Ok(());
    }
    Err(io::Error::other(format!(
        "{name} unavailable or filtered: {err}"
    )))
}
