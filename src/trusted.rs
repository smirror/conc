//! Explicit local configuration and executables. Never resolve a program
//! from the current directory, a report, or the caller's PATH.
use std::{
    fs::File,
    io,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

fn invalid() -> io::Error {
    io::Error::other("untrusted configuration or executable")
}

fn uid() -> u32 {
    // SAFETY: geteuid takes no arguments and cannot fail.
    unsafe { libc::geteuid() }
}

pub(crate) fn directory(dir: &Path) -> io::Result<()> {
    let m = dir.symlink_metadata()?;
    // A trusted sticky directory such as /tmp protects the owned child
    // entry, even though another user can create unrelated entries.
    if !m.is_dir()
        || (m.uid() != uid() && m.uid() != 0)
        || (m.mode() & 0o022 != 0 && m.mode() & 0o1000 == 0)
    {
        return Err(invalid());
    }
    Ok(())
}

pub(crate) fn parents(path: &Path) -> io::Result<()> {
    if !path.is_absolute() || path.canonicalize()?.as_os_str() != path.as_os_str() {
        return Err(invalid());
    }
    for dir in path
        .ancestors()
        .skip(1)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        directory(dir)?;
    }
    Ok(())
}

pub(crate) fn file(path: &Path) -> io::Result<File> {
    parents(path)?;
    if !path.symlink_metadata()?.is_file() {
        return Err(invalid());
    }
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let m = file.metadata()?;
    if !m.is_file() || m.uid() != uid() || m.mode() & 0o022 != 0 || m.nlink() != 1 {
        return Err(invalid());
    }
    Ok(file)
}
