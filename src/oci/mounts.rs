//! Additional pseudo filesystems, inside the private mount namespace after pivot.
use serde::Deserialize;
use std::{
    ffi::CString,
    fs, io,
    os::unix::fs::{symlink, PermissionsExt},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Mount {
    destination: String,
    #[serde(rename = "type")]
    kind: String,
    source: String,
    #[serde(default)]
    options: Vec<String>,
}

impl Mount {
    fn flags(&self) -> io::Result<(libc::c_ulong, Vec<&str>)> {
        let mut flags = 0;
        let mut data = Vec::new();
        for opt in &self.options {
            flags |= match opt.as_str() {
                "nosuid" => libc::MS_NOSUID,
                "nodev" => libc::MS_NODEV,
                "noexec" => libc::MS_NOEXEC,
                "strictatime" => libc::MS_STRICTATIME,
                "ro" => libc::MS_RDONLY,
                value => {
                    data.push(value);
                    0
                }
            };
        }
        let safe = libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC;
        let valid = match (
            self.destination.as_str(),
            self.kind.as_str(),
            self.source.as_str(),
        ) {
            ("/proc", "proc", "proc") => flags & !safe == 0 && data.is_empty(),
            ("/dev", "tmpfs", "tmpfs") => {
                flags == libc::MS_NOSUID | libc::MS_STRICTATIME
                    && data == ["mode=755", "size=65536k"]
            }
            ("/dev/pts", "devpts", "devpts") => {
                flags == libc::MS_NOSUID | libc::MS_NOEXEC
                    && data == ["newinstance", "ptmxmode=0666", "mode=0620", "gid=5"]
            }
            ("/dev/shm", "tmpfs", "shm") => flags == safe && data == ["mode=1777", "size=65536k"],
            ("/dev/mqueue", "mqueue", "mqueue") => flags == safe && data.is_empty(),
            ("/sys", "sysfs", "sysfs") => flags == safe | libc::MS_RDONLY && data.is_empty(),
            _ => false,
        };
        if !valid {
            return Err(io::Error::other(format!(
                "unsupported OCI mount: {}",
                self.destination
            )));
        }
        Ok((flags, data))
    }
}

pub(super) fn apply(mounts: &[Mount]) -> io::Result<()> {
    let mut dev = false;
    let mut pts = false;
    for (i, m) in mounts.iter().enumerate() {
        let (flags, data) = m.flags()?;
        if mounts[..i]
            .iter()
            .any(|other| other.destination == m.destination)
            || (m.destination.starts_with("/dev/") && !dev)
            || (m.destination == "/proc" && i != 0)
        {
            return Err(io::Error::other(
                "unsupported mount order or duplicate destination",
            ));
        }
        // /proc was already mounted by the backend.
        if m.destination == "/proc" {
            continue;
        }
        if let Err(err) = fs::create_dir(&m.destination) {
            if err.kind() != io::ErrorKind::AlreadyExists
                || !fs::symlink_metadata(&m.destination)?.is_dir()
            {
                return Err(err);
            }
        }
        let source = CString::new(m.source.as_str())?;
        let kind = CString::new(m.kind.as_str())?;
        let dest = CString::new(m.destination.as_str())?;
        let options = CString::new(data.join(","))?;
        // SAFETY: only allowlisted locations (one component or below a fresh
        // /dev); all arguments are terminated strings in the new root.
        if unsafe {
            libc::mount(
                source.as_ptr(),
                dest.as_ptr(),
                kind.as_ptr(),
                flags,
                options.as_ptr().cast(),
            )
        } < 0
        {
            return Err(io::Error::last_os_error());
        }
        dev |= m.destination == "/dev";
        pts |= m.destination == "/dev/pts";
    }
    if dev {
        if !pts {
            return Err(io::Error::other("private /dev requires /dev/pts"));
        }
        for (name, major, minor) in [
            ("null", 1, 3),
            ("zero", 1, 5),
            ("full", 1, 7),
            ("random", 1, 8),
            ("urandom", 1, 9),
            ("tty", 5, 0),
        ] {
            let path = format!("/dev/{name}");
            let node = CString::new(path.as_str())?;
            // SAFETY: fixed device numbers on a fresh private tmpfs.
            if unsafe {
                libc::mknod(
                    node.as_ptr(),
                    libc::S_IFCHR | 0o666,
                    libc::makedev(major, minor),
                )
            } < 0
            {
                return Err(io::Error::last_os_error());
            }
            fs::set_permissions(path, fs::Permissions::from_mode(0o666))?;
        }
        symlink("pts/ptmx", "/dev/ptmx")?;
        symlink("/proc/self/fd", "/dev/fd")?;
        for (i, name) in ["stdin", "stdout", "stderr"].iter().enumerate() {
            symlink(format!("/proc/self/fd/{i}"), format!("/dev/{name}"))?;
        }
    }
    Ok(())
}
