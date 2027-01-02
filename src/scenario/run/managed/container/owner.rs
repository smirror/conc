use std::fs::File;
use std::io;
use std::path::PathBuf;

use super::super::{perform, Request};
use super::{
    control, remove,
    state::{self, State},
};

pub(super) fn run(mut req: Request, dir: PathBuf, mut s: State, lock: File) -> io::Result<u8> {
    let settings = super::super::Settings::load(req.selection.as_ref())?;
    if settings.base != req.base {
        return Err(super::super::invalid());
    }
    super::super::pins::retained(&settings, &dir.join("layer/merged"))?;
    remove::clear_control(&dir)?;
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(false)
        .mode(0o700)
        .create(dir.join("control"))?;

    let previous = (s.generation, s.phase.clone(), s.report.clone(), s.exit);
    // Increment generation with overflow check
    s.generation = s
        .generation
        .checked_add(1)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "generation counter overflow"))?;
    s.phase = "starting".to_string();
    s.report = req.destination.clone();
    s.exit = None;
    state::save(&dir, &s)?;

    if req.detached {
        // SAFETY: We are single-threaded before spawning any threads and hold no locks
        // other than the inherited file lock on `lock`. Forking here is safe because
        // no other threads exist that could be holding mutexes in an inconsistent state.
        let pid = unsafe { libc::fork() };
        match pid {
            -1 => {
                let fork_err = io::Error::last_os_error();
                (s.generation, s.phase, s.report, s.exit) = previous;
                state::save(&dir, &s)?;
                return Err(fork_err);
            }
            0 => {
                // SAFETY: called immediately after fork in the child process; no other threads exist,
                // and we only invoke async-signal-safe functions before _exit.
                unsafe {
                    if libc::setsid() < 0 {
                        libc::_exit(1);
                    }
                    let fd = libc::open(c"/dev/null".as_ptr(), libc::O_RDWR);
                    if fd < 0 {
                        libc::_exit(1);
                    }
                    for target in 0..=2_i32 {
                        if libc::dup2(fd, target) < 0 {
                            libc::_exit(1);
                        }
                    }
                    if fd > 2 {
                        libc::close(fd);
                    }
                }
                let code = foreground(&mut req, &dir, &mut s, lock).unwrap_or(1);

                // SAFETY: _exit is always safe; we must never return to the parent CLI.
                unsafe { libc::_exit(code as libc::c_int) };
            }
            _ => {
                // Parent: drop lock before awaiting ready signal
                drop(lock);
                return control::await_ready(&dir, &s, pid);
            }
        }
    }

    // Foreground (non-detached) path — no new session
    foreground(&mut req, &dir, &mut s, lock)
}

fn foreground(
    req: &mut Request,
    dir: &std::path::Path,
    s: &mut State,
    lock: File,
) -> io::Result<u8> {
    let layer_path = dir.join("layer");
    let control = dir.join("control");
    let limits = &mut req.suite.cases[0].config.limits;
    let budget = crate::linux::Budget::create(limits)?;
    super::gate::publish(&control, &budget, s)?;
    limits.parent = Some(budget.path().to_path_buf());
    let result = perform(
        req,
        Some(crate::scenario::run::Layer {
            layer: &layer_path,
            extra: false,
            generation: s.generation,
            selector: &s.selector,
            layer_dev: s.layer_dev,
            layer_id: s.layer_id.as_deref(),
            layer_ino: s.layer_ino,
        }),
    );
    let released = match super::gate::drain(dir, s, &control) {
        Ok(()) => budget
            .close()
            .and_then(|_| std::fs::remove_file(control.join("budget"))),
        Err(error) => {
            budget.retain();
            Err(error)
        }
    };

    let (code, mut result) = match result {
        Ok(c) => c,
        Err(e) => {
            // perform itself failed; enter recovery
            s.phase = "recovery".to_string();
            state::save(dir, s)?;
            drop(lock);
            return Err(e);
        }
    };

    // Confirm completion via evidence
    let confirmed = (|| -> Option<bool> {
        let evidence = crate::journal::evidence(&req.destination).ok()?;
        let view = &evidence.view;
        if view["complete"] != true {
            return Some(false);
        }
        let events = view["events"].as_array()?;
        if events.is_empty() {
            return Some(false);
        }
        let has_cleanup = events.iter().any(|e| e["stage"] == "cleanup");
        if !has_cleanup {
            return Some(false);
        }
        let failing_cleanup = events
            .iter()
            .any(|e| e["stage"] == "cleanup" && e["outcome"] != "ok");
        if failing_cleanup {
            return Some(false);
        }
        crate::trusted::file(&dir.join("control/ready")).ok()?;
        crate::trusted::file(&req.destination.join("0001/execution.json")).ok()?;
        state::verify_layer(dir, s).ok()?;
        crate::branch::verify_overlay(&req.base, &dir.join("layer")).ok()?;
        Some(true)
    })()
    .unwrap_or(false);

    if !confirmed || released.is_err() {
        result["status"] = serde_json::json!("ERROR");
        if result.get("recovery_required").is_none() {
            result["recovery_required"] = serde_json::json!({"resource": "container"});
        }
        s.phase = "recovery".to_string();
        state::save(dir, s)?;
        drop(lock);
        println!("{result}");
        return Ok(1);
    }

    // Confirmed completion (including nonzero application exit or explicit stop)
    s.exit = Some(code);
    s.phase = "stopped".to_string();
    state::save(dir, s)?;

    if code == 0 && confirmed && req.rm {
        if let Err(e) = remove::remove(dir, s) {
            result["status"] = serde_json::json!("ERROR");
            if result.get("recovery_required").is_none() {
                result["recovery_required"] = serde_json::json!({"resource": "container"});
            }
            result["container_removed"] = serde_json::json!(false);
            drop(lock);
            println!("{result}");
            return Err(e);
        }
        result["container_removed"] = serde_json::json!(true);
    } else {
        result["container_removed"] = serde_json::json!(false);
    }

    drop(lock);
    println!("{result}");
    Ok(code)
}
