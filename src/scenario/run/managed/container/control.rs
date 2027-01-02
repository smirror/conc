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
            s.phase = if crate::artifact::present(&dir.join("control/stop"))?
                || super::gate::parent(&dir.join("control"), &s).is_err()
            {
                "stopping"
            } else {
                "running"
            }
            .to_string();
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
    let transition = super::gate::transition(dir, &s)?;

    // Recheck generation and layer dev/ino
    let s2 = state::load(dir)?;
    if s2.generation != gen || s2.layer_dev != layer_dev || s2.layer_ino != layer_ino {
        return Err(io::Error::other("generation changed during stop attempt"));
    }

    // Write stop file via /proc/self/fd to prevent cross-generation race
    let fd = ctrl_fd.as_raw_fd();
    let stop_path = format!("/proc/self/fd/{}/stop", fd);
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&stop_path)?;
    drop(transition);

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

pub(super) fn await_ready(dir: &Path, s: &State, pid: libc::pid_t) -> io::Result<u8> {
    loop {
        // Poll our direct child without blocking; never waitpid(-1) or signal.
        let mut raw: libc::c_int = 0;
        let rc = loop {
            // SAFETY: pid is our direct child, raw is a local int, WNOHANG is safe.
            let r = unsafe { libc::waitpid(pid, &mut raw, libc::WNOHANG) };
            if r == -1 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue; // EINTR – retry
            }
            break r;
        };

        if rc == pid {
            // Child has exited. Only a clean exit (status 0) is confirmed completion.
            if libc::WIFEXITED(raw) && libc::WEXITSTATUS(raw) == 0 {
                println!(
                    "{}",
                    serde_json::json!({
                        "container": s.name,
                        "generation": s.generation,
                        "status": "completed",
                    })
                );
                return Ok(0);
            } else {
                println!(
                    "{}",
                    serde_json::json!({
                        "container": s.name,
                        "generation": s.generation,
                        "status": "failed",
                    })
                );
                return Ok(1);
            }
        } else if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        // Child still running – best-effort state check; transient errors mean teardown, keep looping.
        if let Ok(s2) = state::load(dir) {
            if s2.phase == "starting"
                && s2.generation == s.generation
                && s2.layer_dev == s.layer_dev
                && s2.layer_ino == s.layer_ino
                && crate::trusted::file(&dir.join("control/ready")).is_ok()
                && super::gate::parent(&dir.join("control"), &s2).is_ok()
                && matches!(
                    crate::artifact::present(&dir.join("control/stop")),
                    Ok(false)
                )
            {
                let mut s3 = s2;
                s3.phase = "running".to_string();
                println!("{}", status_json(&s3));
                return Ok(0);
            }
        }

        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}
