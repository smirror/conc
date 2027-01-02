// Linux musl guest server only. Private request pipe and response file.
use std::io::{self, Read, Write};
use std::process::ExitCode;
use std::thread::sleep;
use std::time::{Duration, Instant};

fn expect<const N: usize>(input: &mut impl Read, line: &[u8; N]) -> io::Result<()> {
    let mut bytes = [0; N];
    input.read_exact(&mut bytes)?;
    if &bytes != line {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(())
}

fn send(output: &mut impl Write, line: &[u8]) -> io::Result<()> {
    output.write_all(line)?;
    output.flush()
}

fn serve(mode: &str) -> io::Result<()> {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    send(&mut output, b"READY\n")?;
    expect(&mut input, b"REQUEST\n")?;
    if mode == "no-reply" {
        sleep(Duration::from_secs(3));
        return Ok(());
    }
    let response = Instant::now();
    if mode == "invalid-reply" {
        send(&mut output, b"ERROR\n")?;
    } else {
        send(&mut output, b"OK\n")?;
    }
    if mode == "early-stop" {
        return Ok(());
    }
    if mode == "autonomous" {
        sleep(Duration::from_millis(250));
    } else {
        expect(&mut input, b"STOP\n")?;
    }
    if response.elapsed() < Duration::from_millis(80) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    if mode == "ignore-stop" {
        sleep(Duration::from_secs(4));
        return Ok(());
    }
    send(&mut output, b"STOPPED\n")
}

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let mode = args.next();
    let (Some(mode), None) = (mode.as_deref().and_then(|s| s.to_str()), args.next()) else {
        return ExitCode::from(2);
    };
    match mode {
        "startup-failed" => return ExitCode::from(8),
        "not-ready" => {
            sleep(Duration::from_secs(3));
            return ExitCode::SUCCESS;
        }
        "wait-ready" => sleep(Duration::from_millis(500)),
        "good" | "invalid-reply" | "early-stop" | "ignore-stop" | "no-reply" | "autonomous" => {}
        _ => return ExitCode::from(2),
    }
    match serve(mode) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}
