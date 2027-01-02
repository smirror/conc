//! Evaluate only the sealed journal projection. Policy is selected by the
//! caller, never loaded from the report or its working tree.
mod import;
mod plugin;

use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    ffi::OsString,
    io,
    path::{Path, PathBuf},
};

const REQUIRED: [&str; 3] = ["complete", "execution", "cleanup"];

#[derive(Default)]
pub(crate) struct Options {
    profile: Option<String>,
    skip: BTreeSet<String>,
    plugin: Option<PathBuf>,
    srt: Option<PathBuf>,
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "invalid check options or evidence",
    )
}

impl Options {
    pub(crate) fn parse(mut args: impl Iterator<Item = OsString>) -> io::Result<Self> {
        let mut options = Self::default();
        while let Some(flag) = args.next() {
            let arg = args.next().filter(|s| !s.is_empty()).ok_or_else(invalid)?;
            match flag.to_str() {
                Some("--profile") if options.profile.is_none() => {
                    options.profile = Some(arg.into_string().map_err(|_| invalid())?);
                }
                Some("--skip") => {
                    if !options
                        .skip
                        .insert(arg.into_string().map_err(|_| invalid())?)
                    {
                        return Err(invalid());
                    }
                }
                Some("--plugin") if options.plugin.is_none() => options.plugin = Some(arg.into()),
                Some("--srt") if options.srt.is_none() => options.srt = Some(arg.into()),
                _ => return Err(invalid()),
            }
        }
        let optional = options.optional()?;
        if options
            .skip
            .iter()
            .any(|name| !optional.contains(&name.as_str()))
        {
            return Err(invalid());
        }
        Ok(options)
    }

    fn profile(&self) -> &str {
        self.profile.as_deref().unwrap_or("standard")
    }

    fn optional(&self) -> io::Result<&'static [&'static str]> {
        match self.profile() {
            "lifecycle" => Ok(&[]),
            "standard" => Ok(&["expectations"]),
            "strict" => Ok(&["expectations", "audit", "samples", "exit-zero"]),
            _ => Err(invalid()),
        }
    }
}

// Keep each trial's evidence and verdict, even if a different trial has
// missing evidence or a checker fails. The aggregate is not an exit code.
fn status(rows: &[Value]) -> &'static str {
    for flag in ["FAIL", "ERROR", "UNKNOWN"] {
        if rows.iter().any(|row| row["status"] == flag) {
            return flag;
        }
    }
    if rows.iter().any(|row| row["status"] == "PASS") {
        "PASS"
    } else {
        "ERROR"
    }
}

fn builtin(name: &str, view: &Value) -> Value {
    if name == "complete" {
        return json!({"status":if view["complete"] == true {"PASS"} else {"UNKNOWN"}});
    }
    let stage = match name {
        "execution" => "execute",
        "cleanup" => "cleanup",
        "expectations" => "check",
        "audit" => "enforce",
        "samples" => "observe",
        "exit-zero" => "stop",
        _ => return json!({"status":"ERROR"}),
    };
    let events = view["events"].as_array().map_or(&[][..], Vec::as_slice);
    let mut missing: BTreeSet<_> = events
        .iter()
        .filter_map(|e| e["trial_id"].as_str())
        .collect();
    let mut findings = Vec::new();
    for row in events.iter().filter(|e| e["stage"] == stage) {
        missing.remove(row["trial_id"].as_str().unwrap_or_default());
        let verdict = match row["outcome"].as_str() {
            Some("ok") if name == "exit-zero" => match row["exit"].as_u64() {
                Some(0) => "PASS",
                Some(_) => "FAIL",
                None => "UNKNOWN",
            },
            Some("ok") => "PASS",
            Some("failed" | "blocked" | "timeout" | "killed") => "FAIL",
            Some("error") if name == "cleanup" => "FAIL",
            Some("error") => "ERROR",
            _ => "UNKNOWN",
        };
        findings.push(
            json!({"seq":row["seq"],"trial_id":row["trial_id"],"status":verdict,
            "outcome":row["outcome"],"missing":row["missing"]}),
        );
    }
    // The current journal emits every stage for every trial. Even if a
    // future projection is sparse, a peer's evidence cannot fill the gap.
    for trial in missing {
        findings.push(json!({"trial_id":trial,"status":"UNKNOWN","missing":"stage_absent"}));
    }
    let verdict = if findings.is_empty() {
        "UNKNOWN"
    } else {
        status(&findings)
    };
    json!({"status":verdict,"findings":findings})
}

#[test]
fn a_peer_cannot_supply_missing_cleanup() {
    let view = json!({"complete":true, "events":[
        {"trial_id":"0001","stage":"execute","outcome":"ok"},
        {"trial_id":"0001","stage":"cleanup","outcome":"ok"},
        {"trial_id":"0002","stage":"execute","outcome":"ok"}
    ]});
    let result = builtin("cleanup", &view);
    assert_eq!(result["status"], "UNKNOWN");
    assert_eq!(result["findings"][1]["trial_id"], "0002");
}

fn observation_check(observations: &[crate::journal::Observation]) -> Value {
    let findings: Vec<_> = observations
        .iter()
        .map(|obs| {
            let mut row = json!({"trial_id":obs.trial_id,"coverage":obs.coverage});
            if let Some(open) = obs.model_open {
                row["model_open_observed"] = open.into();
            }
            if let Some(bound) = obs.listen_bound {
                row["bind_observed"] = bound.into();
            }
            let stopped = obs.service.as_ref().map(|s| s["stopped"].as_bool());
            if let Some(stop) = stopped {
                row["stopped"] = json!(stop);
            }
            let descendants = obs
                .service
                .as_ref()
                .and_then(|s| s["descendants"].as_bool());
            if let Some(found) = descendants {
                row["descendants"] = found.into();
            }
            if let Some(count) = obs.network_denials {
                row["observed_network_denials"] = count.into();
            }
            row["status"] = match stopped {
                _ if obs.network_denials.is_some_and(|count| count > 0) => "FAIL",
                _ if descendants == Some(true) => "FAIL",
                Some(Some(false)) => "FAIL",
                Some(None) => "UNKNOWN",
                _ if obs.coverage != "complete"
                    || obs.model_open == Some(false)
                    || obs.listen_bound == Some(false) =>
                {
                    "UNKNOWN"
                }
                _ => "PASS",
            }
            .into();
            row
        })
        .collect();
    json!({"check":"behavior", "required":true,"status":status(&findings),"findings":findings})
}

#[test]
fn observation_requirements_apply_to_each_trial() {
    let mut obs = [true, false].map(|open| crate::journal::Observation {
        trial_id: if open { "0001" } else { "0002" }.into(),
        coverage: "complete",
        model_open: Some(open),
        listen_bound: None,
        network_denials: None,
        service: Some(json!({"stopped":true})),
    });
    let row = observation_check(&obs);
    assert_eq!(row["findings"][0]["status"], "PASS");
    assert_eq!(row["findings"][1]["model_open_observed"], false);
    assert_eq!(row["status"], "UNKNOWN");
    obs[0].service = Some(json!({"stopped":false}));
    assert_eq!(observation_check(&obs)["status"], "FAIL");
}

pub(crate) fn evaluate(
    root: &Path,
    evidence: &crate::journal::Evidence,
    options: &Options,
) -> io::Result<Value> {
    let view = &evidence.view;
    let mut rows = Vec::new();
    for name in REQUIRED
        .into_iter()
        .chain(options.optional()?.iter().copied())
    {
        let mut row = if options.skip.contains(name) {
            json!({"status":"SKIPPED","reason":"explicit_exclusion"})
        } else {
            builtin(name, view)
        };
        row["check"] = name.into();
        row["required"] = REQUIRED.contains(&name).into();
        rows.push(row);
    }
    if !evidence.observations.is_empty() {
        rows.push(observation_check(&evidence.observations));
    }
    if let Some(path) = &options.srt {
        let mut row = import::load(path, view).unwrap_or_else(|_| json!({"status":"ERROR"}));
        row["check"] = "srt-violations".into();
        rows.push(row);
    }
    if let Some(path) = &options.plugin {
        let mut row = plugin::run(path, root, view).unwrap_or_else(|_| json!({"status":"ERROR"}));
        row["check"] = "plugin".into();
        rows.push(row);
    }
    Ok(
        json!({"format_version":1,"run_id":view["run_id"],"profile":options.profile(),
        "excluded":options.skip,"status":status(&rows),"checks":rows}),
    )
}

pub(crate) fn cli(verb: &str, mut args: impl Iterator<Item = OsString>) -> io::Result<u8> {
    let root = PathBuf::from(args.next().filter(|s| !s.is_empty()).ok_or_else(invalid)?);
    if verb == "check" && root == Path::new("--scope") {
        let path = args.next().filter(|s| !s.is_empty()).ok_or_else(invalid)?;
        if args.next().is_some() {
            return Err(invalid());
        }
        return crate::compare::scope::check(Path::new(&path));
    }
    let options = Options::parse(args)?;
    let evidence = crate::journal::evidence(&root)?;
    if verb == "import" {
        if options.profile.is_some() || !options.skip.is_empty() || options.plugin.is_some() {
            return Err(invalid());
        }
        let path = options.srt.ok_or_else(invalid)?;
        let capture = import::load(&path, &evidence.view).map_err(|_| invalid())?;
        println!("{capture}");
        return Ok(0);
    }
    let report = evaluate(&root, &evidence, &options)?;
    println!("{report}");
    Ok(u8::from(report["status"] != "PASS"))
}
