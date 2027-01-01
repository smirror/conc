use super::{fixed, fs, json, Command, Report, Value, RUN};

fn fixture(label: &str) -> (Report, Value) {
    let report = Report::new(label, Some(3), true);
    fixed(&report, "none");
    let capture = json!({
        "format_version":1,"source":"srt","run_id":RUN,
        "records":[{"ordinal":1,"source":"srt","run_id":RUN,"trial_id":"0001",
            "event":{"line":"private-line: denied /private-path", "timestamp":1700000000000_u64,
                "command":format!("touch {}",report.0.join("private-marker").display()),
                "encodedCommand":"private-encoded"}}]
    });
    (report, capture)
}

fn import(report: &Report, code: i32) -> Value {
    let before = report.artifacts();
    let output = Command::new(env!("CARGO_BIN_EXE_terra"))
        .arg("import")
        .arg(&report.0)
        .arg("--srt")
        .arg(report.0.join("private-capture"))
        .output()
        .unwrap();
    assert_eq!(
        before,
        report.artifacts(),
        "report or capture changed, or a command ran"
    );
    assert_eq!(output.status.code(), Some(code), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(!stderr.contains("private-") && !stderr.contains('/'));
    if code == 2 {
        assert!(output.stdout.is_empty() && !stderr.trim().is_empty());
        Value::Null
    } else {
        assert!(stderr.is_empty());
        serde_json::from_slice(&output.stdout).unwrap()
    }
}

#[test]
fn external_reports_are_redacted_and_silence_is_unknown() {
    let (report, mut capture) = fixture("import-redaction");
    let path = report.0.join("private-capture");
    let mut second = capture["records"][0].clone();
    second["ordinal"] = 2.into();
    second["event"] = json!({"line":"private-text: no attempts", "timestamp":42});
    capture["records"].as_array_mut().unwrap().push(second);
    fs::write(&path, capture.to_string()).unwrap();
    let mut expected = json!({
        "format_version":1,"source":"srt","run_id":RUN,"status":"FAIL",
        "coverage":"external_violation_reports_only",
        "gaps":["capture_completeness_unknown","enforcement_unknown"],
        "observations":[
            {"ordinal":1,"trial_id":"0001","category":"reported_violation"},
            {"ordinal":2,"trial_id":"0001","category":"reported_violation"}]
    });
    assert_eq!(import(&report, 0), expected);
    capture["records"] = json!([]);
    fs::write(path, capture.to_string()).unwrap();
    expected["status"] = "UNKNOWN".into();
    expected["observations"] = json!([]);
    assert_eq!(import(&report, 0), expected);
}

#[test]
fn invalid_or_mixed_captures_fail_without_partial_output() {
    let (report, capture) = fixture("import-invalid");
    let path = report.0.join("private-capture");
    let other = "a".repeat(32);
    for (pointer, bad) in [
        ("/format_version", json!(2)),
        ("/source", json!("private-source")),
        ("/run_id", json!(other)),
        ("/records/0/run_id", json!(other)),
        ("/records/0/source", json!("private-source")),
        ("/records/0/trial_id", json!("0002")),
        ("/records/0/ordinal", json!(0)),
        ("/records/0/event", json!(["private-line", 42, "", ""])),
        ("/records/0/event/timestamp", json!(null)),
        ("/records/0/event/line", json!(false)),
        ("/records/0/event/command", json!([])),
    ] {
        let mut data = capture.clone();
        *data.pointer_mut(pointer).unwrap() = bad;
        fs::write(&path, data.to_string()).unwrap();
        import(&report, 2);
    }
    for pointer in ["", "/records/0", "/records/0/event"] {
        let mut data = capture.clone();
        data.pointer_mut(pointer).unwrap()["private-unknown"] = true.into();
        fs::write(&path, data.to_string()).unwrap();
        import(&report, 2);
    }
    let mut repeated = capture.clone();
    repeated["records"]
        .as_array_mut()
        .unwrap()
        .push(capture["records"][0].clone());
    fs::write(&path, repeated.to_string()).unwrap();
    import(&report, 2);
    for raw in [
        "{".to_owned(),
        capture.to_string().replacen("{", "{\"source\":\"srt\",", 1),
        format!("{capture}{}", " ".repeat(1024 * 1024)),
    ] {
        fs::write(&path, raw).unwrap();
        import(&report, 2);
    }
    fs::write(report.0.join("target"), capture.to_string()).unwrap();
    fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink("target", path).unwrap();
    import(&report, 2);
}
