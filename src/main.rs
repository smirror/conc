use std::{env, ffi::OsString, io, path::PathBuf, process::ExitCode};

// All CLI result writers return io::Result. Propagate write failures (including
// an early pipe close) instead of panicking, and never mask an existing error
// when its diagnostic cannot be delivered either.
macro_rules! println {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        writeln!(std::io::stdout().lock(), $($arg)*)?
    }};
}
macro_rules! eprintln {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr().lock(), $($arg)*);
    }};
}

mod artifact;
mod audit;
mod behavior;
#[cfg(target_os = "linux")]
mod branch;
mod check;
#[cfg(target_os = "linux")]
mod checkpoint;
#[cfg(target_os = "linux")]
mod children;
mod compare;
mod decision;
mod fault;
mod journal;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod oci;
mod plan;
mod provenance;
#[cfg(target_os = "linux")]
mod replay;
mod report;
mod save_trace;
mod scenario;
#[cfg(target_os = "linux")]
mod stream;
#[cfg(target_os = "linux")]
mod trials;
#[cfg(target_os = "linux")]
mod trusted;
#[cfg(target_os = "linux")]
mod wire;

const USAGE: &str = "Usage: terra run ROOTFS [--config FILE] -- /absolute/command [ARG ...]
       terra run ROOTFS --config FILE --behavior NEW_FILE -- /absolute/command [ARG ...]
       terra run ROOTFS --config FILE --audit NEW_FILE -- /absolute/command [ARG ...]
       terra run --scenario offline-service --report NEW_REPORT -- PROGRAM [ARG ...]
       terra run --scenario offline-http --report NEW_REPORT -- PROGRAM [ARG ...]
       terra run --scenario offline-llm --report NEW_REPORT -- PROGRAM
       terra run [-d] [--name NAME] [--rm] [OPTIONS] ENV PROGRAM [ARG ...]
       terra container verify --clean [--report NEW_REPORT] --scenario offline-http ENV PROGRAM [ARG ...]
       terra container verify --live NAME [--count N] [--timeout-ms N]
       terra run -d --name NAME --scenario live-http ENV PROGRAM [ARG ...]
       terra exec NAME PROGRAM [ARG ...]
       terra container create --name NAME ENV PROGRAM [ARG ...]
       terra container start|stop|status|rm NAME
       terra run [--report NEW_REPORT] [--behavior] [--profile NAME] [--skip CHECK]... [--plugin SPEC] [--with-srt] -- PROGRAM [ARG ...]
       terra plan|explain ROOTFS [--config FILE] -- /absolute/command [ARG ...]
       terra verify ROOTFS --pid HOST_PID [--config FILE] [--json]
       terra record ROOTFS [--config FILE] [--audit NEW_FILE] TRACE --time SECONDS --random BYTE [--scenario FILE | --enospc N]
       terra inject ROOTFS --time SECONDS --random BYTE (--scenario FILE | --enospc N)
       terra replay ROOTFS [--config FILE] [--audit NEW_FILE] TRACE [--scenario FILE]
       terra vm-branch KERNEL ISO PLAN
       terra vm-faults KERNEL ISO
       terra vm-http KERNEL ISO
       terra wire direct|pending
       terra wire record|replay TRACE
       terra branch create [--copy] BASE WORKSPACE
       terra branch diff|discard WORKSPACE
       terra trials BASE REPORT_DIR
       terra check REPORT [--profile standard|strict|lifecycle] [--skip CHECK]... [--srt FILE] [--plugin SPEC]
       terra import REPORT --srt FILE
       terra behavior REPORT
       terra inspect REPORT
       terra export REPORT --format jsonl
       terra scenario check SPEC
       terra scenario test BASE SPEC NEW_REPORT
       terra scenario diff REPORT ID ID
       terra scenario compare [--regressions-only [--same-inputs]] BEFORE AFTER
       terra check --scope REPORT
       terra scenario compare --scope BEFORE AFTER
       terra scenario compare --behavior BEFORE AFTER
       terra scenario limits REPORT
       terra scenario replay BASE REPORT ID NEW_REPORT
       terra checkpoint BASE OUT -- /absolute/program [ARG ...]
       terra checkpoint save BASE CHECKPOINT -- /absolute/program [ARG ...]
       terra checkpoint restore CHECKPOINT OUT -- /absolute/program [ARG ...]
       terra stream record ROOTFS TRACE -- /bin/count [--offset N | --readv] INPUT ...
       terra stream replay ROOTFS TRACE
       terra [--root STATE_DIR] create|start|state|kill|delete ...";
const RUNTIME_ERROR: u8 = 125;

#[derive(Default)]
struct Run {
    rootfs: PathBuf,
    command: PathBuf,
    args: Vec<OsString>,
    #[cfg(target_os = "linux")]
    env: Vec<OsString>,
    #[cfg(target_os = "linux")]
    audit: Option<PathBuf>,
    #[cfg(target_os = "linux")]
    observe: Option<PathBuf>,
    #[cfg(target_os = "linux")]
    samples: Option<PathBuf>,
    #[cfg(target_os = "linux")]
    behavior: Option<PathBuf>,
    #[cfg(target_os = "linux")]
    client_stop: bool,
    #[cfg(target_os = "linux")]
    control: Option<PathBuf>,
    #[cfg(target_os = "linux")]
    kill_after_ms: Option<u32>,
    #[cfg(target_os = "linux")]
    live_main: bool,
    config: plan::Config,
}

fn usage() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, USAGE)
}

fn cli(mut args: impl Iterator<Item = OsString>) -> io::Result<u8> {
    let verb = args.next().ok_or_else(usage)?;
    let verb = verb.to_str().ok_or_else(usage)?;
    match verb {
        "--help" | "-h" => {
            println!("{USAGE}");
            return Ok(0);
        }
        #[cfg(target_os = "linux")]
        "exec" => return scenario::exec(args),
        #[cfg(target_os = "linux")]
        "container" => {
            let op = args.next().ok_or_else(usage)?;
            return scenario::container(op.to_str().ok_or_else(usage)?, args);
        }
        "check" | "import" => return check::cli(verb, args),
        "behavior" => {
            let root = args.next().filter(|s| !s.is_empty()).ok_or_else(usage)?;
            if args.next().is_some() {
                return Err(usage());
            }
            return behavior::cli(&PathBuf::from(root));
        }
        "inspect" | "export" => {
            let root = args.next().filter(|s| !s.is_empty()).ok_or_else(usage)?;
            let jsonl = verb == "export";
            if (jsonl
                && (args.next().as_deref() != Some("--format".as_ref())
                    || args.next().as_deref() != Some("jsonl".as_ref())))
                || args.next().is_some()
            {
                return Err(usage());
            }
            return journal::cli(&PathBuf::from(root), jsonl);
        }
        #[cfg(target_os = "linux")]
        "record" | "replay" | "inject" => {
            return replay::cli(std::iter::once(verb.into()).chain(args).collect())
        }
        #[cfg(unix)]
        "vm-branch" | "vm-faults" | "vm-http" => {
            use std::os::unix::process::CommandExt;
            let paths: Vec<_> = args.collect();
            let expected = if verb == "vm-branch" { 3 } else { 2 };
            if paths.len() != expected {
                return Err(usage());
            }
            // Replace the CLI so the VM supervisor owns cancellation and cleanup.
            // Embed the reviewed driver; never load code from the trial directory.
            return Err(std::process::Command::new("python3")
                .args([
                    "-I",
                    "-B",
                    "-c",
                    concat!(
                        include_str!("../tools/vm_branch.py"),
                        "\n",
                        include_str!("../tools/vm_faults.py"),
                        "\nsys.exit(dispatch(*sys.argv[1:]))"
                    ),
                ])
                .arg(verb)
                .args(paths)
                .exec());
        }
        #[cfg(target_os = "linux")]
        "branch" => return branch::cli(args.collect()),
        #[cfg(target_os = "linux")]
        "wire" => return wire::cli(args.collect()),
        "scenario" | "stream" | "checkpoint" => {
            let args = args
                .map(|s| s.into_string().map_err(|_| usage()))
                .collect::<io::Result<Vec<_>>>()?;
            return match (verb, args.as_slice()) {
                ("scenario", [op, spec]) if op == "check" => scenario::check(spec),
                ("scenario", [op, rest @ ..]) if op == "compare" => compare::cli(rest),
                ("scenario", [op, path]) if op == "limits" => compare::limits::cli(path),
                #[cfg(target_os = "linux")]
                ("scenario", _) => scenario::cli(&args),
                #[cfg(target_os = "linux")]
                ("stream", _) => stream::cli(&args),
                #[cfg(target_os = "linux")]
                ("checkpoint", _) => checkpoint::cli(&args),
                _ => Err(usage()),
            };
        }
        #[cfg(target_os = "linux")]
        "trials" => return trials::cli(args.collect()),
        #[cfg(target_os = "linux")]
        "create" | "start" | "state" | "kill" | "delete" | "features" | "--version" | "-v"
        | "--root" | "--log" | "--log-format" | "--rootless" => {
            return oci::cli(std::iter::once(verb.into()).chain(args).collect())
        }
        #[cfg(target_os = "linux")]
        v if v.starts_with("--root=") || v.starts_with("--log=") => {
            return oci::cli(std::iter::once(verb.into()).chain(args).collect())
        }
        "run" | "plan" | "explain" | "verify" => (),
        _ => return Err(usage()),
    }
    let mut request = Run {
        rootfs: args
            .next()
            .filter(|v| !v.is_empty())
            .ok_or_else(usage)?
            .into(),
        ..Run::default()
    };
    #[cfg(target_os = "linux")]
    let mut args = args.peekable();
    #[cfg(target_os = "linux")]
    if verb == "run"
        && (matches!(
            request.rootfs.to_str(),
            Some(
                "--" | "--report"
                    | "--profile"
                    | "--skip"
                    | "--plugin"
                    | "--with-srt"
                    | "--name"
                    | "--rm"
                    | "-d"
                    | "--scenario"
                    | "--behavior"
            )
        ) || (request
            .rootfs
            .as_os_str()
            .as_encoded_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
            && args
                .peek()
                .is_some_and(|a| !a.as_encoded_bytes().starts_with(b"-"))))
    {
        return scenario::managed(std::iter::once(request.rootfs.into_os_string()).chain(args));
    }
    let mut pid = None;
    let mut json = false;
    loop {
        match args.next().as_deref().and_then(|v| v.to_str()) {
            #[cfg(target_os = "linux")]
            Some("--container-control") if verb == "run" => {
                if request.control.is_some() {
                    return Err(usage());
                }
                request.control = Some(PathBuf::from(args.next().ok_or_else(usage)?));
            }
            Some("--config") => {
                request.config = plan::Config::load(&PathBuf::from(args.next().ok_or_else(usage)?))?
            }
            #[cfg(target_os = "linux")]
            Some("--live-main") if verb == "run" && !request.live_main => request.live_main = true,
            #[cfg(target_os = "linux")]
            Some("--client-stop") if verb == "run" && !request.client_stop => {
                request.client_stop = true
            }
            #[cfg(target_os = "linux")]
            Some(flag @ ("--audit" | "--observe" | "--samples" | "--behavior"))
                if verb == "run" =>
            {
                let file = PathBuf::from(args.next().ok_or_else(usage)?);
                let name = file.file_name().ok_or_else(usage)?;
                let path = std::path::absolute(&file)?;
                let parent = path.parent().ok_or_else(usage)?.canonicalize()?;
                request.rootfs = request.rootfs.canonicalize()?;
                if parent.starts_with(&request.rootfs) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "audit must be outside rootfs",
                    ));
                }
                if flag == "--audit" {
                    request.audit = Some(parent.join(name));
                } else if flag == "--behavior" {
                    if request.behavior.replace(parent.join(name)).is_some() {
                        return Err(usage());
                    }
                } else if flag == "--samples" {
                    request.samples = Some(parent.join(name));
                } else {
                    request.observe = Some(parent.join(name));
                }
            }
            #[cfg(target_os = "linux")]
            Some("--kill-after-ms") if request.observe.is_some() => {
                request.kill_after_ms = Some(
                    args.next()
                        .and_then(|s| s.to_str()?.parse().ok())
                        .filter(|&n| n > 0 && request.config.timeout_ms.is_some_and(|t| n < t))
                        .ok_or_else(usage)?,
                );
            }
            Some("--pid") if verb == "verify" => {
                pid = Some(
                    args.next()
                        .and_then(|v| v.to_str()?.parse::<u32>().ok())
                        .filter(|&p| p > 0)
                        .ok_or_else(usage)?,
                );
            }
            Some("--json") if verb == "verify" => json = true,
            None if verb == "verify" => return verify(&request, pid.ok_or_else(usage)?, json),
            Some("--") if verb != "verify" => break,
            _ => return Err(usage()),
        }
    }
    request.command = args.next().ok_or_else(usage)?.into();
    if !request.command.is_absolute() {
        return Err(usage());
    }
    request.args = args.collect();
    if verb == "run" {
        return run(request);
    }
    plan::show(&request, verb == "explain")?;
    Ok(0)
}

#[cfg(target_os = "linux")]
use linux::{execute, run, verify};

#[cfg(not(target_os = "linux"))]
fn run(request: Run) -> io::Result<u8> {
    request.config.validate_audit(false)?;
    verify(&request, 0, false)
}

#[cfg(not(target_os = "linux"))]
fn verify(_: &Run, _: u32, _: bool) -> io::Result<u8> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Linux namespaces are required; run inside a Linux VM",
    ))
}

fn main() -> ExitCode {
    match cli(env::args_os().skip(1)) {
        Ok(code) => ExitCode::from(code),
        // A syscall returning EINVAL is a runtime failure, not a CLI usage error.
        Err(err) if err.kind() == io::ErrorKind::InvalidInput && err.raw_os_error().is_none() => {
            eprintln!("{err}");
            ExitCode::from(2)
        }
        Err(err) => {
            eprintln!("terra: {err}");
            ExitCode::from(RUNTIME_ERROR)
        }
    }
}
