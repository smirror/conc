//! Only typed, validated reports may cross the activity projection boundary.
mod delta;
use super::{invalid, present, read_with_activity, store};
use crate::behavior::{Action, Basis, Event, Family, FileAction, Protocol, Report, ResultKind};
use serde::{Deserialize, Deserializer};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{io, path::Path};

// Old receipts omit this field. An explicit null is not a seal.
pub(super) fn digest_field<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

pub(super) fn load(
    dir: &Path,
    case: &Value,
    result: &Value,
) -> io::Result<(Option<String>, Option<Report>)> {
    let path = dir.join("behavior.json");
    let requested = case["behavior"] == true;
    let unstarted = result["preparation_failed"] == true
        || (case["audit"] == true
            && result.get("audit").is_some()
            && result["audit"]["outcome"] != "verified");
    if !present(&path)? {
        if requested && !unstarted && result.get("trial_error").is_none() {
            return Err(invalid());
        }
        return Ok((None, None));
    }
    if !requested || unstarted {
        return Err(invalid());
    }
    // Never reopen the path between validating the report and hashing it.
    let bytes = store::load_bytes(&path, 2 * 1024 * 1024)?;
    if bytes.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return Err(invalid());
    }
    let report: Report = serde_json::from_slice(&bytes)?;
    report.validate()?;
    if let Some(r) = &report.resources {
        verify_samples(dir, case, result, r)?;
    }
    let mut root = 1;
    for event in &report.events {
        match event {
            Event::Replaced { actor, by } if *actor == root => root = *by,
            Event::Exit {
                actor,
                code,
                signal,
                ..
            } if *actor == root && result.get("trial_error").is_none() => {
                // An unconfirmed supervisor status is not a target exit. A failed
                // inspection, on the other hand, still has a verified stop.
                let execution;
                let stop = if case["termination"].is_null() {
                    execution = store::load::<Value>(&dir.join("execution.json"))?;
                    crate::scenario::verify_stop(
                        case,
                        &execution,
                        u8::deserialize(&result["exit"])?,
                    )?;
                    &execution
                } else {
                    &result["termination"]
                };
                verify_exit(stop, &result["exit"], *code, *signal)?;
            }
            Event::Network { .. } => verify_network(&case["config"], event)?,
            _ => {}
        }
    }
    Ok((
        Some(crate::artifact::hex(&Sha256::digest(&bytes))),
        Some(report),
    ))
}

// A sealed maximum must also agree with the independently recorded series.
// A missing, partial or failed observation is not a zero-length measurement.
fn verify_samples(
    dir: &Path,
    case: &Value,
    result: &Value,
    r: &crate::behavior::Resources,
) -> io::Result<()> {
    if result.get("trial_error").is_some() {
        return Ok(());
    }
    if case["monitor"] == true {
        let series: Value = store::load(&dir.join("samples.json"))?;
        let samples = series["samples"].as_array().ok_or_else(invalid)?;
        check_series(samples, series["truncated"] != false, r)
    } else {
        check_series(&[], false, r)
    }
}

fn check_series(
    samples: &[Value],
    truncated: bool,
    r: &crate::behavior::Resources,
) -> io::Result<()> {
    let mut max = None;
    let mut missing = truncated;
    for sample in samples {
        let cpu = sample["cpu_usage_us"].as_u64();
        let memory = sample["memory_bytes"].as_u64();
        if cpu
            .zip(r.cpu_total_us)
            .is_some_and(|(seen, total)| seen > total)
            || memory
                .zip(r.memory_peak_bytes)
                .is_some_and(|(seen, peak)| seen > peak)
        {
            return Err(invalid());
        }
        missing |= memory.is_none();
        max = max.max(memory);
    }
    if samples.len() != r.sample_count as usize
        || (if missing { None } else { max }) != r.sampled_max_bytes
    {
        return Err(invalid());
    }
    Ok(())
}

fn verify_exit(stop: &Value, exit: &Value, code: Option<u8>, signal: Option<u8>) -> io::Result<()> {
    // A deadline overrides the supervisor code with 124, even if the target
    // raced the kill and exited voluntarily. The wait signal remains exact.
    if stop["signal"] != json!(signal)
        || (signal.is_none() && stop["timed_out"] != true && *exit != json!(code))
    {
        return Err(invalid());
    }
    Ok(())
}

fn verify_network(config: &Value, event: &Event) -> io::Result<()> {
    let Event::Network {
        action,
        family,
        protocol,
        port,
        outcome,
        basis,
        ..
    } = *event
    else {
        return Ok(());
    };
    let access = &config["access"];
    if access.is_null() {
        return if basis.is_none() {
            Ok(())
        } else {
            Err(invalid())
        };
    }
    let service = config["service"]["port"].as_u64();
    // The private peer's Landlock grant is port-wide, not address-specific.
    let peer = (access["synthetic_peer"] == true).then_some(9001);
    let listen = access["listen"].as_u64();
    let connect_granted = port.is_some_and(|p| Some(u64::from(p)) == service || Some(p) == peer);
    let bind_granted = port.is_some_and(|p| Some(u64::from(p)) == listen);
    let stream_allowed =
        (service.is_some() || peer.is_some() || listen.is_some()) && family == Family::Ipv4;
    // Report::validate binds each denial basis to its action and protocol.
    // A failed syscall alone is never proof of a policy refusal. Unknown
    // protocol does not identify the socket type tested by seccomp.
    let consistent = match basis {
        Some(Basis::SocketFilter) => !(stream_allowed && protocol == Protocol::Tcp),
        Some(Basis::TcpPort) => !connect_granted,
        Some(Basis::TcpBind) => !bind_granted,
        None if matches!(outcome, ResultKind::Ok | ResultKind::Pending) => match action {
            Action::Socket => stream_allowed && protocol != Protocol::Udp,
            Action::Connect if protocol == Protocol::Tcp && port.is_some() => connect_granted,
            Action::Bind if protocol == Protocol::Tcp => family == Family::Ipv4 && bind_granted,
            _ => true,
        },
        _ => true,
    };
    if !consistent {
        return Err(invalid());
    }
    Ok(())
}

fn coverage(report: Option<&Report>, result: &Value) -> (&'static str, Option<Vec<Value>>) {
    let Some(report) = report else {
        return ("unknown", None);
    };
    let changes = if report.version() == 2
        && result.get("inspection_error").is_none()
        && result.get("trial_error").is_none()
    {
        delta::project(result)
    } else {
        None
    };
    let complete = report.complete() && (report.version() == 1 || changes.is_some());
    (if complete { "complete" } else { "partial" }, changes)
}

pub(crate) struct Observation {
    pub trial_id: String,
    pub coverage: &'static str,
    pub model_open: Option<bool>,
    pub listen_bound: Option<bool>,
    pub network_denials: Option<usize>,
    pub service: Option<Value>,
}

impl Observation {
    pub(super) fn new(id: &str, case: &Value, report: Option<&Report>, result: &Value) -> Self {
        let model_open = crate::scenario::service::required_open(case).map(|path| {
            let model_id = crate::artifact::hex(&Sha256::digest(path));
            report.is_some_and(|r| {
                r.events.iter().any(|e| {
                    matches!(e, Event::File {
                        actor: 1, action: FileAction::Read,
                        path_id: Some(path), outcome: ResultKind::Ok,
                    } if *path == model_id)
                })
            })
        });
        let listen_bound = case["config"]["access"]["listen"].as_u64().map(|port| {
            report.is_some_and(|r| r.events.iter().any(|event| matches!(event,
                Event::Network { action: Action::Bind, family: Family::Ipv4, protocol: Protocol::Tcp,
                    port: Some(actual), outcome: ResultKind::Ok, .. } if u64::from(*actual) == port)))
        });
        Self {
            trial_id: id.to_owned(),
            network_denials: case["config"]["exchange"]
                .get("post_sha256")
                .and(report)
                .map(|r| {
                    r.events
                        .iter()
                        .filter(|event| {
                            matches!(
                                event,
                                Event::Network {
                                    outcome: ResultKind::Denied,
                                    ..
                                }
                            )
                        })
                        .count()
                }),
            listen_bound,
            coverage: coverage(report, result).0,
            model_open,
            service: (!case["lifecycle"].is_null() && case["lifecycle"] != "live-http")
                .then(|| result["service"].clone()),
        }
    }
}

#[test]
fn model_open_requires_the_registered_input_and_target() {
    let case = json!({"lifecycle":"offline-llm"});
    let id = crate::artifact::hex(&Sha256::digest(b"/input/model.bin"));
    let mut report: Report = serde_json::from_value(json!({"format_version":1,
        "events":[],"gaps":[]}))
    .unwrap();
    for (actor, path, outcome, expected) in [
        (2, &id, ResultKind::Ok, false),
        (1, &id, ResultKind::Denied, false),
        (1, &"0".repeat(64), ResultKind::Ok, false),
        (1, &id, ResultKind::Ok, true),
    ] {
        report.events = vec![Event::File {
            actor,
            action: FileAction::Read,
            path_id: Some(path.clone()),
            outcome,
        }];
        let obs = Observation::new("0001", &case, Some(&report), &Value::Null);
        assert_eq!(obs.model_open, Some(expected));
    }
}

pub(crate) fn activity(root: &Path) -> io::Result<Value> {
    let mut trials = Vec::new();
    let mut complete = true;
    let view = read_with_activity(root, |trial_id, _, behavior, result| {
        let v2 = behavior
            .as_ref()
            .is_some_and(|report| report.version() == 2);
        let (coverage, final_changes) = coverage(behavior.as_ref(), result);
        complete &= coverage == "complete";
        let mut trial = json!({
            "trial_id": trial_id, "coverage": coverage, "behavior": behavior,
            "final_changes": final_changes,
        });
        if result.get("container_execution").is_some() {
            trial["changes_scope"] = "shared_layer_snapshot".into();
            trial["change_attribution"] = "unknown".into();
        }
        if v2
            && result.get("service").is_some()
            && result.get("trial_error").is_none()
            && result.get("inspection_error").is_none()
        {
            // Service proof was type-checked by scenario::verify_result.
            trial["service"] = result["service"].clone();
            trial["client_role"] = "test_client".into();
        }
        trials.push(trial);
    })
    .map_err(|_| invalid())?;
    let mut projection = json!({
        "format_version": 1,
        "run_id": view.run_id,
        "complete": complete && view.complete && view.run_id.is_some(),
    });
    projection["trials"] = Value::Array(trials);
    Ok(projection)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incomplete_samples_retain_tick_count_and_bound_totals() {
        let mut r = crate::behavior::Resources {
            sample_count: 3,
            ..Default::default()
        };
        let series = [
            json!({"memory_bytes":3}),
            json!({"memory_bytes":null,"cpu_usage_us":7}),
            json!({"memory_bytes":5}),
        ];
        assert!(check_series(&series, false, &r).is_ok());
        r.sample_count = 0;
        assert!(check_series(&series, false, &r).is_err());
        r.sample_count = 3;
        r.cpu_total_us = Some(6);
        assert!(check_series(&series, false, &r).is_err());
        r.cpu_total_us = Some(7);
        let full = vec![json!({"memory_bytes":3}); 3];
        assert!(check_series(&full, true, &r).is_ok());
        r.sampled_max_bytes = Some(3);
        assert!(check_series(&full, true, &r).is_err());
        assert!(check_series(&full, false, &r).is_ok());
    }

    #[test]
    fn root_status_distinguishes_exit_signal_and_deadline() {
        let normal = json!({"signal": null, "timed_out": false});
        let killed = json!({"signal": 9, "timed_out": false});
        let timeout = json!({"signal": 9, "timed_out": true});
        assert!(verify_exit(&normal, &json!(0), Some(42), None).is_err());
        assert!(verify_exit(&normal, &json!(137), Some(137), None).is_ok());
        assert!(verify_exit(&normal, &json!(137), None, Some(9)).is_err());
        assert!(verify_exit(&killed, &json!(137), Some(137), None).is_err());
        assert!(verify_exit(&killed, &json!(137), None, Some(9)).is_ok());
        assert!(verify_exit(&timeout, &json!(124), None, Some(9)).is_ok());
        assert!(verify_exit(&timeout, &json!(124), None, Some(15)).is_err());
    }

    #[test]
    fn listen_grants_ipv4_stream_and_bind_but_not_connect() {
        let config = json!({"access": {"listen": 8080}});
        let check = |action, port: Option<u16>, outcome, basis| {
            verify_network(
                &config,
                &Event::Network {
                    actor: 1,
                    action,
                    family: Family::Ipv4,
                    protocol: Protocol::Tcp,
                    address: port.map(|_| std::net::Ipv4Addr::LOCALHOST.into()),
                    port,
                    outcome,
                    basis,
                },
            )
            .is_ok()
        };
        let ok = |action, port| check(action, port, ResultKind::Ok, None);
        let denied = |action, port, basis| check(action, port, ResultKind::Denied, Some(basis));
        assert!(ok(Action::Socket, None));
        assert!(!denied(Action::Socket, None, Basis::SocketFilter));
        assert!(ok(Action::Bind, Some(8080)));
        assert!(!denied(Action::Bind, Some(8080), Basis::TcpBind));
        assert!(check(Action::Bind, Some(8080), ResultKind::Failed, None));
        assert!(!ok(Action::Bind, Some(0)));
        assert!(denied(Action::Bind, Some(0), Basis::TcpBind));
        assert!(!ok(Action::Connect, Some(8080)));
        assert!(denied(Action::Connect, Some(8080), Basis::TcpPort));
    }

    #[test]
    fn refusal_requires_access_and_an_ungranted_port() {
        let config = json!({"access": {"synthetic_peer": true}, "service": {"port": 9000}});
        let connect = |port, outcome, basis| Event::Network {
            actor: 1,
            action: Action::Connect,
            family: Family::Ipv4,
            protocol: Protocol::Tcp,
            address: Some(std::net::Ipv4Addr::LOCALHOST.into()),
            port: Some(port),
            outcome,
            basis,
        };
        let denied = |port| connect(port, ResultKind::Denied, Some(Basis::TcpPort));
        assert!(verify_network(&config, &denied(9000)).is_err());
        assert!(verify_network(&config, &denied(9001)).is_err());
        assert!(verify_network(&config, &denied(9002)).is_ok());
        assert!(verify_network(&json!({}), &denied(9002)).is_err());
        assert!(verify_network(&config, &connect(9000, ResultKind::Failed, None)).is_ok());
    }
}
