use super::{fixed, fs, hash, json, Report, Value};

// Re-seal the result and the projected exit together. Check the marker
// against the stop evidence, not just against an unchanged checksum.
fn check(fixture: &str, exit: u8, marker: Option<Value>, damage: &str, valid: bool) {
    let mismatch = fixture == "none" && exit != 0;
    let report = Report::new("confirmation", Some(3), !mismatch);
    fixed(&report, fixture);
    let dir = report.0.join("0001");
    let read =
        |name: &str| serde_json::from_slice::<Value>(&fs::read(dir.join(name)).unwrap()).unwrap();
    let case = read("case.json");
    let mut result = read("result.json");
    let mut events = read("events.json");
    if let Some(value) = marker {
        result["executed"] = value;
    }
    result["exit"] = exit.into();
    let target_exit = if fixture == "recorder" { 0 } else { exit };
    events[4]["exit"] = target_exit.into();
    let path = report.0.join("run-end.json");
    let mut end: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    if mismatch {
        // Reserved exits are never allowed as expectations. A confirmed
        // spontaneous exit is a completed mismatch, not a runtime error.
        events[5]["outcome"] = "failed".into();
        end["trials"][0]["matched"] = false.into();
    }
    match damage {
        "" => (),
        "deadline" | "kill" | "both" => {
            result["termination"]["timed_out"] = (damage != "kill").into();
            result["termination"]["injected"] = (damage != "deadline").into();
            result["termination"]["signal"] = 9.into();
            events[4]["outcome"] = if damage == "kill" {
                "killed"
            } else {
                "timeout"
            }
            .into();
            events[4].as_object_mut().unwrap().remove("exit");
            fs::write(
                dir.join("observation.json"),
                result["termination"].to_string(),
            )
            .unwrap();
        }
        "injected" => {
            result["termination"]["injected"] = true.into();
            fs::write(
                dir.join("observation.json"),
                result["termination"].to_string(),
            )
            .unwrap();
        }
        "unexpected_samples" => {
            fs::write(dir.join("samples.json"), "{}").unwrap();
            end["trials"][0]["samples_sha256"] = hash("{}").into();
        }
        "verdict" => result["change_mismatches"] = json!([]),
        "other_content" => result["contents"]["data/value"] = hash("not the saved value").into(),
        "partial_diff" => {
            result.as_object_mut().unwrap().remove("contents");
        }
        "no_diff" => {
            for name in ["changes", "contents"] {
                result.as_object_mut().unwrap().remove(name);
            }
        }
        _ => unreachable!(),
    }
    for (name, value) in [("case", case), ("result", result), ("events", events)] {
        let text = value.to_string();
        end["trials"][0][format!("{name}_sha256")] = hash(&text).into();
        fs::write(dir.join(format!("{name}.json")), text).unwrap();
    }
    fs::write(path, end.to_string()).unwrap();
    let code = if !valid {
        2
    } else if fixture == "none" {
        0
    } else {
        1
    };
    let view = report.read("inspect", code);
    let lines = report.read("export", code);
    if valid {
        let view: Value = serde_json::from_str(&view).unwrap();
        let events: Vec<Value> = lines
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        assert_eq!(view["events"], json!(events));
        assert_eq!(events[3]["outcome"], "ok");
        if matches!(damage, "deadline" | "kill") {
            assert!(events[4].get("exit").is_none());
        } else {
            assert_eq!(events[4]["exit"], target_exit);
        }
    }
}

#[test]
fn execution_confirmation_is_independent_of_the_checker() {
    for fixture in ["command_diagnostic", "diagnostic", "none", "recorder"] {
        let exit = if fixture == "recorder" { 3 } else { 0 };
        check(fixture, exit, None, "", true);
        for marker in [json!(false), json!(true), Value::Null, json!("unknown")] {
            check(fixture, exit, Some(marker), "", false);
        }
        if fixture != "recorder" {
            for exit in 125..=127 {
                check(fixture, exit, Some(json!(true)), "", true);
                check(fixture, exit, None, "", false);
                check(fixture, exit, Some(json!(false)), "", false);
            }
        }
    }
    check("diagnostic", 127, Some(json!(true)), "injected", false);
    check("diagnostic", 124, None, "deadline", true);
    check("diagnostic", 137, None, "kill", true);
    check("diagnostic", 124, None, "both", false);
    check("recorder", 3, None, "no_diff", true);
    check("recorder", 3, None, "other_content", false);
    check("command_diagnostic", 0, None, "no_diff", true);
    for damage in ["verdict", "partial_diff", "unexpected_samples"] {
        check("command_diagnostic", 0, None, damage, false);
    }
}
