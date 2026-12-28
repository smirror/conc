//! Opt-in, single-process musl save fixture. No general process tracing.
use crate::Run;
use serde::{de::IntoDeserializer, Deserialize, Deserializer, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, Write},
    num::NonZeroU32,
    path::Path,
    str::FromStr,
};

const USAGE: &str =
    "Usage: tera record ROOTFS TRACE --time SECONDS --random BYTE [--scenario FILE | --enospc N]
       tera inject ROOTFS --time SECONDS --random BYTE (--scenario FILE | --enospc N)
       tera replay ROOTFS TRACE [--scenario FILE]";
const FORMAT: &str = "conc.save.v2";
const PROGRAM: &str = "/bin/save";
const TEMP: &str = "/data/value.tmp";
const FILES: [&str; 3] = ["/data/value", "/data/attempt", TEMP];

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
enum Target {
    #[serde(rename = "/data/value")]
    Value,
    #[serde(rename = "/data/attempt")]
    Attempt,
    #[serde(rename = "/data/value.tmp")]
    Temp,
}

impl Target {
    fn path(self) -> &'static str {
        match self {
            Self::Value => "/data/value",
            Self::Attempt => "/data/attempt",
            Self::Temp => TEMP,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
enum Fault {
    Enospc,
    Eio,
    #[serde(rename = "short_write")]
    ShortWrite,
}

// Require JSON strings, not serde's alternate {"Variant": null} syntax.
fn string_enum<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<T, D::Error> {
    T::deserialize(String::deserialize(d)?.into_deserializer())
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Scenario {
    #[serde(deserialize_with = "string_enum")]
    target: Target,
    nth_write: NonZeroU32,
    #[serde(deserialize_with = "string_enum")]
    fault: Fault,
    count: NonZeroU32,
}

impl Scenario {
    pub(crate) fn valid(&self) -> bool {
        self.nth_write
            .get()
            .checked_add(self.count.get() - 1)
            .is_some()
    }

    fn load(path: &OsStr) -> io::Result<Self> {
        if !fs::symlink_metadata(path)?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected regular scenario file",
            ));
        }
        let text = fs::read_to_string(path)?;
        // Serde also accepts positional arrays for structs; a rule must name its fields.
        if !text.trim_start().starts_with('{') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected scenario object",
            ));
        }
        serde_json::from_str(&text).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid scenario: {e}"),
            )
        })
    }

    fn enospc(n: u32) -> io::Result<Self> {
        Ok(Self {
            target: Target::Temp,
            nth_write: NonZeroU32::new(n).ok_or_else(usage)?,
            fault: Fault::Enospc,
            count: NonZeroU32::MIN,
        })
    }
}

fn usage() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, USAGE)
}

fn number<T: FromStr>(arg: &OsStr) -> io::Result<T> {
    arg.to_str().and_then(|s| s.parse().ok()).ok_or_else(usage)
}

pub fn cli(args: Vec<OsString>) -> io::Result<u8> {
    let [verb, root, rest @ ..] = args.as_slice() else {
        return Err(usage());
    };
    let (config, rest) = match rest {
        [flag, file, rest @ ..] if flag == "--config" => {
            (crate::plan::Config::load(Path::new(file))?, rest)
        }
        _ => (Default::default(), rest),
    };
    let request = Run {
        config,
        rootfs: root.into(),
        command: PROGRAM.into(),
        ..Run::default()
    };
    let (path, flags) = match rest {
        [path] if verb == "replay" => return replay(request, Path::new(path)),
        [path, flag, file] if verb == "replay" && flag == "--scenario" => {
            return replay_checked(request, Path::new(path), Some(Scenario::load(file)?));
        }
        [path, flags @ ..] if verb == "record" => (Some(Path::new(path)), flags),
        flags if verb == "inject" => (None, flags),
        _ => return Err(usage()),
    };
    let [time, seconds, random, byte, fault @ ..] = flags else {
        return Err(usage());
    };
    if time != "--time" || random != "--random" {
        return Err(usage());
    }
    let scenario = match fault {
        [] if path.is_some() => None,
        [flag, n] if flag == "--enospc" => Some(Scenario::enospc(number(n)?)?),
        [flag, file] if flag == "--scenario" => Some(Scenario::load(file)?),
        _ => return Err(usage()),
    };
    let (seconds, byte) = (number(seconds)?, number(byte)?);
    match path {
        Some(path) => record_scenario(request, path, seconds, byte, scenario),
        None => trial(
            request,
            scenario,
            Mode::Capture {
                seconds,
                byte,
                path: None,
            },
        ),
    }
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
enum Event {
    Clock {
        seconds: u32,
    },
    Rand {
        byte: u8,
    },
    Write {
        size: u64,
        result: i64,
        injected: bool,
    },
    Unexpected {
        request: char,
        size: u64,
    },
}

type Hashes = BTreeMap<String, Option<String>>;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Trace {
    format: String,
    initial: Hashes,
    #[serde(deserialize_with = "string_enum")]
    target: Target,
    scenario: Option<Scenario>,
    events: Vec<Event>,
    code: u8,
    output: Hashes,
}

impl Trace {
    // Build the tape only from typed synthetic values, never raw environment strings.
    fn tape(&self) -> io::Result<OsString> {
        let mut tape = String::from("CONC_TAPE=");
        for event in &self.events {
            tape.push_str(&match event {
                Event::Clock { seconds } => format!("T{seconds},"),
                Event::Rand { byte } => format!("R{byte},"),
                Event::Write { size, .. } => format!("W{size},"),
                Event::Unexpected { .. } => {
                    return Err(io::Error::other("invalid recorded request"))
                }
            });
        }
        Ok(tape.into())
    }
}

fn hashes(root: &Path, files: &[&str]) -> io::Result<Hashes> {
    let mut result = Hashes::new();
    for &file in files {
        let path = root.join(&file[1..]);
        let hash = match fs::symlink_metadata(&path) {
            Ok(m) if m.is_file() => Some(format!("{:x}", Sha256::digest(fs::read(path)?))),
            Ok(_) => return Err(io::Error::other(format!("expected regular file: {file}"))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        result.insert(file.into(), hash);
    }
    Ok(result)
}

fn difference(expected: &Hashes, actual: &Hashes) -> Option<String> {
    actual
        .keys()
        .chain(expected.keys())
        .find(|k| expected.get(*k) != actual.get(*k))
        .cloned()
}

enum Mode<'a> {
    Capture {
        seconds: u32,
        byte: u8,
        path: Option<&'a Path>,
    },
    Replay(Trace),
}

pub(crate) fn record(
    request: Run,
    path: &Path,
    seconds: u32,
    byte: u8,
    nth: Option<u32>,
) -> io::Result<u8> {
    record_scenario(
        request,
        path,
        seconds,
        byte,
        nth.map(Scenario::enospc).transpose()?,
    )
}

fn record_scenario(
    request: Run,
    path: &Path,
    seconds: u32,
    byte: u8,
    scenario: Option<Scenario>,
) -> io::Result<u8> {
    let parent = path.parent().ok_or_else(usage)?;
    let parent = if parent == Path::new("") {
        Path::new(".")
    } else {
        parent
    };
    if path.try_exists()?
        || parent
            .canonicalize()?
            .starts_with(request.rootfs.canonicalize()?)
    {
        return Err(io::Error::other("use a new trace outside the rootfs"));
    }
    trial(
        request,
        scenario,
        Mode::Capture {
            seconds,
            byte,
            path: Some(path),
        },
    )
}

pub(crate) fn replay(request: Run, path: &Path) -> io::Result<u8> {
    replay_checked(request, path, None)
}

fn replay_checked(request: Run, path: &Path, expected: Option<Scenario>) -> io::Result<u8> {
    let trace: Trace = serde_json::from_reader(File::open(path)?)?;
    if trace.format != FORMAT || trace.target != trace.scenario.map_or(Target::Temp, |s| s.target) {
        return Err(io::Error::other("unsupported replay format or target"));
    }
    if expected.is_some() && expected != trace.scenario {
        return mismatch("scenario".into());
    }
    trial(request, trace.scenario, Mode::Replay(trace))
}

fn mismatch(detail: String) -> io::Result<u8> {
    eprintln!("first discrepancy: {detail}");
    Ok(4)
}

fn trial(mut request: Run, scenario: Option<Scenario>, mode: Mode<'_>) -> io::Result<u8> {
    if request.rootfs.as_os_str().is_empty()
        || request.command != Path::new(PROGRAM)
        || !request.args.is_empty()
        || !request.env.is_empty()
        || scenario.is_some_and(|s| !s.valid())
    {
        return Err(usage());
    }
    let root = request.rootfs.clone();
    for dir in ["data", "bin", "lib"] {
        if !fs::symlink_metadata(root.join(dir))?.is_dir() {
            return Err(io::Error::other(format!("expected real /{dir} directory")));
        }
    }
    let mut initial = hashes(&root, &FILES)?;
    initial.extend(hashes(
        &root,
        &[PROGRAM, "/lib/conc-test.so", "/lib/ld-musl-aarch64.so.1"],
    )?);
    let target = scenario.map_or(Target::Temp, |s| s.target);
    let errno = match scenario.map(|s| s.fault) {
        Some(Fault::Enospc) => libc::ENOSPC,
        Some(Fault::Eio) => libc::EIO,
        Some(Fault::ShortWrite) | None => 0,
    };
    request.env = vec![
        "LD_PRELOAD=/lib/conc-test.so".into(),
        format!("CONC_TARGET={}", target.path()).into(),
        format!("CONC_NTH={}", scenario.map_or(0, |s| s.nth_write.get())).into(),
        format!("CONC_COUNT={}", scenario.map_or(0, |s| s.count.get())).into(),
        format!("CONC_ERRNO={errno}").into(),
    ];
    match &mode {
        Mode::Capture { seconds, byte, .. } => {
            request.env.push(format!("CONC_TIME={seconds}").into());
            request.env.push(format!("CONC_RANDOM={byte}").into());
        }
        Mode::Replay(trace) => {
            if let Some(file) = difference(&trace.initial, &initial) {
                return mismatch(format!("initial {file}"));
            }
            request.env.push(trace.tape()?);
        }
    }
    for (file, hash) in &initial {
        if hash.is_none() != (file == "/data/attempt" || file == TEMP) {
            return Err(io::Error::other(format!("need clean save fixture: {file}")));
        }
    }
    let (code, events, complete) = execute(request)?;
    if let Mode::Replay(trace) = &mode {
        for i in 0..events.len().max(trace.events.len()) {
            let want = trace.events.get(i);
            let got = events.get(i);
            if want != got {
                return mismatch(format!("event {} expected {want:?}, got {got:?}", i + 1));
            }
        }
        if code != trace.code {
            return mismatch(format!("exit expected {}, got {code}", trace.code));
        }
    }
    if !complete
        || !events.iter().any(|e| matches!(e, Event::Clock { .. }))
        || !events.iter().any(|e| matches!(e, Event::Rand { .. }))
    {
        return Err(io::Error::other(format!(
            "incomplete save adapter log (exit {code})"
        )));
    }
    let output = hashes(&root, &FILES)?;
    if let Mode::Replay(trace) = &mode {
        if let Some(file) = difference(&trace.output, &output) {
            return mismatch(format!("output {file}"));
        }
    }
    let fired_count = events
        .iter()
        .filter(|e| matches!(e, Event::Write { injected: true, .. }))
        .count();
    let injection = if fired_count > 0 {
        "fired"
    } else if scenario.is_some() {
        "not-fired"
    } else {
        "disabled"
    };
    let preserved = initial["/data/value"] == output["/data/value"];
    let trace = Trace {
        format: FORMAT.into(),
        initial,
        target,
        scenario,
        events,
        code,
        output,
    };
    if let Mode::Capture {
        path: Some(path), ..
    } = mode
    {
        let mut out = File::create_new(path)?;
        serde_json::to_writer(&mut out, &trace)?;
        writeln!(out)?;
    }
    let report = json!({
        "trace": trace,
        "injection": injection,
        "fired_count": fired_count,
        "preserved": preserved,
        "replay_match": matches!(mode, Mode::Replay(_)).then_some(true),
    });
    println!("{report}");
    Ok(if scenario.is_some() && fired_count == 0 {
        3
    } else {
        code
    })
}

// Open exclusively and unlink even on a supervisor error. No log survives in a branch diff.
fn execute(request: Run) -> io::Result<(u8, Vec<Event>, bool)> {
    let path = request.rootfs.join("data/.conc-events");
    File::create_new(&path)?;
    let result = crate::execute(request).and_then(|code| Ok((code, fs::read_to_string(&path)?)));
    fs::remove_file(path)?;
    let (code, log) = result?;
    let complete = log.strip_suffix("done\n");
    let events = complete
        .unwrap_or(&log)
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    Ok((code, events, complete.is_some()))
}
