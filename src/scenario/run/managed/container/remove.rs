use super::state::{self, State};
use std::{fs, io, path::Path};

fn check_control(path: &Path) -> io::Result<bool> {
    if !crate::artifact::present(path)? {
        return Ok(false);
    }
    state::private(path)?;
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let phase = entry.file_name();
        let phase = phase.to_string_lossy();
        if phase != "ready" && phase != "stop" {
            return Err(io::Error::other(format!(
                "unexpected control entry: {}",
                phase
            )));
        }
        crate::trusted::file(&entry.path())?;
    }
    Ok(true)
}

pub(super) fn clear_control(dir: &Path) -> io::Result<()> {
    let control = dir.join("control");
    if check_control(&control)? {
        let ready = control.join("ready");
        if crate::artifact::present(&ready)? {
            fs::remove_file(&ready)?;
        }
        let stop = control.join("stop");
        if crate::artifact::present(&stop)? {
            fs::remove_file(&stop)?;
        }
        fs::remove_dir(&control)?;
    }
    Ok(())
}

pub(super) fn remove(dir: &Path, s: &State) -> io::Result<()> {
    if !matches!(s.phase.as_str(), "created" | "stopped") {
        return Err(io::Error::other(format!("unexpected phase: {}", s.phase)));
    }
    state::private(dir)?;
    state::verify_layer(dir, s)?;
    crate::trusted::file(&dir.join("state.json"))?;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name != "layer" && name != "control" && name != "state.json" {
            return Err(io::Error::other(format!(
                "unexpected entry in dir: {}",
                name
            )));
        }
    }
    check_control(&dir.join("control"))?;
    let status = crate::branch::cli(vec!["discard".into(), dir.join("layer").into_os_string()])?;
    if status != 0 {
        return Err(io::Error::other(format!(
            "branch discard exited with status {}",
            status
        )));
    }
    clear_control(dir)?;
    fs::remove_file(dir.join("state.json"))?;
    fs::remove_dir(dir)?;
    Ok(())
}
