use crate::{Run, RUNTIME_ERROR};
use std::{
    env,
    ffi::CString,
    fs,
    io::{self, Write},
    os::unix::net::UnixStream,
    os::{
        fd::{FromRawFd, OwnedFd},
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    ptr,
    time::Instant,
};

mod access;
mod activity;
mod budget;
pub(crate) use budget::Budget;
mod execution;
mod group;
mod http;
mod live;
pub(crate) use live::probe;
mod mounts;
mod network;
mod preflight;
mod reap;
mod record;
mod sampling;
mod service;
mod startup;
mod supervise;
mod verify;
mod watch;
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
    let mapping = prepare(&request)?;
    let watch = match watch::Watch::open(request.control.as_deref()) {
        Ok(w) => w,
        Err(e) => {
            if let Some(extra) = request.control.as_deref().filter(|p| p.ends_with("extra")) {
                watch::aborted(extra)?;
            }
            return Err(e);
        }
    };
    // Resolve the registered input in the prepared root before any target
    // exists. A request error must not strand a running service.
    let http = request
        .config
        .listen()
        .filter(|_| !request.live_main)
        .map(|port| {
            let exchange = request.config.exchange.clone().unwrap_or_default();
            exchange
                .request(std::path::Path::new("."))
                .map(|bytes| (port, exchange, bytes))
        })
        .transpose()?;
    if watch.as_ref().is_some_and(watch::Watch::ended) {
        if let Some(extra) = request.control.as_deref().filter(|p| p.ends_with("extra")) {
            watch::aborted(extra)?;
        }
        return Err(io::Error::other("container no longer running"));
    }
    let signals = supervise::block_signals()?;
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
    if mapping.is_some() {
        args.flags |= libc::CLONE_NEWUSER as u64;
    }
    args.flags |= network::Policy::new(&request.config).clone_flags();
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
    let clock = supervise::Clock::start(request.config.timeout_ms);
    // SAFETY: args and the pidfd output slot are live for the duration of the syscall.
    let pid = unsafe { libc::syscall(libc::SYS_clone3, &args, std::mem::size_of_val(&args)) };
    if let Err(error) = check(
        pid,
        "clone3 (requires Linux namespace support and CAP_SYS_ADMIN)",
    ) {
        if let Some(extra) = request.control.as_deref().filter(|p| p.ends_with("extra")) {
            watch::aborted(extra)?;
        }
        return Err(error);
    }
    if pid == 0 {
        drop(startup);
        // Own the gate through the error diagnostic. EOF must not let the
        // supervisor reap us before the original setup failure is reported.
        let mut child = gate.map(|(_parent, child)| child);
        let code = match start(&request, mapping, init, &mut child, clock.deadline) {
            Ok(code) => code,
            Err(err) => {
                if let Some(init) = init {
                    init.setup_failed(&err);
                }
                eprintln!("terra: {err}");
                RUNTIME_ERROR
            }
        };
        // SAFETY: only reached in the child when setup or exec failed.
        unsafe { libc::_exit(code.into()) }
    }
    // SAFETY: CLONE_PIDFD returned a new descriptor in the parent only.
    let pidfd = unsafe { OwnedFd::from_raw_fd(fd) };
    let pid = pid as libc::pid_t;
    if let Some(init) = init {
        init.created(pid)?;
        return Ok(0);
    }
    let (parent, child) = gate.unwrap();
    drop(child);
    let executed = match startup
        .unwrap()
        .confirm(parent, &request, pid, &clock, watch.as_ref())?
    {
        startup::Handoff::Stopped(code) => return Ok(code),
        startup::Handoff::Executed => true,
        startup::Handoff::ExecFailed => false,
    };
    let exec = execution::Execution::new(pid, pidfd);
    let mut observation = supervise::Observation::start(&request, group, executed, pid);
    observation.watch = watch;
    if executed {
        if let Some((port, exchange, bytes)) = http {
            // Dedicated single-use supervisor. Join only our audited child's
            // network, never its PID namespace, tracing lineage or cgroup.
            // SAFETY: clone3 supplied the still-owned pidfd for this launch.
            use std::os::fd::AsRawFd;
            check(
                unsafe { libc::setns(exec.pidfd().as_raw_fd(), libc::CLONE_NEWNET) } as _,
                "join private service network",
            )?;
            observation.http = Some(http::Client::new(
                port,
                exchange,
                bytes,
                group.ok_or_else(|| io::Error::other("missing service group"))?,
            ));
        }
    }
    let code = supervise::wait(exec, &signals, clock.deadline, &mut observation)?;
    // A returning execve still needs its direct 126/127 status, not a record.
    if executed {
        observation.finish(&request, group)?;
    }
    Ok(code)
}

fn prepare(request: &Run) -> io::Result<Option<access::Mapping>> {
    #[cfg(target_os = "linux")]
    if let Some(control) = &request.control {
        use std::os::unix::fs::MetadataExt;
        if !request.client_stop {
            return Err(io::Error::other(
                "--container-control requires --client-stop",
            ));
        }
        crate::trusted::parents(control)?;
        crate::trusted::directory(control)?;
        let canonical_control = control.canonicalize()?;
        let canonical_rootfs = request.rootfs.canonicalize()?;
        if canonical_control.starts_with(&canonical_rootfs) {
            return Err(io::Error::other("control path must be outside rootfs"));
        }
        let merged = request.rootfs.canonicalize()?;
        let root = merged
            .parent()
            .and_then(|v| v.parent())
            .ok_or_else(|| io::Error::other("invalid control path"))?;
        if canonical_control != root.join("control")
            && canonical_control != root.join("control/extra")
        {
            return Err(io::Error::other("invalid control path"));
        }
        if root.join("layer/merged") != merged {
            return Err(io::Error::other("invalid control path"));
        }
        let meta = std::fs::metadata(&canonical_control)?;
        // SAFETY: geteuid() is always safe to call; it has no preconditions.
        let euid = unsafe { libc::geteuid() };
        if meta.mode() & 0o077 != 0 {
            return Err(io::Error::other(
                "control path must not be group- or world-accessible",
            ));
        }
        if meta.uid() != euid {
            return Err(io::Error::other(
                "control path must be owned by the current user",
            ));
        }
    }
    request.config.validate_audit(request.audit.is_some())?;
    if request.live_main
        && !(request
            .control
            .as_deref()
            .is_some_and(|p| p.ends_with("control"))
            && request.client_stop
            && request.config.listen().is_some()
            && request.config.exchange.is_some()
            && request.config.limits.parent.is_some())
    {
        return Err(io::Error::other(
            "live-main requires control ending in \"control\", client-stop, listen, exchange, and parent limit",
        ));
    }
    if request.config.listen().is_some()
        && (!request.client_stop
            || request.config.limits.controls().count() != 3
            || request.config.timeout_ms.is_none_or(|ms| ms > 10000))
    {
        return Err(io::Error::other(
            "listen requires a bounded, traced service",
        ));
    }
    if request.client_stop
        && (request.behavior.is_none()
            || request.audit.is_none()
            || request.observe.is_none()
            || request.samples.is_none()
            || request.kill_after_ms.is_some()
            || request.config.service.is_some()
            || request
                .config
                .access
                .as_ref()
                .is_none_or(|a| a.synthetic_peer))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "client stop requires an offline, audited and monitored service",
        ));
    }
    if request.behavior.is_some()
        && (request.config.timeout_ms.is_none()
            || (request.config.access.is_none() && request.config.service.is_none()))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "behavior requires timeout and isolated networking",
        ));
    }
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
    Ok(rootless.then(access::Mapping::caller))
}

fn expired(deadline: Option<Instant>) -> bool {
    deadline.is_some_and(|end| Instant::now() >= end)
}

fn apply_constraints(
    request: &Run,
    mapping: Option<access::Mapping>,
    init: Option<&crate::oci::Init<'_>>,
    gate: &mut Option<UnixStream>,
    deadline: Option<Instant>,
) -> io::Result<Option<access::Receipt>> {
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
    let (dns_answer, mut receipt) =
        network::Policy::new(&request.config).prepare(gate, deadline)?;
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
    if let Some(receipt) = &mut receipt {
        receipt.dns_answer = dns_answer;
    }
    Ok(receipt)
}

fn start(
    request: &Run,
    mapping: Option<access::Mapping>,
    init: Option<&crate::oci::Init<'_>>,
    gate: &mut Option<UnixStream>,
    deadline: Option<Instant>,
) -> io::Result<u8> {
    let receipt = apply_constraints(request, mapping, init, gate, deadline)?;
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
        if !startup::release(child, request, receipt, deadline)? {
            eprintln!("terra: deadline exceeded before exec");
            return Ok(124);
        }
    } else if expired(deadline) {
        eprintln!("terra: deadline exceeded before exec");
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
    eprintln!("terra: exec {}: {err}", request.command.display());
    Ok(if err.kind() == io::ErrorKind::NotFound {
        127
    } else {
        126
    })
}
