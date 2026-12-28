//! Landlock does not mediate owner metadata changes such as chmod. Keep the
//! entire private root read-only, except for isolated output bind mounts.
use super::{check, Access};
use std::{
    ffi::CString,
    fs, io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::Path,
};

pub(super) fn open_dir(path: &Path) -> io::Result<OwnedFd> {
    open_dir_at(libc::AT_FDCWD, path)
}

fn open_dir_at(parent: libc::c_int, path: &Path) -> io::Result<OwnedFd> {
    let name = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: zero is a valid default for every open_how field.
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = (libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC) as _;
    how.resolve = libc::RESOLVE_NO_SYMLINKS;
    // SAFETY: name and how live through the call. Success returns a new fd.
    unsafe {
        let fd = libc::syscall(
            libc::SYS_openat2,
            parent,
            name.as_ptr(),
            &how,
            std::mem::size_of_val(&how),
        );
        check(
            fd,
            &format!("open non-symlink directory {}", path.display()),
        )?;
        Ok(OwnedFd::from_raw_fd(fd as _))
    }
}

// A read-only mount cannot protect an inode with another name on a writable
// mount. Reject multiply linked output entries without needing to traverse
// (possibly DAC-inaccessible) inputs. Never recurse through a symlink.
fn check_output(root: &OwnedFd) -> io::Result<()> {
    let mut pending = vec![Path::new(".").to_owned()];
    while let Some(path) = pending.pop() {
        let dir = open_dir_at(root.as_raw_fd(), &path)?;
        for entry in fs::read_dir(format!("/proc/self/fd/{}", dir.as_raw_fd()))? {
            let entry = entry?;
            let meta = entry.metadata()?; // lstat, not stat
            if meta.is_dir() {
                pending.push(path.join(entry.file_name()));
            } else if meta.nlink() != 1 {
                return Err(io::Error::other("hard link in writable grant"));
            }
        }
    }
    Ok(())
}

pub(super) fn protect(access: &Access) -> io::Result<()> {
    let mut outputs = Vec::new();
    for (index, path) in access.write.iter().enumerate() {
        if access
            .read
            .iter()
            .chain(&access.execute)
            .any(|input| input.starts_with(path) || path.starts_with(input))
        {
            return Err(io::Error::other(
                "overlapping writable and read-only grants",
            ));
        }
        // Only the outermost write grant needs a mount.
        if access.write[..index].contains(path)
            || access
                .write
                .iter()
                .any(|other| other != path && path.starts_with(other))
        {
            continue;
        }
        let dir = open_dir(path)?;
        check_output(&dir)?;
        // SAFETY: clone the pinned directory as a detached bind mount, keeping
        // all original mount restrictions. Success returns a new descriptor.
        unsafe {
            let fd = libc::syscall(
                libc::SYS_open_tree,
                dir.as_raw_fd(),
                c"".as_ptr(),
                libc::OPEN_TREE_CLONE | libc::OPEN_TREE_CLOEXEC | libc::AT_EMPTY_PATH as u32,
            );
            check(fd, "clone output mount")?;
            outputs.push((dir, OwnedFd::from_raw_fd(fd as _)));
        }
    }
    let attr = libc::mount_attr {
        attr_set: libc::MOUNT_ATTR_RDONLY,
        attr_clr: 0,
        propagation: 0,
        userns_fd: 0,
    };
    // SAFETY: the root is private after pivot_root. Only change per-mount
    // flags, not the backing filesystem; detached outputs are unaffected.
    unsafe {
        check(
            libc::syscall(
                libc::SYS_mount_setattr,
                libc::AT_FDCWD,
                c"/".as_ptr(),
                libc::AT_RECURSIVE,
                &attr,
                std::mem::size_of_val(&attr),
            ),
            "make access root read-only",
        )?;
        for (dir, mount) in outputs {
            check(
                libc::syscall(
                    libc::SYS_move_mount,
                    mount.as_raw_fd(),
                    c"".as_ptr(),
                    dir.as_raw_fd(),
                    c"".as_ptr(),
                    libc::MOVE_MOUNT_F_EMPTY_PATH | libc::MOVE_MOUNT_T_EMPTY_PATH,
                ),
                "attach output mount",
            )?;
        }
    }
    Ok(())
}
