//! Bounded input replay for the offline musl count utility, separate from save.
use crate::artifact::{digest, hex, valid_digest};
use crate::replay::cancel;
use crate::Run;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, BufWriter, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::Path,
};

const USAGE: &str =
    "Usage: terra stream record ROOTFS TRACE -- /bin/count [--offset N | --readv] /data/NAME ...
       terra stream replay ROOTFS TRACE";
const FORMAT: &str = "tera.stream.v1";
const POSITIONED_FORMAT: &str = "tera.stream.v2";
const SCATTER_FORMAT: &str = "tera.stream.v3";
const PROGRAM: &str = "/bin/count";
const ADAPTER: &str = "/lib/tera-stream.so";
const MAX_EVENTS: usize = 64;
const CHUNK: usize = 256;
const MAX_OFFSET: i64 = u32::MAX as i64 + (MAX_EVENTS * CHUNK) as i64;
const MAX_TRACE: u64 = 128 * 1024;

// Field order is also the private JSON-lines protocol with the adapter. Never
// pass raw user JSON through: check bounds and serialize canonical requests.
#[derive(PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
enum Event {
    Openat {
        path: String,
        flags: i32,
        result: i32,
    },
    Read {
        fd: i32,
        size: usize,
        result: i32,
        bytes: Vec<u8>,
    },
    Pread {
        fd: i32,
        size: usize,
        offset: i64,
        result: i32,
        bytes: Vec<u8>,
    },
    Readv {
        fd: i32,
        lengths: [usize; 2],
        result: i32,
        bytes: Vec<u8>,
    },
    Close {
        fd: i32,
        result: i32,
    },
}

impl Event {
    fn valid(&self, format: &str) -> bool {
        match self {
            Self::Openat {
                path,
                flags,
                result,
            } => valid_input(path) && *flags == libc::O_RDONLY && *result >= -4095,
            Self::Read {
                fd,
                size,
                result,
                bytes,
            } => format == FORMAT && valid_read(*fd, *size, *result, bytes),
            Self::Pread {
                fd,
                size,
                offset,
                result,
                bytes,
            } => {
                format == POSITIONED_FORMAT
                    && (0..=MAX_OFFSET).contains(offset)
                    && valid_read(*fd, *size, *result, bytes)
            }
            Self::Readv {
                fd,
                lengths,
                result,
                bytes,
            } => {
                format == SCATTER_FORMAT
                    && lengths.iter().all(|n| (1..=CHUNK).contains(n))
                    && valid_read(*fd, lengths.iter().sum(), *result, bytes)
            }
            Self::Close { fd, result } => *fd >= 0 && (-4095..=0).contains(result),
        }
    }
}

fn valid_read(fd: i32, size: usize, result: i32, bytes: &[u8]) -> bool {
    fd >= 0
        && (1..=CHUNK).contains(&size)
        && result >= -4095
        && bytes.len() == result.max(0) as usize
        && bytes.len() <= size
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Trace {
    format: String,
    initial: BTreeMap<String, String>,
    inputs: Vec<String>,
    events: Vec<Event>,
    code: u8,
    stdout: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    events_sha256: Option<String>,
}

fn valid_input(path: &str) -> bool {
    path.strip_prefix("/data/").is_some_and(|name| {
        (1..=64).contains(&name.len())
            && name.as_bytes()[0].is_ascii_alphanumeric()
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
    })
}

fn regular(path: &Path, limit: u64) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.len() > limit {
        return Err(io::Error::other(format!(
            "expected bounded regular file: {}",
            path.display()
        )));
    }
    Ok(())
}

fn identity(root: &Path) -> io::Result<BTreeMap<String, String>> {
    for dir in ["bin", "lib"] {
        if !fs::symlink_metadata(root.join(dir))?.is_dir() {
            return Err(io::Error::other(format!("expected real /{dir} directory")));
        }
    }
    let mut hashes = BTreeMap::new();
    for file in [PROGRAM, ADAPTER, "/lib/ld-musl-aarch64.so.1"] {
        let path = root.join(&file[1..]);
        regular(&path, 8 * 1024 * 1024)?;
        hashes.insert(file.into(), digest(&path)?);
    }
    Ok(hashes)
}

fn check_sources(root: &Path, inputs: &[String]) -> io::Result<()> {
    if !fs::symlink_metadata(root.join("data"))?.is_dir() {
        return Err(io::Error::other("expected real /data directory"));
    }
    for input in inputs {
        match fs::symlink_metadata(root.join(&input[1..])) {
            Ok(meta) if meta.is_file() => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (), // Record real ENOENT.
            Err(e) => return Err(e),
            _ => return Err(io::Error::other(format!("expected regular input: {input}"))),
        }
    }
    Ok(())
}

fn load(path: &Path) -> io::Result<Trace> {
    regular(path, MAX_TRACE)?;
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn save(path: &Path, trace: &Trace) -> io::Result<()> {
    let mut data = serde_json::to_vec(trace)?;
    data.push(b'\n');
    write_record(path, &data, cancel::check)
}

fn write_record(
    path: &Path,
    data: &[u8],
    commit: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let mut out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    // A cancellation while serializing or writing still owns this output.
    // Once committed, reporting errors must not undo a completed recording.
    let result = out.write_all(data).and_then(|()| commit());
    drop(out);
    if let Err(e) = result {
        return cancel::finish(Err(e), fs::remove_file(path));
    }
    Ok(())
}

#[test]
fn cancellation_at_stream_commit_permits_retry() -> io::Result<()> {
    let path = std::env::temp_dir().join(format!("tera-stream-{}", std::process::id()));
    let result = write_record(&path, b"first", || {
        assert_eq!(fs::read(&path)?, b"first");
        Err(io::ErrorKind::Interrupted.into())
    });
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
    write_record(&path, b"retry", || Ok(()))?;
    fs::remove_file(path)
}

fn usage() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, USAGE)
}

fn mismatch(detail: impl std::fmt::Display) -> io::Result<u8> {
    // A mismatch commits a replay result just as a successful comparison does.
    cancel::check()?;
    eprintln!("first discrepancy: {detail}");
    Ok(4)
}

pub fn cli(args: &[String]) -> io::Result<u8> {
    let [mode, root, path, rest @ ..] = args else {
        return Err(usage());
    };
    if root.is_empty() || path.is_empty() {
        return Err(usage());
    }
    let root = Path::new(root).canonicalize()?;
    let path = std::path::absolute(path)?;
    if root == Path::new("/")
        || path
            .parent()
            .ok_or_else(usage)?
            .canonicalize()?
            .starts_with(&root)
    {
        return Err(io::Error::other(
            "use a separate rootfs and a trace outside it",
        ));
    }
    let (inputs, expected) = match (mode.as_str(), rest) {
        ("record", [sep, program, inputs @ ..]) if sep == "--" && program == PROGRAM => {
            match fs::symlink_metadata(&path) {
                Ok(_) => return Err(io::Error::other("trace already exists")),
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(e),
            }
            (inputs.to_vec(), None)
        }
        ("replay", []) => {
            let trace = load(&path)?;
            (trace.inputs.clone(), Some(trace))
        }
        _ => return Err(usage()),
    };
    // Bad recorded argv is a malformed trace, not a caller usage error.
    let invalid_inputs = || {
        if expected.is_some() {
            io::Error::other("unsupported stream trace")
        } else {
            usage()
        }
    };
    // Preserve the complete argv in the trace, but only paths belong in TERA_INPUTS.
    let (format, paths) = match inputs.as_slice() {
        [flag, offset, paths @ ..] if flag == "--offset" => {
            if offset.len() > 10
                || !offset.bytes().all(|b| b.is_ascii_digit())
                || offset.parse::<u32>().is_err()
            {
                return Err(invalid_inputs());
            }
            (POSITIONED_FORMAT, paths)
        }
        [flag, paths @ ..] if flag == "--readv" => (SCATTER_FORMAT, paths),
        paths => (FORMAT, paths),
    };
    if !(1..=4).contains(&paths.len()) || !paths.iter().all(|name| valid_input(name)) {
        return Err(invalid_inputs());
    }
    if let Some(trace) = &expected {
        if trace.format != format
            || match &trace.events_sha256 {
                Some(hash) => format != SCATTER_FORMAT || !valid_digest(hash),
                None => format == SCATTER_FORMAT,
            }
            || trace.events.len() > MAX_EVENTS
            || !trace.events.iter().all(|event| event.valid(format))
        {
            return Err(io::Error::other("unsupported stream trace"));
        }
    }
    let initial = identity(&root)?;
    if let Some(trace) = &expected {
        if trace.initial != initial {
            return mismatch("initial executable, loader or adapter");
        }
    } else {
        check_sources(&root, paths)?;
    }
    cancel::prepare()?;
    let dir = root.join(".tera-stream");
    fs::DirBuilder::new().mode(0o700).create(&dir)?;
    // Only remove scratch after exclusive creation, including on launch failure.
    let result = execute(&root, &dir, &inputs, paths, expected.as_ref());
    if cancel::unreaped(&result) {
        return result.map(|(code, _, _)| code);
    }
    let mut cleanup = if expected.is_some() {
        cancel::remove(&dir.join("tape"))
    } else {
        Ok(())
    };
    for file in ["events", "stdout"] {
        cleanup = cancel::finish(cleanup, cancel::remove(&dir.join(file)));
    }
    let cleanup = cancel::finish(cleanup, fs::remove_dir(dir));
    let (code, log, stdout) = cancel::finish(result, cleanup)?;
    cancel::check()?;
    if log.ends_with("limit\n") {
        return Err(io::Error::other("stream exceeds 64 events"));
    }
    if expected.is_some() && log.ends_with("mismatch\n") {
        return mismatch(format!("event {} request", log.lines().count()));
    }
    let complete = log.strip_suffix("done\n").ok_or_else(|| {
        io::Error::other(format!(
            "incomplete stream (unsupported call or adapter failure, exit {code})"
        ))
    })?;
    let events = complete
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<Vec<Event>, _>>()?;
    if code > 1
        || events.is_empty()
        || events.len() > MAX_EVENTS
        || !events.iter().all(|event| event.valid(format))
    {
        return Err(io::Error::other("invalid stream result"));
    }
    // Counts alone cannot distinguish e.g. two different letters. Check the
    // canonical v3 events after the more specific request/output diagnostics.
    let events_sha256 = if format == SCATTER_FORMAT {
        Some(hex(&Sha256::digest(serde_json::to_vec(&events)?)))
    } else {
        None
    };
    if let Some(trace) = &expected {
        for i in 0..events.len().max(trace.events.len()) {
            if events.get(i) != trace.events.get(i) {
                return mismatch(format!("event {}", i + 1));
            }
        }
        if trace.code != code {
            return mismatch(format!("exit expected {}, got {code}", trace.code));
        }
        if trace.stdout != stdout {
            return mismatch("stdout");
        }
        if trace.events_sha256 != events_sha256 {
            return mismatch("events sha256");
        }
    }
    let report = json!({
        "code": code,
        "events": events.len(),
        "stdout": stdout,
        "replay_match": expected.is_some().then_some(true),
    });
    cancel::check()?;
    if expected.is_none() {
        save(
            &path,
            &Trace {
                format: format.into(),
                initial,
                inputs,
                events,
                code,
                stdout,
                events_sha256,
            },
        )?;
    }
    println!("{report}");
    Ok(code)
}

fn execute(
    root: &Path,
    dir: &Path,
    inputs: &[String],
    paths: &[String],
    expected: Option<&Trace>,
) -> io::Result<(u8, String, String)> {
    let mut request = Run {
        command: PROGRAM.into(),
        rootfs: root.into(),
        args: inputs.iter().map(Into::into).collect(),
        env: vec![
            format!("LD_PRELOAD={ADAPTER}").into(),
            format!("TERA_INPUTS={}:", paths.join(":")).into(),
        ],
        ..Run::default()
    };
    request.config.timeout_ms = Some(5000);
    if let Some(trace) = expected {
        let mut tape = BufWriter::new(File::create_new(dir.join("tape"))?);
        for event in &trace.events {
            serde_json::to_writer(&mut tape, event)?;
            writeln!(tape)?;
        }
        tape.flush()?;
        request.env.push("TERA_REPLAY=1".into());
    }
    cancel::check()?;
    let code = crate::execute(request)?;
    cancel::check()?;
    let log = dir.join("events");
    let output = dir.join("stdout");
    regular(&log, MAX_TRACE)?;
    regular(&output, 4096)?;
    Ok((code, fs::read_to_string(log)?, fs::read_to_string(output)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_distinguishes_errno_eof_and_short_payloads() {
        assert!(valid_read(0, 1, -4095, &[]));
        assert!(!valid_read(0, 1, -4096, &[]));
        assert!(!valid_read(0, 1, -1, &[0]));
        assert!(valid_read(0, 1, 0, &[]));
        assert!(valid_read(0, 2, 1, &[0]));
        assert!(!valid_read(0, 2, 2, &[0]));
        assert!(!valid_read(0, 1, 2, &[0, 1]));
    }

    #[test]
    fn positioned_read_requires_v2_and_bounded_offset() {
        let read = |offset| Event::Pread {
            fd: 3,
            size: CHUNK,
            offset,
            result: 0,
            bytes: vec![],
        };
        assert!(read(0).valid(POSITIONED_FORMAT));
        assert!(!read(0).valid(FORMAT));
        assert!(!read(-1).valid(POSITIONED_FORMAT));
        assert!(read(MAX_OFFSET).valid(POSITIONED_FORMAT));
        assert!(!read(MAX_OFFSET + 1).valid(POSITIONED_FORMAT));
    }

    #[test]
    fn scatter_bounds_each_region_before_adding_lengths() {
        let read = |lengths| Event::Readv {
            fd: 3,
            lengths,
            result: 0,
            bytes: vec![],
        };
        assert!(read([1, CHUNK - 1]).valid(SCATTER_FORMAT));
        assert!(!read([1, CHUNK - 1]).valid(POSITIONED_FORMAT));
        for lengths in [[0, CHUNK], [CHUNK, 1], [1, usize::MAX]] {
            assert!(!read(lengths).valid(SCATTER_FORMAT));
        }
    }
}
