//! A dedicated cgroup v2 device filter. Only the unconditional rwm denial
//! is supported; no fallback to node permissions or a partial syscall filter.
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::fs::MetadataExt,
    },
    path::{Component, Path, PathBuf},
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

// A cgroup namespace and the visible mount need not have the same root.
// Never infer membership from a path alone, or fall back to the mount root.
fn parent(relative: &Path) -> io::Result<File> {
    if !relative
        .components()
        .all(|c| matches!(c, Component::Normal(_)))
    {
        return Err(io::Error::other("cgroup outside visible hierarchy"));
    }
    let file = File::open(Path::new("/sys/fs/cgroup").join(relative))?;
    // SAFETY: fstatfs initializes the output on success; file remains open.
    let mut stat = std::mem::MaybeUninit::uninit();
    if unsafe { libc::fstatfs(file.as_raw_fd(), stat.as_mut_ptr()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: successful fstatfs above.
    if i128::from(unsafe { stat.assume_init() }.f_type) != i128::from(libc::CGROUP2_SUPER_MAGIC) {
        return Err(io::Error::other("expected cgroup v2"));
    }
    Ok(file)
}

fn pinned(file: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

fn group_path(parent: &File, dir: &Path) -> io::Result<PathBuf> {
    let m = dir.metadata()?;
    Ok(pinned(parent).join(format!("conc-oci-{}-{}", m.dev(), m.ino())))
}

#[derive(Deserialize, Serialize)]
struct Group {
    parent: PathBuf,
    parent_ino: u64,
    dev: u64,
    ino: u64,
    boot: String,
}

fn create_group(dir: &Path, pid: libc::pid_t) -> io::Result<File> {
    let membership = fs::read_to_string("/proc/self/cgroup")?;
    let relative = membership
        .strip_suffix('\n')
        .and_then(|s| s.strip_prefix("0::/"))
        .filter(|s| !s.contains('\n'))
        .ok_or_else(|| io::Error::other("expected unified cgroup v2 membership"))?;
    let parent = parent(Path::new(relative))?;
    let members = fs::read_to_string(pinned(&parent).join("cgroup.procs"))?;
    for expected in [std::process::id(), pid as u32] {
        if !members
            .lines()
            .any(|line| line.parse::<u32>() == Ok(expected))
        {
            return Err(io::Error::other("cannot verify inherited cgroup"));
        }
    }
    let path = group_path(&parent, dir)?;
    fs::create_dir(&path)?;
    let result = (|| {
        let target = File::open(&path)?;
        let m = target.metadata()?;
        let group = Group {
            parent: relative.into(),
            parent_ino: parent.metadata()?.ino(),
            dev: m.dev(),
            ino: m.ino(),
            boot: super::state::boot_id()?,
        };
        let data = serde_json::to_vec(&group)?;
        let marker = dir.join("devices");
        if let Err(e) = File::create_new(&marker)?.write_all(&data) {
            fs::remove_file(marker)?;
            return Err(e);
        }
        Ok(target)
    })();
    if result.is_err() {
        fs::remove_dir(&path)?;
    }
    result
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
        let target = create_group(dir, pid)?;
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
        File::options()
            .write(true)
            .open(pinned(&target).join("cgroup.procs"))?
            .write_all(pid.to_string().as_bytes())
    }
}

pub(super) fn cleanup(dir: &Path) -> io::Result<()> {
    let data = match fs::read(dir.join("devices")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        result => result?,
    };
    let group: Group = serde_json::from_slice(&data)?;
    if group.boot != super::state::boot_id()? {
        return Ok(()); // cgroups do not survive a reboot
    }
    let parent = parent(&group.parent)?;
    let metadata = parent.metadata()?;
    if (metadata.dev(), metadata.ino()) != (group.dev, group.parent_ino) {
        return Err(io::Error::other("device cgroup parent changed"));
    }
    let path = group_path(&parent, dir)?;
    let m = match path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        result => result?,
    };
    if !m.is_dir() || (m.dev(), m.ino()) != (group.dev, group.ino) {
        return Err(io::Error::other("device cgroup identity changed"));
    }
    fs::remove_dir(path)
}
