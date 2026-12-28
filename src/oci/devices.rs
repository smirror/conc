//! A dedicated cgroup v2 device filter. Only the unconditional rwm denial
//! is supported; no fallback to node permissions or a partial syscall filter.
use serde::Deserialize;
use std::{
    fs::{self, File},
    io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::fs::MetadataExt,
    },
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Resources {
    devices: [Rule; 1],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    allow: bool,
    access: String,
}

fn path(dir: &Path) -> io::Result<PathBuf> {
    let m = dir.metadata()?;
    Ok(PathBuf::from(format!(
        "/sys/fs/cgroup/conc-oci-{}-{}",
        m.dev(),
        m.ino()
    )))
}

impl Resources {
    pub fn validate(&self) -> io::Result<()> {
        let rule = &self.devices[0];
        if rule.allow || rule.access != "rwm" {
            return Err(io::Error::other("only deny-all device access is supported"));
        }
        Ok(())
    }

    // Parent only: init has finished creating the default nodes on tmpfs,
    // but cannot reach exec until we acknowledge the cgroup.procs write.
    pub fn restrict(&self, dir: &Path, pid: libc::pid_t) -> io::Result<()> {
        let group = path(dir)?;
        fs::create_dir(&group)?;
        if let Err(e) = File::create_new(dir.join("devices")) {
            fs::remove_dir(&group)?;
            return Err(e);
        }
        let target = File::open(&group)?;
        // Linux uapi/linux/bpf.h: BPF_PROG_TYPE_CGROUP_DEVICE (15),
        // BPF_MOV64_IMM r0,0; BPF_EXIT. Return zero for every device check.
        let insns = [[0xb7u8, 0, 0, 0, 0, 0, 0, 0], [0x95, 0, 0, 0, 0, 0, 0, 0]];
        #[repr(C)]
        struct Load {
            kind: u32,
            count: u32,
            insns: u64,
            license: u64,
        }
        let load = Load {
            kind: 15,
            count: insns.len() as u32,
            insns: insns.as_ptr() as u64,
            license: c"GPL".as_ptr() as u64,
        };
        // SAFETY: BPF_PROG_LOAD copies this initialized bpf_attr prefix and
        // live instruction/license buffers; success returns a new descriptor.
        let fd = unsafe { libc::syscall(libc::SYS_bpf, 5, &load, std::mem::size_of_val(&load)) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: sole owner of the fd returned by BPF_PROG_LOAD.
        let prog = unsafe { OwnedFd::from_raw_fd(fd as _) };
        let attach = [target.as_raw_fd() as u32, prog.as_raw_fd() as u32, 6, 0, 0];
        // SAFETY: BPF_PROG_ATTACH, BPF_CGROUP_DEVICE. Both fds remain live;
        // the kernel holds the attachment until cgroup removal.
        if unsafe {
            libc::syscall(
                libc::SYS_bpf,
                8,
                attach.as_ptr(),
                std::mem::size_of_val(&attach),
            )
        } < 0
        {
            return Err(io::Error::last_os_error());
        }
        fs::write(group.join("cgroup.procs"), pid.to_string())
    }
}

pub(super) fn cleanup(dir: &Path) -> io::Result<()> {
    if dir.join("devices").try_exists()? {
        match fs::remove_dir(path(dir)?) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            result => result?,
        }
    }
    Ok(())
}
