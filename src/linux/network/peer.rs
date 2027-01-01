//! A single connected /30 between two fresh network namespaces. Neither end
//! has an uplink or a default route.
use super::super::check;
use std::{
    io::{self, Read, Write},
    net::{Ipv4Addr, TcpListener, UdpSocket},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    time::Duration,
};

const TIMEOUT: Duration = Duration::from_secs(2);
const CLIENT: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);
use super::PEER;

pub(super) fn start(gate: &mut Option<UnixStream>) -> io::Result<()> {
    let (mut parent, child) = UnixStream::pair()?;
    for socket in [&parent, &child] {
        socket.set_read_timeout(Some(TIMEOUT))?;
        socket.set_write_timeout(Some(TIMEOUT))?;
    }
    // SAFETY: PID 1 is still single-threaded, before exec and access restrictions.
    let pid = unsafe { libc::fork() };
    check(pid as _, "fork network peer")?;
    if pid == 0 {
        drop(gate.take());
        drop(parent);
        let _ = serve(child);
        // SAFETY: never rejoin launch; PID namespace teardown kills a live worker.
        unsafe { libc::_exit(1) }
    }
    drop(child);
    parent.read_exact(&mut [0])?; // unshare completed
    veth(pid)?;
    parent.write_all(b"+")?;
    configure(b"client", CLIENT)?;
    parent.read_exact(&mut [0]) // listener ready
}

fn serve(mut sync: UnixStream) -> io::Result<()> {
    // SAFETY: only the single-threaded worker enters the new namespace.
    check(
        unsafe { libc::unshare(libc::CLONE_NEWNET) } as _,
        "isolate network peer",
    )?;
    sync.write_all(b"+")?;
    sync.read_exact(&mut [0])?;
    configure(b"peer", *PEER.ip())?;
    let listener = TcpListener::bind(PEER)?;
    sync.write_all(b"+")?;
    drop(sync);
    for stream in listener.incoming() {
        let mut stream = stream?;
        stream.set_read_timeout(Some(TIMEOUT))?;
        stream.set_write_timeout(Some(TIMEOUT))?;
        if let Ok(1..) = stream.read(&mut [0; 1024]) {
            let _ = stream.write_all(b"HTTP/1.0 200 OK\r\nContent-Length: 5\r\n\r\npeer\n");
        }
    }
    Ok(())
}

fn configure(name: &[u8], ip: Ipv4Addr) -> io::Result<()> {
    let control = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    // SAFETY: zeroing terminates both fixed names. Each ioctl receives a live
    // ifreq with the matching union member; sockaddr_in has a two-byte port.
    unsafe {
        let mut req: libc::ifreq = std::mem::zeroed();
        for (dst, src) in req.ifr_name.iter_mut().zip(name) {
            *dst = *src as _;
        }
        for (op, addr) in [
            (libc::SIOCSIFADDR, ip),
            (libc::SIOCSIFNETMASK, Ipv4Addr::new(255, 255, 255, 252)),
        ] {
            let mut sa: libc::sockaddr = std::mem::zeroed();
            sa.sa_family = libc::AF_INET as _;
            sa.sa_data[2..6].copy_from_slice(&addr.octets().map(|b| b as libc::c_char));
            req.ifr_ifru.ifru_addr = sa;
            check(
                libc::ioctl(control.as_raw_fd(), op as _, &req) as _,
                "configure veth IPv4",
            )?;
        }
        req.ifr_ifru.ifru_flags = libc::IFF_UP as _;
        check(
            libc::ioctl(control.as_raw_fd(), libc::SIOCSIFFLAGS as _, &req) as _,
            "bring up veth",
        )
    }
}

// Netlink attributes count the header but not their own alignment padding.
fn attr(buf: &mut Vec<u8>, kind: u16, data: &[u8]) {
    buf.extend_from_slice(&((4 + data.len()) as u16).to_ne_bytes());
    buf.extend_from_slice(&kind.to_ne_bytes());
    buf.extend_from_slice(data);
    buf.resize(buf.len().next_multiple_of(4), 0);
}

fn veth(pid: libc::pid_t) -> io::Result<()> {
    const VETH_INFO_PEER: u16 = 1;
    const NESTED: u16 = libc::NLA_F_NESTED as u16;
    // Both link descriptions start with an empty Linux ifinfomsg (AF_UNSPEC).
    let mut peer = vec![0; 16];
    attr(&mut peer, libc::IFLA_IFNAME, b"peer\0");
    attr(&mut peer, libc::IFLA_NET_NS_PID, &pid.to_ne_bytes());
    let mut data = Vec::new();
    attr(&mut data, NESTED | VETH_INFO_PEER, &peer);
    let mut info = Vec::new();
    attr(&mut info, libc::IFLA_INFO_KIND, b"veth\0");
    attr(&mut info, NESTED | libc::IFLA_INFO_DATA, &data);

    let flags = libc::NLM_F_REQUEST | libc::NLM_F_CREATE | libc::NLM_F_EXCL | libc::NLM_F_ACK;
    let mut msg = vec![0; 16 + 16]; // nlmsghdr + ifinfomsg
    attr(&mut msg, libc::IFLA_IFNAME, b"client\0");
    attr(&mut msg, NESTED | libc::IFLA_LINKINFO, &info);
    let len = msg.len() as u32;
    msg[..4].copy_from_slice(&len.to_ne_bytes());
    msg[4..6].copy_from_slice(&libc::RTM_NEWLINK.to_ne_bytes());
    msg[6..8].copy_from_slice(&(flags as u16).to_ne_bytes());
    msg[8..12].copy_from_slice(&1u32.to_ne_bytes());
    request(&msg)
}

fn request(msg: &[u8]) -> io::Result<()> {
    let mut ack = [0u8; 20]; // nlmsghdr + signed error; ignore echoed request

    // SAFETY: the fresh descriptor is owned exactly once. Netlink defaults to
    // kernel port 0; all buffers and the single pollfd live through their calls.
    unsafe {
        let fd = libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            libc::NETLINK_ROUTE,
        );
        check(fd as _, "open route netlink")?;
        let _socket = OwnedFd::from_raw_fd(fd);
        check(
            libc::send(fd, msg.as_ptr().cast(), msg.len(), 0) as _,
            "send veth request",
        )?;
        let mut poll = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = libc::poll(&mut poll, 1, TIMEOUT.as_millis() as _);
        check(ready as _, "wait for veth ack")?;
        if ready == 0 {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let n = libc::recv(fd, ack.as_mut_ptr().cast(), ack.len(), 0);
        check(n as _, "receive veth ack")?;
        if n as usize != ack.len()
            || ack[4..6] != (libc::NLMSG_ERROR as u16).to_ne_bytes()
            || ack[8..12] != 1u32.to_ne_bytes()
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
    let error = i32::from_ne_bytes(ack[16..20].try_into().unwrap());
    if error != 0 {
        return Err(io::Error::from_raw_os_error(-error));
    }
    Ok(())
}
