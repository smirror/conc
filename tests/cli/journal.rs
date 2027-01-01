//! Offline inspection and JSONL export of fixed scenario reports.
#[path = "journal/audit.rs"]
mod audit;
#[path = "journal/check.rs"]
mod check;
#[path = "journal/confirmation.rs"]
mod confirmation;
#[path = "journal/import.rs"]
mod import;
#[path = "journal/unconfirmed.rs"]
mod unconfirmed;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs, path::PathBuf, process::Command};

struct Report(PathBuf);

impl Drop for Report {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn hash(text: &str) -> String {
    use std::fmt::Write;
    let mut hex = String::with_capacity(64);
    for byte in Sha256::digest(text) {
        write!(hex, "{byte:02x}").unwrap();
    }
    hex
}

impl Report {
    fn new(label: &str, version: Option<u8>, matched: bool) -> Self {
        let root =
            std::env::temp_dir().join(format!("tera-journal-{label}-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let report = Self(root);
        let dir = report.0.join("0001");
        fs::create_dir(&dir).unwrap();
        let stdout = if matched {
            "private-expect"
        } else {
            "private-output"
        };
        let case = json!({
            "command":["/usr/bin/touch",report.0.join("private-command")],
            "config":{"timeout_ms":3000}, "expect":{"exit":0,"stdout":"private-expect"}
        });
        let result = json!({
            "exit":0,"matched":matched,"changes":{},"contents":{},
            "stdout_sha256":hash(stdout),"stderr_sha256":hash("private-stderr")
        });
        fs::write(dir.join("case.json"), case.to_string()).unwrap();
        fs::write(dir.join("config.json"), case["config"].to_string()).unwrap();
        fs::write(dir.join("result.json"), result.to_string()).unwrap();
        fs::write(dir.join("stdout"), stdout).unwrap();
        fs::write(dir.join("stderr"), "private-stderr").unwrap();

        let mut summary = json!({"matched":matched,"trials":[{"id":"0001","matched":matched}]});
        if let Some(v) = version {
            summary["format_version"] = v.into();
            if v >= 2 {
                summary["case_count"] = 1.into();
                summary["trials"][0]["origin"] = Value::Null;
            }
            if v >= 3 {
                summary["trials"][0]["origin"] = json!({
                    "os":"linux","kernel":"6.1","architecture":"aarch64",
                    "runtime":"tera","runtime_sha256":hash("tera"),
                    "application_sha256":hash("demo"),"inputs_sha256":hash("base")
                });
            }
        }
        fs::write(report.0.join("summary.json"), summary.to_string()).unwrap();
        report
    }

    fn artifacts(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut files = BTreeMap::new();
        for dir in [self.0.clone(), self.0.join("0001")] {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path != self.0.join("0001") {
                    files.insert(path.clone(), fs::read(path).unwrap());
                }
            }
        }
        files
    }

    fn read(&self, action: &str, code: i32) -> String {
        let before = self.artifacts();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_terra"));
        cmd.arg(action).arg(&self.0);
        if action == "export" {
            cmd.args(["--format", "jsonl"]);
        }
        let output = cmd.output().unwrap();
        assert!(
            !self.0.join("private-command").exists(),
            "stored command ran"
        );
        assert_eq!(before, self.artifacts());
        assert_eq!(output.status.code(), Some(code), "{cmd:?}: {output:?}");
        let stdout = String::from_utf8(output.stdout).unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        for text in [&stdout, &stderr] {
            assert!(!text.contains("private-"));
            assert!(!text.contains(self.0.file_name().unwrap().to_str().unwrap()));
        }
        if code != 2 {
            assert!(stderr.is_empty());
        } else {
            assert!(stdout.is_empty());
            assert!(!stderr.trim().is_empty());
            assert!(!stderr.contains('/') && !stderr.contains(".json"));
        }
        stdout
    }
}

#[test]
fn completed_legacy_reports_export_the_inspected_events_even_on_mismatch() {
    for version in [None, Some(1), Some(2), Some(3)] {
        for matched in [true, false] {
            let report = Report::new("completed", version, matched);
            if version == Some(1) {
                let path = report.0.join("0001/case.json");
                let mut case: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                case["expect"]["fired_count"] = Value::Null;
                fs::write(path, case.to_string()).unwrap();
            }
            let view: Value = serde_json::from_str(&report.read("inspect", 0)).unwrap();
            assert_eq!(view["format_version"], 1);
            assert_eq!(view.get("run_id"), Some(&Value::Null));
            assert_eq!(view["complete"], true);
            let events = view["events"].as_array().unwrap();
            assert_eq!(events.len(), 8);
            assert_eq!(events[3]["outcome"], "unknown");
            assert_eq!(events[5]["outcome"], if matched { "ok" } else { "failed" });
            assert_eq!(events[7]["missing"], "legacy_or_missing");
            for (i, event) in events.iter().enumerate() {
                assert_eq!(event["seq"], i + 1);
                assert_eq!(event.get("run_id"), Some(&Value::Null));
                assert_eq!(event["trial_id"], "0001");
                for key in [
                    "stage", "source", "subject", "outcome", "coverage", "missing",
                ] {
                    assert!(event.get(key).is_some(), "missing {key}: {event}");
                }
            }
            let lines: Vec<Value> = report
                .read("export", 0)
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            assert_eq!(&lines, events);
        }
    }
}

// Unfired rule: recorder exit 3, application exit 0. Preserve this distinction
// even when the checker could not obtain a branch diff.
fn recorded_diagnostic(dir: &std::path::Path, array: bool) {
    super::compare::write_save(
        dir,
        json!({
            "/bin/save":hash("save"), "/lib/conc-test.so":hash("adapter"),
            "/lib/ld-musl-aarch64.so.1":hash("loader"), "/data/value":hash("old"),
            "/data/attempt":null, "/data/value.tmp":null
        }),
    );
    let read =
        |name: &str| serde_json::from_slice::<Value>(&fs::read(dir.join(name)).unwrap()).unwrap();
    let mut case = read("case.json");
    let mut output = read("stdout");
    let mut result = read("result.json");
    let rule = json!({"target":"/data/value.tmp","nth_write":3,"count":1,"fault":"ENOSPC"});
    case["fault"] = rule.clone();
    if array {
        case["record"] = json!([7, 1]);
    }
    output["trace"]["scenario"] = rule.clone();
    output["injection"] = "not-fired".into();
    result["exit"] = 3.into();
    result["stdout_sha256"] = hash(&output.to_string()).into();
    result["trace_sha256"] = hash(&output["trace"].to_string()).into();
    for (name, value) in [
        ("case.json", &case),
        ("stdout", &output),
        ("result.json", &result),
        ("trace.json", &output["trace"]),
        ("rule.json", &rule),
    ] {
        fs::write(dir.join(name), value.to_string()).unwrap();
    }
}

// Build an independent wire fixture, not a round-trip through the producer.
const RUN: &str = "000102030405060708090a0b0c0d0e0f";

fn fixed(report: &Report, damage: &str) {
    let root = &report.0;
    let dir = root.join("0001");
    let mut header = json!({"format_version":1,"run_id":RUN,"trial_count":1});
    let mut rows: Vec<_> = [
        ("prepare","environment","supervisor","trial"),
        ("enforce","enforcement","supervisor","launch_audit"),
        ("observe","observer","target","resource_samples"),
        ("execute","scenario","target","execution"),
        ("stop","scenario","target","termination"),
        ("check","checker","supervisor","expectations"),
        ("record","scenario","supervisor","trial_result"),
    ].into_iter().enumerate().map(|(i,(stage,source,subject,coverage))| {
        let mut row=json!({"format_version":1,"run_id":RUN,"seq":i+1,"trial_id":"0001","stage":stage,"source":source,"subject":subject,"coverage":coverage,"outcome":"ok","missing":null});
        if i==1 || i==2 {row["outcome"]="not_requested".into();row["missing"]="not_requested".into();}
        if i==4 {row["exit"]=0.into();}
        row
    }).collect();
    let mut end = json!({"format_version":1,"run_id":RUN,"complete":true,"trials":[{"trial_id":"0001","matched":true,"cleanup_ok":true}]});
    let mut stop = json!({"signal":null,"timed_out":false,"oom_kill":null,"injected":false});
    match damage {
        "none" | "truncated" => (),
        "version" => header["format_version"] = 2.into(),
        "seq" => rows[3]["seq"] = 3.into(),
        "order" => rows.swap(0, 1),
        "client" => rows[3]["subject"] = "test_client".into(),
        "extra" => rows[2]["private-secret"] = "private-response".into(),
        "other_run" => rows[0]["run_id"] = "a".repeat(32).into(),
        "different_exit" => rows[4]["exit"] = 1.into(),
        "stop" => stop["signal"] = 9.into(),
        "injected" => stop["injected"] = true.into(),
        "diagnostic" | "command_diagnostic" | "application_exit" | "files" | "fired_count"
        | "trace_sha256" | "recorder" | "record_array" | "missing_audit" => {
            if matches!(damage, "recorder" | "record_array") {
                recorded_diagnostic(&dir, damage == "record_array");
            }
            fs::remove_file(root.join("summary.json")).unwrap();
            end["complete"] = false.into();
            end["trials"][0]["matched"] = false.into();
            let path = dir.join("result.json");
            let mut result: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            result["cleanup_ok"] = true.into();
            result["matched"] = false.into();
            result["inspection_error"] = "private-diagnostic".into();
            match damage {
                "diagnostic" => {
                    let case_path = dir.join("case.json");
                    let mut case: Value =
                        serde_json::from_slice(&fs::read(&case_path).unwrap()).unwrap();
                    case["termination"] = json!({"kind":"kill","after_ms":5});
                    case["expect"]["exit"] = 137.into();
                    fs::write(case_path, case.to_string()).unwrap();
                    result["termination"] = stop.clone();
                    fs::write(dir.join("observation.json"), stop.to_string()).unwrap();
                }
                "command_diagnostic" | "recorder" | "missing_audit" => (),
                "record_array" => rows[4]["exit"] = 3.into(),
                "application_exit" => {
                    // The event agrees with the forgery, not the command's exit (0).
                    result["application_exit"] = 42.into();
                    rows[4]["exit"] = 42.into();
                }
                "files" => result["files"] = json!({}),
                "fired_count" => result["fired_count"] = 0.into(),
                "trace_sha256" => result["trace_sha256"] = hash("private-trace").into(),
                _ => unreachable!(),
            }
            fs::write(path, result.to_string()).unwrap();
            for event in &mut rows[5..] {
                event["outcome"] = "error".into();
                event["missing"] = "inspection_error".into();
            }
            if damage == "missing_audit" {
                // The stored events claim an audit refusal despite an exec
                // receipt and no audit snapshot. Even fresh hashes cannot
                // reconcile those claims.
                let path = dir.join("case.json");
                let mut case: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                case["audit"] = true.into();
                fs::write(path, case.to_string()).unwrap();
                rows[1]["outcome"] = "unknown".into();
                rows[1]["missing"] = "insufficient_evidence".into();
                for row in &mut rows[2..=5] {
                    row["outcome"] = "not_run".into();
                    row["missing"] = "not_run".into();
                    row.as_object_mut().unwrap().remove("exit");
                }
            }
        }
        "cleanup" => {
            fs::remove_file(root.join("summary.json")).unwrap();
            end["complete"] = false.into();
            end["trials"][0]["cleanup_ok"] = false.into();
            let path = dir.join("result.json");
            let mut result: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            result["cleanup_ok"] = false.into();
            result["matched"] = false.into();
            result["cleanup_error"] = "private-path".into();
            fs::write(path, result.to_string()).unwrap();
        }
        _ => unreachable!(),
    }
    fs::write(root.join("run.json"), header.to_string()).unwrap();
    if !matches!(damage, "diagnostic" | "recorder" | "record_array") {
        fs::write(dir.join("execution.json"), stop.to_string()).unwrap();
    }
    fs::write(dir.join("events.json"), serde_json::to_vec(&rows).unwrap()).unwrap();
    // Recompute digests even for semantic corruption. A matching checksum
    // alone must not allow a reordered or fabricated fact to be displayed.
    for name in ["case", "result", "events"] {
        end["trials"][0][format!("{name}_sha256")] =
            hash(&fs::read_to_string(dir.join(format!("{name}.json"))).unwrap()).into();
    }
    end["summary_sha256"] = if end["complete"] == false {
        Value::Null
    } else {
        hash(&fs::read_to_string(root.join("summary.json")).unwrap()).into()
    };
    let mut text = end.to_string();
    if damage == "truncated" {
        text.pop();
    }
    fs::write(root.join("run-end.json"), text).unwrap();
}

#[test]
fn current_views_preserve_facts_on_cleanup_failure_and_reject_invalid_transitions() {
    for damage in [
        "none",
        "cleanup",
        "version",
        "seq",
        "order",
        "client",
        "extra",
        "other_run",
        "different_exit",
        "stop",
        "injected",
        "truncated",
    ] {
        let report = Report::new("fixed", Some(3), true);
        fixed(&report, damage);
        let code = match damage {
            "none" => 0,
            "cleanup" => 1,
            _ => 2,
        };
        let inspected = report.read("inspect", code);
        let lines = report.read("export", code);
        if code == 2 {
            continue;
        }
        let view: Value = serde_json::from_str(&inspected).unwrap();
        let events: Vec<Value> = lines
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(view["events"], json!(events));
        assert_eq!(view["complete"], code == 0);
        assert_eq!(events.len(), 8);
        assert_eq!(events[4]["exit"], 0);
        assert_eq!(events[5]["outcome"], "ok");
        assert_eq!(events[7]["outcome"], if code == 0 { "ok" } else { "error" });
    }
}

#[test]
fn diagnostic_claims_still_require_their_observation() {
    let report = Report::new("diagnostic", Some(3), true);
    fixed(&report, "diagnostic");
    report.read("inspect", 1);
    report.read("export", 1);
    fs::remove_file(report.0.join("0001/observation.json")).unwrap();
    report.read("inspect", 2);
    report.read("export", 2);
}

#[test]
fn diagnostic_recording_cannot_substitute_the_recorder_status() {
    for (damage, code) in [("recorder", 1), ("record_array", 2)] {
        let report = Report::new(damage, Some(3), true);
        fixed(&report, damage);
        let view = report.read("inspect", code);
        report.read("export", code);
        if code == 1 {
            assert_eq!(
                serde_json::from_str::<Value>(&view).unwrap()["events"][4]["exit"],
                0
            );
        }
    }
}

#[test]
fn command_inspection_errors_do_not_allow_recording_fields() {
    for (damage, code) in [
        ("command_diagnostic", 1),
        ("missing_audit", 2),
        ("application_exit", 2),
        ("files", 2),
        ("fired_count", 2),
        ("trace_sha256", 2),
    ] {
        let report = Report::new(damage, Some(3), true);
        fixed(&report, damage);
        report.read("inspect", code);
        report.read("export", code);
    }
}

#[test]
fn invalid_reports_emit_no_partial_journal_or_private_details() {
    for problem in [
        "unknown",
        "malformed",
        "inconsistent",
        "missing",
        "trial_error",
        "inspection_error",
        "cleanup_ok",
    ] {
        let report = Report::new(problem, Some(3), true);
        let path = report.0.join("summary.json");
        let mut summary: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        match problem {
            "unknown" => summary["format_version"] = 999.into(),
            "malformed" => fs::write(report.0.join("0001/case.json"), "{").unwrap(),
            "inconsistent" => summary["matched"] = false.into(),
            "missing" => fs::remove_file(report.0.join("0001/result.json")).unwrap(),
            "trial_error" | "inspection_error" | "cleanup_ok" => {
                let file = report.0.join("0001/result.json");
                let mut result: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
                result[problem] = if problem == "cleanup_ok" {
                    false.into()
                } else {
                    "private-message".into()
                };
                fs::write(file, result.to_string()).unwrap();
            }
            _ => unreachable!(),
        }
        fs::write(path, summary.to_string()).unwrap();
        report.read("inspect", 2);
        report.read("export", 2);
    }
}
