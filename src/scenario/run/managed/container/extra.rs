use std::ffi::OsString;
use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::fs::DirBuilderExt;

use super::super::{invalid, perform, Request};
use super::{gate, state};

pub(crate) fn exec(mut args: impl Iterator<Item = OsString>) -> io::Result<u8> {
    let name_os = args.next().ok_or_else(invalid)?;
    let name = name_os.to_str().ok_or_else(invalid)?;
    if !state::valid(name) {
        return Err(invalid());
    }
    let dir = state::root()?.join(name);
    let control = dir.join("control");
    let _admission = state::lock(&control)?.ok_or_else(invalid)?;
    {
        use std::os::unix::fs::MetadataExt;
        let adm_meta = _admission.metadata()?;
        let ctl_meta = std::fs::symlink_metadata(&control)?;
        if adm_meta.dev() != ctl_meta.dev() || adm_meta.ino() != ctl_meta.ino() {
            return Err(invalid());
        }
    }
    if state::lock(&dir)?.is_some() {
        return Err(invalid());
    }
    let s = state::load(&dir)?;
    if s.name != name {
        return Err(invalid());
    }
    if s.phase != "starting" {
        return Err(invalid());
    }

    if crate::artifact::present(&control.join("stop"))? {
        return Err(invalid());
    }
    if crate::artifact::present(&control.join("extra"))? {
        return Err(invalid());
    }
    // Parse request from selector + forwarded args (pinned alias, no application options reinterpreted)
    let mut req = Request::parse(std::iter::once(OsString::from(&s.selector)).chain(args))?;

    // Set name and parent limit
    req.name = Some(name.to_string());
    req.suite.cases[0].config.limits.parent = Some(gate::parent(&control, &s)?);

    // Verify overlay layer integrity
    let layer_path = dir.join("layer");
    crate::branch::verify_overlay(&req.base, &layer_path)?;
    let settings = super::super::Settings::load(req.selection.as_ref())?;
    if settings.base != req.base {
        return Err(invalid());
    }
    super::super::pins::retained(&settings, &layer_path.join("merged"))?;
    state::verify_layer(&dir, &s)?;
    let transition = gate::transition(&dir, &s)?;
    if state::lock(&dir)?.is_some()
        || gate::parent(&control, &s)? != req.suite.cases[0].config.limits.parent()
    {
        return Err(invalid());
    }

    if crate::artifact::present(&control.join("stop"))? {
        return Err(invalid());
    }
    if crate::artifact::present(&control.join("extra"))? {
        return Err(invalid());
    }
    // Create fresh helper control/extra directory (mode 0700, exclusive)
    let extra_dir = control.join("extra");
    DirBuilder::new().mode(0o700).create(&extra_dir)?;
    drop(transition);

    // Run perform with extra layer
    let result = perform(
        &req,
        Some(crate::scenario::run::Layer {
            layer: &layer_path,
            extra: true,
            generation: s.generation,
            selector: &s.selector,
            layer_dev: s.layer_dev,
            layer_ino: s.layer_ino,
        }),
    );

    let (code, mut view) = result?;
    if view["complete"] != true {
        return Err(invalid());
    }
    if view.get("recovery_required").is_some() {
        return Err(invalid());
    }
    let events = view["events"].as_array().ok_or_else(invalid)?;
    let has_cleanup_ok = events
        .iter()
        .any(|e| e["stage"] == "cleanup" && e["outcome"] == "ok");
    let has_cleanup_bad = events
        .iter()
        .any(|e| e["stage"] == "cleanup" && e["outcome"] != "ok");
    if !has_cleanup_ok || has_cleanup_bad {
        return Err(invalid());
    }
    // Verify trusted files
    crate::trusted::file(&req.destination.join("0001/execution.json"))?;
    crate::trusted::file(&extra_dir.join("ready"))?;

    // Read exit code from result.json
    let result_path = req.destination.join("0001/result.json");
    let result_file = fs::File::open(&result_path)?;
    let result_json: serde_json::Value = serde_json::from_reader(result_file)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let exit_code = result_json["exit"]
        .as_u64()
        .and_then(|n| u8::try_from(n).ok())
        .ok_or_else(invalid)?;
    fs::remove_file(extra_dir.join("ready"))?;
    fs::remove_dir(&extra_dir)?;
    drop(_admission);
    view["command_exit"] = exit_code.into();
    println!("{}", view);
    Ok(if exit_code == 0 { code } else { exit_code })
}
