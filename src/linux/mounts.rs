use super::check;
use std::{env, io, ptr};

// Called only after clone3(CLONE_NEWNS), with cwd already set to the rootfs.
pub(super) fn enter() -> io::Result<()> {
    // SAFETY: all paths are NUL-terminated; these mounts have no data argument.
    unsafe {
        check(
            libc::mount(
                ptr::null(),
                c"/".as_ptr(),
                ptr::null(),
                libc::MS_REC | libc::MS_PRIVATE,
                ptr::null(),
            ) as _,
            "make mounts private",
        )?;
        let here = c".".as_ptr();
        check(
            libc::mount(here, here, ptr::null(), libc::MS_BIND, ptr::null()) as _,
            "bind rootfs",
        )?;
        // Re-enter the new bind mount, not the directory underneath it.
        env::set_current_dir(env::current_dir()?)?;
        // A new user namespace must still see the original proc mount when the
        // kernel checks whether a fresh procfs would expose more of the system.
        check(
            libc::mount(
                c"proc".as_ptr(),
                c"proc".as_ptr(),
                c"proc".as_ptr(),
                libc::MS_NOSUID | libc::MS_NOEXEC | libc::MS_NODEV,
                ptr::null(),
            ) as _,
            "mount /proc",
        )?;
        // pivot_root(2)'s stacked-mount idiom avoids writing a put_old directory.
        check(
            libc::syscall(libc::SYS_pivot_root, here, here),
            "pivot_root",
        )?;
        check(
            libc::umount2(here, libc::MNT_DETACH) as _,
            "detach old root",
        )?;
        env::set_current_dir("/")
    }
}

pub(super) fn scratch(bytes: u64) -> io::Result<()> {
    if !std::fs::symlink_metadata("/scratch")?.is_dir() {
        return Err(io::Error::other("/scratch must be a real directory"));
    }
    let options = std::ffi::CString::new(format!("size={bytes},mode=1777"))?;
    // SAFETY: the mount data is a NUL-terminated option string, not user-supplied flags.
    unsafe {
        check(
            libc::mount(
                c"tmpfs".as_ptr(),
                c"/scratch".as_ptr(),
                c"tmpfs".as_ptr(),
                libc::MS_NOSUID | libc::MS_NOEXEC | libc::MS_NODEV,
                options.as_ptr().cast(),
            ) as _,
            "mount /scratch",
        )
    }
}
