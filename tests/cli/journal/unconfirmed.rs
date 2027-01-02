use super::{fixed, fs, hash, json, Report, Value};

fn diagnostic(termination: bool, variant: &str) -> Report {
    let report = Report::new(
        &format!("unconfirmed-{termination}-{variant}"),
        Some(3),
        true,
    );
    let (fixture, expected, other) = if termination {
        ("diagnostic", "observation.json", "execution.json")
    } else {
        ("command_diagnostic", "execution.json", "observation.json")
    };
    fixed(&report, fixture);
    let dir = report.0.join("0001");
    let read =
        |name: &str| serde_json::from_slice::<Value>(&fs::read(dir.join(name)).unwrap()).unwrap();
    let mut case = read("case.json");
    let mut result = read("result.json");
    let mut rows = read("events.json");
    let stop = read(expected);
    fs::remove_file(dir.join(expected)).unwrap();
    result.as_object_mut().unwrap().remove("inspection_error");
    result.as_object_mut().unwrap().remove("termination");
    result["exit"] = 127.into();
    result["trial_error"] = "execution not confirmed (supervisor exit 127)".into();
    let mut missing = "execution_unconfirmed";
    match variant {
        "absent" => (),
        "added" => fs::write(dir.join(expected), stop.to_string()).unwrap(),
        "wrong_kind" => fs::write(dir.join(other), stop.to_string()).unwrap(),
        "stopped" | "stopped_wrong_kind" | "uncollected" | "missing_status" => {
            // Interrupted before collection: a receipt may still be mid-write.
            for stream in ["stdout", "stderr"] {
                fs::remove_file(dir.join(stream)).unwrap();
            }
            let name = if variant == "stopped_wrong_kind" {
                other
            } else {
                expected
            };
            fs::write(dir.join(name), "{").unwrap();
            let error = match variant {
                "missing_status" => "execution not confirmed (supervisor exit 127)",
                "uncollected" => {
                    missing = "trial_error";
                    "unrecognized private failure"
                }
                _ => {
                    missing = "supervisor_stopped";
                    "supervisor stopped; trials interrupted"
                }
            };
            result = json!({"matched":false,"cleanup_ok":true,"trial_error":error});
        }
        "exit_mismatch" => result["exit"] = 126.into(),
        "inspection" => result["inspection_error"] = "private-diagnostic".into(),
        "invalid_inspection" => result["inspection_error"] = false.into(),
        "stopped_with_status" => {
            result["trial_error"] = "supervisor stopped".into();
            missing = "supervisor_stopped";
        }
        "record" => {
            case["command"] = json!(["/bin/save"]);
            case["record"] = json!({"seconds":7,"byte":1});
            case["expect"] = json!({"exit":0,"fired_count":0});
        }
        "application_exit" => result["application_exit"] = 0.into(),
        "termination" => result["termination"] = stop,
        "executed" => result["executed"] = true.into(),
        "service" => {
            result["service"] = json!({"ready":true,"requested":true,"response_valid":true,"waited":true,"stop_sent":true,"stopped":true})
        }
        _ => unreachable!(),
    }
    // A supervisor status never becomes a target exit.
    rows[4].as_object_mut().unwrap().remove("exit");
    for i in [3, 4] {
        rows[i]["outcome"] = "unknown".into();
        rows[i]["missing"] = missing.into();
    }
    rows[5]["outcome"] = "not_run".into();
    rows[5]["missing"] = "not_run".into();
    rows[6]["missing"] = missing.into();

    let path = report.0.join("run-end.json");
    let mut end: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for (name, value) in [("case", case), ("result", result), ("events", rows)] {
        let text = value.to_string();
        end["trials"][0][format!("{name}_sha256")] = hash(&text).into();
        fs::write(dir.join(format!("{name}.json")), text).unwrap();
    }
    fs::write(path, end.to_string()).unwrap();
    report
}

#[test]
fn unconfirmed_execution_requires_absent_stop_receipts() {
    for termination in [false, true] {
        for (variant, code) in [
            ("absent", 1),
            ("added", 2),
            ("wrong_kind", 2),
            ("stopped", 1),
            ("stopped_wrong_kind", 2),
            ("stopped_with_status", 2),
            ("inspection", 1),
            ("invalid_inspection", 2),
            ("uncollected", 1),
            ("missing_status", 2),
            ("exit_mismatch", 2),
            ("record", 2),
            ("application_exit", 2),
            ("termination", 2),
            ("executed", 2),
            ("service", 2),
        ] {
            if termination && variant == "record" {
                continue; // Recording and termination are mutually exclusive.
            }
            let report = diagnostic(termination, variant);
            let inspected = report.read("inspect", code);
            let exported = report.read("export", code);
            if code == 1 {
                let view: Value = serde_json::from_str(&inspected).unwrap();
                let events: Vec<Value> = exported
                    .lines()
                    .map(|line| serde_json::from_str(line).unwrap())
                    .collect();
                assert_eq!(view["complete"], false);
                assert_eq!(view["events"], json!(events));
                assert_eq!(events[4]["outcome"], "unknown");
                assert!(events[4].get("exit").is_none());
            }
        }
    }
}
