//! One bounded exchange in the launch supervisor, after joining its child's
//! isolated network. No client socket or response is inherited by the target.
use super::group::Group;
use crate::scenario::service::Receipt;
use std::{
    fs,
    io::{self, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    time::{Duration, Instant},
};

const REQUEST: &[u8] = b"GET /index.html HTTP/1.0\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";
const TICK: Duration = Duration::from_millis(5);
const MAX: usize = 4096;

fn valid(bytes: &[u8]) -> bool {
    let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") else {
        return false;
    };
    let Ok(headers) = std::str::from_utf8(&bytes[..end]) else {
        return false;
    };
    let mut lines = headers.split("\r\n");
    if !matches!(lines.next(), Some("HTTP/1.0 200 OK" | "HTTP/1.1 200 OK")) {
        return false;
    }
    let mut length = false;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            return false;
        };
        if name.is_empty()
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || value.bytes().any(|b| b.is_ascii_control())
            || name.eq_ignore_ascii_case("Transfer-Encoding")
        {
            return false;
        }
        if name.eq_ignore_ascii_case("Content-Length") {
            if length || value.trim() != "3" {
                return false;
            }
            length = true;
        }
    }
    length && &bytes[end + 4..] == b"ok\n"
}

pub(super) struct Client<'a> {
    address: SocketAddr,
    group: &'a Group,
    socket: Option<TcpStream>,
    sent: usize,
    reply: Vec<u8>,
    hold: Option<Instant>,
    pub next: Instant,
    pub receipt: Receipt,
}

impl<'a> Client<'a> {
    pub fn new(port: u16, group: &'a Group) -> Self {
        Self {
            address: (Ipv4Addr::LOCALHOST, port).into(),
            group,
            socket: None,
            sent: 0,
            reply: Vec::new(),
            hold: None,
            next: Instant::now(),
            receipt: Receipt::default(),
        }
    }

    // Advance one bounded operation, then return to draining trace events and
    // signals. Never wait for the traced server while it needs us to resume it.
    pub fn poll(&mut self, pid: i32) -> io::Result<bool> {
        let now = Instant::now();
        if now < self.next {
            return Ok(false);
        }
        self.next = now + TICK;
        if let Some(end) = self.hold {
            if now < end {
                return Ok(false);
            }
            let procs = fs::read_to_string(self.group.0.join("cgroup.procs"))?;
            let alone = procs.trim() == pid.to_string();
            self.receipt.descendants = Some(!alone);
            self.receipt.waited = true;
            return Ok(true);
        }
        let Some(stream) = self.socket.as_mut() else {
            match TcpStream::connect_timeout(&self.address, TICK) {
                Ok(stream) => {
                    stream.set_nonblocking(true)?;
                    self.socket = Some(stream);
                    self.receipt.ready = true;
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::ConnectionRefused | io::ErrorKind::TimedOut
                    ) => {}
                Err(e) => return Err(e),
            }
            return Ok(false);
        };
        if !self.receipt.requested {
            match stream.write(&REQUEST[self.sent..]) {
                Ok(0) => return Ok(true),
                Ok(n) => self.sent += n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => (),
                Err(e) => return Err(e),
            }
            self.receipt.requested = self.sent == REQUEST.len();
            return Ok(false);
        }
        let mut buf = [0; MAX];
        match stream.read(&mut buf) {
            Ok(0) => {
                self.socket.take();
                self.receipt.response_valid = valid(&self.reply);
                if !self.receipt.response_valid {
                    return Ok(true);
                }
                // A delayed final read or validation must not consume the hold.
                self.hold = Some(hold_deadline());
            }
            Ok(n) if self.reply.len() + n <= MAX => self.reply.extend_from_slice(&buf[..n]),
            Ok(_) => return Ok(true),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => (),
            Err(e) => return Err(e),
        }
        Ok(false)
    }
}

fn hold_deadline() -> Instant {
    Instant::now() + Duration::from_millis(80)
}

#[test]
fn hold_does_not_include_time_spent_reading() {
    let validated = Instant::now();
    assert!(hold_deadline().duration_since(validated) >= Duration::from_millis(80));
}

#[test]
fn response_requires_exact_framing_status_and_body() {
    let good = "HTTP/1.0 200 OK\r\nContent-Length: 3\r\n\r\nok\n";
    assert!(valid(good.as_bytes()));
    for bad in [
        good.replace("200", "404"),
        good.replace("3", "4"),
        good.replace("ok", "no"),
        good.replace("3", "3\r\nContent-Length: 3"),
        good.replace("3", "3\r\nTransfer-Encoding: chunked"),
        format!("{good}x"),
    ] {
        assert!(!valid(bad.as_bytes()));
    }
}
