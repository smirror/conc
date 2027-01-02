//! Opt-in capability profile. Requires Landlock ABI 4, including TCP controls.
use super::{check, network::RestrictedTcp};
use crate::plan::Access;
use std::{
    fs, io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::fs::OpenOptionsExt,
    },
    path::Path,
    time::{Duration, Instant},
};

mod mounts;

pub(super) struct Mapping(libc::uid_t, libc::gid_t);

impl Mapping {
    pub fn caller() -> Self {
        // SAFETY: these calls have no arguments or preconditions.
        unsafe { Self(libc::geteuid(), libc::getegid()) }
    }
    pub fn install(&self) -> io::Result<()> {
        fs::write("/proc/self/setgroups", "deny")?;
        fs::write("/proc/self/uid_map", format!("0 {} 1", self.0))?;
        fs::write("/proc/self/gid_map", format!("0 {} 1", self.1))
    }
}

// Linux UAPI <linux/landlock.h>. ABI 4 handles filesystem bits 0..14;
// do not grant device creation, sockets, FIFOs, or execution on writable paths.
const EXECUTE: u64 = 1;
const READ: u64 = (1 << 2) | (1 << 3);
const WRITE: u64 =
    (1 << 1) | (1 << 4) | (1 << 5) | (1 << 7) | (1 << 8) | (1 << 12) | (1 << 13) | (1 << 14);
const HANDLED_FS: u64 = (1 << 15) - 1;

#[repr(C)]
struct Ruleset {
    fs: u64,
    net: u64,
}
#[repr(C, packed)]
struct Beneath {
    allowed: u64,
    parent: i32,
}
#[repr(C)]
struct Port {
    allowed: u64,
    port: u64,
}

fn tcp_grants(tcp: &RestrictedTcp, peer: Option<u16>) -> impl Iterator<Item = Port> {
    [
        (tcp.connect, RestrictedTcp::CONNECT),
        (
            peer.filter(|port| Some(*port) != tcp.connect),
            RestrictedTcp::CONNECT,
        ),
        (tcp.bind, RestrictedTcp::BIND),
    ]
    .into_iter()
    .filter_map(|(port, allowed)| {
        port.map(|port| Port {
            allowed,
            port: port.into(),
        })
    })
}

#[test]
fn landlock_grants_bind_and_connect_independently() {
    assert_eq!(RestrictedTcp::HANDLED, 3);
    let rules = |connect, bind, peer| {
        tcp_grants(&RestrictedTcp { connect, bind }, peer)
            .map(|rule| (rule.allowed, rule.port))
            .collect::<Vec<_>>()
    };
    assert!(rules(None, None, None).is_empty());
    assert_eq!(rules(Some(9000), None, None), [(2, 9000)]);
    assert_eq!(rules(Some(9001), None, Some(9001)), [(2, 9001)]);
    assert_eq!(rules(None, Some(9000), None), [(1, 9000)]);
}

pub(super) fn available() -> io::Result<()> {
    // SAFETY: VERSION query takes no attributes.
    let abi = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<Ruleset>(),
            0usize,
            1u32,
        )
    };
    check(abi, "Landlock ABI query")?;
    if abi < 4 {
        return Err(io::Error::other("access requires Landlock ABI >= 4"));
    }
    Ok(())
}

fn allow_dir(rules: &OwnedFd, path: &Path, rights: u64) -> io::Result<()> {
    let dir = mounts::open_dir(path)?;
    let rule = Beneath {
        allowed: rights,
        parent: dir.as_raw_fd(),
    };
    // SAFETY: PATH_BENEATH accepts this packed structure; both fds are live.
    unsafe {
        check(
            libc::syscall(libc::SYS_landlock_add_rule, rules.as_raw_fd(), 1, &rule, 0),
            "Landlock path grant",
        )
    }
}

// Generated in the trusted child, from the rules that the kernel accepted.
// This is sent before exec only; it is not an assertion by the workload.
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub(super) struct Receipt {
    pub read: Vec<std::path::PathBuf>,
    pub write: Vec<std::path::PathBuf>,
    pub execute: Vec<std::path::PathBuf>,
    pub tcp: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub listen: Option<u16>,
    pub synthetic_peer: bool,
    pub dns_answer: Option<std::net::Ipv4Addr>,
    pub http_response: Option<bool>,
    pub http_delay: Option<crate::audit::HttpDelay>,
    pub probe_error: Option<String>,
}

fn effective_access(path: &Path, mode: libc::c_int, operation: &str) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: terminated path. AT_EACCESS uses the restricted child's effective IDs.
    unsafe {
        check(
            libc::syscall(
                libc::SYS_faccessat2,
                libc::AT_FDCWD,
                name.as_ptr(),
                mode,
                libc::AT_EACCESS,
            ),
            operation,
        )
    }
}

// Listing names (r) does not imply the right to look them up (x). Check
// the entire declared input tree without following links or consuming data.
fn probe_input(root: &Path) -> io::Result<()> {
    let mut pending = vec![root.to_owned()];
    while let Some(dir) = pending.pop() {
        effective_access(&dir, libc::R_OK | libc::X_OK, "input directory read/search")?;
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                pending.push(entry.path());
            } else if kind.is_file() {
                fs::OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                    .open(entry.path())
                    .map_err(|e| io::Error::new(e.kind(), format!("input file open: {e}")))?;
            } else {
                return Err(io::Error::other(
                    "cannot verify links or special files in a read grant",
                ));
            }
        }
    }
    Ok(())
}

impl Receipt {
    pub fn probe(&mut self, executable: &Path) -> io::Result<()> {
        use std::io::{Read, Write};
        let program = executable.canonicalize()?;
        if !self.execute.iter().any(|dir| program.starts_with(dir))
            || !fs::metadata(&program)?.is_file()
        {
            return Err(io::Error::other("command not covered by an execute grant"));
        }
        effective_access(&program, libc::X_OK, "executable access")?;
        for dir in &self.read {
            probe_input(dir)?;
        }
        for dir in &self.execute {
            effective_access(
                dir,
                libc::R_OK | libc::X_OK,
                "executable directory read/search",
            )?;
            fs::read_dir(dir)?;
        }
        // O_TMPFILE exercises the writable grant without changing the visible tree.
        for dir in &self.write {
            effective_access(
                dir,
                libc::R_OK | libc::W_OK | libc::X_OK,
                "output directory read/write/search",
            )?;
            fs::read_dir(dir)?;
            let mut file = fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_TMPFILE)
                .open(dir)?;
            std::io::Write::write_all(&mut file, b"probe")?;
        }
        if !matches!(fs::read_dir("/"),Err(e) if e.kind()==io::ErrorKind::PermissionDenied) {
            return Err(io::Error::other("ungranted root is readable"));
        }
        if self.dns_answer.is_some()
            && !matches!(
                std::net::UdpSocket::bind((std::net::Ipv4Addr::LOCALHOST, 0)),
                Err(e) if e.raw_os_error() == Some(libc::EPERM)
            )
        {
            return Err(io::Error::other("restricted UDP socket was not denied"));
        }
        if let Some(port) = self.listen.take() {
            use std::net::{Ipv4Addr, TcpListener};
            // Flip only the low bit so both ports are unprivileged, even at the bounds.
            if !matches!(TcpListener::bind((Ipv4Addr::LOCALHOST, port ^ 1)), Err(e) if e.raw_os_error() == Some(libc::EACCES))
            {
                return Err(io::Error::other("ungranted TCP bind was not denied"));
            }
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
            self.listen = Some(listener.local_addr()?.port());
        }
        if self.synthetic_peer {
            // A grant alone doesn't establish connectivity. Verify the worker
            // from the restricted client before the supervisor permits exec.
            let limit = Duration::from_secs(1);
            let mut socket =
                std::net::TcpStream::connect_timeout(&super::network::PEER.into(), limit)?;
            socket.set_read_timeout(Some(limit))?;
            socket.set_write_timeout(Some(limit))?;
            socket.write_all(b"GET / HTTP/1.0\r\n\r\n")?;
            let mut reply = Vec::new();
            socket.take(1024).read_to_end(&mut reply)?;
            if !reply.starts_with(b"HTTP/1.0 200 OK\r\n") || !reply.ends_with(b"\r\n\r\npeer\n") {
                return Err(io::Error::other("unexpected synthetic peer response"));
            }
        }
        let denied = if let Some(port) = self.tcp {
            let mut stream = std::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port))?;
            let probe = super::service::DELAY_PROBE.get();
            let delay = probe.map_or(Duration::ZERO, |(delay, _)| *delay);
            stream.set_read_timeout(Some(delay + Duration::from_secs(1)))?;
            let started = Instant::now();
            stream.write_all(b"GET / HTTP/1.0\r\n\r\n")?;
            // Measure only to first byte or clean EOF, not time spent draining.
            stream.peek(&mut [0]).map_err(|e| match e.kind() {
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => io::Error::new(
                    io::ErrorKind::TimedOut,
                    "restricted HTTP client timed out before first byte or EOF",
                ),
                _ => e,
            })?;
            let client = started.elapsed();
            let mut response = Vec::new();
            stream.take(1024).read_to_end(&mut response)?;
            if let Some((_, reader)) = probe {
                let (sleep, worker): (Duration, Duration) = serde_json::from_reader(reader)
                    .map_err(|e| io::Error::other(format!("HTTP fixture delay receipt: {e}")))?;
                self.http_delay = Some(crate::audit::HttpDelay {
                    sleep_ms: sleep.as_millis() as u64,
                    worker_us: worker.as_micros() as u64,
                    client_us: client.as_micros() as u64,
                });
            }
            self.http_response = match response.as_slice() {
                b"HTTP/1.0 200 OK\r\nContent-Length: 3\r\n\r\nok\n" => Some(true),
                b"" => Some(false),
                _ => None,
            };
            if port == 1 {
                2
            } else {
                1
            }
        } else {
            1
        };
        let probe_ip = if self.synthetic_peer {
            *super::network::PEER.ip()
        } else {
            std::net::Ipv4Addr::LOCALHOST
        };
        if !matches!(std::net::TcpStream::connect((probe_ip,denied)),Err(e) if e.kind()==io::ErrorKind::PermissionDenied)
        {
            return Err(io::Error::other("ungranted TCP port was not denied"));
        }
        Ok(())
    }
}

pub(super) fn restrict(access: &Access, tcp: RestrictedTcp) -> io::Result<Receipt> {
    mounts::protect(access)?;
    let mut installed = Receipt::default();
    let attr = Ruleset {
        fs: HANDLED_FS,
        net: RestrictedTcp::HANDLED,
    };
    // SAFETY: create_ruleset receives an ABI-4 attribute of exactly this size.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            &attr,
            std::mem::size_of_val(&attr),
            0,
        )
    };
    check(fd, "Landlock ruleset")?;
    // SAFETY: success returned a newly owned file descriptor.
    let rules = unsafe { OwnedFd::from_raw_fd(fd as i32) };
    for (paths, rights) in [
        (&access.read, READ),
        (&access.write, READ | WRITE),
        (&access.execute, READ | EXECUTE),
    ] {
        for path in paths {
            allow_dir(&rules, path, rights)?;
            let grants = if rights & EXECUTE != 0 {
                &mut installed.execute
            } else if rights & WRITE != 0 {
                &mut installed.write
            } else {
                &mut installed.read
            };
            grants.push(path.clone());
        }
    }
    let peer = access.synthetic_peer.then_some(super::network::PEER.port());
    for rule in tcp_grants(&tcp, peer) {
        // SAFETY: NET_PORT accepts a pair of u64s, port in host byte order.
        unsafe {
            check(
                libc::syscall(libc::SYS_landlock_add_rule, rules.as_raw_fd(), 2, &rule, 0),
                "Landlock TCP grant",
            )?;
        }
    }
    installed.tcp = tcp.connect;
    installed.listen = tcp.bind;
    installed.synthetic_peer = access.synthetic_peer;
    // SAFETY: only the single-threaded workload child is affected. Before exec,
    // empty the capability bounding set, disable root's implicit privileges and
    // disallow future privilege gains. No lowering of these restrictions on error.
    unsafe {
        for n in 0..64 {
            if libc::prctl(libc::PR_CAPBSET_DROP, n, 0, 0, 0) < 0 {
                let e = io::Error::last_os_error();
                if e.raw_os_error() == Some(libc::EINVAL) {
                    break;
                }
                return Err(e);
            }
        }
        const NOROOT_LOCKED: i32 = 3;
        check(
            libc::prctl(libc::PR_SET_SECUREBITS, NOROOT_LOCKED, 0, 0, 0) as _,
            "lock securebits",
        )?;
        // Bounding-set changes constrain future execs, not this process. Clear
        // effective, permitted and inheritable sets *before* doing DAC probes.
        // Linux capability ABI v3: (version, self) and two sets of three u32s.
        let header = [0x20080522u32, 0];
        let empty = [0u32; 6];
        check(
            libc::syscall(libc::SYS_capset, header.as_ptr(), empty.as_ptr()),
            "drop current capabilities",
        )?;
        check(
            libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) as _,
            "no_new_privs",
        )?;
        check(
            libc::syscall(libc::SYS_landlock_restrict_self, rules.as_raw_fd(), 0),
            "apply Landlock",
        )?;
    }
    filter_sockets(tcp.connect.is_some() || peer.is_some(), tcp.bind.is_some())?;
    Ok(installed)
}

// Landlock limits TCP ports, not other socket types. In a private network
// namespace only the requested fixtures exist. Refuse all other new sockets.
const X86_64: u32 = 0xc000003e;
const AARCH64: u32 = 0xc00000b7;

fn socket_program(connect: bool, listen: bool, target: &str) -> io::Result<Vec<libc::sock_filter>> {
    let arch = match target {
        "aarch64" => AARCH64,
        "x86_64" => X86_64,
        _ => return Err(io::Error::other("unsupported access profile architecture")),
    };
    let insn = |code: u32, jt, jf, k| libc::sock_filter {
        code: code as u16,
        jt,
        jf,
        k,
    };
    let load = |offset| insn(libc::BPF_LD | libc::BPF_W | libc::BPF_ABS, 0, 0, offset);
    let equal = |value, yes, no| insn(libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K, yes, no, value);
    let deny = insn(
        libc::BPF_RET,
        0,
        0,
        libc::SECCOMP_RET_ERRNO | libc::EPERM as u32,
    );
    let allow = insn(libc::BPF_RET, 0, 0, libc::SECCOMP_RET_ALLOW);
    // seccomp_data: nr at 0, arch at 4, arguments at 16/24/32 on supported ABIs.
    let mut program = vec![load(4), equal(arch, 1, 0), deny, load(0)];
    // Only the native 64-bit syscall ABI is supported. The audit architecture
    // alone does not distinguish x32 from x86-64.
    if arch == X86_64 {
        program.extend([
            insn(libc::BPF_JMP | libc::BPF_JSET | libc::BPF_K, 0, 1, 1 << 30),
            deny,
        ]);
    }
    for nr in [libc::SYS_io_uring_setup, libc::SYS_setns, libc::SYS_unshare] {
        program.extend([equal(nr as _, 0, 1), deny]);
    }
    if !listen {
        program.extend([equal(libc::SYS_listen as _, 0, 1), deny]);
    }
    program.extend([equal(libc::SYS_socket as _, 1, 0), allow]);
    if connect || listen {
        program.extend([
            load(16),
            equal(libc::AF_INET as _, 1, 0),
            deny,
            load(24),
            insn(libc::BPF_ALU | libc::BPF_AND | libc::BPF_K, 0, 0, 0xf),
            equal(libc::SOCK_STREAM as _, 1, 0),
            deny,
        ]);
        if listen {
            program.extend([
                load(32),
                equal(0, 2, 0),
                equal(libc::IPPROTO_TCP as _, 1, 0),
                deny,
            ]);
        }
        program.push(allow);
    } else {
        program.push(deny);
    }
    Ok(program)
}

#[test]
fn require_native_syscall_abi() -> io::Result<()> {
    for (connect, listen) in [(false, false), (true, false), (false, true)] {
        let arm = socket_program(connect, listen, "aarch64")?;
        let x86 = socket_program(connect, listen, "x86_64")?;
        assert!(socket_program(connect, listen, "unsupported").is_err());
        for (filter, arch) in [(&arm, AARCH64), (&x86, X86_64)] {
            assert_eq!(filter[1].k, arch);
            assert_eq!(filter[2].k, libc::SECCOMP_RET_ERRNO | libc::EPERM as u32);
            let denies_listen = filter.windows(2).any(|pair| {
                (pair[0].k, pair[0].jt, pair[0].jf) == (libc::SYS_listen as u32, 0, 1)
                    && pair[1].k == filter[2].k
            });
            assert_eq!(denies_listen, !listen);
            if listen {
                let tail = &filter[filter.len() - 5..];
                assert_eq!(tail[0].k, 32);
                assert_eq!((tail[1].k, tail[1].jt, tail[1].jf), (0, 2, 0));
                assert_eq!(
                    (tail[2].k, tail[2].jt, tail[2].jf),
                    (libc::IPPROTO_TCP as u32, 1, 0)
                );
                assert_eq!(tail[3].k, filter[2].k);
                assert_eq!(tail[4].k, libc::SECCOMP_RET_ALLOW);
            }
        }
        assert_eq!(
            x86[4].code as u32,
            libc::BPF_JMP | libc::BPF_JSET | libc::BPF_K
        );
        assert_eq!((x86[4].k, x86[4].jt, x86[4].jf), (0x4000_0000, 0, 1));
        assert_eq!(x86[5].k, x86[2].k);
        assert_eq!(x86[6].k, arm[4].k);
    }
    Ok(())
}

fn filter_sockets(connect: bool, listen: bool) -> io::Result<()> {
    let mut program = socket_program(connect, listen, std::env::consts::ARCH)?;
    let filter = libc::sock_fprog {
        len: program.len() as _,
        filter: program.as_mut_ptr(),
    };
    // SAFETY: the kernel copies the complete instruction array during prctl.
    unsafe {
        check(
            libc::prctl(
                libc::PR_SET_SECCOMP,
                libc::SECCOMP_MODE_FILTER,
                &filter,
                0,
                0,
            ) as _,
            "socket filter",
        )
    }
}
