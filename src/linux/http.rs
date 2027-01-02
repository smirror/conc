//! One bounded exchange in the launch supervisor, after joining its child's
//! isolated network. No client socket or response is inherited by the target.
use super::group::Group;
use crate::scenario::service::{http::Exchange, Receipt};
use std::{
    fs,
    io::{self, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    time::{Duration, Instant},
};

const TICK: Duration = Duration::from_millis(5);
const MAX: usize = 4096;

pub(super) fn valid(exchange: &Exchange, bytes: &[u8], readiness: bool) -> bool {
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
            if length || value.trim() != (bytes.len() - end - 4).to_string() {
                return false;
            }
            length = true;
        }
    }
    length && (readiness || exchange.accepts(&bytes[end + 4..]))
}

pub(super) struct Client<'a> {
    address: SocketAddr,
    exchange: Exchange,
    request: Vec<u8>,
    ready_request: Option<Vec<u8>>,
    group: &'a Group,
    socket: Option<TcpStream>,
    sent: usize,
    reply: Vec<u8>,
    hold: Option<Instant>,
    pub next: Instant,
    pub receipt: Receipt,
}

impl<'a> Client<'a> {
    pub fn new(port: u16, exchange: Exchange, request: Vec<u8>, group: &'a Group) -> Self {
        Self {
            request,
            ready_request: exchange.readiness(),
            exchange,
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
                    self.receipt.ready = self.ready_request.is_none();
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
        let request = self.ready_request.as_ref().unwrap_or(&self.request);
        if self.sent < request.len() {
            match stream.write(&request[self.sent..]) {
                Ok(0) => return Ok(true),
                Ok(n) => self.sent += n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => (),
                Err(e) => return Err(e),
            }
            self.receipt.requested = self.ready_request.is_none() && self.sent == request.len();
            return Ok(false);
        }
        let mut buf = [0; MAX];
        match stream.read(&mut buf) {
            Ok(0) => {
                self.socket.take();
                if self.ready_request.is_some() {
                    if valid(&self.exchange, &self.reply, true) {
                        self.ready_request = None;
                        self.receipt.ready = true;
                    } else if self.reply.starts_with(b"HTTP/1.1 503 ")
                        || self.reply.starts_with(b"HTTP/1.0 503 ")
                    {
                        self.next = Instant::now() + Duration::from_millis(60);
                    } else {
                        return Ok(true);
                    }
                    self.sent = 0;
                    self.reply.clear();
                    return Ok(false);
                }
                self.receipt.response_valid = valid(&self.exchange, &self.reply, false);
                if !self.receipt.response_valid {
                    return Ok(true);
                }
                // A delayed final read or validation must not consume the hold.
                self.hold = Some(hold_deadline(&self.exchange));
            }
            Ok(n) if self.reply.len() + n <= if self.exchange.is_post() { 65536 } else { MAX } => {
                self.reply.extend_from_slice(&buf[..n])
            }
            Ok(_) => return Ok(true),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => (),
            Err(e) => return Err(e),
        }
        Ok(false)
    }
}

fn hold_deadline(exchange: &Exchange) -> Instant {
    Instant::now() + exchange.hold()
}

#[test]
fn hold_does_not_include_time_spent_reading() {
    let validated = Instant::now();
    assert!(
        hold_deadline(&Exchange::default()).duration_since(validated) >= Duration::from_millis(80)
    );
}

#[test]
fn response_requires_exact_framing_status_and_body() {
    let good = "HTTP/1.0 200 OK\r\nContent-Length: 3\r\n\r\nok\n";
    let exchange = Exchange::default();
    assert!(valid(&exchange, good.as_bytes(), false));
    for bad in [
        good.replace("200", "404"),
        good.replace("3", "4"),
        good.replace("ok", "no"),
        good.replace("3", "3\r\nContent-Length: 3"),
        good.replace("3", "3\r\nTransfer-Encoding: chunked"),
        format!("{good}x"),
    ] {
        assert!(!valid(&exchange, bad.as_bytes(), false));
    }
}
