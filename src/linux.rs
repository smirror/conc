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
mod reap;
mod record;
mod sampling;
mod service;
mod startup;
mod verify;
pub(crate) use record::execute;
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
    launch(request, None, None)
}

pub(crate) fn run_oci(request: Run, init: &crate::oci::Init<'_>) -> io::Result<u8> {
    launch(request, Some(init), None)
}

fn launch(
    request: Run,
    init: Option<&crate::oci::Init<'_>>,
    recorder_group: Option<&group::Group>,
) -> io::Result<u8> {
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
    // Every regular launch needs a positive handoff, not just audited runs.
    // OCI has its own create/start protocol and separate exec status socket.
    let gate = init.is_none().then(UnixStream::pair).transpose()?;
    let startup = init
        .is_none()
        .then(|| startup::Startup::new(signals))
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
    let owned_group = if recorder_group.is_none() {
        group::Group::create(&request.config.limits)?
    } else {
        None
    };
    let group = recorder_group.or(owned_group.as_ref());
    let _group_fd = group.map(|g| g.attach(&mut args)).transpose()?;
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
        drop(startup);
        // Own the gate through the error diagnostic. EOF must not let the
        // supervisor reap us before the original setup failure is reported.
        let mut child = gate.map(|(_parent, child)| child);
        let code = match start(&request, mapping, init, &mut child, deadline) {
            Ok(code) => code,
            Err(err) => {
                if let Some(init) = init {
                    init.setup_failed(&err);
                }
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
    let executed = {
        let (mut parent, child) = gate.unwrap();
        drop(child);
        let mut startup = startup.unwrap();
        let mut evidence = None;
        let result = (|| {
            let setup_end = deadline.or_else(|| {
                request
                    .audit
                    .as_ref()
                    .map(|_| started + Duration::from_secs(5))
            });
            let receipt = read_receipt(&mut parent, &mut startup, setup_end)?;
            startup::verify_phase(pid as _, true)?;
            if let Some(path) = &request.audit {
                evidence = Some(verify::audit(
                    &request,
                    pid as u32,
                    path,
                    receipt.as_ref(),
                    budget,
                )?);
            }
            startup.check_cancel()?;
            authorize(&mut parent, deadline)?;
            startup.executed(&mut parent, pid as _, deadline)
        })();
        let result = startup.resolve(result);
        if let Err(err) = result {
            let timed_out = expired(deadline);
            drop(parent);
            let phase = if request.audit.is_some() {
                "audit"
            } else {
                "startup"
            };
            let (code, diagnostic) = reap::startup_failure(
                err,
                startup.cancelled,
                timed_out.then_some(phase),
                pid as _,
                reap::stop(pid as _),
                evidence,
            );
            if let Some(code) = code {
                eprintln!("tera: {diagnostic}");
                return Ok(code);
            }
            return Err(diagnostic);
        }
        result?
    };
    let mut observation = Observation::new(request.kill_after_ms.filter(|_| executed));
    let mut samples = request
        .samples
        .as_ref()
        .map(|_| sampling::Sampler::new(group, &request.config.limits));
    let code = supervise(
        pid as libc::pid_t,
        &pidfd,
        &signals,
        deadline,
        &mut observation,
        samples.as_mut(),
    )?;
    if !executed {
        // Preserve direct run's 126/127 contract, but never publish this as
        // an observed application exit or an injected termination.
        return Ok(code);
    }
    if let (Some(samples), Some(path)) = (samples, request.samples) {
        samples.save(&path)?;
    }
    if let Some(path) = request.observe {
        // Read counters before the per-run cgroup guard is dropped.
        let evidence = serde_json::json!({"signal":observation.signal,"injected":observation.injected,
            "timed_out":observation.timed_out,"oom_kill":group.and_then(group::Group::oom_kills)});
        serde_json::to_writer(fs::File::create_new(path)?, &evidence)?;
    }
    Ok(code)
}

fn authorize(parent: &mut UnixStream, deadline: Option<Instant>) -> io::Result<()> {
    if expired(deadline) {
        return Err(io::ErrorKind::TimedOut.into());
    }
    parent.write_all(b"+")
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
    let (mut parent, mut child) = UnixStream::pair()?;
    let error = authorize(&mut parent, Some(Instant::now())).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    drop(parent);
    assert_eq!(child.read(&mut [0])?, 0);
    // Model a token written on time but consumed after expiry, without sleeps.
    let (mut parent, mut child) = UnixStream::pair()?;
    authorize(&mut parent, None)?;
    assert!(!accept_release(&mut child, Some(Instant::now()))?);
    drop(child);
    assert_eq!(parent.read(&mut [0])?, 0);
    Ok(())
}

fn expired(deadline: Option<Instant>) -> bool {
    deadline.is_some_and(|end| Instant::now() >= end)
}

fn read_receipt(
    stream: &mut UnixStream,
    startup: &mut startup::Startup,
    deadline: Option<Instant>,
) -> io::Result<Option<access::Receipt>> {
    let mut data = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        startup.wait(stream, deadline)?;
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
    gate: &mut Option<UnixStream>,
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
        let flags = libc::CLOSE_RANGE_CLOEXEC;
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
        service::start(service, gate)?;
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
    if let Some(child) = gate.as_mut() {
        if request.audit.is_none() {
            receipt = None;
        }
        if let Some(receipt) = &mut receipt {
            receipt.dns_answer = dns_answer;
            if let Err(err) = receipt.probe(&request.command) {
                receipt.probe_error = Some(err.to_string());
            }
        }
        serde_json::to_writer(&*child, &receipt)?;
        child.write_all(b"\n")?;
        if !accept_release(child, deadline)? {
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
    if let Some(child) = gate {
        child.write_all(b"!")?;
    }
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
    deadline: Option<Instant>,
    observation: &mut Observation,
    mut samples: Option<&mut sampling::Sampler<'_>>,
) -> io::Result<u8> {
    let status = loop {
        let mut status = 0;
        // SAFETY: pid identifies our only child and status is writable.
        let result = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        check(result as _, "waitpid")?;
        if result == pid && (libc::WIFEXITED(status) || libc::WIFSIGNALED(status)) {
            break status;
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
        if signal == libc::SIGKILL {
            let cause = if observation.timed_out {
                "deadline exceeded"
            } else {
                "SIGKILL"
            };
            break reap::wait(pid, Instant::now() + reap::BUDGET).map_err(|err| {
                io::Error::other(format!("{cause}; child {pid} cleanup failed: {err}"))
            })?;
        }
    };
    if libc::WIFSIGNALED(status) {
        observation.signal = Some(libc::WTERMSIG(status));
    }
    if observation.timed_out {
        eprintln!("tera: deadline exceeded");
        return Ok(124);
    }
    Ok(if libc::WIFEXITED(status) {
        libc::WEXITSTATUS(status) as u8
    } else {
        128 + libc::WTERMSIG(status) as u8
    })
}
