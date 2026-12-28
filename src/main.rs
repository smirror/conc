use std::{env, ffi::OsString, io, path::PathBuf, process::ExitCode};

#[cfg(target_os = "linux")]
mod linux;
mod plan;

const USAGE: &str = "Usage: conc run ROOTFS [--config FILE] -- /absolute/command [ARG ...]
       conc plan|explain ROOTFS [--config FILE] -- /absolute/command [ARG ...]
       conc verify ROOTFS --pid HOST_PID [--config FILE] [--json]";
const RUNTIME_ERROR: u8 = 125;

#[derive(Default)]
struct Run {
    rootfs: PathBuf,
    command: PathBuf,
    args: Vec<OsString>,
    #[cfg(target_os = "linux")]
    env: Vec<OsString>,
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
    let mut pid = None;
    let mut json = false;
    loop {
        match args.next().as_deref().and_then(|v| v.to_str()) {
            Some("--config") => {
                request.config = plan::Config::load(&PathBuf::from(args.next().ok_or_else(usage)?))?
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
use linux::{run, verify};

#[cfg(not(target_os = "linux"))]
fn run(request: Run) -> io::Result<u8> {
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
        Err(err) if err.kind() == io::ErrorKind::InvalidInput => {
            eprintln!("{err}");
            ExitCode::from(2)
        }
        Err(err) => {
            eprintln!("conc: {err}");
            ExitCode::from(RUNTIME_ERROR)
        }
    }
}
