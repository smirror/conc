//! Local-only HTTP and DNS fixtures for a fresh network and PID namespace.
use super::check;
use crate::plan::Service;
use std::{
    io::{self, Read, Write},
    net::{Ipv4Addr, TcpListener, UdpSocket},
    os::fd::AsRawFd,
    time::Duration,
};

fn loopback() -> io::Result<()> {
    let control = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    // SAFETY: ifreq is zero-initialized including the interface name terminator.
    unsafe {
        let mut interface: libc::ifreq = std::mem::zeroed();
        interface.ifr_name[0] = b'l' as _;
        interface.ifr_name[1] = b'o' as _;
        interface.ifr_ifru.ifru_flags = libc::IFF_UP as _;
        check(
            libc::ioctl(control.as_raw_fd(), libc::SIOCSIFFLAGS as _, &interface) as _,
            "bring up isolated loopback",
        )
    }
}

// Workers share no memory with the workload and are reaped by the kernel when
// the namespace's PID 1 exits. Bind in the parent to avoid a readiness race.
fn worker(serve: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    // SAFETY: the runtime is single-threaded here, before exec.
    let pid = unsafe { libc::fork() };
    check(pid as _, "create service fixture")?;
    if pid == 0 {
        let _ = serve();
        // SAFETY: never return to the launch path in this worker.
        unsafe { libc::_exit(1) }
    }
    Ok(())
}

pub(super) fn start(spec: &Service) -> io::Result<()> {
    loopback()?;
    if spec.dns {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 53))?;
        worker(move || dns(socket))?;
    }
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, spec.port))?;
    worker(move || {
        for stream in listener.incoming() {
            let mut stream = stream?;
            stream.set_read_timeout(Some(Duration::from_secs(2)))?;
            if stream.read(&mut [0; 1024]).is_err() {
                continue;
            }
            std::thread::sleep(Duration::from_millis(spec.delay_ms.into()));
            if !spec.disconnect {
                let _ = stream.write_all(b"HTTP/1.0 200 OK\r\nContent-Length: 3\r\n\r\nok\n");
            }
        }
        Ok(())
    })
}

// Only one question is supported: the reserved test name conc.test, type A.
// Never follow pointers, forward queries, or access host resolver configuration.
fn dns(socket: UdpSocket) -> io::Result<()> {
    const QUESTION: &[u8] = b"\x04conc\x04test\0\0\x01\0\x01";
    let mut buf = [0u8; 512];
    loop {
        let (n, peer) = socket.recv_from(&mut buf)?;
        if n < 12 + QUESTION.len() || &buf[4..6] != b"\0\x01" || !buf[12..n].starts_with(QUESTION) {
            continue;
        }
        let mut reply = buf[..2].to_vec();
        reply.extend_from_slice(b"\x81\x80\0\x01\0\x01\0\0\0\0");
        reply.extend_from_slice(QUESTION);
        reply.extend_from_slice(b"\xc0\x0c\0\x01\0\x01\0\0\0\0\0\x04\x7f\0\0\x01");
        socket.send_to(&reply, peer)?;
    }
}
