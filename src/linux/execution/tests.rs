use super::Execution;
use std::{
    io::{self, Read, Write},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    os::unix::net::UnixStream,
    time::Duration,
};

fn owned_pidfd(raw: i32) -> OwnedFd {
    // SAFETY: fd comes from clone3 CLONE_PIDFD in the same process
    unsafe { OwnedFd::from_raw_fd(raw) }
}

/// Spawn a child in a new PID namespace via clone3 CLONE_PIDFD|CLONE_NEWPID.
/// `main`: PID-1 that echoes bytes back (exits on EOF). Else: helper child.
/// Child never returns; parent gets Execution + socket.
unsafe fn spawn(main: bool) -> io::Result<(Execution, UnixStream)> {
    let (parent_sock, child_sock) = UnixStream::pair()?;
    parent_sock.set_read_timeout(Some(Duration::from_secs(2)))?;
    parent_sock.set_write_timeout(Some(Duration::from_secs(2)))?;

    let mut pidfd_raw: i32 = -1;
    // SAFETY: zeroed is valid for clone_args; all fields default to 0
    let mut args: libc::clone_args = unsafe { std::mem::zeroed() };
    // SAFETY: assign fields individually; non-exhaustive struct forbids struct literal
    args.flags = (libc::CLONE_NEWPID | libc::CLONE_PIDFD) as u64;
    args.pidfd = std::ptr::addr_of_mut!(pidfd_raw) as u64;
    args.exit_signal = libc::SIGCHLD as u64;

    // SAFETY: args is fully initialised; size matches kernel expectation
    let ret = unsafe {
        libc::syscall(
            libc::SYS_clone3,
            &args as *const libc::clone_args,
            std::mem::size_of::<libc::clone_args>(),
        )
    };
    match ret {
        -1 => Err(io::Error::last_os_error()),
        0 => {
            // --- child: one unsafe block of async-safe libc calls only ---
            unsafe {
                // close parent end
                libc::close(parent_sock.as_raw_fd());
                let fd = child_sock.as_raw_fd();
                std::mem::forget(child_sock);
                std::mem::forget(parent_sock);
                if main {
                    // PID-1: read a byte, echo it back; exit on EOF
                    loop {
                        let mut b = [0u8; 1];
                        let n = libc::read(fd, b.as_mut_ptr().cast(), 1);
                        if n <= 0 {
                            libc::_exit(0);
                        }
                        libc::write(fd, b.as_ptr().cast(), 1);
                    }
                } else {
                    // helper: fork grandchild that writes 'r' and pauses
                    let gc = libc::fork();
                    if gc < 0 {
                        libc::_exit(1);
                    }
                    if gc == 0 {
                        // grandchild: write ready byte, hold socket, pause forever
                        libc::write(fd, b"r".as_ptr().cast(), 1);
                        loop {
                            libc::pause();
                        }
                    }
                    // PID-1 inside namespace: read one byte then exit with it as status
                    let mut cmd = [0u8; 1];
                    let n = libc::read(fd, cmd.as_mut_ptr().cast(), 1);
                    let code = if n == 1 { cmd[0] as i32 } else { 0 };
                    libc::_exit(code);
                }
            }
        }
        pid => {
            drop(child_sock);
            let exec = Execution::new(pid as libc::pid_t, owned_pidfd(pidfd_raw));
            Ok((exec, parent_sock))
        }
    }
}

/// Ping main: signal(0) must succeed and echo-nonce must round-trip.
fn ping_main(exec: &Execution, sock: &mut UnixStream) -> io::Result<()> {
    assert!(exec.signal(0)?, "ping: main must be alive");
    sock.write_all(&[0x55])?;
    let mut echo = [0u8; 1];
    sock.read_exact(&mut echo)?;
    assert_eq!(echo[0], 0x55, "ping: echo mismatch");
    Ok(())
}

/// Poll pidfd for POLLIN; returns the raw poll(2) result.
/// Asserts that revents contains POLLIN when the return value is positive.
fn poll_pidfd(pidfd: &OwnedFd, timeout_ms: i32) -> libc::c_int {
    let mut pfd = libc::pollfd {
        fd: pidfd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: pfd is a valid stack-allocated pollfd; nfds=1 matches slice length
    let ret = unsafe { libc::poll(std::ptr::addr_of_mut!(pfd), 1, timeout_ms) };
    if ret > 0 {
        assert!(
            (pfd.revents & libc::POLLIN) != 0,
            "poll returned positive but POLLIN not set in revents"
        );
    }
    ret
}
#[test]
#[ignore = "requires Linux VM with CLONE_NEWPID capability"]
fn coexistence() -> io::Result<()> {
    // SAFETY: spawn uses only async-safe calls in child; child never returns
    let (main_exec, mut main_sock) = unsafe { spawn(true) }?;
    ping_main(&main_exec, &mut main_sock)?;
    println!("[coexistence] main PID {} live", main_exec.pid());

    for case in ["success", "failure", "cancel", "deadline"] {
        ping_main(&main_exec, &mut main_sock)?;

        // SAFETY: same invariants as above
        let (helper, mut hsock) = unsafe { spawn(false) }?;

        // require ready byte from grandchild
        let mut ready = [0u8; 1];
        hsock.read_exact(&mut ready)?;
        assert_eq!(ready[0], b'r', "{case}: expected ready byte");

        let exit_code: u8 = if case == "success" { 0 } else { 42 };

        if case == "success" || case == "failure" {
            hsock.write_all(&[exit_code])?;
            assert_eq!(
                poll_pidfd(helper.pidfd(), 2000),
                1,
                "{case}: pidfd not ready"
            );
            // SAFETY: pid is valid and unreaped; WNOHANG is safe after poll confirms exit
            let mut wstatus: i32 = 0;
            let reaped = unsafe { libc::waitpid(helper.pid(), &mut wstatus, libc::WNOHANG) };
            assert_eq!(reaped, helper.pid(), "{case}: waitpid returned wrong pid");
            assert!(libc::WIFEXITED(wstatus), "{case}: expected normal exit");
            assert_eq!(
                libc::WEXITSTATUS(wstatus),
                exit_code as i32,
                "{case}: exit status mismatch"
            );
            assert!(!helper.signal(0)?, "{case}: process should be gone");
            assert!(
                helper.after_kill(false).is_err(),
                "{case}: after_kill should err when already reaped"
            );
        } else {
            if case == "deadline" {
                assert_eq!(
                    poll_pidfd(helper.pidfd(), 75),
                    0,
                    "{case}: pidfd should not be ready before kill"
                );
            }
            assert!(
                helper.signal(libc::SIGKILL)?,
                "{case}: SIGKILL must deliver"
            );
            let status = helper.after_kill(case == "deadline")?;
            assert!(
                libc::WIFSIGNALED(status),
                "{case}: expected signal termination"
            );
            assert_eq!(
                libc::WTERMSIG(status),
                libc::SIGKILL,
                "{case}: expected SIGKILL"
            );
        }

        let mut eof_buf = [0u8; 1];
        let n = hsock.read(&mut eof_buf)?;
        assert_eq!(n, 0, "{case}: expected EOF on helper socket");
        ping_main(&main_exec, &mut main_sock)?;
        println!("[coexistence] case={case} OK");
    }

    ping_main(&main_exec, &mut main_sock)?;

    // shut down main via production API
    assert!(
        main_exec.signal(libc::SIGKILL)?,
        "main: SIGKILL delivery must return true"
    );
    let raw_main = main_exec.after_kill(false)?;
    assert!(libc::WIFSIGNALED(raw_main), "main: must be signaled");
    assert_eq!(
        libc::WTERMSIG(raw_main),
        libc::SIGKILL,
        "main: must be killed by SIGKILL"
    );
    println!("[coexistence] cleanup OK");

    Ok(())
}
