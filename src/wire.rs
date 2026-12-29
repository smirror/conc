//! One trusted client and three one-shot fixtures, not a socket interceptor.
use crate::artifact::{hex, input};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsString,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    net::{Ipv4Addr, Shutdown, TcpListener, TcpStream, UdpSocket},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    time::Duration,
};

const USAGE: &str = "Usage: tera wire direct
       tera wire record TRACE
       tera wire replay TRACE";
const FORMAT: &str = "tera.wire.v1";
const MAX_TRACE: u64 = 4096;
const LIMIT: usize = 128;
const TIMEOUT: Duration = Duration::from_secs(2);
const LOCAL: (Ipv4Addr, u16) = (Ipv4Addr::LOCALHOST, 0);

const GET: &[u8] = b"GET / HTTP/1.0\r\nHost: conc.test\r\n\r\n";
const HEADER: &[u8] = b"HTTP/1.0 200 OK\r\nContent-Length: 2\r\n\r\n";
const QUERY: &[u8] = b"\x54\x41\x01\0\0\x01\0\0\0\0\0\0\x04conc\x04test\0\0\x01\0\x01";
// Same ID and question, one compressed A/IN answer with a four-byte RDATA.
const ANSWER: &[u8] = b"\x54\x41\x81\x80\0\x01\0\x01\0\0\0\0\x04conc\x04test\0\0\x01\0\x01\xc0\x0c\0\x01\0\x01\0\0\0\0\0\x04";
const PING: &[u8] = b"\0\xff?";

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Http,
    Dns,
    Raw,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Event {
    kind: Kind,
    request: Vec<u8>,
    received: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Trace {
    format: String,
    events: Vec<Event>,
}

fn require(ok: bool, message: &'static str) -> io::Result<()> {
    if !ok {
        return Err(io::Error::new(io::ErrorKind::InvalidData, message));
    }
    Ok(())
}

// The messages fit in the socket buffers. Alternate endpoints in this process
// so no background server, child or listening socket survives an exchange.
fn tcp(request: &[u8], reply: &[u8]) -> io::Result<Vec<u8>> {
    let listener = TcpListener::bind(LOCAL)?;
    let mut client = TcpStream::connect_timeout(&listener.local_addr()?, TIMEOUT)?;
    let (mut server, peer) = listener.accept()?;
    require(peer == client.local_addr()?, "unexpected TCP peer")?;
    for socket in [&client, &server] {
        socket.set_read_timeout(Some(TIMEOUT))?;
        socket.set_write_timeout(Some(TIMEOUT))?;
    }
    client.write_all(request)?;
    client.shutdown(Shutdown::Write)?;
    let mut sent = Vec::new();
    (&server).take(LIMIT as u64 + 1).read_to_end(&mut sent)?;
    require(sent == request, "unexpected TCP request")?;
    server.write_all(reply)?;
    server.shutdown(Shutdown::Write)?;
    let mut received = Vec::new();
    client.take(LIMIT as u64 + 1).read_to_end(&mut received)?;
    require(received.len() <= LIMIT, "oversized TCP reply")?;
    Ok(received)
}

fn dns(request: &[u8]) -> io::Result<Vec<u8>> {
    let server = UdpSocket::bind(LOCAL)?;
    let client = UdpSocket::bind(LOCAL)?;
    server.connect(client.local_addr()?)?;
    client.connect(server.local_addr()?)?;
    for socket in [&client, &server] {
        socket.set_read_timeout(Some(TIMEOUT))?;
        socket.set_write_timeout(Some(TIMEOUT))?;
    }
    let mut buf = [0; LIMIT + 1];
    client.send(request)?;
    let n = server.recv(&mut buf)?;
    require(&buf[..n] == request, "unexpected DNS request")?;
    server.send(&[ANSWER, b"\x7f\0\0\x01"].concat())?;
    let n = client.recv(&mut buf)?;
    require(n <= LIMIT, "oversized DNS reply")?;
    Ok(buf[..n].to_vec())
}

fn live(kind: Kind, request: &[u8]) -> io::Result<Vec<u8>> {
    match kind {
        Kind::Http => tcp(request, &[HEADER, b"ok"].concat()),
        Kind::Dns => dns(request),
        Kind::Raw => tcp(request, b"\xff\0\x80!"),
    }
}

#[derive(Serialize)]
struct Observed {
    http_body: String,
    dns_a: Ipv4Addr,
    raw_hex: String,
}

// Direct, record and replay all run this client, including response parsing.
fn client(mut exchange: impl FnMut(Kind, &[u8]) -> io::Result<Vec<u8>>) -> io::Result<Observed> {
    let http = exchange(Kind::Http, GET)?;
    let body = http
        .strip_prefix(HEADER)
        .filter(|body| body.len() == 2)
        .ok_or_else(|| io::Error::other("invalid HTTP response"))?;
    let dns = exchange(Kind::Dns, QUERY)?;
    let addr: [u8; 4] = dns
        .strip_prefix(ANSWER)
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| io::Error::other("invalid DNS response"))?;
    let raw = exchange(Kind::Raw, PING)?;
    require(raw.len() == 4, "invalid raw response")?;
    Ok(Observed {
        http_body: String::from_utf8(body.to_vec()).map_err(io::Error::other)?,
        dns_a: Ipv4Addr::from(addr),
        raw_hex: hex(&raw),
    })
}

fn replay(path: &Path) -> io::Result<Observed> {
    let mut data = Vec::new();
    input(path)?.take(MAX_TRACE + 1).read_to_end(&mut data)?;
    require(data.len() as u64 <= MAX_TRACE, "oversized wire trace")?;
    // Serde also accepts positional structs and externally tagged unit enums.
    // Check the JSON shape, then decode the original bytes (not the Value)
    // so duplicate fields are still rejected. Input is bounded by MAX_TRACE.
    let shape: serde_json::Value = serde_json::from_slice(&data)?;
    require(
        shape["events"]
            .as_array()
            .is_some_and(|events| events.iter().all(|event| event["kind"].is_string())),
        "expected wire objects",
    )?;
    let trace: Trace = serde_json::from_slice(&data)?;
    require(trace.format == FORMAT, "unsupported wire format")?;
    let mut events = trace.events.into_iter();
    let observed = client(|kind, request| {
        let event = events
            .next()
            .ok_or_else(|| io::Error::other("missing wire event"))?;
        require(event.kind == kind, "wire order mismatch")?;
        require(event.request == request, "wire request mismatch")?;
        require(event.received.len() <= LIMIT, "oversized wire response")?;
        Ok(event.received)
    })?;
    require(events.len() == 0, "leftover wire event")?;
    Ok(observed)
}

fn save(path: &Path, events: Vec<Event>) -> io::Result<()> {
    let mut data = serde_json::to_vec(&Trace {
        format: FORMAT.into(),
        events,
    })?;
    data.push(b'\n');
    require(data.len() as u64 <= MAX_TRACE, "oversized wire trace")?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    if let Err(e) = file.write_all(&data) {
        fs::remove_file(path)?;
        return Err(e);
    }
    Ok(())
}

pub fn cli(args: Vec<OsString>) -> io::Result<u8> {
    let (observed, recording) = match args.as_slice() {
        [mode] if mode == "direct" => (client(live)?, None),
        [mode, path] if mode == "record" && !path.is_empty() => {
            let mut events = Vec::new();
            let observed = client(|kind, request| {
                let received = live(kind, request)?;
                events.push(Event {
                    kind,
                    request: request.to_vec(),
                    received: received.clone(),
                });
                Ok(received)
            })?;
            (observed, Some((Path::new(path), events)))
        }
        [mode, path] if mode == "replay" && !path.is_empty() => (replay(Path::new(path))?, None),
        _ => return Err(io::Error::new(io::ErrorKind::InvalidInput, USAGE)),
    };
    let result = serde_json::to_string(&observed)?;
    if observed.http_body != "ok"
        || observed.dns_a != Ipv4Addr::LOCALHOST
        || observed.raw_hex != "ff008021"
    {
        eprintln!("wire observation mismatch: {result}");
        return Ok(4);
    }
    if let Some((path, events)) = recording {
        save(path, events)?;
    }
    println!("{result}");
    Ok(0)
}
