use super::{fixed, fs, hash, json, Report, Value};

fn audited_diagnostic(outcome: &str, proof: &str, supervisor: u8) -> Report {
    let report = Report::new(
        &format!("audit-{outcome}-{proof}-{supervisor}"),
        Some(3),
        true,
    );
    // Start with a valid kill case and matching, non-injected stop receipts.
    fixed(&report, "diagnostic");
    let dir = report.0.join("0001");
    let read =
        |name: &str| serde_json::from_slice::<Value>(&fs::read(dir.join(name)).unwrap()).unwrap();
    let mut case = read("case.json");
    let mut result = read("result.json");
    let mut rows = read("events.json");
    let end_path = report.0.join("run-end.json");
    let mut end: Value = serde_json::from_slice(&fs::read(&end_path).unwrap()).unwrap();
    let trial = &mut end["trials"][0];
    case["audit"] = true.into();
    case["config"]["limits"] = json!({"memory_bytes":67108864});
    fs::write(dir.join("config.json"), case["config"].to_string()).unwrap();

    let mut checks = json!({});
    let mut receipt = vec![];
    for (key, requested) in [
        ("pid", "isolated"),
        ("uts", "isolated"),
        ("mnt", "isolated"),
        ("ipc", "isolated"),
        ("procfs", "true"),
        ("rootfs", "selected"),
        ("timeout_ms", "3000"),
        ("memory.max", "67108864"),
    ] {
        let (observed, status) = match (key, outcome) {
            ("memory.max", "different") => (Some("33554432"), outcome),
            ("memory.max", "unknown") => (None, outcome),
            _ => (Some(requested), "match"),
        };
        let mut check = json!({"requested":requested,"observed":observed,"status":status});
        checks[key] = check.clone();
        check["property"] = key.into();
        check["source"] = "fixture".into();
        receipt.push(check);
    }
    result["audit"] = json!({"outcome":outcome,"checks":checks});
    let audit = json!({"verified":outcome=="verified","checks":receipt});
    rows[1]["missing"] = Value::Null;
    if outcome == "verified" {
        rows[1]["outcome"] = "ok".into();
    } else {
        fs::write(dir.join("stdout"), "").unwrap();
        result["stdout_sha256"] = hash("").into();
        result["exit"] = supervisor.into();
        rows[1]["outcome"] = "blocked".into();
        if outcome == "unknown" {
            rows[1]["outcome"] = "unknown".into();
            rows[1]["missing"] = "insufficient_evidence".into();
        }
        // Even a forged pair of stop receipts leaves the projection unchanged.
        for row in &mut rows.as_array_mut().unwrap()[2..=5] {
            row["outcome"] = "not_run".into();
            row["missing"] = "not_run".into();
            row.as_object_mut().unwrap().remove("exit");
        }
    }
    if !matches!(proof, "pair" | "file") {
        fs::remove_file(dir.join("observation.json")).unwrap();
    }
    if !matches!(proof, "pair" | "status") {
        let stop = result
            .as_object_mut()
            .unwrap()
            .remove("termination")
            .unwrap();
        match proof {
            "none" | "file" => (),
            "execution" => fs::write(dir.join("execution.json"), stop.to_string()).unwrap(),
            "executed" => result["executed"] = true.into(),
            "trace" => fs::write(dir.join("trace.json"), "{}").unwrap(),
            "samples" => {
                fs::write(dir.join("samples.json"), "[]").unwrap();
                trial["samples_sha256"] = hash("[]").into();
            }
            "application_exit" | "fired_count" => result[proof] = 0.into(),
            "files" => result[proof] = json!({}),
            "trace_sha256" => result[proof] = hash("{}").into(),
            _ => unreachable!(),
        }
    }
    for (name, value) in [
        ("case", case),
        ("result", result),
        ("events", rows),
        ("audit", audit),
    ] {
        let text = value.to_string();
        trial[format!("{name}_sha256")] = hash(&text).into();
        fs::write(dir.join(format!("{name}.json")), text).unwrap();
    }
    fs::write(end_path, end.to_string()).unwrap();
    report
}

#[test]
fn refused_audit_diagnostics_cannot_have_target_evidence() {
    for outcome in ["different", "unknown"] {
        for proof in [
            "none",
            "pair",
            "file",
            "status",
            "execution",
            "executed",
            "trace",
            "samples",
            "application_exit",
            "fired_count",
            "files",
            "trace_sha256",
        ] {
            let report = audited_diagnostic(outcome, proof, 125);
            let code = if proof == "none" { 1 } else { 2 };
            report.read("inspect", code);
            report.read("export", code);
        }
    }
}

#[test]
fn startup_cancellation_is_not_target_execution() {
    // Refusal can be published just before the pending signal is resolved.
    // Only the supervisor status changes, never the no-target invariant.
    for outcome in ["different", "unknown"] {
        for exit in [130, 143, 129, 131, 124, 0, 126, 127, 137] {
            for proof in ["none", "pair"] {
                let report = audited_diagnostic(outcome, proof, exit);
                let valid = matches!(exit, 124 | 129..=131 | 143) && proof == "none";
                let code = if valid { 1 } else { 2 };
                let view = report.read("inspect", code);
                report.read("export", code);
                if valid {
                    let events = &serde_json::from_str::<Value>(&view).unwrap()["events"];
                    assert_eq!(events[3]["outcome"], "not_run");
                    assert!(events[4].get("exit").is_none());
                }
            }
        }
    }
}

#[test]
fn verified_audit_diagnostics_still_require_the_requested_stop() {
    for (proof, code) in [("pair", 1), ("none", 2)] {
        let report = audited_diagnostic("verified", proof, 0);
        report.read("inspect", code);
        report.read("export", code);
    }
}
