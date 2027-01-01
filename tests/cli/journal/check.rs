use super::{fixed, fs, json, Command, Report, Value, RUN};

fn check(report: &Report, options: &[&str], code: i32) -> Value {
    let before = report.artifacts();
    let out = Command::new(env!("CARGO_BIN_EXE_terra"))
        .arg("check")
        .arg(&report.0)
        .args(options)
        .output()
        .unwrap();
    assert_eq!(before, report.artifacts());
    assert!(!report.0.join("private-command").exists());
    assert_eq!(out.status.code(), Some(code), "{options:?} {out:?}");
    for bytes in [&out.stdout, &out.stderr] {
        let s = String::from_utf8_lossy(bytes);
        assert!(!s.contains("private-") && !s.contains(report.0.to_str().unwrap()));
    }
    if code == 2 {
        assert!(out.stdout.is_empty() && !out.stderr.is_empty());
        return Value::Null;
    }
    assert!(out.stderr.is_empty());
    serde_json::from_slice(&out.stdout).unwrap()
}

fn result<'a>(report: &'a Value, name: &str) -> &'a Value {
    report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["check"] == name)
        .unwrap()
}

#[test]
fn select_checks_without_changing_collection_or_reexecuting() {
    let report = Report::new("policy", Some(3), true);
    fixed(&report, "none");
    let default = check(&report, &[], 0);
    assert_eq!(default["run_id"], RUN);
    assert_eq!(result(&default, "expectations")["status"], "PASS");
    let strict = check(&report, &["--profile", "strict"], 1);
    assert_eq!(strict["status"], "UNKNOWN");
    assert_eq!(
        result(&strict, "samples")["findings"][0]["missing"],
        "not_requested"
    );
    assert_eq!(result(&strict, "audit")["status"], "UNKNOWN");
    let skipped = check(
        &report,
        &[
            "--profile",
            "strict",
            "--skip",
            "samples",
            "--skip",
            "audit",
        ],
        0,
    );
    assert_eq!(skipped["excluded"], json!(["audit", "samples"]));
    assert_eq!(result(&skipped, "samples")["status"], "SKIPPED");
    assert_eq!(result(&skipped, "exit-zero")["findings"][0]["seq"], 5);
    for name in ["complete", "execution", "cleanup", "private-unknown", ""] {
        check(&report, &["--skip", name], 2);
    }
    check(&report, &["--profile", ""], 2);
    check(
        &report,
        &["--skip", "expectations", "--skip", "expectations"],
        2,
    );
    let lifecycle = check(&report, &["--profile", "lifecycle"], 0);
    assert_eq!(lifecycle["checks"].as_array().unwrap().len(), 3);
    assert!(lifecycle["checks"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["required"] == true));
    let bad_checker = check(&report, &["--plugin", "/private-missing-spec"], 1);
    assert_eq!(result(&bad_checker, "plugin")["status"], "ERROR");
    assert_eq!(check(&report, &[], 0), default);
}

#[test]
fn violations_survive_unknown_coverage_and_checker_errors() {
    let report = Report::new("policy-mismatch", Some(3), false);
    let legacy = check(&report, &[], 1);
    assert_eq!(legacy["status"], "FAIL");
    assert_eq!(result(&legacy, "expectations")["status"], "FAIL");
    assert_eq!(result(&legacy, "cleanup")["status"], "UNKNOWN");
    let report = Report::new("policy-incomplete", Some(3), true);
    fixed(&report, "command_diagnostic");
    let diagnostic = check(&report, &[], 1);
    assert_eq!(diagnostic["status"], "ERROR");
    assert_eq!(result(&diagnostic, "complete")["status"], "UNKNOWN");
    let path = report.0.join("private-capture");
    let args = ["--srt", path.to_str().unwrap()];
    let mut capture = json!({"format_version":1,"run_id":RUN,"source":"srt","records":[]});
    fs::write(&path, capture.to_string()).unwrap();
    assert_eq!(
        result(&check(&report, &args, 1), "srt-violations")["status"],
        "UNKNOWN"
    );
    capture["records"] = json!([{"ordinal":1,"source":"srt","trial_id":"0001","run_id":RUN,"event":{"line":"private-note","timestamp":42}}]);
    fs::write(&path, capture.to_string()).unwrap();
    let combined = check(&report, &args, 1);
    assert_eq!(combined["status"], "FAIL");
    assert_eq!(result(&combined, "expectations")["status"], "ERROR");
    assert_eq!(result(&combined, "srt-violations")["status"], "FAIL");
    fs::write(report.0.join("0001/events.json"), "[").unwrap();
    check(&report, &args, 2);
}
