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
    let mut req = Request::parse_for(
        std::iter::once(OsString::from(&s.selector)).chain(args),
        true,
        true,
    )?;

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
    let extra_dir = control.join("extra");
    // Run perform with extra layer
    let result = perform(
        &req,
        Some(crate::scenario::run::Layer {
            layer: &layer_path,
            extra: true,
            generation: s.generation,
            selector: &s.selector,
            layer_dev: s.layer_dev,
            layer_id: s.layer_id.as_deref(),
            layer_ino: s.layer_ino,
        }),
    );

    let (code, mut view) = result.unwrap_or_else(|_| {
        (
            1,
            serde_json::json!({
                "status": "ERROR",
                "complete": false,
                "execution_role": "exec",
                "generation": s.generation,
                "report_name": req.destination.file_name().and_then(|n| n.to_str())
            }),
        )
    });
    let proof = (|| -> io::Result<u8> {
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
        let result_file = crate::trusted::file(&result_path)?;
        let result_json: serde_json::Value = serde_json::from_reader(result_file)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let exit_code = result_json["exit"]
            .as_u64()
            .and_then(|n| u8::try_from(n).ok())
            .ok_or_else(invalid)?;
        fs::remove_file(extra_dir.join("ready"))?;
        fs::remove_dir(&extra_dir)?;
        Ok(exit_code)
    })();
    if proof.is_err() && release_aborted(&extra_dir, &req, &view).is_ok() {
        view["target_started"] = false.into();
    }
    drop(_admission);
    match proof {
        Ok(exit_code) => {
            view["command_exit"] = exit_code.into();
            println!("{view}");
            Ok(if exit_code == 0 { code } else { exit_code })
        }
        Err(_) => {
            view["status"] = "ERROR".into();
            if crate::trials::uninterrupted().is_err() {
                view["interrupted"] = true.into();
            }
            if crate::artifact::present(&extra_dir).unwrap_or(true)
                && view.get("recovery_required").is_none()
            {
                view["recovery_required"] = serde_json::json!({"resource": "exec"});
            }
            println!("{view}");
            Ok(1)
        }
    }
}

pub(in crate::scenario::run) fn reserve(layer: &std::path::Path) -> io::Result<()> {
    let dir = layer.parent().ok_or_else(invalid)?;
    let s = state::load(dir)?;
    let control = dir.join("control");
    let _transition = gate::transition(dir, &s)?;
    if state::lock(dir)?.is_some() || crate::artifact::present(&control.join("stop"))? {
        return Err(invalid());
    }
    gate::parent(&control, &s)?;
    crate::trials::uninterrupted()?;
    DirBuilder::new().mode(0o700).create(control.join("extra"))
}

fn release_aborted(
    extra: &std::path::Path,
    req: &Request,
    view: &serde_json::Value,
) -> io::Result<()> {
    if view.get("recovery_required").is_some()
        || crate::artifact::present(&extra.join("ready"))?
        || crate::artifact::present(&extra.join("starting"))?
        || crate::trusted::file(&extra.join("aborted"))?
            .metadata()?
            .len()
            != 0
    {
        return Err(invalid());
    }
    let report: serde_json::Value = serde_json::from_reader(crate::trusted::file(
        &req.destination.join("0001/result.json"),
    )?)?;
    if report["cleanup_ok"] != true
        || !report["trial_error"].is_string()
        || report.get("cleanup_error").is_some()
    {
        return Err(invalid());
    }
    let events = view["events"].as_array().ok_or_else(invalid)?;
    if !events
        .iter()
        .any(|e| e["stage"] == "cleanup" && e["outcome"] == "ok")
        || events
            .iter()
            .any(|e| e["stage"] == "cleanup" && e["outcome"] != "ok")
    {
        return Err(invalid());
    }
    fs::remove_file(extra.join("aborted"))?;
    fs::remove_dir(extra)
}
