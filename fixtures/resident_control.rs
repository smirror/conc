//! Synthetic controls only, in the disposable offline guest. The same PID
//! then execs the unmodified server; the extra operations are not its own.
use std::{
    env, io,
    net::{Ipv4Addr, TcpStream},
    os::unix::process::CommandExt,
    process::Command,
};

fn main() {
    let mut args = env::args_os().skip(1);
    let mode = args.next().expect("control mode");
    if mode == "gap" {
        // The observer does not resolve a relative path against a directory FD.
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        unsafe extern "C" {
            fn openat(dir: i32, name: *const std::ffi::c_char, flags: i32, ...) -> i32;
        }
        let input = std::fs::File::open("/input").unwrap();
        // SAFETY: live directory, NUL-terminated name, O_RDONLY needs no mode.
        let fd = unsafe { openat(input.as_raw_fd(), c"request.json".as_ptr(), 0) };
        assert!(fd >= 0);
        // SAFETY: sole owner of the new file descriptor.
        drop(unsafe { OwnedFd::from_raw_fd(fd) });
    } else {
        assert_eq!(mode, "denied");
        let refusal = TcpStream::connect((Ipv4Addr::LOCALHOST, 18085)).unwrap_err();
        assert_eq!(refusal.kind(), io::ErrorKind::PermissionDenied);
    }
    let _ = Command::new("/bin/llama-server").args(args).exec();
    std::process::exit(1);
}
