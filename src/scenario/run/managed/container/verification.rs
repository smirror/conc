use super::super::{invalid, perform, Protocol, Request};
use std::{ffi::OsString, io};

pub(super) fn command(mut args: impl Iterator<Item = OsString>) -> io::Result<u8> {
    match args.next().as_deref().and_then(|v| v.to_str()) {
        Some("--live") => super::live::command(args),
        Some("--clean") => {
            let req = Request::parse_for(args, false, true)?;
            if req.selection.is_none() {
                return Err(invalid());
            }
            if req.rm {
                return Err(invalid());
            }
            if req.detached {
                return Err(invalid());
            }
            if req.name.is_some() {
                return Err(invalid());
            }
            if req.srt {
                return Err(invalid());
            }
            let lifecycle = req.suite.cases.first().and_then(|c| c.lifecycle);
            if !matches!(lifecycle, Some(Protocol::Http)) {
                return Err(invalid());
            }
            if req.options.iter().any(|v| v == "--plugin") {
                return Err(invalid());
            }
            let (code, mut result) = perform(&req, None)?;
            result["verification_mode"] = serde_json::json!("clean");
            result["owns_target"] = serde_json::json!(true);
            println!("{}", result);
            Ok(code)
        }
        _ => Err(invalid()),
    }
}
