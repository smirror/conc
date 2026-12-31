//! Host-only inspection and JSONL export of completed scenario reports.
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
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tera"));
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
        if code == 0 {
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
            let view: Value = serde_json::from_str(&report.read("inspect", 0)).unwrap();
            assert_eq!(view["format_version"], 1);
            assert_eq!(view.get("run_id"), Some(&Value::Null));
            assert_eq!(view["complete"], true);
            let events = view["events"].as_array().unwrap();
            assert!(!events.is_empty());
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

#[test]
fn invalid_reports_emit_no_partial_journal_or_private_details() {
    for problem in ["unknown", "malformed", "inconsistent", "missing"] {
        let report = Report::new(problem, Some(3), true);
        let path = report.0.join("summary.json");
        let mut summary: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        match problem {
            "unknown" => summary["format_version"] = 999.into(),
            "malformed" => fs::write(report.0.join("0001/case.json"), "{").unwrap(),
            "inconsistent" => summary["matched"] = false.into(),
            "missing" => fs::remove_file(report.0.join("0001/result.json")).unwrap(),
            _ => unreachable!(),
        }
        fs::write(path, summary.to_string()).unwrap();
        report.read("inspect", 2);
        report.read("export", 2);
    }
}
