//! Persistent M5 workspaces, managed in the caller's Linux mount namespace.
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::BTreeMap,
    ffi::{CString, OsStr, OsString},
    fs::{self, File, Metadata},
    io::{self, Read},
    os::unix::{ffi::OsStrExt, fs::DirBuilderExt, fs::MetadataExt},
    path::{Path, PathBuf},
    process::Command,
    time::Instant,
};

const USAGE: &str = "Usage: terra branch create [--copy] BASE WORKSPACE\n       terra branch (diff|discard) WORKSPACE";
const STATE: &str = ".conc-branch.json";

pub fn cli(args: Vec<OsString>) -> io::Result<u8> {
    match args.as_slice() {
        [op, base, dir] if op == "create" => create_cli(base, dir, false)?,
        [op, flag, base, dir] if op == "create" && flag == "--copy" => create_cli(base, dir, true)?,
        [op, dir] if op == "diff" => println!("{}", serde_json::to_string(&diff(dir)?)?),
        [op, dir] if op == "discard" => {
            let dir = workspace(dir)?;
            let (branch, mounted) = Branch::open(&dir, true)?;
            branch.discard(&dir, mounted)?;
        }
        [flag] if flag == "--help" || flag == "-h" => println!("{USAGE}"),
        _ => {
            eprintln!("{USAGE}");
            return Ok(2);
        }
    }
    Ok(0)
}

// Resolve only the parent. Never follow a final symlink supplied for discard.
fn workspace(arg: &OsStr) -> io::Result<PathBuf> {
    let path = Path::new(arg);
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::other("expected a workspace name"))?;
    let parent = path.parent().unwrap();
    let dir = fs::canonicalize(if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    })?
    .join(name);
    mount_path(&dir)?;
    Ok(dir)
}

// Keep mount(2) options unambiguous and mountinfo prefixes literal.
fn mount_path(path: &Path) -> io::Result<()> {
    if path.to_str().is_none()
        || path
            .as_os_str()
            .as_bytes()
            .iter()
            .any(|&b| b.is_ascii_control() || matches!(b, b' ' | b',' | b':' | b'\\'))
    {
        return Err(io::Error::other(
            "branch paths require UTF-8 without whitespace, commas, colons or backslashes",
        ));
    }
    Ok(())
}

type Id = (u64, u64);

fn directory(path: &Path) -> io::Result<Id> {
    let m = fs::symlink_metadata(path)?;
    if !m.is_dir() {
        return Err(io::Error::other("expected a real directory"));
    }
    Ok((m.dev(), m.ino()))
}

#[derive(Serialize, Deserialize)]
struct Branch {
    base: PathBuf,
    lower: Id,
    workspace: Id,
    merged: Id,
    // Copy baselines have no mount, upper or work directory.
    overlay: Option<Overlay>,
}

#[derive(Serialize, Deserialize)]
struct Overlay {
    mount: u64,
    // Older markers can only prove ownership while the overlay is mounted.
    mountpoint: Option<Id>,
    upper: Id,
    work: Id,
}

pub(crate) fn create_overlay(base: &Path, work: &Path) -> io::Result<()> {
    create(base.as_os_str(), work.as_os_str(), false).map(|_| ())
}

pub(crate) fn verify_overlay(base: &Path, work: &Path) -> io::Result<()> {
    let dir = workspace(work.as_os_str())?;
    let (branch, mounted) = Branch::open(&dir, false)?;
    if !mounted {
        return Err(io::Error::other("overlay is not mounted"));
    }
    if branch.base != base {
        return Err(io::Error::other("branch base mismatch"));
    }
    if directory(base)? != branch.lower {
        return Err(io::Error::other("branch lower mismatch"));
    }
    Ok(())
}

pub(crate) fn changes(work: &Path) -> io::Result<serde_json::Value> {
    Ok(serde_json::to_value(diff(work.as_os_str())?)?)
}

fn diff(work: &OsStr) -> io::Result<BTreeMap<PathBuf, &'static str>> {
    let dir = workspace(work)?;
    let (branch, _) = Branch::open(&dir, false)?;
    branch.diff(&dir)
}

fn create_cli(base: &OsStr, arg: &OsStr, copy: bool) -> io::Result<()> {
    let start = Instant::now();
    let merged = create(base, arg, copy)?;
    let prepare_ns = start.elapsed().as_nanos() as u64;
    println!("{}", json!({"merged": merged, "prepare_ns": prepare_ns}));
    Ok(())
}

fn create(base: &OsStr, arg: &OsStr, copy: bool) -> io::Result<PathBuf> {
    let base = fs::canonicalize(base)?;
    let lower = directory(&base)?;
    mount_path(&base)?;
    let dir = workspace(arg)?;
    if dir.starts_with(&base) || base.starts_with(&dir) {
        return Err(io::Error::other("base and workspace must be disjoint"));
    }
    let merged = dir.join("merged");
    let mut mounted = false;
    // Exclusive creation is the ownership boundary, including for rollback.
    fs::DirBuilder::new().mode(0o700).create(&dir)?;
    let result = (|| -> io::Result<()> {
        let overlay = if copy {
            // Explicit full-copy benchmark baseline, never a mount fallback.
            if !Command::new("/bin/busybox")
                .args(["cp", "-a"])
                .arg(&base)
                .arg(&merged)
                .status()?
                .success()
            {
                return Err(io::Error::other("BusyBox cp -a failed"));
            }
            None
        } else {
            for name in ["upper", "work", "merged"] {
                fs::DirBuilder::new().mode(0o755).create(dir.join(name))?;
            }
            let mountpoint = directory(&merged)?;
            mount(&base, &dir)?;
            mounted = true;
            Some(Overlay {
                mountpoint: Some(mountpoint),
                mount: overlay_mount(&dir)?
                    .ok_or_else(|| io::Error::other("missing overlay mount"))?,
                upper: directory(&dir.join("upper"))?,
                work: directory(&dir.join("work"))?,
            })
        };
        let state = Branch {
            base,
            lower,
            workspace: directory(&dir)?,
            merged: directory(&merged)?,
            overlay,
        };
        fs::write(dir.join(STATE), serde_json::to_vec(&state)?)
    })();
    if let Err(err) = result {
        if mounted {
            unmount(&merged)?;
        }
        fs::remove_dir_all(&dir)?;
        return Err(err);
    }
    Ok(merged)
}

fn mount(base: &Path, dir: &Path) -> io::Result<()> {
    let options = CString::new(format!(
        "lowerdir={},upperdir={}/upper,workdir={}/work",
        base.display(),
        dir.display(),
        dir.display()
    ))?;
    let target = CString::new(dir.join("merged").as_os_str().as_bytes())?;
    // The legacy mount API reads at most one page of option data.
    if options.as_bytes_with_nul().len() > 4096 {
        return Err(io::Error::other("overlay options too long"));
    }
    // SAFETY: all strings are NUL-terminated and live through the call.
    if unsafe {
        libc::mount(
            c"conc-branch".as_ptr(),
            target.as_ptr(),
            c"overlay".as_ptr(),
            libc::MS_NODEV | libc::MS_NOSUID,
            options.as_ptr().cast(),
        )
    } == -1
    {
        return Err(io::Error::other(format!(
            "mount overlay: {}",
            io::Error::last_os_error()
        )));
    }
    Ok(())
}

fn unmount(merged: &Path) -> io::Result<()> {
    let target = CString::new(merged.as_os_str().as_bytes())?;
    // SAFETY: target is NUL-terminated. Never detach a busy branch lazily.
    if unsafe { libc::umount2(target.as_ptr(), libc::UMOUNT_NOFOLLOW) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

// Reject stacked, nested and bind mounts before recursive removal, even when
// they share the same st_dev. Unrelated mount names need not be valid UTF-8.
fn overlay_mount(dir: &Path) -> io::Result<Option<u64>> {
    parse_overlay_mount(dir, &fs::read("/proc/self/mountinfo")?)
}

fn parse_overlay_mount(dir: &Path, mountinfo: &[u8]) -> io::Result<Option<u64>> {
    let merged = dir.join("merged");
    let mut found = None;
    for line in mountinfo.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
        let mut fields = line.split(|&b| b == b' ');
        let id = fields.next().unwrap();
        let target = fields
            .nth(3)
            .ok_or_else(|| io::Error::other("invalid mountinfo"))?;
        let target = Path::new(OsStr::from_bytes(target));
        if target.starts_with(dir) {
            if target != merged
                || found.is_some()
                || !fields.any(|f| f == b"-")
                || fields.next() != Some(b"overlay")
                || fields.next() != Some(b"conc-branch")
            {
                return Err(io::Error::other("unexpected mount in workspace"));
            }
            found = Some(
                std::str::from_utf8(id)
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .ok_or_else(|| io::Error::other("invalid mount ID"))?,
            );
        }
    }
    Ok(found)
}

impl Branch {
    fn open(dir: &Path, discard: bool) -> io::Result<(Self, bool)> {
        let m = fs::symlink_metadata(dir)?;
        // SAFETY: geteuid has no preconditions.
        if !m.is_dir() || m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o077 != 0 {
            return Err(io::Error::other("expected an owned, private workspace"));
        }
        let marker = dir.join(STATE);
        if !fs::symlink_metadata(&marker)?.is_file() {
            return Err(io::Error::other("expected a branch marker"));
        }
        let branch: Self = serde_json::from_slice(&fs::read(marker)?)?;
        // Reject unexpected user files before unmounting or removing anything.
        for entry in fs::read_dir(dir)? {
            let name = entry?.file_name();
            if name != STATE
                && name != "merged"
                && !(branch.overlay.is_some() && (name == "upper" || name == "work"))
            {
                return Err(io::Error::other("unexpected workspace entry"));
            }
        }
        let mount = overlay_mount(dir)?;
        let merged = directory(&dir.join("merged"))?;
        let identity_matches = match (&branch.overlay, mount) {
            (Some(o), None) => discard && o.mountpoint == Some(merged),
            (Some(o), Some(id)) => o.mount == id && branch.merged == merged,
            (None, None) => branch.merged == merged,
            (None, Some(_)) => false,
        };
        if branch.workspace != directory(dir)? || !identity_matches {
            return Err(io::Error::other("branch identity or mount changed"));
        }
        if let Some(o) = &branch.overlay {
            if directory(&dir.join("upper"))? != o.upper || directory(&dir.join("work"))? != o.work
            {
                return Err(io::Error::other("branch layers changed"));
            }
        }
        Ok((branch, mount.is_some()))
    }

    fn discard(&self, dir: &Path, mounted: bool) -> io::Result<()> {
        // Only remove known entries, never paths read from the state file.
        if let Some(overlay) = &self.overlay {
            let merged = dir.join("merged");
            if mounted {
                unmount(&merged)?;
                if let Some(id) = overlay.mountpoint {
                    if directory(&merged)? != id {
                        return Err(io::Error::other("branch mountpoint changed"));
                    }
                }
            }
            // Even a recognized mountpoint may contain unrelated data.
            fs::remove_dir(merged)?;
            fs::remove_dir_all(dir.join("upper"))?;
            fs::remove_dir_all(dir.join("work"))?;
        } else {
            fs::remove_dir_all(dir.join("merged"))?;
        }
        fs::remove_file(dir.join(STATE))?;
        fs::remove_dir(dir)
    }

    fn diff(&self, dir: &Path) -> io::Result<BTreeMap<PathBuf, &'static str>> {
        if directory(&self.base)? != self.lower {
            return Err(io::Error::other("base changed"));
        }
        // Compare visible trees, not upperdir internals: this also handles
        // whiteouts, opaque directories and changes reverted after copy-up.
        let mut before = BTreeMap::new();
        let mut after = BTreeMap::new();
        let merged = dir.join("merged");
        collect(&self.base, Path::new(""), &mut before)?;
        collect(&merged, Path::new(""), &mut after)?;
        let mut changes = BTreeMap::new();
        for (path, old) in before {
            let Some(new) = after.remove(&path) else {
                changes.insert(path, "deleted");
                continue;
            };
            let a = self.base.join(&path);
            let b = merged.join(&path);
            if (old.mode(), old.uid(), old.gid(), old.rdev())
                != (new.mode(), new.uid(), new.gid(), new.rdev())
                || (old.is_symlink() && fs::read_link(&a)? != fs::read_link(&b)?)
                || (old.is_file() && (old.len() != new.len() || !same_contents(&a, &b, old.len())?))
            {
                changes.insert(path, "modified");
            }
        }
        changes.extend(after.into_keys().map(|p| (p, "added")));
        if changes.keys().any(|path| path.to_str().is_none()) {
            return Err(io::Error::other("non-UTF-8 filename in branch diff"));
        }
        Ok(changes)
    }
}

fn collect(root: &Path, relative: &Path, tree: &mut BTreeMap<PathBuf, Metadata>) -> io::Result<()> {
    for entry in fs::read_dir(root.join(relative))? {
        let entry = entry?;
        let path = relative.join(entry.file_name());
        let metadata = fs::symlink_metadata(entry.path())?;
        if metadata.is_dir() {
            collect(root, &path, tree)?;
        }
        tree.insert(path, metadata);
    }
    Ok(())
}

fn same_contents(a: &Path, b: &Path, mut len: u64) -> io::Result<bool> {
    let mut a = File::open(a)?;
    let mut b = File::open(b)?;
    let mut left = [0; 16384];
    let mut right = [0; 16384];
    while len > 0 {
        let n = len.min(left.len() as u64) as usize;
        a.read_exact(&mut left[..n])?;
        b.read_exact(&mut right[..n])?;
        if left[..n] != right[..n] {
            return Ok(false);
        }
        len -= n as u64;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mount_lookup_matches_components_and_skips_optional_fields() {
        let dir = Path::new("/work");
        let sibling = "1 0 0:1 / /work2/merged rw - tmpfs none rw\n";
        assert_eq!(parse_overlay_mount(dir, sibling.as_bytes()).unwrap(), None);
        let mounts =
            format!("{sibling}42 1 0:2 / /work/merged rw shared:1 - overlay conc-branch rw\n");
        assert_eq!(
            parse_overlay_mount(dir, mounts.as_bytes()).unwrap(),
            Some(42)
        );
    }

    #[test]
    fn workspace_rejects_foreign_nested_or_stacked_mounts() {
        let line = "42 1 0:2 / /work/merged rw - overlay conc-branch rw\n";
        for mounts in [
            line.replace("conc-branch", "other"),
            line.replace("overlay", "tmpfs"),
            line.replace("merged", "merged/sub"),
            line.replace("42", "bad"),
            format!("{line}{}", line.replace("42", "43")),
        ] {
            assert!(
                parse_overlay_mount(Path::new("/work"), mounts.as_bytes()).is_err(),
                "{mounts}"
            );
        }
    }
}
