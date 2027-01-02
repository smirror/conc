use crate::behavior::{Action, Basis, Event, Family, Gap, Protocol, Report, ResultKind};
use crate::plan::Config;
use std::{cell::Cell, collections::BTreeMap, net::IpAddr, rc::Rc};

type Endpoint = (IpAddr, u16);

#[derive(Clone)]
struct Socket {
    family: Family,
    protocol: Protocol,
    cloexec: bool,
    // dup and fork share the socket's peer, but not descriptor flags.
    peer: Rc<Cell<Option<Endpoint>>>,
}

#[derive(Clone, Default)]
pub(super) struct Sockets(BTreeMap<i32, Socket>);

pub(super) struct Pending(Op);

impl Pending {
    pub(super) fn bookkeeping(&self) -> bool {
        matches!(self.0, Op::Accept(_))
    }
}

enum Op {
    Create(Socket, i32),
    Accept(Socket),
    Endpoint(Action, Option<Socket>, Option<Endpoint>, bool),
    Close(i32),
    Range(u32, u32, bool),
    Dup(Option<Socket>),
    Flags(i32, bool),
    Unsupported,
}

enum Data {
    Buffer(u64, u64),
    Vectors(u64, u64),
}

// Native 64-bit msghdr through msg_iovlen, excluding control data.
fn message(pid: i32, ptr: u64) -> Option<(u64, i32, Data)> {
    let mut header = [0; 32];
    super::read(pid, ptr, &mut header).ok()?;
    let name = u64::from_ne_bytes(header[..8].try_into().ok()?);
    let len = i32::from_ne_bytes(header[8..12].try_into().ok()?);
    let iov = u64::from_ne_bytes(header[16..24].try_into().ok()?);
    let count = u64::from_ne_bytes(header[24..].try_into().ok()?);
    Some((name, len, Data::Vectors(iov, count)))
}

// Only UDP/53. Gather at most the fixed header, even across iovecs. A query
// needs at least 17 bytes; check lengths only for the remaining five.
fn dns_header(pid: i32, data: Data) -> Option<bool> {
    let mut header = [0; 12];
    match data {
        Data::Buffer(ptr, len) => {
            if len < 17 {
                return Some(false);
            }
            super::read(pid, ptr, &mut header).ok()?;
        }
        Data::Vectors(iov, count) => {
            let mut total = 0u64;
            for index in 0..count.min(16) {
                let mut item = [0; 16];
                super::read(pid, iov.checked_add(index * 16)?, &mut item).ok()?;
                let ptr = u64::from_ne_bytes(item[..8].try_into().ok()?);
                let len = u64::from_ne_bytes(item[8..].try_into().ok()?);
                let start = total.min(12) as usize;
                total = total.saturating_add(len);
                let end = total.min(12) as usize;
                if start < end {
                    super::read(pid, ptr, &mut header[start..end]).ok()?;
                }
                if total >= 17 {
                    break;
                }
            }
            if total < 17 {
                return (count <= 16).then_some(false);
            }
        }
    }
    Some(header[2] & 0xf8 == 0 && header[4..6] == [0, 1])
}

fn endpoint(pid: i32, ptr: u64, len: i32) -> Option<(IpAddr, u16)> {
    if ptr == 0 || !(2..=128).contains(&len) {
        return None;
    }
    let mut family = [0; 2];
    super::read(pid, ptr, &mut family).ok()?;
    let end = match u16::from_ne_bytes(family) as i32 {
        libc::AF_INET if len >= 16 => 8,
        libc::AF_INET6 if len >= 24 => 24,
        _ => return None,
    };
    let mut bytes = [0; 24];
    super::read(pid, ptr, &mut bytes[..end]).ok()?;
    if bytes[..2] != family {
        return None;
    }
    let ip = if end == 8 {
        IpAddr::from(<[u8; 4]>::try_from(&bytes[4..8]).ok()?)
    } else {
        IpAddr::from(<[u8; 16]>::try_from(&bytes[8..]).ok()?)
    };
    Some((ip, u16::from_be_bytes([bytes[2], bytes[3]])))
}

impl Sockets {
    pub(super) fn enter(&self, pid: i32, nr: i64, args: [u64; 6]) -> Option<Pending> {
        let [a, b, c, d, e, f] = args;
        let fd = a as i32;
        let socket = || self.0.get(&fd).cloned();
        let dup = |cloexec| Op::Dup(socket().map(|s| Socket { cloexec, ..s }));
        Some(Pending(match nr {
            libc::SYS_socket => {
                let family = match fd {
                    libc::AF_INET => Family::Ipv4,
                    libc::AF_INET6 => Family::Ipv6,
                    _ => return Some(Pending(Op::Unsupported)),
                };
                let kind = b as i32 & 0xf;
                let protocol = match (kind, c as i32) {
                    (libc::SOCK_STREAM, 0 | libc::IPPROTO_TCP) => Protocol::Tcp,
                    (libc::SOCK_DGRAM, 0 | libc::IPPROTO_UDP) => Protocol::Udp,
                    _ => Protocol::Unknown,
                };
                let cloexec = b as i32 & libc::SOCK_CLOEXEC != 0;
                let socket = Socket {
                    family,
                    protocol,
                    cloexec,
                    peer: Rc::default(),
                };
                Op::Create(socket, kind)
            }
            libc::SYS_connect | libc::SYS_bind => {
                let action = if nr == libc::SYS_bind {
                    Action::Bind
                } else {
                    Action::Connect
                };
                Op::Endpoint(action, socket(), endpoint(pid, b, c as i32), false)
            }
            libc::SYS_sendto
            | libc::SYS_sendmsg
            | libc::SYS_write
            | libc::SYS_writev
            | libc::SYS_pwritev2 => {
                let socket = socket();
                let udp = socket.as_ref().filter(|s| s.protocol == Protocol::Udp);
                if matches!(nr, libc::SYS_write | libc::SYS_writev | libc::SYS_pwritev2)
                    && udp.is_none()
                {
                    return None;
                }
                let (ptr, len, data) = match nr {
                    libc::SYS_sendto => (e, f as i32, Data::Buffer(b, c)),
                    libc::SYS_sendmsg => match message(pid, b) {
                        Some(msg) => msg,
                        None => {
                            return Some(Pending(Op::Endpoint(Action::Send, socket, None, true)));
                        }
                    },
                    libc::SYS_write => (0, 0, Data::Buffer(b, c)),
                    _ => (0, 0, Data::Vectors(b, c)),
                };
                let addr = if ptr == 0 || (nr == libc::SYS_sendmsg && len == 0) {
                    if socket.as_ref().is_some_and(|s| s.protocol == Protocol::Tcp) {
                        return None;
                    }
                    udp.and_then(|s| s.peer.get())
                } else {
                    endpoint(pid, ptr, len)
                };
                let dns = match (udp, addr) {
                    (Some(s), Some((ip, 53))) if ip.is_ipv4() == (s.family == Family::Ipv4) => {
                        dns_header(pid, data)
                    }
                    _ => Some(false),
                };
                let action = if dns == Some(true) {
                    Action::DnsQueryHeader
                } else {
                    Action::Send
                };
                Op::Endpoint(action, socket, addr, dns.is_none())
            }
            libc::SYS_close => Op::Close(fd),
            libc::SYS_close_range => Op::Range(
                a as u32,
                b as u32,
                c as u32 & libc::CLOSE_RANGE_CLOEXEC != 0,
            ),
            libc::SYS_dup => dup(false),
            #[cfg(target_arch = "x86_64")]
            libc::SYS_dup2 if fd != b as i32 => dup(false),
            libc::SYS_dup3 => dup(c as i32 & libc::O_CLOEXEC != 0),
            libc::SYS_fcntl => match b as i32 {
                libc::F_DUPFD => dup(false),
                libc::F_DUPFD_CLOEXEC => dup(true),
                libc::F_SETFD => Op::Flags(fd, c as i32 & libc::FD_CLOEXEC != 0),
                _ => return None,
            },
            libc::SYS_ioctl if b as u32 == libc::FIOCLEX as u32 => Op::Flags(fd, true),
            libc::SYS_ioctl if b as u32 == libc::FIONCLEX as u32 => Op::Flags(fd, false),
            libc::SYS_sendfile | libc::SYS_splice
                if self
                    .0
                    .get(&(if nr == libc::SYS_splice { c as i32 } else { fd }))
                    .is_some_and(|s| s.protocol == Protocol::Udp) =>
            {
                Op::Unsupported
            }
            libc::SYS_accept | libc::SYS_accept4 => match self.0.get(&fd) {
                Some(s) if s.family == Family::Ipv4 && s.protocol == Protocol::Tcp => {
                    // A successful accept creates a distinct socket, not a target connect.
                    Op::Accept(Socket {
                        family: s.family,
                        protocol: s.protocol,
                        cloexec: nr == libc::SYS_accept4 && d as i32 & libc::SOCK_CLOEXEC != 0,
                        peer: Rc::default(),
                    })
                }
                _ => Op::Unsupported,
            },
            libc::SYS_sendmmsg | libc::SYS_io_uring_setup => Op::Unsupported,
            _ => return None,
        }))
    }

    fn assign(&mut self, fd: i32, socket: Option<Socket>, report: &mut Report) {
        self.0.remove(&fd);
        if let Some(s) = socket {
            if self.0.len() < 1024 {
                self.0.insert(fd, s);
            } else {
                report.gap(Gap::Descriptor);
            }
        }
    }

    pub(super) fn exec(&mut self) {
        self.0.retain(|_, s| !s.cloexec);
    }

    pub(super) fn leave(
        &mut self,
        pending: Pending,
        ret: i64,
        actor: u32,
        config: &Config,
        report: &mut Report,
    ) {
        let (action, family, protocol, addr, kind) = match pending.0 {
            Op::Create(s, kind) => {
                if ret >= 0 {
                    self.assign(ret as i32, Some(s.clone()), report);
                }
                if matches!(s.protocol, Protocol::Unknown) {
                    report.gap(Gap::Unsupported);
                }
                (Action::Socket, s.family, s.protocol, None, Some(kind))
            }
            Op::Endpoint(action, socket, addr, unsupported) => {
                if unsupported {
                    report.gap(Gap::Unsupported);
                }
                if addr.is_none() {
                    report.gap(Gap::Address);
                }
                let (family, protocol) = if let Some(s) = &socket {
                    (s.family, s.protocol)
                } else {
                    report.gap(Gap::Descriptor);
                    let Some((ip, _)) = addr else { return };
                    let family = if ip.is_ipv4() {
                        Family::Ipv4
                    } else {
                        Family::Ipv6
                    };
                    (family, Protocol::Unknown)
                };
                let addr = addr.filter(|(ip, _)| {
                    let valid = ip.is_ipv4() == matches!(family, Family::Ipv4);
                    if !valid {
                        report.gap(Gap::Address);
                    }
                    valid
                });
                if let Some(s) = socket {
                    if ret == 0 && action == Action::Connect && protocol == Protocol::Udp {
                        // A successful AF_UNSPEC disconnect also clears the peer.
                        s.peer.set(addr);
                    }
                }
                (action, family, protocol, addr, None)
            }
            Op::Unsupported => return report.gap(Gap::Unsupported),
            Op::Close(fd) => {
                // Linux releases the descriptor even on late close errors.
                self.0.remove(&fd);
                return;
            }
            _ if ret < 0 => return,
            Op::Accept(s) => return self.assign(ret as i32, Some(s), report),
            Op::Dup(s) => return self.assign(ret as i32, s, report),
            Op::Flags(fd, value) => {
                if let Some(s) = self.0.get_mut(&fd) {
                    s.cloexec = value;
                }
                return;
            }
            Op::Range(first, last, cloexec) => {
                self.0.retain(|fd, s| {
                    if !(first..=last).contains(&(*fd as u32)) {
                        return true;
                    }
                    s.cloexec = cloexec;
                    cloexec
                });
                return;
            }
        };
        let port = addr.map(|(_, port)| port);
        let basis = config.access.as_ref().and_then(|access| {
            let service = config.service.as_ref().map(|s| s.port);
            let peer = access
                .synthetic_peer
                .then_some(super::super::network::PEER.port());
            // Mirror access::socket_program: the filter masks the type, not the protocol.
            if let Some(kind) = kind {
                let allowed = (service.is_some() || peer.is_some() || access.listen.is_some())
                    && matches!(family, Family::Ipv4)
                    && kind == libc::SOCK_STREAM;
                return (!allowed && ret == -i64::from(libc::EPERM)).then_some(Basis::SocketFilter);
            }
            if protocol != Protocol::Tcp || ret != -i64::from(libc::EACCES) || port.is_none() {
                return None;
            }
            match action {
                Action::Bind if port != access.listen => Some(Basis::TcpBind),
                Action::Connect if port != service && port != peer => Some(Basis::TcpPort),
                _ => None,
            }
        });
        let outcome = if basis.is_some() {
            ResultKind::Denied
        } else if ret >= 0 {
            ResultKind::Ok
        } else if matches!(action, Action::Connect)
            && (ret == -i64::from(libc::EINPROGRESS) || ret == -i64::from(libc::EALREADY))
        {
            ResultKind::Pending
        } else {
            ResultKind::Failed
        };
        report.push(Event::Network {
            actor,
            action,
            family,
            protocol,
            address: addr.map(|(ip, _)| ip),
            port,
            outcome,
            basis,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tcp() -> Socket {
        Socket {
            family: Family::Ipv4,
            protocol: Protocol::Tcp,
            cloexec: true,
            peer: Rc::default(),
        }
    }

    #[test]
    fn accept_tracks_new_descriptors_without_network_events() {
        let mut sockets = Sockets::default();
        sockets.0.insert(3, tcp());
        let mut report = Report::new();
        let config = Config::default();
        for (nr, ret) in [(libc::SYS_accept, 4), (libc::SYS_accept4, 5)] {
            let args = [3, 0, 0, libc::SOCK_CLOEXEC as u64, 0, 0];
            let pending = sockets.enter(0, nr, args).unwrap();
            assert!(pending.bookkeeping());
            sockets.leave(pending, ret, 1, &config, &mut report);
            let fd = ret as i32;
            assert!(!Rc::ptr_eq(&sockets.0[&3].peer, &sockets.0[&fd].peer));
            assert!(sockets
                .enter(0, libc::SYS_sendto, [ret as u64, 0, 0, 0, 0, 0])
                .is_none());
        }
        let mut child = sockets.clone();
        child.exec();
        assert_eq!(child.0.len(), 1);
        assert!(Rc::ptr_eq(&child.0[&4].peer, &sockets.0[&4].peer));
        assert_eq!(sockets.0.len(), 3);
        assert!(report.events.is_empty());
        assert_eq!(
            serde_json::to_value(&report).unwrap()["gaps"],
            serde_json::json!([])
        );

        let unknown = sockets.enter(0, libc::SYS_accept, [0; 6]).unwrap();
        assert!(!unknown.bookkeeping());
        assert!(matches!(unknown.0, Op::Unsupported));
    }

    #[test]
    fn listen_is_only_a_bind_grant() {
        let mut config = Config::default();
        config.access.get_or_insert_default().listen = Some(8080);
        let mut sockets = Sockets::default();
        let mut report = Report::new();
        for (action, port, errno, expected) in [
            (Action::Bind, 8080, libc::EACCES, None),
            (Action::Bind, 8081, libc::EACCES, Some(Basis::TcpBind)),
            (Action::Bind, 8081, libc::EADDRINUSE, None),
            (Action::Connect, 8080, libc::EACCES, Some(Basis::TcpPort)),
        ] {
            let addr = (std::net::Ipv4Addr::LOCALHOST.into(), port);
            let pending = Pending(Op::Endpoint(action, Some(tcp()), Some(addr), false));
            sockets.leave(pending, -i64::from(errno), 1, &config, &mut report);
            assert!(
                matches!(report.events.pop(), Some(Event::Network { basis, .. }) if basis == expected)
            );
        }
    }
}
