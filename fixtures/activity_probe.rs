use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::os::fd::{FromRawFd, IntoRawFd};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

fn denied_udp() {
    let err = UdpSocket::bind("127.0.0.1:0").unwrap_err();
    assert_eq!(err.kind(), ErrorKind::PermissionDenied);
}

fn dns() {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let query = b"AB\x01\0\0\x01\0\0\0\0\0\0\x04conc\x04test\0\0\x01\0\x01";
    socket.send_to(query, "127.0.0.1:53").unwrap();
    check_reply(&socket, query);
    socket.connect("127.0.0.1:53").unwrap();
    socket.send(query).unwrap();
    check_reply(&socket, query);

    // pwritev2(offset=-1) uses the ordinary vectored write semantics.
    use std::os::fd::AsRawFd;
    #[cfg(target_arch = "aarch64")]
    const PWRITEV2: i64 = 287;
    #[cfg(target_arch = "x86_64")]
    const PWRITEV2: i64 = 328;
    unsafe extern "C" {
        fn syscall(nr: i64, ...) -> i64;
    }
    let iov = [query.as_ptr() as usize, query.len()];
    // SAFETY: live fixed query and iovec; connected synthetic DNS socket only.
    assert_eq!(
        unsafe {
            syscall(
                PWRITEV2,
                socket.as_raw_fd(),
                iov.as_ptr(),
                1usize,
                -1i64,
                -1i64,
                0usize,
            )
        },
        query.len() as i64
    );
    check_reply(&socket, query);
    assert_eq!(
        TcpStream::connect("127.0.0.1:9003").unwrap_err().kind(),
        ErrorKind::ConnectionRefused
    );
    let v6 = UdpSocket::bind("[::1]:0").unwrap();
    v6.send_to(b"private-datagram", "[::1]:9002").unwrap();
}

fn check_reply(socket: &UdpSocket, query: &[u8]) {
    let mut reply = [0; 512];
    let (n, peer) = socket.recv_from(&mut reply).unwrap();
    assert_eq!(peer, "127.0.0.1:53".parse().unwrap());
    assert_eq!(&reply[..12], b"AB\x81\x80\0\x01\0\x01\0\0\0\0");
    assert_eq!(&reply[12..query.len()], &query[12..]);
    assert_eq!(
        &reply[query.len()..n],
        b"\xc0\x0c\0\x01\0\x01\0\0\0\0\0\x04\x7f\0\0\x01"
    );
}

fn replace_fd() {
    unsafe extern "C" {
        fn socket(domain: i32, kind: i32, protocol: i32) -> i32;
        fn dup2(old: i32, new: i32) -> i32;
        fn connect(fd: i32, addr: *const u8, len: u32) -> i32;
    }
    let fd = UdpSocket::bind("127.0.0.1:0").unwrap().into_raw_fd();
    thread::spawn(move || {
        // Linux AF_INET, SOCK_STREAM. Only this thread touches fd until join.
        let tcp = unsafe { socket(2, 1, 0) };
        assert!(tcp >= 0);
        let _source = unsafe { TcpStream::from_raw_fd(tcp) };
        assert_eq!(unsafe { dup2(tcp, fd) }, fd);
    })
    .join()
    .unwrap();
    // Linux sockaddr_in: native family, network-order port and address.
    let mut addr = [0u8; 16];
    addr[..2].copy_from_slice(&2u16.to_ne_bytes());
    addr[2..4].copy_from_slice(&9000u16.to_be_bytes());
    addr[4..8].copy_from_slice(&[127, 0, 0, 1]);
    let _stream = unsafe { TcpStream::from_raw_fd(fd) };
    assert_eq!(unsafe { connect(fd, addr.as_ptr(), 16) }, 0);
}

fn files() {
    assert_eq!(
        fs::read("/input/private-reference").unwrap(),
        b"private-input-value"
    );
    unsafe extern "C" {
        fn listxattr(path: *const i8, names: *mut u8, size: usize) -> isize;
    }
    for (path, exists) in [
        (c"/input/private-reference", true),
        (c"/input/private-missing", false),
    ] {
        // SAFETY: constant C strings, size probe only, no attributes read.
        assert_eq!(
            unsafe { listxattr(path.as_ptr().cast(), std::ptr::null_mut(), 0) } >= 0,
            exists
        );
    }
    let denied = File::open("/private-outside").unwrap_err();
    assert_eq!(denied.raw_os_error(), Some(13)); // Linux EACCES
    let missing = File::open("/input/private-missing").unwrap_err();
    assert_eq!(missing.kind(), ErrorKind::NotFound);

    let transient = "/out/private-transient";
    let mut output = File::options();
    output.write(true).create_new(true);
    output
        .open(transient)
        .unwrap()
        .write_all(b"private-transient-value")
        .unwrap();
    fs::remove_file(transient).unwrap();
    output
        .open("/out/private-retained")
        .unwrap()
        .write_all(b"private-retained-value")
        .unwrap();

    // A short burst may be missed by the periodic sampler. It must still
    // count toward the kernel high water mark, independent of timer phase.
    let burst = vec![0x6bu8; 6 * 1024 * 1024];
    std::hint::black_box(&burst);
    drop(burst);
    let pages = vec![0x5au8; 2 * 1024 * 1024];
    std::hint::black_box(&pages);
    thread::sleep(Duration::from_millis(200));
    std::hint::black_box(&pages);
}

fn flood() {
    let stop = Instant::now() + Duration::from_secs(4);
    println!("active");
    // Exercise the syscall wait loop without consuming the separate file
    // event budget; the loss case already exercises that cap.
    unsafe extern "C" {
        fn getppid() -> i32;
    }
    while Instant::now() < stop {
        // SAFETY: getppid takes no arguments and returns a scalar.
        std::hint::black_box(unsafe { getppid() });
    }
}

fn main() {
    let mode = std::env::args().nth(1).unwrap();
    let mode = match mode.strip_prefix("compare-") {
        Some(mode) => {
            // Allow distinct resource samples even for otherwise short probes.
            thread::sleep(Duration::from_millis(70));
            mode
        }
        None => mode.as_str(),
    };
    match mode {
        "quiet" => println!("private-output"),
        "files" => files(),
        "relative" => {
            std::env::set_current_dir("/input").unwrap();
            assert_eq!(
                fs::read("private-reference").unwrap(),
                b"private-input-value"
            );
        }
        "exec-blocked" => {
            use std::os::fd::AsRawFd;
            use std::os::unix::process::CommandExt;
            unsafe extern "C" {
                fn listen(fd: i32, backlog: i32) -> i32;
            }
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            // SAFETY: live TCP listener. On Linux backlog 0 admits one
            // connection. Leave it queued so the second connect blocks.
            assert_eq!(unsafe { listen(listener.as_raw_fd(), 0) }, 0);
            let _first = TcpStream::connect(addr).unwrap();
            thread::spawn(|| {
                thread::sleep(Duration::from_millis(120));
                panic!("{}", Command::new("/bin/probe").arg("http").exec());
            });
            let _second = TcpStream::connect(addr);
            panic!("unexpected return from blocked connect");
        }
        "exec-thread" => {
            use std::os::unix::process::CommandExt;
            thread::spawn(|| panic!("{}", Command::new("/bin/probe").arg("http").exec()))
                .join()
                .unwrap();
        }
        "http" => {
            let mut stream = TcpStream::connect("127.0.0.1:9000").unwrap();
            stream
                .write_all(b"GET / HTTP/1.0\r\nHost: private-host\r\n\r\n")
                .unwrap();
            let mut reply = String::new();
            stream.read_to_string(&mut reply).unwrap();
            assert!(reply.starts_with("HTTP/1.0 200 OK\r\n") && reply.ends_with("\r\n\r\nok\n"));
        }
        "child" => {
            let status = Command::new("/bin/probe")
                .arg("private-child")
                .status()
                .unwrap();
            assert!(status.success());
        }
        "private-child" => {
            let err = TcpStream::connect("192.0.2.2:9001").unwrap_err();
            assert_eq!(err.kind(), ErrorKind::PermissionDenied);
        }
        "destination" => {
            unsafe extern "C" {
                fn getrandom(buf: *mut u8, len: usize, flags: u32) -> isize;
            }
            let mut byte = 0u8;
            // SAFETY: one writable byte. Vary only the denied TEST-NET address.
            assert_eq!(unsafe { getrandom(&mut byte, 1, 0) }, 1);
            let addr = std::net::Ipv4Addr::new(192, 0, 2, 10 + (byte & 1));
            let err = TcpStream::connect((addr, 9001)).unwrap_err();
            assert_eq!(err.kind(), ErrorKind::PermissionDenied);
        }
        "restricted" => {
            let err = TcpListener::bind("[::1]:0").unwrap_err();
            assert_eq!(err.kind(), ErrorKind::PermissionDenied);
            denied_udp();
        }
        "bind" => {
            let err = TcpListener::bind("127.0.0.1:9002").unwrap_err();
            assert_eq!(err.kind(), ErrorKind::PermissionDenied);
        }
        "absent" => {
            let err = Command::new("/bin/absent").status().unwrap_err();
            assert_eq!(err.kind(), ErrorKind::NotFound);
        }
        "dns" => dns(),
        "replace" => replace_fd(),
        "flood" => {
            let mut children: Vec<_> = (0..2)
                .map(|_| Command::new("/bin/probe").arg("worker").spawn().unwrap())
                .collect();
            for child in &mut children {
                child.wait().unwrap();
            }
        }
        "worker" => {
            let other = thread::spawn(flood);
            flood();
            other.join().unwrap();
        }
        "loss" => {
            for _ in 0..2300 {
                denied_udp();
            }
        }
        _ => panic!("unexpected mode"),
    }
}
