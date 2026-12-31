//! A bounded, live Linux checkpoint session. See checkpoint/point.rs for the
//! cooperative safepoint compiled into the application (not into this binary).
use serde_json::json;
use std::{
    fs,
    io::{self, Read, Write},
    os::{
        fd::OwnedFd,
        unix::{
            fs::{DirBuilderExt, MetadataExt},
            net::UnixStream,
            process::{CommandExt, ExitStatusExt},
        },
    },
    path::Path,
    process::{Command, ExitStatus, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

mod durable;
const USAGE: &str = "Usage: tera checkpoint [save|restore] BASE OUT -- /absolute/program [ARG ...]";
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn interrupt(_: i32) {
    INTERRUPTED.store(true, Ordering::Relaxed);
}

pub fn cli(args: &[String]) -> io::Result<u8> {
    if matches!(args, [flag] if flag == "--help" || flag == "-h") {
        println!("{}", include_str!("../docs/checkpoint.md"));
        return Ok(0);
    }
    let usage = || io::Error::new(io::ErrorKind::InvalidInput, USAGE);
    let (operation, args) = match args {
        [op, _, separator, ..] if separator == "--" && !op.is_empty() => (None, args),
        [op, rest @ ..] if op == "save" || op == "restore" => (Some(op.as_str()), rest),
        _ => (None, args),
    };
    let [base, out, separator, program, args @ ..] = args else {
        return Err(usage());
    };
    if separator != "--" || !Path::new(program).is_absolute() {
        return Err(usage());
    }
    let base = fs::canonicalize(base)?;
    let output = std::path::absolute(out)?;
    let parent = output.parent().ok_or_else(usage)?.canonicalize()?;
    let out = parent.join(output.file_name().ok_or_else(usage)?);
    if !base.is_dir() || out.starts_with(&base) {
        return Err(io::Error::other("use a new OUT outside the BASE directory"));
    }
    // SAFETY: this CLI owns the process and all of its children. Adopt the
    // keeper on original exit and any orphaned restore on failure.
    unsafe {
        if libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) == -1 {
            return Err(io::Error::last_os_error());
        }
        for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP, libc::SIGQUIT] {
            if libc::signal(signal, interrupt as *const () as libc::sighandler_t) == libc::SIG_ERR {
                return Err(io::Error::last_os_error());
            }
        }
    }
    fs::DirBuilder::new().mode(0o700).create(&out)?;
    let deadline = Instant::now() + Duration::from_secs(10);
    let result = match operation {
        Some(op) => durable::session(op, &base, &out, program, args, deadline),
        None => session(&base, &out, program, args, deadline),
    };
    if result.is_err() {
        fs::remove_dir_all(out)?;
    }
    result.map(|_| 0)
}

fn check(deadline: Instant) -> io::Result<()> {
    if INTERRUPTED.load(Ordering::Relaxed) {
        return Err(io::Error::other("checkpoint interrupted"));
    }
    if Instant::now() >= deadline {
        return Err(io::Error::other("checkpoint deadline exceeded"));
    }
    Ok(())
}

// Only private regular files and directories. No links to the original tree
// or special files that could block a copy. The caller guarantees quiescence.
fn copy_tree(source: &Path, dest: &Path, deadline: Instant) -> io::Result<()> {
    check(deadline)?;
    let meta = source.symlink_metadata()?;
    if meta.is_dir() {
        fs::create_dir(dest)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            copy_tree(&entry.path(), &dest.join(entry.file_name()), deadline)?;
        }
        fs::set_permissions(dest, meta.permissions())?;
    } else if meta.is_file() && meta.nlink() == 1 {
        fs::copy(source, dest)?;
    } else {
        return Err(io::Error::other("unsupported checkpoint file or link"));
    }
    Ok(())
}

fn session(
    base: &Path,
    out: &Path,
    program: &str,
    args: &[String],
    deadline: Instant,
) -> io::Result<()> {
    let original = out.join("original");
    copy_tree(base, &original, deadline)?;
    let (mut socket, app) = UnixStream::pair()?;
    socket.set_read_timeout(Some(Duration::from_millis(50)))?;
    let child = Command::new(program)
        .args(args)
        .env_clear()
        .current_dir(&original)
        .stdin(Stdio::from(OwnedFd::from(app)))
        .stdout(Stdio::null())
        .process_group(0)
        .spawn()?;
    let pid = child.id() as i32;
    let result = drive(&mut socket, out, pid, deadline);
    if result.is_err() {
        terminate(pid)?;
    }
    result
}

fn terminate(group: i32) -> io::Result<()> {
    // Reap zombies first. Only signal the group while a live child still
    // anchors it, including when just an orphaned restore remains.
    let mut flags = libc::WNOHANG;
    loop {
        // SAFETY: the CLI owns all children. No status is needed on rollback.
        match unsafe { libc::waitpid(-1, std::ptr::null_mut(), flags) } {
            -1 => {
                let error = io::Error::last_os_error();
                match error.raw_os_error() {
                    Some(libc::ECHILD) => return Ok(()),
                    Some(libc::EINTR) => continue,
                    _ => return Err(error),
                }
            }
            0 => {
                // SAFETY: this is our private group from spawn, not a protocol PID.
                if unsafe { libc::kill(-group, libc::SIGKILL) } == -1 {
                    return Err(io::Error::last_os_error());
                }
                flags = 0;
            }
            _ => (),
        }
    }
}

fn drive(socket: &mut UnixStream, out: &Path, pid: i32, deadline: Instant) -> io::Result<()> {
    if receive::<1>(socket, deadline)? != *b"!" {
        return Err(io::Error::other("expected cooperative checkpoint"));
    }
    let proc = Path::new("/proc").join(pid.to_string());
    if fs::read_dir(proc.join("task"))?.count() != 1 {
        return Err(io::Error::other("checkpoint requires one thread"));
    }
    for entry in fs::read_dir(proc.join("fd"))? {
        if !matches!(entry?.file_name().to_str(), Some("0" | "1" | "2")) {
            return Err(io::Error::other(
                "close application files before checkpoint",
            ));
        }
    }
    let original = out.join("original");
    if fs::read_link(proc.join("cwd"))? != original {
        return Err(io::Error::other("checkpoint working directory changed"));
    }
    let snapshot = out.join("snapshot");
    copy_tree(&original, &snapshot, deadline)?;
    socket.write_all(b"F")?;
    let keeper = i32::from_ne_bytes(receive(socket, deadline)?);
    wait(pid, "original", deadline)?;
    // A live direct child here proves that the original exited and the
    // subreaper adopted the template. Do not authorize restore before this.
    // SAFETY: check only a positive PID; no exit status needed for this probe.
    if keeper <= 0 || unsafe { libc::waitpid(keeper, std::ptr::null_mut(), libc::WNOHANG) } != 0 {
        return Err(io::Error::other("no live checkpoint keeper"));
    }
    let mut restored = json!({});
    for name in ["a", "b"] {
        copy_tree(&snapshot, &out.join(name), deadline)?;
        socket.write_all(name.as_bytes())?;
        let branch = i32::from_ne_bytes(receive(socket, deadline)?);
        let status = i32::from_ne_bytes(receive(socket, deadline)?);
        success(name, status)?;
        restored[name] = json!(branch);
    }
    wait(keeper, "keeper", deadline)?;
    check(deadline)?;
    writeln!(
        io::stdout(),
        "{}",
        json!({"original":pid, "keeper":keeper, "restored":restored})
    )
}

fn receive<const N: usize>(socket: &mut UnixStream, deadline: Instant) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    let mut rest = &mut bytes[..];
    while !rest.is_empty() {
        check(deadline)?;
        match socket.read(rest) {
            Ok(0) => return Err(io::Error::other("checkpoint channel closed early")),
            Ok(n) => rest = &mut rest[n..],
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(bytes)
}

fn wait(pid: i32, stage: &str, deadline: Instant) -> io::Result<()> {
    let mut status = 0;
    loop {
        check(deadline)?;
        // SAFETY: positive direct child PID and writable status storage.
        match unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) } {
            -1 => return Err(io::Error::last_os_error()),
            0 => std::thread::sleep(Duration::from_millis(5)),
            _ => return success(stage, status),
        }
    }
}

fn success(stage: &str, status: i32) -> io::Result<()> {
    let status = ExitStatus::from_raw(status);
    if !status.success() {
        return Err(io::Error::other(format!("checkpoint {stage}: {status}")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receive_consumes_one_frame_and_rejects_truncated_next_frame() {
        let (mut tx, mut rx) = UnixStream::pair().unwrap();
        tx.write_all(b"abcdx").unwrap();
        drop(tx);
        let deadline = Instant::now() + Duration::from_secs(10);
        assert_eq!(receive::<4>(&mut rx, deadline).unwrap(), *b"abcd");
        assert_eq!(
            receive::<2>(&mut rx, deadline).unwrap_err().to_string(),
            "checkpoint channel closed early"
        );
    }

    #[test]
    fn expired_deadline_does_not_consume_ready_data() {
        let (mut tx, mut rx) = UnixStream::pair().unwrap();
        tx.write_all(b"x").unwrap();
        drop(tx);
        assert!(receive::<1>(&mut rx, Instant::now()).is_err());
        assert_eq!(
            receive::<1>(&mut rx, Instant::now() + Duration::from_secs(10)).unwrap(),
            *b"x"
        );
    }
}
