use crate::{Run, RUNTIME_ERROR};
use std::{
    env,
    ffi::CString,
    fs,
    io::{self, Read, Write},
    os::unix::net::UnixStream,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    ptr,
    time::{Duration, Instant},
};

mod access;
mod group;
mod mounts;
mod preflight;
mod sampling;
mod service;
mod verify;
pub(crate) use verify::verify;

fn check(result: libc::c_long, operation: &str) -> io::Result<()> {
    if result == -1 {
        let err = io::Error::last_os_error();
        return Err(io::Error::new(err.kind(), format!("{operation}: {err}")));
    }
    Ok(())
}

// This CLI stays single-threaded from startup through clone3 and exec.
pub(super) fn run(request: Run) -> io::Result<u8> {
    launch(request, None)
}

pub(crate) fn run_oci(request: Run, init: &crate::oci::Init<'_>) -> io::Result<u8> {
    launch(request, Some(init))
}

fn launch(request: Run, init: Option<&crate::oci::Init<'_>>) -> io::Result<u8> {
    request.config.validate_audit(request.audit.is_some())?;
    // Validate the directory we entered, not a second lookup of the CLI path.
    env::set_current_dir(&request.rootfs).map_err(|err| {
        io::Error::new(
            err.kind(),
            format!("rootfs {}: {err}", request.rootfs.display()),
        )
    })?;
    let root = fs::metadata(".")?;
    let host = fs::metadata("/")?;
    if (root.dev(), root.ino()) == (host.dev(), host.ino()) {
        return Err(io::Error::other("rootfs must be a directory other than /"));
    }
    if !fs::symlink_metadata("proc").is_ok_and(|m| m.is_dir()) {
        return Err(io::Error::other("rootfs needs a real /proc directory"));
    }
    let rootless = request.config.access.as_ref().is_some_and(|a| a.rootless);
    preflight::check_host(rootless)?;
    if let Some(profile) = &request.config.access {
        profile.validate(request.config.service.as_ref())?;
        access::available()?;
    }
    let mapping = rootless.then(access::Mapping::caller);
    let signals = block_signals()?;
    let audit = request
        .audit
        .as_ref()
        .map(|_| UnixStream::pair())
        .transpose()?;
    let mut fd: libc::c_int = -1;
    // SAFETY: all-zero fields select fork-like behavior, without shared memory or stack.
    let mut args: libc::clone_args = unsafe { std::mem::zeroed() };
    args.flags = (libc::CLONE_NEWPID
        | libc::CLONE_NEWUTS
        | libc::CLONE_NEWNS
        | libc::CLONE_NEWIPC
        | libc::CLONE_PIDFD) as u64;
    if rootless {
        args.flags |= libc::CLONE_NEWUSER as u64;
    }
    if request.config.service.is_some() || request.config.access.is_some() {
        args.flags |= libc::CLONE_NEWNET as u64;
    }
    args.pidfd = (&mut fd as *mut libc::c_int) as u64;
    args.exit_signal = libc::SIGCHLD as u64;
    let group = group::Group::create(&request.config.limits)?;
    let _group_fd = group.as_ref().map(|g| g.attach(&mut args)).transpose()?;
    // The supervisor and child share one monotonic deadline, including setup
    // and the audit exchange. Neither side can restart the clock at exec.
    let started = Instant::now();
    let budget = request
        .config
        .timeout_ms
        .map(|ms| Duration::from_millis(ms.into()));
    let deadline = budget.map(|duration| started + duration);
    // SAFETY: args and the pidfd output slot are live for the duration of the syscall.
    let pid = unsafe { libc::syscall(libc::SYS_clone3, &args, std::mem::size_of_val(&args)) };
    check(
        pid,
        "clone3 (requires Linux namespace support and CAP_SYS_ADMIN)",
    )?;
    if pid == 0 {
        let child = audit.map(|(_parent, child)| child);
        let code = match start(&request, mapping, init, child, deadline) {
            Ok(code) => code,
            Err(err) => {
                eprintln!("tera: {err}");
                RUNTIME_ERROR
            }
        };
        // SAFETY: only reached in the child when setup or exec failed.
        unsafe { libc::_exit(code.into()) }
    }
    // SAFETY: CLONE_PIDFD returned a new descriptor in the parent only.
    let pidfd = unsafe { OwnedFd::from_raw_fd(fd) };
    if let Some(init) = init {
        init.created(pid as libc::pid_t)?;
        return Ok(0);
    }
    // Keep short-lived trial workloads at the exec boundary while reading the
    // actual child state. EOF on either end aborts the launch, never bypasses it.
    let mut pending_audit = None;
    if let Some((mut parent, child)) = audit {
        drop(child);
        let result = (|| {
            let receipt = read_receipt(
                &mut parent,
                deadline.unwrap_or(started + Duration::from_secs(5)),
            )?;
            let evidence = verify::audit(
                &request,
                pid as u32,
                request.audit.as_ref().unwrap(),
                receipt.as_ref(),
                budget,
            )?;
            authorize(&mut parent, &evidence, deadline)?;
            Ok::<_, io::Error>(evidence)
        })();
        if let Err(err) = result {
            let timed_out = expired(deadline);
            drop(parent);
            // SAFETY: only this supervisor reaps the child. Wait before the
            // group guard removes its directory, even on an interrupted wait.
            unsafe {
                libc::kill(pid as _, libc::SIGKILL);
                while libc::waitpid(pid as _, ptr::null_mut(), 0) == -1 {
                    let e = io::Error::last_os_error();
                    if e.kind() != io::ErrorKind::Interrupted {
                        return Err(e);
                    }
                }
            }
            if timed_out {
                eprintln!("tera: deadline exceeded during audit; reaped child {pid}");
                return Ok(124);
            }
            return Err(err);
        }
        pending_audit = Some((parent, result?));
    }
    let mut observation = Observation::new(request.kill_after_ms);
    let mut samples = request
        .samples
        .as_ref()
        .map(|_| sampling::Sampler::new(group.as_ref(), &request.config.limits));
    let code = supervise(
        pid as libc::pid_t,
        &pidfd,
        &signals,
        deadline,
        &mut observation,
        samples.as_mut(),
    )?;
    // The child might not have consumed the token before its own deadline.
    // Check its acknowledgement after reaping, never holding up supervision.
    if let Some((mut parent, file)) = pending_audit {
        if !confirm_release(&mut parent, &file, code)? {
            eprintln!("tera: deadline exceeded during audit; reaped child {pid}");
            return Ok(124);
        }
    }
    if let (Some(samples), Some(path)) = (samples, request.samples) {
        samples.save(&path)?;
    }
    if let Some(path) = request.observe {
        // Read counters before the per-run cgroup guard is dropped.
        let evidence = serde_json::json!({"signal":observation.signal,"injected":observation.injected,
            "timed_out":observation.timed_out,"oom_kill":group.as_ref().and_then(group::Group::oom_kills)});
        serde_json::to_writer(fs::File::create_new(path)?, &evidence)?;
    }
    Ok(code)
}

// A verified receipt without a release must not be mistaken for an app
// timeout. Invalidate only the newly created file, never reopen its path.
fn authorize(
    parent: &mut UnixStream,
    evidence: &fs::File,
    deadline: Option<Instant>,
) -> io::Result<()> {
    let release = if expired(deadline) {
        Err(io::ErrorKind::TimedOut.into())
    } else {
        parent.write_all(b"+")
    };
    if release.is_err() {
        evidence.set_len(0)?;
    }
    release
}

// False denotes an expired launch (124), not a workload timeout with evidence.
fn confirm_release(parent: &mut UnixStream, evidence: &fs::File, code: u8) -> io::Result<bool> {
    parent.set_nonblocking(true)?;
    let mut ack = [0];
    if parent.read_exact(&mut ack).is_err() || ack != *b"+" {
        evidence.set_len(0)?;
        if code == 124 {
            return Ok(false);
        }
        return Err(io::Error::other("child did not confirm audit release"));
    }
    Ok(true)
}

fn accept_release(child: &mut UnixStream, deadline: Option<Instant>) -> io::Result<bool> {
    let mut token = [0];
    child.read_exact(&mut token)?;
    if token != *b"+" || expired(deadline) {
        return Ok(false);
    }
    child.write_all(b"+")?;
    Ok(true)
}

#[test]
fn expired_after_audit_cannot_leave_a_passing_receipt() -> io::Result<()> {
    let path = std::env::temp_dir().join(format!("tera-receipt-{}", std::process::id()));
    let file = fs::File::create_new(&path)?;
    fs::remove_file(&path)?;
    serde_json::to_writer(&file, &serde_json::json!({"verified":true}))?;
    let (mut parent, mut child) = UnixStream::pair()?;
    let error = authorize(&mut parent, &file, Some(Instant::now())).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    drop(parent);
    assert_eq!(child.read(&mut [0])?, 0);
    assert_eq!(file.metadata()?.len(), 0);

    // Model a token written on time but consumed after expiry, without sleeps.
    let (mut parent, mut child) = UnixStream::pair()?;
    file.set_len(32)?;
    authorize(&mut parent, &file, None)?;
    assert!(!accept_release(&mut child, Some(Instant::now()))?);
    drop(child);
    assert!(!confirm_release(&mut parent, &file, 124)?);
    assert!(confirm_release(&mut parent, &file, 0).is_err());
    assert_eq!(file.metadata()?.len(), 0);
    Ok(())
}

fn expired(deadline: Option<Instant>) -> bool {
    deadline.is_some_and(|end| Instant::now() >= end)
}

// A per-read socket timeout alone is not an end-to-end budget. Recompute the
// remainder after every partial read, including an interrupted syscall.
fn read_receipt(stream: &mut UnixStream, end: Instant) -> io::Result<Option<access::Receipt>> {
    let mut data = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let remaining = end.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        stream.set_read_timeout(Some(remaining))?;
        match stream.read(&mut chunk) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => {
                // Compact JSON has no literal newlines. Reserve the following
                // byte for the acknowledgement, sent only after our reply.
                data.extend_from_slice(&chunk[..n]);
                if data.ends_with(b"\n") {
                    break;
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::Interrupted
                        | io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                ) =>
            {
                continue
            }
            Err(e) => return Err(e),
        }
    }
    Ok(serde_json::from_slice(&data)?)
}

fn start(
    request: &Run,
    mapping: Option<access::Mapping>,
    init: Option<&crate::oci::Init<'_>>,
    audit: Option<UnixStream>,
    deadline: Option<Instant>,
) -> io::Result<u8> {
    if let Some(mapping) = mapping {
        mapping.install()?;
    }
    // SAFETY: these operations affect only the new process and its private fd table.
    unsafe {
        // OCI create exits before start. The init must survive that exit and
        // retain its readiness sockets only until exec (CLOSE_RANGE_CLOEXEC).
        if init.is_none() {
            check(
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) as _,
                "prctl",
            )?;
        }
        let flags = if init.is_some() || audit.is_some() {
            libc::CLOSE_RANGE_CLOEXEC
        } else {
            0
        };
        check(
            libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, flags),
            "close_range",
        )?;
    }
    mounts::enter()?;
    if let Some(size) = request.config.scratch_bytes {
        mounts::scratch(size)?;
    }
    let mut dns_answer = None;
    if let Some(service) = &request.config.service {
        service::start(service)?;
        // Only the trusted launch child may use UDP, before the socket filter.
        // A missing or malformed reply leaves this check unknown, not HTTP.
        if service.dns_expect.is_some() {
            dns_answer = service::probe_dns(deadline).ok();
        }
    }
    let mut receipt = request
        .config
        .access
        .as_ref()
        .map(|profile| access::restrict(profile, request.config.service.as_ref()))
        .transpose()?;
    // SAFETY: sigemptyset initializes the mask before it is installed.
    unsafe {
        let mut empty = std::mem::zeroed();
        libc::sigemptyset(&mut empty);
        check(
            libc::sigprocmask(libc::SIG_SETMASK, &empty, ptr::null_mut()) as _,
            "unblock signals",
        )?;
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    // Use execve directly: execvp may fall back to /bin/sh on ENOEXEC.
    let args = std::iter::once(request.command.as_os_str())
        .chain(request.args.iter().map(|s| s.as_os_str()))
        .map(|s| CString::new(s.as_bytes()))
        .collect::<Result<Vec<_>, _>>()?;
    let mut argv: Vec<_> = args.iter().map(|s| s.as_ptr()).collect();
    argv.push(ptr::null());
    let vars = init
        .map_or(&request.env, |init| &init.env)
        .iter()
        .map(|s| CString::new(s.as_bytes()))
        .collect::<Result<Vec<_>, _>>()?;
    let mut envp = Vec::new();
    if init.is_none() {
        envp.push(c"PATH=/bin:/usr/bin:/sbin:/usr/sbin".as_ptr());
    }
    envp.extend(vars.iter().map(|v| v.as_ptr()));
    envp.push(ptr::null());
    if let Some(init) = init {
        init.before_exec()?;
    }
    if let Some(mut child) = audit {
        if let Some(receipt) = &mut receipt {
            receipt.dns_answer = dns_answer;
            if let Err(err) = receipt.probe(&request.command) {
                receipt.probe_error = Some(err.to_string());
            }
        }
        serde_json::to_writer(&child, &receipt)?;
        child.write_all(b"\n")?;
        if !accept_release(&mut child, deadline)? {
            eprintln!("tera: deadline exceeded before exec");
            return Ok(124);
        }
    } else if expired(deadline) {
        eprintln!("tera: deadline exceeded before exec");
        return Ok(124);
    }
    let exec = |path: &std::ffi::CStr| {
        // SAFETY: both vectors are null-terminated and args/vars own their strings until exec.
        unsafe { libc::execve(path.as_ptr(), argv.as_ptr(), envp.as_ptr()) };
        io::Error::last_os_error()
    };
    let err = match init {
        Some(init) => init.exec(&args[0], exec),
        None => exec(&args[0]),
    };
    if let Some(init) = init {
        init.exec_failed(&err);
    }
    eprintln!("tera: exec {}: {err}", request.command.display());
    Ok(if err.kind() == io::ErrorKind::NotFound {
        127
    } else {
        126
    })
}

fn block_signals() -> io::Result<libc::sigset_t> {
    // Block before cloning so an early exit cannot race the parent's sigwait.
    // SAFETY: the mask is initialized before use. This supervisor exits after one run.
    unsafe {
        let mut signals = std::mem::zeroed();
        libc::sigemptyset(&mut signals);
        for signal in [
            libc::SIGCHLD,
            libc::SIGTERM,
            libc::SIGINT,
            libc::SIGHUP,
            libc::SIGQUIT,
        ] {
            libc::sigaddset(&mut signals, signal);
        }
        check(
            libc::sigprocmask(libc::SIG_BLOCK, &signals, ptr::null_mut()) as _,
            "block signals",
        )?;
        libc::signal(libc::SIGCHLD, libc::SIG_DFL);
        Ok(signals)
    }
}

struct Observation {
    kill_at: Option<Instant>,
    injected: bool,
    timed_out: bool,
    signal: Option<i32>,
}

impl Observation {
    fn new(after: Option<u32>) -> Self {
        Self {
            kill_at: after.map(|ms| Instant::now() + Duration::from_millis(ms.into())),
            injected: false,
            timed_out: false,
            signal: None,
        }
    }
}

fn supervise(
    pid: libc::pid_t,
    pidfd: &OwnedFd,
    signals: &libc::sigset_t,
    mut deadline: Option<Instant>,
    observation: &mut Observation,
    mut samples: Option<&mut sampling::Sampler<'_>>,
) -> io::Result<u8> {
    loop {
        let mut status = 0;
        // SAFETY: pid identifies our only child and status is writable.
        let result = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        check(result as _, "waitpid")?;
        if result == pid {
            if libc::WIFSIGNALED(status) {
                observation.signal = Some(libc::WTERMSIG(status));
            }
            if observation.timed_out {
                eprintln!("tera: deadline exceeded");
                return Ok(124);
            }
            return Ok(if libc::WIFEXITED(status) {
                libc::WEXITSTATUS(status) as u8
            } else {
                128 + libc::WTERMSIG(status) as u8
            });
        }
        let mut injecting = false;
        let sample_at = samples.as_mut().and_then(|s| s.tick(pid));
        let wake = deadline
            .into_iter()
            .chain(observation.kill_at)
            .chain(sample_at)
            .min();
        let remaining = wake
            .map(|at| at.saturating_duration_since(Instant::now()))
            .map(|duration| libc::timespec {
                tv_sec: duration.as_secs() as _,
                tv_nsec: duration.subsec_nanos() as _,
            });
        // SAFETY: signals is blocked, and the optional timeout remains live.
        let mut signal = unsafe {
            libc::sigtimedwait(
                signals,
                ptr::null_mut(),
                remaining.as_ref().map_or(ptr::null(), ptr::from_ref),
            )
        };
        if signal == libc::SIGCHLD {
            continue;
        }
        if signal == -1 {
            let err = io::Error::last_os_error();
            match err.raw_os_error() {
                Some(libc::EINTR) => continue,
                Some(libc::EAGAIN) if wake.is_some() => {
                    if expired(deadline) {
                        observation.timed_out = true;
                        deadline = None;
                    } else if expired(observation.kill_at) {
                        injecting = true;
                    } else {
                        continue;
                    }
                    observation.kill_at = None;
                    signal = libc::SIGKILL;
                }
                _ => return Err(err),
            }
        }
        // SAFETY: the pidfd remains owned throughout the call; no custom siginfo.
        let sent = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                pidfd.as_raw_fd(),
                signal,
                ptr::null::<libc::siginfo_t>(),
                0,
            )
        };
        if injecting && sent == 0 {
            observation.injected = true;
        }
        if sent == -1 && io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH) {
            check(sent, "pidfd_send_signal")?;
        }
    }
}
