//! A bounded, live Linux checkpoint session. See checkpoint/point.rs for the
//! cooperative safepoint compiled into the application (not into this binary).
use serde_json::json;
use std::{
    fs,
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
            net::UnixStream,
            process::{CommandExt, ExitStatusExt},
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

mod durable;
const USAGE: &str = "Usage: tera checkpoint [save|restore] BASE OUT -- /absolute/program [ARG ...]";
// Reserve the end of the ten-second session for reaping, even on timeout.
const REAP_BUDGET: Duration = Duration::from_millis(250);
const CHILDREN: &str = "/proc/thread-self/children";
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
    // Don't launch a workload if this kernel cannot enumerate adopted children.
    fs::File::open(CHILDREN).map_err(|e| io::Error::other(format!("{CHILDREN}: {e}")))?;
    fs::DirBuilder::new().mode(0o700).create(&out)?;
    let out = Output {
        path: &out,
        dir: fs::File::options()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&out)?,
    };
    let deadline = Instant::now() + Duration::from_secs(10) - REAP_BUDGET;
    let result = match operation {
        Some(op) => durable::session(op, &base, &out, program, args, deadline),
        None => session(&base, &out, program, args, deadline),
    };
    result.map(|_| 0).map_err(|error| match out.rollback() {
        Ok(()) => error,
        Err(cleanup) => diagnostic(error, format!("remove OUT: {cleanup}")),
    })
}

struct Output<'a> {
    path: &'a Path,
    dir: fs::File,
}

impl Output<'_> {
    fn pinned(&self) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}", self.dir.as_raw_fd()))
    }

    fn verify(&self) -> io::Result<()> {
        let owned = self.dir.metadata()?;
        let current = self.path.symlink_metadata()?;
        if (owned.dev(), owned.ino()) != (current.dev(), current.ino()) {
            return Err(io::Error::other("checkpoint OUT replaced"));
        }
        Ok(())
    }

    fn rollback(&self) -> io::Result<()> {
        self.verify()?;
        // Anchor recursive deletion to the original directory, not a replacement
        // that might appear at the same path while cleanup is in progress.
        for entry in fs::read_dir(self.pinned())? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                fs::remove_dir_all(entry.path())?;
            } else {
                fs::remove_file(entry.path())?;
            }
        }
        self.verify()?;
        fs::remove_dir(self.path)
    }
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
    check(deadline)
}

fn launch(command: &mut Command, deadline: Instant) -> io::Result<Child> {
    check(deadline)?;
    command.spawn()
}

#[test]
fn expired_preparation_does_not_attempt_exec() {
    // Without the final check this would instead report an exec error.
    let error = launch(&mut Command::new(""), Instant::now()).unwrap_err();
    assert_eq!(error.to_string(), "checkpoint deadline exceeded");
}

fn session(
    base: &Path,
    out: &Output<'_>,
    program: &str,
    args: &[String],
    deadline: Instant,
) -> io::Result<()> {
    let original = out.path.join("original");
    copy_tree(base, &original, deadline)?;
    let (mut socket, app) = UnixStream::pair()?;
    out.verify()?;
    let child = launch(
        Command::new(program)
            .args(args)
            .env_clear()
            .current_dir(&original)
            .stdin(Stdio::from(OwnedFd::from(app)))
            .stdout(Stdio::null())
            .process_group(0),
        deadline,
    )?;
    let pid = child.id() as i32;
    let report = finish(drive(&mut socket, out, pid, deadline), pid, deadline)?;
    out.verify()?;
    writeln!(io::stdout(), "{report}")
}

fn diagnostic(error: io::Error, detail: String) -> io::Error {
    io::Error::new(
        error.kind(),
        format!("{error}; checkpoint cleanup: {detail}"),
    )
}

// This single-threaded CLI owns all children. A successful session must not
// leave any behind, even when the application exited with status zero.
fn finish<T>(result: io::Result<T>, group: i32, deadline: Instant) -> io::Result<T> {
    let mut error = match result {
        Err(error) => error,
        Ok(value) => {
            // SAFETY: no exit status is needed for an unexpected child.
            if unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) } == -1 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() == Some(libc::ECHILD) {
                    return Ok(value);
                }
                error
            } else {
                io::Error::other("unexpected checkpoint worker")
            }
        }
    };
    let mut changed = false;
    let cleanup = terminate(
        group,
        deadline.min(Instant::now()) + REAP_BUDGET,
        &mut changed,
    );
    if changed {
        error = diagnostic(error, "child changed process group".into());
    }
    if let Err(reason) = cleanup {
        error = diagnostic(error, format!("child cleanup incomplete: {reason}"));
    }
    Err(error)
}

fn terminate(group: i32, deadline: Instant, changed: &mut bool) -> io::Result<()> {
    // Killing the original group alone can miss adopted workers. Signal only
    // verified direct children, then rescan as their descendants are adopted.
    loop {
        // SAFETY: no status is needed on rollback. Never block, even after KILL.
        let reaped = unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) };
        if reaped == -1 {
            let error = io::Error::last_os_error();
            match error.raw_os_error() {
                Some(libc::ECHILD) => return Ok(()),
                Some(libc::EINTR) => (),
                _ => return Err(error),
            }
        }
        if reaped == 0 {
            let children = fs::read_to_string(CHILDREN)?;
            for child in children.split_whitespace() {
                let pid = child.parse::<i32>().map_err(io::Error::other)?;
                // SAFETY: only a positive, live, waitable child. No other
                // thread can reap it and allow PID reuse before the signal.
                if pid <= 0
                    || unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) } != 0
                {
                    continue;
                }
                // SAFETY: the PID remains pinned even if the child exits.
                unsafe {
                    let pgid = libc::getpgid(pid);
                    *changed |= pgid > 0 && pgid != group;
                    if libc::kill(pid, libc::SIGKILL) == -1 {
                        let error = io::Error::last_os_error();
                        if error.raw_os_error() != Some(libc::ESRCH) {
                            return Err(error);
                        }
                    }
                }
            }
        }
        if Instant::now() >= deadline {
            return Err(io::Error::other("reap deadline exceeded"));
        }
        if reaped == 0 {
            pause(deadline);
        }
    }
}

fn pause(deadline: Instant) {
    std::thread::sleep(
        deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(5)),
    );
}

fn drive(
    socket: &mut UnixStream,
    out: &Output<'_>,
    pid: i32,
    deadline: Instant,
) -> io::Result<serde_json::Value> {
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
    let original = out.path.join("original");
    if fs::read_link(proc.join("cwd"))? != original {
        return Err(io::Error::other("checkpoint working directory changed"));
    }
    out.verify()?;
    let snapshot = out.path.join("snapshot");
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
        out.verify()?;
        copy_tree(&snapshot, &out.path.join(name), deadline)?;
        socket.write_all(name.as_bytes())?;
        let branch = i32::from_ne_bytes(receive(socket, deadline)?);
        let status = i32::from_ne_bytes(receive(socket, deadline)?);
        success(name, status)?;
        restored[name] = json!(branch);
    }
    wait(keeper, "keeper", deadline)?;
    check(deadline)?;
    Ok(json!({"original":pid, "keeper":keeper, "restored":restored}))
}

fn receive<const N: usize>(socket: &mut UnixStream, deadline: Instant) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    let mut rest = &mut bytes[..];
    while !rest.is_empty() {
        check(deadline)?;
        let timeout = deadline.saturating_duration_since(Instant::now());
        if timeout.is_zero() {
            return Err(io::Error::other("checkpoint deadline exceeded"));
        }
        socket.set_read_timeout(Some(timeout.min(Duration::from_millis(50))))?;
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
            0 => pause(deadline),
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
