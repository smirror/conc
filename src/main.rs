use std::{env, ffi::OsString, path::PathBuf, process::ExitCode};

#[cfg(target_os = "linux")]
mod linux;

const USAGE: &str = "Usage: conc run ROOTFS -- /absolute/command [ARG ...]";
const RUNTIME_ERROR: u8 = 125;

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
struct Run {
    rootfs: PathBuf,
    command: PathBuf,
    args: Vec<OsString>,
}

fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Run, &'static str> {
    if args.next().ok_or(USAGE)? != "run" {
        return Err(USAGE);
    }
    let rootfs = PathBuf::from(args.next().ok_or(USAGE)?);
    if rootfs.as_os_str().is_empty() || args.next().ok_or(USAGE)? != "--" {
        return Err(USAGE);
    }
    let command = PathBuf::from(args.next().ok_or(USAGE)?);
    if !command.is_absolute() {
        return Err(USAGE);
    }
    Ok(Run {
        rootfs,
        command,
        args: args.collect(),
    })
}

#[cfg(not(target_os = "linux"))]
fn run(_: Run) -> std::io::Result<u8> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "Linux namespaces are required; run inside a Linux VM",
    ))
}

#[cfg(target_os = "linux")]
use linux::run;

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1).peekable();
    if args
        .peek()
        .is_some_and(|arg| arg == "--help" || arg == "-h")
    {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let request = match parse(args) {
        Ok(request) => request,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::from(2);
        }
    };
    match run(request) {
        Ok(code) => ExitCode::from(code),
        Err(err) => {
            eprintln!("conc: {err}");
            ExitCode::from(RUNTIME_ERROR)
        }
    }
}
