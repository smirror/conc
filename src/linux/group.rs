use crate::plan::Limits;
use std::{
    fs::{self, File},
    io,
    os::fd::AsRawFd,
    path::PathBuf,
};

pub(super) struct Group(pub(super) PathBuf);

impl Group {
    pub fn create(limits: &Limits) -> io::Result<Option<Self>> {
        if limits.controls().next().is_none() {
            return Ok(None);
        }
        let parent = limits.parent().canonicalize()?;
        if !parent.starts_with("/sys/fs/cgroup") || !parent.join("cgroup.controllers").is_file() {
            return Err(io::Error::other("expected a delegated cgroup v2 directory"));
        }
        let path = parent.join(format!("conc-{}", std::process::id()));
        fs::create_dir(&path)
            .map_err(|e| io::Error::other(format!("create {}: {e}", path.display())))?;
        let group = Self(path);
        for (key, value) in limits.controls() {
            let line = if key == "cpu.max" {
                format!("{value} 100000")
            } else {
                value.to_string()
            };
            let control = group.0.join(key);
            File::options()
                .write(true)
                .open(&control)
                .and_then(|mut f| std::io::Write::write_all(&mut f, line.as_bytes()))
                .map_err(|e| {
                    io::Error::other(format!(
                        "{}: {e}; check cgroup.subtree_control",
                        control.display()
                    ))
                })?;
        }
        Ok(Some(group))
    }

    pub fn oom_kills(&self) -> Option<u64> {
        fs::read_to_string(self.0.join("memory.events.local"))
            .ok()?
            .lines()
            .find_map(|line| line.strip_prefix("oom_kill ")?.parse().ok())
    }

    // Keep the descriptor alive through clone3. Moving the child afterwards
    // would leave a window where the workload could run without its limits.
    pub fn attach(&self, args: &mut libc::clone_args) -> io::Result<File> {
        const CLONE_INTO_CGROUP: u64 = 1 << 33;
        let dir = File::open(&self.0)?;
        args.flags |= CLONE_INTO_CGROUP;
        args.cgroup = dir.as_raw_fd() as u64;
        Ok(dir)
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        if let Err(e) = fs::remove_dir(&self.0) {
            eprintln!("conc: remove {}: {e}", self.0.display());
        }
    }
}
