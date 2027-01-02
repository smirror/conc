//! Observe only our own, still gated PID 1 and children born after its exec.
//! No attach-by-name/CLI PID, memory writes, argument or payload collection.
mod files;
mod net;
use crate::{
    behavior::{Event, Gap, Report, Resources},
    plan::Config,
};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    fs, io,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    rc::Rc,
};

const OPTIONS: i32 = libc::PTRACE_O_EXITKILL
    | libc::PTRACE_O_TRACESYSGOOD
    | libc::PTRACE_O_TRACEEXEC
    | libc::PTRACE_O_TRACEFORK
    | libc::PTRACE_O_TRACEVFORK
    | libc::PTRACE_O_TRACECLONE;
const EVENT_STOP: i32 = 128;
const SYSCALL_INFO: i32 = 0x420e;

// SAFETY: the only callers supply kernel event IDs of our own stopped children
// (or our direct gated child for SEIZE), and live output buffers when needed.
fn trace(op: i32, pid: i32, addr: usize, data: usize) -> io::Result<()> {
    let ret = unsafe { libc::syscall(libc::SYS_ptrace, op, pid, addr, data) };
    if ret == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn event_pid(pid: i32) -> io::Result<i32> {
    let mut value = 0usize;
    trace(
        libc::PTRACE_GETEVENTMSG as _,
        pid,
        0,
        std::ptr::addr_of_mut!(value) as usize,
    )?;
    i32::try_from(value)
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| io::Error::other("invalid process event"))
}

pub(super) fn arm(pid: i32) -> io::Result<()> {
    trace(libc::PTRACE_SEIZE as _, pid, 0, OPTIONS as usize)
}

// Only copy fixed-size syscall metadata from this stopped workload task.
fn read(pid: i32, addr: u64, dst: &mut [u8]) -> io::Result<()> {
    let local = libc::iovec {
        iov_base: dst.as_mut_ptr().cast(),
        iov_len: dst.len(),
    };
    let remote = libc::iovec {
        iov_base: addr as *mut _,
        iov_len: dst.len(),
    };
    // SAFETY: the kernel validates remote addresses; the local slice is live.
    let n = unsafe { libc::process_vm_readv(pid, &local, 1, &remote, 1, 0) };
    if n != dst.len() as isize {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(())
}

#[derive(Default)]
struct Task {
    actor: u32,
    sockets: Rc<RefCell<net::Sockets>>,
    pending: Option<net::Pending>,
    file: Option<files::Pending>,
    shared_files: bool,
    unshare: bool,
    exec: bool,
}

impl Task {
    fn snapshot(&self) -> Rc<RefCell<net::Sockets>> {
        Rc::new(RefCell::new(self.sockets.borrow().clone()))
    }

    fn syscall(&mut self, pid: i32, config: &Config, report: &mut Report) -> io::Result<()> {
        // Linux ptrace_syscall_info: op, arch, ip, sp, then entry (nr, args)
        // or exit (return value). Decoding the kernel's op avoids alternation
        // errors across exec, signals or newly attached descendants.
        let mut info = [0u64; 11];
        trace(
            SYSCALL_INFO,
            pid,
            std::mem::size_of_val(&info),
            info.as_mut_ptr() as usize,
        )?;
        let arch = (info[0] >> 32) as u32;
        if !matches!(
            (std::env::consts::ARCH, arch),
            ("x86_64", 0xc000003e) | ("aarch64", 0xc00000b7)
        ) {
            if config.listen().is_some() {
                return Err(io::Error::other("unsupported service ABI"));
            }
            report.gap(Gap::Unsupported);
            return Ok(());
        }
        match info[0] as u8 {
            1 => {
                let nr = info[3] as i64;
                if let Some(port) = config.listen() {
                    if nr == libc::SYS_listen {
                        check_listener(pid, info[4] as i32, port)?;
                    }
                }
                self.exec = matches!(nr, libc::SYS_execve | libc::SYS_execveat);
                let flags = match nr {
                    libc::SYS_clone => info[4],
                    libc::SYS_clone3 => {
                        let mut flags = [0; 8];
                        if read(pid, info[4], &mut flags).is_err() {
                            report.gap(Gap::Descriptor);
                        }
                        u64::from_ne_bytes(flags)
                    }
                    _ => 0,
                };
                self.shared_files = flags & libc::CLONE_FILES as u64 != 0;
                if flags & libc::CLONE_UNTRACED as u64 != 0 {
                    if config.listen().is_some() {
                        return Err(io::Error::other("service requires full lineage"));
                    }
                    report.gap(Gap::Lineage);
                }
                self.unshare = (nr == libc::SYS_unshare && info[4] & libc::CLONE_FILES as u64 != 0)
                    || (nr == libc::SYS_close_range
                        && info[6] & u64::from(libc::CLOSE_RANGE_UNSHARE) != 0);
                let args = info[4..10].try_into().unwrap();
                self.pending = self.sockets.borrow().enter(pid, nr, args);
                self.file = files::enter(pid, nr, args, config.listen().is_some());
            }
            2 => {
                if self.exec && (info[3] as i64) < 0 {
                    report.push(Event::ExecFailed { actor: self.actor });
                }
                if self.unshare && info[3] == 0 {
                    self.sockets = self.snapshot();
                }
                // Internal restart codes are not final syscall results.
                if matches!(info[3] as i64, -512 | -513 | -514 | -516)
                    && (self.pending.is_some() || self.file.is_some())
                {
                    let accepting = self.pending.take().is_some_and(|p| p.bookkeeping());
                    if !accepting || self.file.take().is_some() {
                        self.file = None;
                        report.gap(Gap::Interrupted);
                    }
                    return Ok(());
                }
                if let Some(file) = self.file.take() {
                    file.leave(info[3] as i64, self.actor, report);
                }
                if let Some(p) = self.pending.take() {
                    self.sockets
                        .borrow_mut()
                        .leave(p, info[3] as i64, self.actor, config, report);
                }
            }
            _ => report.gap(Gap::Unsupported),
        }
        Ok(())
    }
}

// Landlock constrains explicit bind. Before resuming a trusted server's
// listen, also require an already bound IPv4 socket on that exact port.
// The duplicate is scoped to this check, never passed to the client.
fn check_listener(pid: i32, fd: i32, port: u16) -> io::Result<()> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    // SAFETY: pid is our stopped tracee. Successful calls return new fds.
    let process = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    super::check(process, "open listener process")?;
    let process = unsafe { OwnedFd::from_raw_fd(process as i32) };
    let socket = unsafe { libc::syscall(libc::SYS_pidfd_getfd, process.as_raw_fd(), fd, 0) };
    super::check(socket, "inspect listener")?;
    let socket = unsafe { OwnedFd::from_raw_fd(socket as i32) };
    let address = std::net::TcpListener::from(socket).local_addr()?;
    if !address.is_ipv4() || address.port() != port {
        return Err(io::Error::other("unconfirmed listener binding"));
    }
    Ok(())
}

pub(super) struct Collector<'a> {
    config: &'a Config,
    tasks: BTreeMap<i32, Task>,
    early: BTreeSet<i32>,
    next: u32,
    report: Report,
}

impl<'a> Collector<'a> {
    pub(super) fn new(pid: i32, config: &'a Config) -> Self {
        Self {
            config,
            tasks: BTreeMap::from([(
                pid,
                Task {
                    actor: 1,
                    ..Task::default()
                },
            )]),
            early: BTreeSet::new(),
            next: 2,
            report: Report::new(),
        }
    }

    pub(super) fn finish(mut self, path: &Path, resources: Resources) -> io::Result<()> {
        self.report.resources = Some(resources);
        if !self.tasks.is_empty() || !self.early.is_empty() {
            self.report.gap(Gap::Lineage);
        }
        self.report.validate()?;
        let file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(path)?;
        serde_json::to_writer(file, &self.report)?;
        Ok(())
    }

    // Drain a bounded batch, then hand control back to sampling, signals and
    // deadline handling even when the application is producing nonstop events.
    pub(super) fn poll(&mut self, root: i32) -> io::Result<(Option<i32>, bool)> {
        for _ in 0..32 {
            let mut status = 0;
            // SAFETY: isolated single-launch supervisor. No other children;
            // __WALL includes traced threads as well as process leaders.
            let pid = unsafe { libc::waitpid(-1, &mut status, libc::__WALL | libc::WNOHANG) };
            super::check(pid as _, "wait for workload event")?;
            if pid == 0 {
                return Ok((None, false));
            }
            if libc::WIFEXITED(status) || libc::WIFSIGNALED(status) {
                if let Some(task) = self.tasks.remove(&pid) {
                    if task.pending.as_ref().is_some_and(|p| !p.bookkeeping())
                        || task.file.is_some()
                    {
                        self.report.gap(Gap::Interrupted);
                    }
                    self.report.push(Event::Exit {
                        actor: task.actor,
                        code: libc::WIFEXITED(status).then(|| libc::WEXITSTATUS(status) as u8),
                        signal: libc::WIFSIGNALED(status).then(|| libc::WTERMSIG(status) as u8),
                    });
                } else {
                    self.report.gap(Gap::Lineage);
                }
                if pid == root {
                    return Ok((Some(status), false));
                }
            } else if libc::WIFSTOPPED(status) {
                if let Err(err) = self.stop(pid, status) {
                    // A concurrent group kill may retire a stopped task.
                    if err.raw_os_error() != Some(libc::ESRCH) {
                        return Err(err);
                    }
                    self.report.gap(Gap::Interrupted);
                }
            }
        }
        Ok((None, true))
    }

    fn stop(&mut self, pid: i32, status: i32) -> io::Result<()> {
        let event = status >> 16;
        let signal = libc::WSTOPSIG(status);
        let mut deliver = 0;
        if event == libc::PTRACE_EVENT_EXEC {
            let former = event_pid(pid)?;
            if former != pid {
                // Linux moves a non-leader that execs to the leader's TID.
                // Do not attribute that thread's new image or FD table to the
                // displaced task, which gets no separate final wait status.
                let running = self
                    .tasks
                    .remove(&former)
                    .ok_or_else(|| io::Error::other("unknown exec actor"))?;
                let by = running.actor;
                if let Some(displaced) = self.tasks.insert(pid, running) {
                    if displaced.pending.is_some() || displaced.file.is_some() {
                        self.report.gap(Gap::Interrupted);
                    }
                    self.report.push(Event::Replaced {
                        actor: displaced.actor,
                        by,
                    });
                } else {
                    self.report.gap(Gap::Lineage);
                }
            }
        }
        let Some(task) = self.tasks.get_mut(&pid) else {
            // The kernel can deliver the newborn's initial stop before the
            // parent's fork event. Hold it until we know its actual lineage.
            if event != EVENT_STOP {
                return Err(io::Error::other("unexpected observation stop"));
            }
            self.early.insert(pid);
            return Ok(());
        };
        match event {
            libc::PTRACE_EVENT_EXEC => {
                task.exec = false;
                task.sockets = task.snapshot();
                task.sockets.borrow_mut().exec();
                self.report.push(Event::Exec { actor: task.actor });
            }
            libc::PTRACE_EVENT_FORK | libc::PTRACE_EVENT_VFORK | libc::PTRACE_EVENT_CLONE => {
                let child = event_pid(pid)?;
                let actor = self.next;
                self.next += 1;
                self.report.push(Event::Spawn {
                    actor: task.actor,
                    child: actor,
                });
                let sockets = if task.shared_files {
                    Rc::clone(&task.sockets)
                } else {
                    task.snapshot()
                };
                self.tasks.insert(
                    child,
                    Task {
                        actor,
                        sockets,
                        ..Task::default()
                    },
                );
                if self.early.remove(&child) {
                    trace(libc::PTRACE_SYSCALL as _, child, 0, 0)?;
                }
            }
            EVENT_STOP if signal != libc::SIGTRAP => {
                return trace(libc::PTRACE_LISTEN as _, pid, 0, 0)
            }
            EVENT_STOP => (),
            0 if signal == (libc::SIGTRAP | 0x80) => {
                task.syscall(pid, self.config, &mut self.report)?
            }
            0 => deliver = signal,
            _ => self.report.gap(Gap::Unsupported),
        }
        trace(libc::PTRACE_SYSCALL as _, pid, 0, deliver as usize)
    }
}
