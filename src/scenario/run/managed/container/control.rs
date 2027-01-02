use super::state::{self, State};
use std::fs::File;
use std::io;
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::time::{Duration, Instant};

fn status_json(s: &State) -> String {
    serde_json::json!({
        "container": s.name,
        "status": s.phase,
        "generation": s.generation,
        "exit": s.exit,
        "selector": s.selector,
    })
    .to_string()
}

fn do_status(dir: &Path) -> io::Result<u8> {
    let _held = state::lock(dir)?;
    let mut s = state::load(dir)?;
    if s.phase == "starting" {
        if _held.is_some() {
            s.phase = "recovery".to_string();
        } else if crate::artifact::present(&dir.join("control/ready"))? {
            crate::trusted::file(&dir.join("control/ready"))?;
            s.phase = "running".to_string();
        }
    }
    println!("{}", status_json(&s));
    Ok(u8::from(s.phase == "recovery"))
}
pub(super) fn command(dir: &Path, verb: &str) -> io::Result<u8> {
    match verb {
        "status" => do_status(dir),
        "stop" => do_stop(dir),
        _ => Err(io::Error::other(format!("unknown verb: {}", verb))),
    }
}

fn do_stop(dir: &Path) -> io::Result<u8> {
    let lock = state::lock(dir)?;
    let s = state::load(dir)?;

    if s.phase != "starting" {
        return Err(io::Error::other("stop requires phase starting"));
    }
    if lock.is_some() {
        return Err(io::Error::other(
            "stop requires lock unavailable (process must be running)",
        ));
    }

    let gen = s.generation;
    let layer_dev = s.layer_dev;
    let layer_ino = s.layer_ino;

    // Open stable reference to control directory
    let ctrl_dir = dir.join("control");
    state::private(&ctrl_dir)?;

    let ctrl_fd = File::open(&ctrl_dir)?;

    // Recheck generation and layer dev/ino
    let s2 = state::load(dir)?;
    if s2.generation != gen || s2.layer_dev != layer_dev || s2.layer_ino != layer_ino {
        return Err(io::Error::other("generation changed during stop attempt"));
    }

    // Write stop file via /proc/self/fd to prevent cross-generation race
    let fd = ctrl_fd.as_raw_fd();
    let stop_path = format!("/proc/self/fd/{}/stop", fd);
    File::create_new(&stop_path)?;

    // Wait up to 4s for stopped state under same generation
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        std::thread::sleep(Duration::from_millis(15));

        if s.rm && !crate::artifact::present(dir)? {
            return Ok(0);
        }
        if let Some(_held) = state::lock(dir)? {
            let s3 = state::load(dir)?;
            if s3.generation == s.generation
                && s3.layer_dev == s.layer_dev
                && s3.layer_ino == s.layer_ino
                && s3.phase == "stopped"
            {
                println!("{}", status_json(&s3));
                return Ok(0);
            } else {
                return Err(io::Error::other("unexpected state after stop"));
            }
        }
        if Instant::now() >= deadline {
            break;
        }
    }

    Err(io::Error::other("timed out waiting for container to stop"))
}

pub(super) fn await_ready(dir: &Path, s: &State) -> io::Result<u8> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if let Some(_held) = state::lock(dir)? {
            return Err(io::Error::other("container failed"));
        }
        let s2 = state::load(dir)?;
        if s2.generation != s.generation
            || s2.layer_dev != s.layer_dev
            || s2.layer_ino != s.layer_ino
        {
            return Err(io::Error::other("state changed"));
        }
        if s2.phase == "starting" && crate::artifact::present(&dir.join("control/ready"))? {
            crate::trusted::file(&dir.join("control/ready"))?;
            let mut s3 = s2;
            s3.phase = "running".to_string();
            println!("{}", status_json(&s3));
            return Ok(0);
        }
        if std::time::Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "timed out waiting for container to become ready",
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}
