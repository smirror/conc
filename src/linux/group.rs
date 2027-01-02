use crate::plan::Limits;
use std::{
    fs::{self, File},
    io,
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::{Component, Path, PathBuf},
};

// A delegated cgroup mount may expose only part of the hierarchy. Resolve
// the exact mount of the clone fd, not just the /sys/fs/cgroup path prefix.
fn within_caller(line: &str, path: &Path, caller: &Path) -> bool {
    let Some((fields, fs)) = line.split_once(" - ") else {
        return false;
    };
    let mut fields = fields.split_whitespace().skip(3);
    let (Some(root), Some(mount)) = (fields.next(), fields.next()) else {
        return false;
    };
    let Ok(relative) = path.strip_prefix(mount) else {
        return false;
    };
    // Fail closed on escaped mount paths and namespace-relative parent hops.
    let normal =
        |p: &Path| p.is_absolute() && !p.components().any(|c| matches!(c, Component::ParentDir));
    fs.starts_with("cgroup2 ")
        && !root.contains('\\')
        && !mount.contains('\\')
        && normal(Path::new(root))
        && normal(caller)
        && Path::new(root).join(relative).starts_with(caller)
}

fn verify_parent(dir: &File, path: &Path) -> io::Result<()> {
    let invalid = || io::Error::other("cannot confirm cgroup is within caller's hierarchy");
    let membership = fs::read_to_string("/proc/self/cgroup")?;
    let caller = membership
        .strip_prefix("0::")
        .and_then(|s| s.strip_suffix('\n'))
        .filter(|s| !s.contains('\n'))
        .ok_or_else(invalid)?;
    let info = fs::read_to_string(format!("/proc/self/fdinfo/{}", dir.as_raw_fd()))?;
    let id = info
        .lines()
        .find_map(|line| line.strip_prefix("mnt_id:"))
        .ok_or_else(invalid)?
        .trim();
    let mounts = fs::read_to_string("/proc/self/mountinfo")?;
    let line = mounts
        .lines()
        .find(|line| line.split_whitespace().next() == Some(id))
        .ok_or_else(invalid)?;
    if !within_caller(line, path, Path::new(caller)) {
        return Err(invalid());
    }
    Ok(())
}

#[test]
fn delegated_limits_stay_under_caller() {
    let mount = "12 1 0:2 /lab /sys/fs/cgroup rw - cgroup2 none rw";
    let path = Path::new("/sys/fs/cgroup/job/child");
    for caller in ["/", "/lab", "/lab/job"] {
        assert!(within_caller(mount, path, Path::new(caller)));
    }
    for caller in ["/labs", "/lab/jo", "/lab/other", "/../lab"] {
        assert!(!within_caller(mount, path, Path::new(caller)));
    }
    assert!(!within_caller(
        &mount.replace("/lab", "/.."),
        path,
        Path::new("/")
    ));
    assert!(!within_caller(
        &mount.replace("cgroup2", "tmpfs"),
        path,
        Path::new("/")
    ));
}

// Retain a directory reference throughout setup and teardown, not just
// across clone. A supervising coordinator can pin the same identity.
pub(super) struct Group(pub(super) PathBuf, File, bool);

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
        let dir = File::open(&path).inspect_err(|_| {
            let _ = fs::remove_dir(&path);
        })?;
        let group = Self(path, dir, true);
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

    // Follow the directory descriptor used for clone, even if the original
    // name has since been reused. Never fall back to a fresh path lookup.
    pub(super) fn counter(&self, name: &str) -> Option<String> {
        fs::read_to_string(format!("/proc/self/fd/{}/{name}", self.1.as_raw_fd())).ok()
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
        let dir = self.1.try_clone()?;
        verify_parent(&dir, &self.0)?;
        args.flags |= CLONE_INTO_CGROUP;
        args.cgroup = dir.as_raw_fd() as u64;
        Ok(dir)
    }
}

#[test]
fn terminal_resources_follow_the_quiescent_clone_directory() -> io::Result<()> {
    use super::sampling::{resources, Sampler};

    let root = std::env::temp_dir().join(format!("terra-counters-{}", std::process::id()));
    fs::create_dir(&root)?;
    let path = root.join("group");
    fs::create_dir(&path)?;
    let group = Group(path.clone(), File::open(&path)?, true);
    let moved = root.join("moved");
    fs::rename(&path, &moved)?;
    fs::create_dir(&path)?;
    fs::write(moved.join("cpu.stat"), "usage_usec 42\nuser_usec 30\n")?;
    fs::write(moved.join("cgroup.events"), "populated 1\n")?;
    fs::write(moved.join("memory.peak"), "100\n")?;
    fs::write(moved.join("memory.current"), "25\n")?;
    let limits = Limits::default();
    let mut sampler = Sampler::new(Some(&group), &limits, true);
    sampler.tick(std::process::id() as i32);
    fs::remove_file(moved.join("memory.current"))?;
    let busy = resources(Some(&group), Some(&sampler));
    assert_eq!((busy.sampled_max_bytes, busy.sample_count), (Some(25), 1));
    assert_eq!((busy.cpu_total_us, busy.memory_peak_bytes), (None, None));
    fs::write(moved.join("cgroup.events"), "populated 0\n")?;
    let done = resources(Some(&group), None);
    assert_eq!(
        (done.cpu_total_us, done.memory_peak_bytes),
        (Some(42), Some(100))
    );
    assert_eq!((done.sampled_max_bytes, done.sample_count), (None, 0));
    fs::remove_file(moved.join("memory.peak"))?;
    let partial = resources(Some(&group), None);
    assert_eq!(
        (partial.cpu_total_us, partial.memory_peak_bytes),
        (Some(42), None)
    );
    fs::remove_file(moved.join("cpu.stat"))?;
    fs::remove_file(moved.join("cgroup.events"))?;
    fs::remove_dir(&path)?;
    fs::rename(moved, path)?;
    drop(group);
    fs::remove_dir(root)
}

impl Group {
    pub(super) fn retain(mut self) {
        self.2 = false;
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        if !self.2 {
            return;
        }
        let remove = || {
            let owned = self.1.metadata()?;
            let current = self.0.symlink_metadata()?;
            if (current.dev(), current.ino()) != (owned.dev(), owned.ino()) {
                return Err(io::Error::other("cgroup identity changed"));
            }
            fs::remove_dir(&self.0)
        };
        if let Err(e) = remove() {
            eprintln!("conc: remove {}: {e}", self.0.display());
        }
    }
}
