//! Opt-in one-shot runs. The initial mapping belongs to the operator, not
//! the working tree. All application execution goes through run_report.
mod container;
mod pins;
mod registry;
pub(super) use container::reserve;
pub(crate) use container::{container, exec};

use super::{run_report, service::Protocol, Case, Suite};
use crate::{artifact, check, journal, plan::Config, trusted};
use serde::{Deserialize, Deserializer};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    env,
    ffi::OsString,
    fs::File,
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::PathBuf,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    format_version: u8,
    base: PathBuf,
    reports: PathBuf,
    #[serde(deserialize_with = "programs")]
    programs: BTreeMap<String, String>,
    pins: Option<Vec<pins::Pin>>,
    config: Config,
    network: Network,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Network {
    external: bool,
    loopback: bool,
}

// Refuse ambiguous bindings rather than silently choosing the last entry.
fn programs<'de, D: Deserializer<'de>>(d: D) -> Result<BTreeMap<String, String>, D::Error> {
    struct Names;
    impl<'de> serde::de::Visitor<'de> for Names {
        type Value = BTreeMap<String, String>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("unique program names")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> Result<Self::Value, A::Error> {
            let mut names = BTreeMap::new();
            while let Some((name, path)) = map.next_entry::<String, String>()? {
                if name.is_empty()
                    || name.starts_with('-')
                    || !name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
                    || names.insert(name, path).is_some()
                {
                    return Err(serde::de::Error::custom("invalid program binding"));
                }
            }
            Ok(names)
        }
    }
    d.deserialize_map(Names)
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "managed run refused: check TERA_MANAGED, program, limits, network and report destination",
    )
}

impl Settings {
    fn load(selected: Option<&registry::Selection>) -> io::Result<Self> {
        let path = match selected {
            Some(sel) => sel.path.clone(),
            None => PathBuf::from(env::var_os("TERA_MANAGED").ok_or_else(invalid)?),
        };
        let mut bytes = Vec::new();
        trusted::file(&path)?.take(65537).read_to_end(&mut bytes)?;
        if bytes.len() > 65536 {
            return Err(invalid());
        }
        if let Some(sel) = selected {
            sel.verify_bytes(&bytes)?;
        }
        let raw: Value = serde_json::from_slice(&bytes)?;
        // Derived struct deserializers also accept positional arrays. Require
        // named pins, and distinguish an absent manifest from explicit null.
        if raw.get("pins").is_some_and(|value| {
            !value.as_array().is_some_and(|pins| {
                (1..=64).contains(&pins.len()) && pins.iter().all(Value::is_object)
            })
        }) || !raw["network"].is_object()
            || !raw["config"]["access"].is_object()
            || !raw["config"]["limits"].is_object()
        {
            return Err(invalid());
        }
        let mut settings: Self = serde_json::from_slice(&bytes)?;
        // A listener uses only private loopback, never the peer topology. Never
        // inherit a host route, even when the off-loopback fixture is enabled.
        if raw["config"]["access"].get("synthetic_peer").is_some() {
            return Err(invalid());
        }
        let config = &mut settings.config;
        config.access.as_mut().ok_or_else(invalid)?.synthetic_peer = settings.network.external;
        if settings.format_version != 1
            || settings.network.loopback != (config.service.is_some() || config.listen().is_some())
            || config.limits.controls().count() != 3
            || config.limits.parent.is_some()
            || settings.base.starts_with(&settings.reports)
            || settings.reports.starts_with(&settings.base)
            || path.starts_with(&settings.base)
            || path.starts_with(&settings.reports)
        {
            return Err(invalid());
        }
        for dir in [&settings.base, &settings.reports] {
            trusted::parents(dir)?;
            trusted::directory(dir)?;
            if dir.parent().is_none() || dir.metadata()?.mode() & 0o022 != 0 {
                return Err(invalid());
            }
        }
        if settings.reports.metadata()?.mode() & 0o077 != 0 {
            return Err(invalid());
        }
        if selected.is_none()
            && config.exchange.as_ref().is_some_and(|e| e.is_post()) != settings.pins.is_some()
        {
            return Err(invalid());
        }
        if let Some(sel) = selected {
            sel.check(&settings)?;
        }
        if let Some(pins) = &settings.pins {
            pins::verify(&settings, pins)?;
        }
        Ok(settings)
    }

    fn executable(&self, program: &str) -> io::Result<()> {
        let relative = program.strip_prefix('/').ok_or_else(invalid)?;
        if relative
            .split('/')
            .any(|part| matches!(part, "" | "." | ".."))
        {
            return Err(invalid());
        }
        let path = self.base.join(relative);
        if trusted::file(&path)?.metadata()?.mode() & 0o111 == 0 {
            return Err(invalid());
        }
        Ok(())
    }
}

struct Request {
    base: PathBuf,
    destination: PathBuf,
    automatic: bool,
    suite: Suite,
    checks: check::Options,
    srt: bool,
    selection: Option<registry::Selection>,
    name: Option<String>,
    detached: bool,
    rm: bool,
    argv: Vec<String>,
    options: Vec<String>,
}
impl Request {
    fn parse(args: impl Iterator<Item = OsString>) -> io::Result<Self> {
        Self::parse_for(args, false, false)
    }
    fn parse_for(
        mut args: impl Iterator<Item = OsString>,
        extra: bool,
        require_selection: bool,
    ) -> io::Result<Self> {
        let mut report = None;
        let mut checks = Vec::new();
        let mut srt = false;
        let mut behavior = false;
        let mut lifecycle = None;
        let mut name = None;
        let mut detached = false;
        let mut rm = false;
        let mut options = Vec::<String>::new();
        let selection = loop {
            let flag = args.next().ok_or_else(invalid)?;
            let mut value = || {
                args.next()
                    .filter(|v| !v.is_empty() && !v.as_encoded_bytes().starts_with(b"--"))
                    .ok_or_else(invalid)
            };
            match flag.to_str() {
                Some("--") if !require_selection => break None,
                Some("--with-srt") if !srt => srt = true,
                Some("--behavior") if !behavior => behavior = true,
                Some("--scenario") if lifecycle.is_none() => {
                    let item = value()?;
                    let name = item.to_str().ok_or_else(invalid)?;
                    options.push("--scenario".to_string());
                    options.push(name.to_owned());
                    lifecycle =
                        Some(Protocol::deserialize(Value::from(name)).map_err(|_| invalid())?);
                }
                Some("--report") if report.is_none() => report = Some(PathBuf::from(value()?)),
                Some("--name") if name.is_none() => {
                    let item = value()?;
                    let n = item.into_string().map_err(|_| invalid())?;
                    if !container::valid(&n) {
                        return Err(invalid());
                    }

                    name = Some(n);
                }
                Some("--rm") if !rm => rm = true,
                Some("-d") if !detached => detached = true,
                Some("--profile" | "--skip" | "--plugin") => {
                    checks.push(flag);
                    checks.push(value()?);
                }
                Some(name) if !name.starts_with('-') => break Some(registry::select(name)?),
                _ => return Err(invalid()),
            }
        };
        if selection.is_none() && (name.is_some() || detached || rm) {
            return Err(invalid());
        }
        // An SRT prerequisite probe is not a target run. Never silently
        // acknowledge (or launch) user checks against the probe instead.
        if srt && (behavior || lifecycle.is_some() || !checks.is_empty()) {
            return Err(invalid());
        }
        if srt && selection.is_some() {
            return Err(invalid());
        }
        if selection.is_some() {
            for c in &checks {
                let s = c.to_str().ok_or_else(invalid)?;
                options.push(s.to_string());
            }
        }
        let checks = check::Options::parse(checks.into_iter())?;
        let mut settings = Settings::load(selection.as_ref())?;
        if lifecycle.is_some_and(Protocol::live)
            && (selection.is_none() || extra || settings.config.exchange.is_none())
        {
            return Err(invalid());
        }
        if extra {
            if selection.is_none() || lifecycle.is_some() {
                return Err(invalid());
            }
            settings.config.exchange = None;
            settings.config.access.as_mut().ok_or_else(invalid)?.listen = None;
        }
        if lifecycle.is_some_and(Protocol::socket) != settings.config.listen().is_some()
            || (settings
                .config
                .exchange
                .as_ref()
                .is_some_and(|e| e.is_post())
                && !matches!(lifecycle, Some(Protocol::Http | Protocol::LiveHttp)))
        {
            return Err(invalid());
        }
        let alias = args.next().ok_or_else(invalid)?;
        let program = settings
            .programs
            .get(alias.to_str().ok_or_else(invalid)?)
            .ok_or_else(invalid)?;
        settings.executable(program)?;
        let mut command = vec![program.clone()];
        let mut argv = vec![alias.into_string().map_err(|_| invalid())?];
        for arg in args {
            let s = arg.into_string().map_err(|_| invalid())?;
            command.push(s.clone());

            argv.push(s);
        }
        if let Some(contract) = lifecycle {
            contract.validate_files(&settings.base)?;
        }
        if srt {
            // Test the real nested runtime before allowing any user command.
            // No argument, path or payload from the workload enters the shell.
            settings.executable("/usr/bin/srt")?;
            trusted::file(&settings.base.join("etc/tera-srt.json"))?;
            command = [
                "/usr/bin/srt",
                "--settings",
                "/etc/tera-srt.json",
                "-c",
                "printf TERA_SRT_READY",
            ]
            .map(String::from)
            .to_vec();
        }
        let case: Case = serde_json::from_value(
            json!({"command":command,"config":settings.config,"audit":true,"monitor":true,"behavior":behavior || lifecycle.is_some() || selection.is_some(),"lifecycle":lifecycle,"expect":{"exit":lifecycle.map_or(0, Protocol::expected_exit)}}),
        )?;
        case.validate()?;
        let automatic = report.is_none();
        let destination = if let Some(path) = report {
            let parent = std::path::absolute(&path)?
                .parent()
                .ok_or_else(invalid)?
                .canonicalize()?;
            if parent != settings.reports {
                return Err(invalid());
            }
            parent.join(path.file_name().ok_or_else(invalid)?)
        } else {
            let mut nonce = [0u8; 16];
            File::open("/dev/urandom")?.read_exact(&mut nonce)?;
            settings
                .reports
                .join(format!("run-{}", artifact::hex(&nonce)))
        };
        Ok(Self {
            base: settings.base,
            destination,
            automatic,
            suite: Suite {
                cases: vec![case],
                count: 1,
                parallel: 1,
            },
            checks,
            srt,
            selection,
            name,
            detached,
            rm,
            argv,
            options,
        })
    }
}

pub(crate) fn managed(args: impl Iterator<Item = OsString>) -> io::Result<u8> {
    let request = Request::parse(args).map_err(|_| invalid())?;
    if request.selection.is_some() {
        return container::new(request, false);
    }
    let (code, result) = perform(&request, None)?;
    println!("{result}");
    Ok(code)
}

fn perform(request: &Request, retained: Option<super::Layer<'_>>) -> io::Result<(u8, Value)> {
    let destination = request.destination.to_str().ok_or_else(invalid)?;
    let mut owned = None;
    let run = run_report(
        &request.base,
        &request.suite,
        destination,
        &mut owned,
        retained,
        request
            .selection
            .as_ref()
            .filter(|_| retained.is_none())
            .map(|s| s.sha256.as_str()),
    );

    let root = owned.ok_or_else(|| io::Error::other("managed run: cannot prepare new report"))?;
    let mut result = json!({"format_version":1,"complete":false,"status":"ERROR"});
    if let Some(sel) = &request.selection {
        result["environment_name"] = json!(sel.name);
        result["environment_sha256"] = json!(sel.sha256);
    }
    if let Some(n) = &request.name {
        result["container"] = json!(n);
    }
    if request.automatic {
        result["report_name"] = json!(root.file_name().and_then(|s| s.to_str()));
    }
    let failure = run
        .as_ref()
        .err()
        .and_then(io::Error::get_ref)
        .and_then(|err| err.downcast_ref::<super::CleanupFailure>());
    let branch = root.join("0001/.branch");
    let absent = matches!(artifact::present(&branch), Ok(false));
    let branch_pending = !absent || failure.is_some_and(|f| f.branch);
    if branch_pending || failure.is_some() {
        let resource = if branch_pending { "branch" } else { "cgroup" };
        let mut recovery = json!({"trial_id":"0001","resource":resource});
        if let Some(failure) = failure {
            if let Some(locator) = &failure.cgroup {
                recovery["cgroup"] = locator.clone();
            }
            if failure.children {
                recovery["children_unconfirmed"] = true.into();
            }
        }
        result["recovery_required"] = recovery;
    }
    if request.srt {
        result["subject"] = "srt_preflight".into();
        result["target_started"] = false.into();
    }
    let Ok(evidence) = journal::evidence(&root) else {
        result["error"] = "unverified_report".into();
        return Ok((1, result));
    };
    let view = &evidence.view;
    result["run_id"] = view["run_id"].clone();
    result["complete"] = view["complete"].clone();
    if let Some(layer) = retained {
        result["execution_role"] = json!(if layer.extra { "exec" } else { "main" });
        result["generation"] = json!(layer.generation);
        result["changes_scope"] = json!("shared_layer_snapshot");
    }
    if view["events"].as_array().is_some_and(|events| {
        events
            .iter()
            .any(|e| e["stage"] == "cleanup" && e["outcome"] != "ok")
    }) && result.get("recovery_required").is_none()
    {
        // An inconsistent receipt is not authority to name or remove anything.
        result["error"] = "unverified_recovery".into();
        return Ok((1, result));
    }
    if request.srt {
        // The tested nested runtime cannot establish a sandbox with the
        // mandatory nodev and socket policies. Even a future CLI returning
        // zero is not an enforcement receipt. Never fall back to bare exec.
        result["srt"] = match run {
            Ok((_, false)) => "probe_failed",
            Ok((_, true)) => "enforcement_unconfirmed",
            Err(_) => "probe_incomplete",
        }
        .into();
        result["probe_events"] = view["events"].clone();
    } else {
        // Do not start a new checker supervisor while recovery is pending.
        if result.get("recovery_required").is_none() {
            let policy = check::evaluate(&root, &evidence, &request.checks)?;
            result["status"] = match run {
                Ok((_, true)) => policy["status"].clone(),
                Ok((_, false)) => "FAIL".into(),
                Err(_) => "ERROR".into(),
            };
            result["policy"] = policy;
        }
        if let Some(observation) = evidence.observations.first() {
            result["behavior_coverage"] = observation.coverage.into();
            if let Some(service) = &observation.service {
                result["client_role"] = "test_client".into();
                result["service"] = service.clone();
            }
            if let Some(opened) = observation.model_open {
                result["model_open_observed"] = opened.into();
            }
        }
        result["events"] = view["events"].clone();
    }
    // Signals stay blocked until cleanup. A cancellation can arrive while
    // rechecking the sealed report or running the selected checks.
    if crate::trials::uninterrupted().is_err() {
        result["interrupted"] = true.into();
        result["status"] = "ERROR".into();
    }
    let code = u8::from(result["status"] != "PASS" || crate::trials::uninterrupted().is_err());
    Ok((code, result))
}
