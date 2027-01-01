//! OCI create/start split for terra's single-threaded clone3 backend.
mod capabilities;
mod config;
mod devices;
mod mounts;
mod rlimits;
mod seccomp;
mod state;
mod syscalls;

use config::Config;
use serde_json::json;
use state::State;
use std::{
    cell::Cell,
    ffi::{CStr, CString, OsString},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt},
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(10);

// Using the directory fd avoids sockaddr_un's short path limit for long container IDs.
fn socket_path(dir: &File) -> String {
    format!("/proc/self/fd/{}/start.sock", dir.as_raw_fd())
}

pub(crate) struct Init<'a> {
    pub env: Vec<OsString>,
    config: Config,
    bundle: PathBuf,
    dir: PathBuf,
    pid_file: Option<PathBuf>,
    lock: &'a Cell<Option<File>>,
    parent: Cell<Option<UnixStream>>,
    child: Cell<Option<UnixStream>>,
    listener: UnixListener,
    exec_status: Cell<Option<UnixStream>>,
}

impl Init<'_> {
    // Parent after clone3: do not publish a PID until namespace and mount setup succeeded.
    pub fn created(&self, host_pid: libc::pid_t) -> io::Result<()> {
        drop(self.child.take());
        let mut parent = self.parent.take().unwrap();
        let result = (|| {
            parent.set_read_timeout(Some(TIMEOUT))?;
            let mut status = [0];
            parent
                .read_exact(&mut status)
                .map_err(|e| io::Error::other(format!("OCI init setup failed: {e}")))?;
            if status != *b"+" {
                let mut detail = Vec::new();
                (&mut parent).take(4096).read_to_end(&mut detail)?;
                return Err(io::Error::other(format!(
                    "OCI init setup failed: {}",
                    String::from_utf8_lossy(&detail)
                )));
            }
            // The root lock hides this record until create finishes. Persist the
            // identity before any device setup that could need a later retry;
            // the public PID file and init acknowledgment still come last.
            State::save(&self.dir, &self.bundle, &self.config, host_pid)?;
            if let Some(resources) = &self.config.linux.resources {
                resources.restrict(&self.dir, host_pid)?;
            }
            if let Some(path) = &self.pid_file {
                let mut file = File::create_new(path)?;
                if let Err(e) = write!(file, "{host_pid}") {
                    let _ = fs::remove_file(path);
                    return Err(e);
                }
            }
            // EOF instead of this acknowledgment aborts init if create failed or died.
            if let Err(e) = parent.write_all(b"+") {
                if let Some(path) = &self.pid_file {
                    let _ = fs::remove_file(path);
                }
                return Err(e);
            }
            Ok(())
        })();
        if let Err(error) = result {
            drop(parent);
            return rollback(error, reap_init(host_pid));
        }
        Ok(())
    }

    // The clone child can fail before it even enters the new root. Report
    // through create's socket, never by resolving a host log in that root.
    pub fn setup_failed(&self, err: &io::Error) {
        if let Some(mut child) = self.child.take() {
            let _ = write!(child, "!{err}");
        }
    }

    // Child inside the new root. All internal descriptors are CLOEXEC. Keep the
    // caller's three stdio descriptors: these carry the shim's pipes to BusyBox.
    pub fn before_exec(&self) -> io::Result<()> {
        drop(self.lock.take());
        drop(self.parent.take());
        self.setup()?;
        let mut child = self.child.take().unwrap();
        child.write_all(b"+")?;
        child.read_exact(&mut [0])?;
        drop(child);
        // Already bound outside the root; no host path lookup after pivot_root.
        let (mut start, _) = self.listener.accept()?;
        start.read_exact(&mut [0])?;
        start.write_all(b"+")?;
        self.exec_status.set(Some(start));
        Ok(())
    }

    fn setup(&self) -> io::Result<()> {
        if self.config.linux.network() {
            // SAFETY: unshare only affects this single-threaded child. Do it
            // before mounting sysfs so /sys/class/net sees the private network.
            if unsafe { libc::unshare(libc::CLONE_NEWNET) } < 0 {
                return Err(io::Error::last_os_error());
            }
        }
        mounts::apply(&self.config.mounts)?;
        let hostname = &self.config.hostname;
        // SAFETY: only the child is affected, UTS is private, and sethostname
        // reads exactly hostname.len() bytes. An empty group list needs no array.
        unsafe {
            if libc::setsid() == -1
                || libc::setgroups(0, std::ptr::null()) == -1
                || libc::setgid(0) == -1
                || libc::setuid(0) == -1
                || (!hostname.is_empty()
                    && libc::sethostname(hostname.as_ptr().cast(), hostname.len()) == -1)
                || (self.config.process.no_new_privileges
                    && libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == -1)
            {
                return Err(io::Error::last_os_error());
            }
        }
        std::env::set_current_dir(&self.config.process.cwd)
            .map_err(|e| io::Error::other(format!("process.cwd: {e}")))?;
        rlimits::apply(&self.config.process.rlimits, &self.listener)?;
        if let Some(mask) = self.config.process.umask() {
            // SAFETY: clone3 does not share CLONE_FS. Change only init's mask,
            // after mount setup and before the workload's syscall filter.
            if unsafe { libc::umask(mask) } > 0o777 {
                return Err(io::Error::other("failed to apply process.user.umask"));
            }
        }
        if let Some(policy) = &self.config.linux.seccomp {
            policy.install()?;
        }
        if let Some(caps) = &self.config.process.capabilities {
            caps.apply()?;
        }
        Ok(())
    }

    // execvp-style search in the new root using *only* process.env. Never
    // replace argv[0], consult the host PATH or retry ENOEXEC through a shell.
    pub fn exec(&self, command: &CStr, exec: impl Fn(&CStr) -> io::Error) -> io::Error {
        if command.to_bytes().starts_with(b"/") {
            return exec(command);
        }
        let path = self
            .env
            .iter()
            .find_map(|s| s.to_str()?.strip_prefix("PATH="))
            .unwrap();
        let mut error = io::Error::from_raw_os_error(libc::ENOENT);
        for dir in path.split(':') {
            let name = if dir.is_empty() {
                command.to_owned()
            } else {
                CString::new(format!("{dir}/{}", command.to_str().unwrap())).unwrap()
            };
            let e = exec(&name);
            match e.raw_os_error() {
                Some(libc::ENOENT | libc::ENOTDIR) => (),
                Some(libc::EACCES) => error = e,
                _ => return e,
            }
        }
        error
    }

    pub fn exec_failed(&self, err: &io::Error) {
        if let Some(mut stream) = self.exec_status.take() {
            let _ = write!(stream, "execve: {err}");
        }
    }
}

fn rollback(error: io::Error, cleanup: io::Result<()>) -> io::Result<()> {
    Err(match cleanup {
        Ok(()) => error,
        Err(e) => io::Error::other(format!("{error}; OCI cleanup failed: {e}")),
    })
}

fn reap_init(pid: libc::pid_t) -> io::Result<()> {
    let deadline = Instant::now() + TIMEOUT;
    let mut sent = false;
    loop {
        // SAFETY: only this parent reaps the child. A positive wait or ECHILD
        // ends the loop without ever signalling a potentially reused PID.
        let result = unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) };
        if result == pid {
            return Ok(());
        }
        if result < 0 {
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        } else if !sent {
            // SAFETY: the child is still ours and has not been reaped.
            if unsafe { libc::kill(pid, libc::SIGKILL) } < 0 {
                return Err(io::Error::last_os_error());
            }
            sent = true;
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "init has not exited",
            ));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn create(lock: File, dir: &Path, bundle: &Path, pid_file: Option<PathBuf>) -> io::Result<()> {
    let bundle = bundle.canonicalize()?;
    let (mut config, request) = Config::load(&bundle)?;
    let env = std::mem::take(&mut config.process.env)
        .into_iter()
        .map(Into::into)
        .collect();
    let (parent, child) = UnixStream::pair()?;
    // The child drops its inherited descriptor before reporting readiness. In
    // the parent retain the lock through rollback, even if setup failed early.
    let lock = Cell::new(Some(lock));
    fs::DirBuilder::new().mode(0o700).create(dir)?;
    let result = (|| {
        let directory = File::open(dir)?;
        let listener = UnixListener::bind(socket_path(&directory))?;
        drop(directory);
        let init = Init {
            env,
            config,
            bundle,
            dir: dir.into(),
            pid_file,
            lock: &lock,
            parent: Cell::new(Some(parent)),
            child: Cell::new(Some(child)),
            listener,
            exec_status: Cell::new(None),
        };
        match crate::linux::run_oci(request, &init)? {
            0 => Ok(()),
            code => Err(io::Error::other(format!("create failed: exit {code}"))),
        }
    })();
    if let Err(e) = result {
        return rollback(e, cleanup(dir));
    }
    Ok(())
}

// Never recursively delete an ID directory. Keep the process identity until
// cgroup cleanup and all other fallible file removals have succeeded.
fn cleanup(dir: &Path) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        match entry.file_name().to_str() {
            Some("start.sock") if kind.is_socket() => (),
            Some("devices" | "conc.json") if kind.is_file() => (),
            _ => return Err(io::Error::other("unexpected OCI state entry")),
        }
    }
    devices::cleanup(dir)?;
    for name in ["start.sock", "devices", "conc.json"] {
        match fs::remove_file(dir.join(name)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            result => result?,
        }
    }
    fs::remove_dir(dir)
}

fn start(dir: &Path) -> io::Result<()> {
    let directory = File::open(dir)?;
    let mut stream = UnixStream::connect(socket_path(&directory))?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.write_all(b"+")?;
    stream.read_exact(&mut [0])?;
    // CLOEXEC closes the child's end on successful exec, even for a short-lived command.
    let mut failure = String::new();
    stream.read_to_string(&mut failure)?;
    if !failure.is_empty() {
        return Err(io::Error::other(failure));
    }
    Ok(())
}

fn signal(value: &str) -> io::Result<i32> {
    let upper = value.to_ascii_uppercase();
    Ok(match upper.strip_prefix("SIG").unwrap_or(&upper) {
        "TERM" => libc::SIGTERM,
        "KILL" => libc::SIGKILL,
        "INT" => libc::SIGINT,
        "QUIT" => libc::SIGQUIT,
        "HUP" => libc::SIGHUP,
        "USR1" => libc::SIGUSR1,
        "USR2" => libc::SIGUSR2,
        "STOP" => libc::SIGSTOP,
        "CONT" => libc::SIGCONT,
        _ => value
            .parse()
            .ok()
            .filter(|n| (0..=64).contains(n))
            .ok_or_else(|| io::Error::other("invalid signal"))?,
    })
}

fn lifecycle(root: &Path, command: &str, mut args: impl Iterator<Item = String>) -> io::Result<()> {
    let mut bundle = PathBuf::from(".");
    let mut pid_file = None;
    let mut force = false;
    let mut all = false;
    let id = loop {
        let arg = args
            .next()
            .ok_or_else(|| io::Error::other("container ID required"))?;
        let (name, inline) = split(&arg);
        match (command, name) {
            ("create", "--bundle" | "-b") => bundle = value(inline, &mut args)?.into(),
            ("create", "--pid-file") => {
                pid_file = Some(std::path::absolute(value(inline, &mut args)?)?)
            }
            ("create", "--no-new-keyring" | "--detach") if inline.is_none() => (),
            ("delete", "--force" | "-f") if inline.is_none() => force = true,
            ("kill", "--all" | "-a") if inline.is_none() => all = true,
            _ if arg.starts_with('-') => {
                return Err(io::Error::other(format!(
                    "unsupported {command} flag: {arg}"
                )))
            }
            _ => break arg,
        }
    };
    if id.is_empty()
        || id == "."
        || id == ".."
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
    {
        return Err(io::Error::other("invalid container ID"));
    }
    let sig = if command == "kill" {
        signal(&args.next().unwrap_or_else(|| "TERM".into()))?
    } else {
        0
    };
    if all && sig != libc::SIGKILL {
        return Err(io::Error::other(
            "--all only supports SIGKILL via PID namespace teardown",
        ));
    }
    if args.next().is_some() {
        return Err(io::Error::other("unexpected argument"));
    }
    // SAFETY: geteuid takes no arguments and has no side effects.
    if unsafe { libc::geteuid() } != 0 {
        return Err(io::Error::other("OCI mode requires root"));
    }
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(root)?;
    let lock = File::open(root)?;
    let metadata = lock.metadata()?;
    if metadata.uid() != 0 || metadata.mode() & 0o022 != 0 {
        return Err(io::Error::other("unsafe OCI state root"));
    }
    // Serialize publication, launch and deletion; never hold this lock across the workload.
    lock.lock()?;
    let dir = root.canonicalize()?.join(&id);
    if command == "create" {
        return create(lock, &dir, &bundle, pid_file);
    }
    if !dir.try_exists()? {
        if force {
            return Ok(());
        }
        return Err(io::Error::other(format!("container {id} does not exist")));
    }
    let metadata = dir.symlink_metadata()?;
    if !metadata.is_dir() || metadata.uid() != 0 || metadata.mode() & 0o022 != 0 {
        return Err(io::Error::other("unsafe OCI state directory"));
    }
    let state = State::load(&dir)?;
    let live = state.live()?;
    let created = dir.join("start.sock").try_exists()?;
    match command {
        "state" => {
            let status = if live.is_none() {
                "stopped"
            } else if created {
                "created"
            } else {
                "running"
            };
            println!(
                "{}",
                json!({
                    "ociVersion": state.version,
                    "id": id,
                    "bundle": state.bundle,
                    "annotations": state.annotations,
                    "status": status,
                    "pid": if live.is_some() {state.pid} else {0},
                })
            );
            Ok(())
        }
        "start" if created && live.is_some() => {
            // Publish running only after the exec handshake. A failed or timed
            // out launch must not leave a pending start that can run later.
            match start(&dir).and_then(|()| fs::remove_file(dir.join("start.sock"))) {
                Ok(()) => Ok(()),
                Err(e) => rollback(e, live.unwrap().terminate()),
            }
        }
        "start" => Err(io::Error::other("container is not created")),
        "kill" => match live {
            Some(process) => process.signal(sig),
            None if all => Ok(()),
            None => Err(io::Error::other("container not running")),
        },
        "delete" => {
            if let Some(process) = live {
                if !created && !force {
                    return Err(io::Error::other("container is running"));
                }
                process.terminate()?;
            }
            cleanup(&dir)
        }
        _ => unreachable!(),
    }
}

fn split(arg: &str) -> (&str, Option<&str>) {
    arg.split_once('=')
        .map_or((arg, None), |(k, v)| (k, Some(v)))
}

fn value(inline: Option<&str>, args: &mut impl Iterator<Item = String>) -> io::Result<String> {
    inline
        .map(String::from)
        .or_else(|| args.next())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| io::Error::other("missing option value"))
}

pub(crate) fn cli(args: Vec<OsString>) -> io::Result<u8> {
    let mut args = args
        .into_iter()
        .map(|s| {
            s.into_string()
                .map_err(|_| io::Error::other("OCI arguments must be UTF-8"))
        })
        .collect::<io::Result<Vec<_>>>()?
        .into_iter();
    let mut root = PathBuf::from("/run/conc");
    let mut log = None;
    let mut format = String::from("text");
    let command = loop {
        let arg = args
            .next()
            .ok_or_else(|| io::Error::other("OCI command required"))?;
        let (name, inline) = split(&arg);
        match name {
            "--root" => root = value(inline, &mut args)?.into(),
            "--log" => {
                log = Some(
                    OpenOptions::new()
                        .create(true)
                        .append(true)
                        .mode(0o600)
                        .open(value(inline, &mut args)?)?,
                )
            }
            "--log-format" => {
                format = value(inline, &mut args)?;
                if format != "json" && format != "text" {
                    return Err(io::Error::other("invalid log format"));
                }
            }
            "--rootless" if matches!(inline, Some("false" | "auto")) => (),
            _ => break arg,
        }
    };
    let result = match command.as_str() {
        "-v" | "--version" if args.len() == 0 => {
            println!(
                "terra version {}\nspec: 1.3.1 (subset)",
                env!("CARGO_PKG_VERSION")
            );
            Ok(())
        }
        "features" if args.len() == 0 => {
            println!(
                "{}",
                json!({
                    "ociVersionMin":"1.0.0", "ociVersionMax":"1.3.1",
                    "hooks":[], "mountOptions":["nosuid","nodev","noexec","ro","strictatime"],
                    "linux":{"namespaces":["pid","mount","uts","ipc","network"]},
                    "annotations":{"org.terrarium.profile":"busybox-subset"},
                })
            );
            Ok(())
        }
        "create" | "start" | "state" | "kill" | "delete" => lifecycle(&root, &command, args),
        _ => Err(io::Error::other(format!(
            "unsupported OCI command or flag: {command}"
        ))),
    };
    if let (Err(err), Some(mut log)) = (&result, log) {
        if format == "json" {
            writeln!(log, "{}", json!({"level":"error", "msg":err.to_string()}))?;
        } else {
            writeln!(log, "{err}")?;
        }
    }
    result.map(|()| 0)
}
