//! Cooperative, process-independent state. No executable is selected by the bundle.
use super::{check, copy_tree, terminate, wait};
use crate::artifact::{digest, input};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io,
    os::unix::{fs::MetadataExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Instant,
};

const FORMAT: &str = "tera.cooperative.v1";
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    format: String,
    architecture: String,
    program_sha256: String,
    saved_boot_id: String,
    entries: BTreeMap<PathBuf, String>,
}

fn inventory(root: &Path, deadline: Instant, sync: bool) -> io::Result<BTreeMap<PathBuf, String>> {
    let mut pending = vec![root.to_owned()];
    let mut entries = BTreeMap::new();
    while let Some(dir) = pending.pop() {
        check(deadline)?;
        for entry in fs::read_dir(&dir)? {
            let path = entry?.path();
            let meta = path.symlink_metadata()?;
            let value = if meta.is_dir() {
                pending.push(path.clone());
                "dir".into()
            } else if meta.is_file() && meta.nlink() == 1 {
                if sync {
                    File::open(&path)?.sync_all()?;
                }
                digest(&path)?
            } else {
                return Err(io::Error::other("unsupported checkpoint entry"));
            };
            entries.insert(
                path.strip_prefix(root).unwrap().to_owned(),
                format!("{:o}:{value}", meta.mode()),
            );
        }
        if sync {
            File::open(dir)?.sync_all()?;
        }
    }
    if input(&root.join("state"))?.metadata()?.len() == 0 {
        return Err(io::Error::other("empty application state"));
    }
    Ok(entries)
}

pub(super) fn session(
    op: &str,
    base: &Path,
    out: &Path,
    program: &str,
    args: &[String],
    deadline: Instant,
) -> io::Result<()> {
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?
        .trim()
        .to_string();
    let hash = digest(Path::new(program))?;
    let saving = op == "save";
    let work = out.join(if saving { "snapshot" } else { "restored" });
    let saved_boot = if saving {
        if base.join("state").try_exists()? {
            return Err(io::Error::other("state is reserved"));
        }
        copy_tree(base, &work, deadline)?;
        boot.clone()
    } else {
        let manifest: Manifest = serde_json::from_reader(input(&base.join("manifest.json"))?)?;
        let snapshot = base.join("snapshot");
        if manifest.format != FORMAT
            || manifest.architecture != std::env::consts::ARCH
            || manifest.program_sha256 != hash
            || manifest.saved_boot_id.is_empty()
            || !snapshot.symlink_metadata()?.is_dir()
        {
            return Err(io::Error::other("incompatible checkpoint or program"));
        }
        // Verify the exact private copy that will be used, never modify the source.
        copy_tree(&snapshot, &work, deadline)?;
        if manifest.entries != inventory(&work, deadline, false)? {
            return Err(io::Error::other("checkpoint inventory mismatch"));
        }
        manifest.saved_boot_id
    };
    let child = Command::new(program)
        .arg(if saving {
            "--tera-save"
        } else {
            "--tera-restore"
        })
        .args(args)
        .env_clear()
        .current_dir(&work)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .process_group(0)
        .spawn()?;
    let pid = child.id() as i32;
    if let Err(error) = wait(pid, op, deadline) {
        terminate(pid)?;
        return Err(error);
    }
    // A successful writer must exit without leaving any descendants behind.
    // SAFETY: this single-purpose CLI owns all children and discards their status.
    if unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) } != -1
        || io::Error::last_os_error().raw_os_error() != Some(libc::ECHILD)
    {
        terminate(pid)?;
        return Err(io::Error::other("unexpected checkpoint worker"));
    }
    if saving {
        let manifest = Manifest {
            format: FORMAT.into(),
            architecture: std::env::consts::ARCH.into(),
            program_sha256: hash,
            saved_boot_id: saved_boot.clone(),
            entries: inventory(&work, deadline, true)?,
        };
        let file = File::create_new(out.join("manifest.json"))?;
        serde_json::to_writer(&file, &manifest)?;
        file.sync_all()?;
        File::open(out)?.sync_all()?;
        File::open(out.parent().unwrap())?.sync_all()?;
    }
    check(deadline)?;
    println!(
        "{}",
        serde_json::json!({"operation":op,"format":FORMAT,"saved_boot_id":saved_boot,"boot_id":boot})
    );
    Ok(())
}
