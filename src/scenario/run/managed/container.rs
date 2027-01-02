mod extra;
mod gate;
pub(crate) use extra::exec;
pub(in crate::scenario::run) use extra::reserve;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::fs::MetadataExt;

use super::{invalid, Request};

mod control;
mod live;
mod owner;
mod remove;
mod state;
mod verification;

pub(super) fn valid(name: &str) -> bool {
    state::valid(name)
}

pub(crate) fn container(verb: &str, mut args: impl Iterator<Item = OsString>) -> io::Result<u8> {
    match verb {
        "create" => new(Request::parse(args)?, true),
        "verify" => verification::command(args),
        "start" | "stop" | "rm" | "status" => {
            let name_os = args.next().ok_or_else(invalid)?;
            if args.next().is_some() {
                return Err(invalid());
            }
            let name = name_os.to_str().ok_or_else(invalid)?;
            if !state::valid(name) {
                return Err(invalid());
            }
            let dir = state::root()?.join(name);
            match verb {
                "status" => control::command(&dir, verb),
                "stop" => control::command(&dir, verb),
                "rm" => {
                    let lock: File = state::lock(&dir)?.ok_or_else(invalid)?;
                    let s = state::load(&dir)?;
                    remove::remove(&dir, &s)?;
                    let out = serde_json::json!({
                        "container": s.name,
                        "removed": true,
                    });
                    println!("{}", out);
                    drop(lock);
                    Ok(0)
                }
                "start" => {
                    let lock: File = state::lock(&dir)?.ok_or_else(invalid)?;
                    let s = state::load(&dir)?;
                    if s.phase != "created" && s.phase != "stopped" {
                        return Err(invalid());
                    }
                    if !s.options.len().is_multiple_of(2) {
                        return Err(invalid());
                    }
                    let mut i = s.options.iter();
                    while let Some(key) = i.next() {
                        let val = i.next().ok_or_else(invalid)?;
                        if !matches!(key.as_str(), "--profile" | "--skip" | "--scenario") {
                            return Err(invalid());
                        }
                        if val.starts_with("--") {
                            return Err(invalid());
                        }
                    }
                    let mut iter_args: Vec<OsString> =
                        s.options.iter().map(OsString::from).collect();
                    iter_args.push(OsString::from(s.selector.clone()));
                    for a in &s.argv {
                        iter_args.push(OsString::from(a));
                    }
                    let mut req = Request::parse(iter_args.into_iter())?;
                    req.name = Some(s.name.clone());
                    req.detached = true;
                    req.rm = s.rm;
                    crate::branch::verify_overlay(&req.base, &dir.join("layer"))?;
                    owner::run(req, dir, s, lock)
                }
                _ => Err(invalid()),
            }
        }
        _ => Err(invalid()),
    }
}

pub(super) fn new(mut request: Request, create_only: bool) -> io::Result<u8> {
    let selection = request.selection.as_ref().ok_or_else(invalid)?;
    let sha256 = selection.sha256.clone();
    let sel_name = selection.name.clone();

    if create_only
        && (request.rm
            || request.detached
            || !request.automatic
            || request.options.iter().any(|o| o == "--plugin"))
    {
        return Err(invalid());
    }

    let name = match request.name.clone() {
        Some(n) => {
            if !state::valid(&n) {
                return Err(invalid());
            }
            n
        }
        None => {
            if create_only {
                return Err(invalid());
            }
            let mut buf = [0u8; 12];
            let mut f = File::open("/dev/urandom")?;
            io::Read::read_exact(&mut f, &mut buf)?;
            crate::artifact::hex(&buf)
        }
    };

    let mut bytes = [0u8; 16];
    let mut f = File::open("/dev/urandom")?;
    io::Read::read_exact(&mut f, &mut bytes)?;
    let layer_id = Some(crate::artifact::hex(&bytes));

    let selector = format!("{}@{}", sel_name, sha256);

    let root = state::root()?;
    let dir = root.join(&name);

    if crate::artifact::present(&request.destination)? {
        return Err(invalid());
    }

    let reports = request.destination.parent().ok_or_else(invalid)?;
    if root.starts_with(reports) || reports.starts_with(&root) {
        return Err(invalid());
    }
    if root.starts_with(&request.base) || request.base.starts_with(&root) {
        return Err(invalid());
    }
    if serde_json::to_vec(&(&request.argv, &request.options))?.len() > 48 * 1024 {
        return Err(invalid());
    }
    fs::DirBuilder::new().mode(0o700).create(&dir)?;

    let lock: File = match state::lock(&dir) {
        Ok(Some(file)) => file,
        Ok(None) | Err(_) => {
            fs::remove_dir(&dir)?;
            return Err(invalid());
        }
    };

    crate::branch::create_overlay(&request.base, &dir.join("layer")).map_err(|err| {
        if let Err(_rm_err) = fs::remove_dir(&dir) {
            return io::Error::other(
                "overlay creation failed and container directory could not be removed; \
                     manual recovery required",
            );
        }
        err
    })?;

    let layer_meta = fs::metadata(dir.join("layer"))?;
    let layer_dev = layer_meta.dev();
    let layer_ino = layer_meta.ino();

    let s = state::State {
        version: 1,
        name: name.clone(),
        selector,
        options: request.options.clone(),
        argv: request.argv.clone(),
        rm: request.rm,
        phase: "created".to_string(),
        generation: 0,
        layer_id,
        layer_dev,
        layer_ino,
        report: request.destination.clone(),
        exit: None,
    };

    state::save(&dir, &s)?;

    if create_only {
        let out = serde_json::json!({
            "container": name,
            "status": "created",
        });
        println!("{}", out);
        drop(lock);
        return Ok(0);
    }

    request.name = Some(name);
    owner::run(request, dir, s, lock)
}
