use super::super::{invalid, pins, registry, Settings};
use super::{gate, state};
use std::{
    fs::{DirBuilder, File, OpenOptions},
    io::{self, Read},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    time::{Duration, Instant},
};
pub(super) fn command(mut args: impl Iterator<Item = std::ffi::OsString>) -> io::Result<u8> {
    let name = args
        .next()
        .and_then(|a| a.into_string().ok())
        .ok_or_else(invalid)?;
    let (mut n, mut timeout_ms_opt) = (None, None);
    while let Some(flag) = args.next() {
        let v = args
            .next()
            .and_then(|a| a.into_string().ok())
            .ok_or_else(invalid)?;
        match flag.to_str() {
            Some("--count") if n.is_none() => n = Some(v.parse::<u8>().map_err(|_| invalid())?),
            Some("--timeout-ms") if timeout_ms_opt.is_none() => {
                timeout_ms_opt = Some(v.parse::<u32>().map_err(|_| invalid())?)
            }
            _ => return Err(invalid()),
        }
    }
    let count = n.unwrap_or(1);
    if !(1..=8).contains(&count) {
        return Err(invalid());
    }
    if !state::valid(&name) {
        return Err(invalid());
    }
    let dir = state::root()?.join(&name);
    let control = dir.join("control");
    let s = state::load(&dir)?;
    if s.phase != "starting" {
        return Err(invalid());
    }
    if state::lock(&dir)?.is_some() {
        return Err(invalid());
    }
    let (pairs, remainder) = s.options.as_chunks::<2>();
    let is_live = remainder.is_empty()
        && pairs
            .iter()
            .any(|c| c[0] == "--scenario" && c[1] == "live-http");
    if !is_live {
        return Err(invalid());
    }
    let selection = registry::select(&s.selector)?;
    let settings = Settings::load(Some(&selection))?;
    crate::branch::verify_overlay(&settings.base, &dir.join("layer"))?;
    pins::retained(&settings, &dir.join("layer/merged"))?;
    let port = settings.config.listen().ok_or_else(invalid)?;
    let exchange = settings.config.exchange.as_ref().ok_or_else(invalid)?;
    let request = exchange.request(&settings.base)?;
    let max_timeout = settings.config.timeout_ms.ok_or_else(invalid)?.min(2000);
    let timeout_ms = timeout_ms_opt.unwrap_or(max_timeout.min(1000));
    if timeout_ms == 0 || timeout_ms > max_timeout {
        return Err(invalid());
    }
    crate::trials::defer_signals()?;
    let transition = gate::transition(&dir, &s)?;
    if state::lock(&dir)?.is_some() || crate::artifact::present(&control.join("stop"))? {
        return Err(invalid());
    }
    let parent = gate::parent(&control, &s)?;
    crate::trials::uninterrupted()?;
    let budget_file = crate::trusted::file(&control.join("budget"))?;
    budget_file.try_lock().map_err(|_| invalid())?;
    let mut nonce = [0u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut nonce)?;
    let report_name = format!("live-{}", crate::artifact::hex(&nonce));
    let report_path = settings.reports.join(&report_name);
    DirBuilder::new().mode(0o700).create(&report_path)?;
    drop(transition);
    let receipt = crate::linux::probe(
        &control,
        port,
        exchange,
        &request,
        count,
        Instant::now() + Duration::from_millis(u64::from(timeout_ms)),
    );
    let interrupted = crate::trials::uninterrupted().is_err();
    let still_live = !crate::artifact::present(&control.join("stop")).unwrap_or(true)
        && gate::parent(&control, &s).is_ok_and(|p| p == parent)
        && state::load(&dir)
            .is_ok_and(|current| current.generation == s.generation && current.phase == "starting")
        && matches!(state::lock(&dir), Ok(None));
    let status = if receipt["outcome"] == "mismatch" {
        "FAIL"
    } else if still_live
        && !interrupted
        && receipt["joined"] == true
        && receipt["socket_closed"] == true
        && receipt["outcome"] == "verified"
        && receipt["accepted"] == count
        && receipt["sent"] == count
        && receipt["attempted"] == count
    {
        "PASS"
    } else {
        "UNKNOWN"
    };
    let result = serde_json::json!({
        "format_version": 1,
        "verification_mode": "live",
        "owns_target": false,
        "execution_role": "test_client",
        "report_name": report_name,
        "count": count,
        "timeout_ms": timeout_ms,
        "generation": s.generation,
        "environment_sha256": selection.sha256,
        "status": status,
        "receipt": receipt,
        "interrupted": interrupted,
        "main_active_at_end": still_live,
        "observation_window": "requests_only",
        "effects_reverted": false
    });
    let mut saved = result.clone();
    saved["layer_dev"] = s.layer_dev.into();
    saved["layer_id"] = serde_json::json!(s.layer_id);
    saved["layer_ino"] = s.layer_ino.into();
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(report_path.join("live.json"))?;
    serde_json::to_writer(file, &saved)?;
    drop(budget_file);
    println!("{result}");
    Ok(u8::from(status != "PASS"))
}
