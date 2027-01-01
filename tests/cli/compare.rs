//! Host counterpart to the cross-report input checks in tests/scenario.sh.
use super::{terra, Scratch};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{fs, path::Path};

fn hash(text: &str) -> String {
    use std::fmt::Write;
    let mut hex = String::with_capacity(64);
    for byte in Sha256::digest(text) {
        write!(hex, "{byte:02x}").unwrap();
    }
    hex
}

fn origin(application: &str, inputs: &str) -> Value {
    json!({
        "os":"linux", "kernel":"6.1", "architecture":"aarch64",
        "runtime":"terra", "runtime_sha256":hash("terra"),
        "application_sha256":hash(application), "inputs_sha256":hash(inputs)
    })
}

fn write_trial(dir: &Path, case: Value, mut result: Value, stdout: &str) {
    fs::create_dir_all(dir).unwrap();
    result["stdout_sha256"] = hash(stdout).into();
    result["stderr_sha256"] = hash("").into();
    fs::write(dir.join("case.json"), case.to_string()).unwrap();
    fs::write(dir.join("config.json"), case["config"].to_string()).unwrap();
    fs::write(dir.join("result.json"), result.to_string()).unwrap();
    fs::write(dir.join("stdout"), stdout).unwrap();
    fs::write(dir.join("stderr"), b"").unwrap();
}

pub(super) fn write_save(dir: &Path, initial: Value) {
    // Successful save: only the initial evidence varies. Serialize the same
    // trace into both artifacts and digest the exact bytes written to disk.
    let sample = "7 sample=01\n";
    let trace = json!({
        "format":"conc.save.v2", "initial":initial, "target":"/data/value.tmp",
        "scenario":null, "code":0,
        "events":[
            {"op":"clock","seconds":7}, {"op":"rand","byte":1},
            {"op":"write","size":6,"result":6,"injected":false},
            {"op":"write","size":sample.len(),"result":sample.len(),"injected":false}
        ],
        "output":{"/data/attempt":hash(sample), "/data/value":hash(&format!("saved {sample}")),
                  "/data/value.tmp":null}
    });
    let stdout = json!({"trace":trace, "injection":"disabled", "preserved":false,
                        "replay_match":null, "fired_count":0});
    let case = json!({"command":["/bin/save"], "config":{"timeout_ms":3000},
                      "record":{"seconds":7,"byte":1}, "expect":{"exit":0,"fired_count":0}});
    let tape = trace.to_string();
    let result = json!({
        "exit":0, "matched":true, "application_exit":0, "fired_count":0,
        "files":trace["output"], "trace_sha256":hash(&tape),
        "changes":{"data/attempt":"added", "data/value":"modified"},
        "contents":{"data/attempt":trace["output"]["/data/attempt"],
                    "data/value":trace["output"]["/data/value"]}
    });
    write_trial(dir, case, result, &stdout.to_string());
    fs::write(dir.join("trace.json"), tape).unwrap();
}

#[derive(Clone, Copy, Debug)]
enum Variant {
    Same,
    Application,
    ChangedInputs,
    Legacy,
    LegacyChangedInputs,
    Conflict(&'static str),
    Sibling(&'static str),
}

fn write_report(root: &Path, variant: Variant) {
    use Variant::*;
    let app = if matches!(variant, Application) {
        "new save"
    } else {
        "save"
    };
    let mut initial = json!({
        "/bin/save":hash(app), "/lib/conc-test.so":hash("adapter"),
        "/lib/ld-musl-aarch64.so.1":hash("loader"), "/data/value":hash("old"),
        "/data/attempt":null, "/data/value.tmp":null
    });
    match variant {
        ChangedInputs | LegacyChangedInputs => initial["/data/value"] = hash("new").into(),
        Conflict(path) => initial[path] = hash("new").into(),
        _ => {}
    }
    write_save(&root.join("0001"), initial);

    let legacy = matches!(variant, Legacy | LegacyChangedInputs);
    let mut save = json!({"id":"0001","matched":true});
    if !legacy {
        let inputs = match variant {
            ChangedInputs => "changed inputs",
            Sibling(_) => "inputs including sibling",
            _ => "inputs",
        };
        save["origin"] = origin(app, inputs);
    }
    let mut trials = vec![save];
    if let Sibling(app) = variant {
        // This executable is excluded from its own inputs, but not save's.
        write_trial(
            &root.join("0002"),
            json!({"command":["/bin/other"],"config":{"timeout_ms":3000},"expect":{"exit":0}}),
            json!({"exit":0,"matched":true,"changes":{},"contents":{}}),
            "",
        );
        trials.push(json!({"id":"0002","matched":true,"origin":origin(app, "other inputs")}));
    }
    let summary = json!({"format_version":if legacy {2} else {3}, "case_count":trials.len(),
                         "matched":true, "trials":trials});
    fs::write(root.join("summary.json"), summary.to_string()).unwrap();
}

fn check_diff(stdout: &[u8], field: Option<&str>, equal: bool, context: &str) {
    let diff: Value = serde_json::from_slice(stdout).unwrap_or_else(|e| panic!("{context}: {e}"));
    let provenance = match field {
        Some(name) => json!([{"before_id":"0001","after_id":"0001","fields":[name]}]),
        None => json!([]),
    };
    assert_eq!(diff["provenance"], provenance, "{context}");
    assert_eq!(diff["equal"], equal, "{context}");
    assert_eq!(diff["regressions"], 0, "{context}");
    if equal {
        assert_eq!(diff["differences"], json!([]), "{context}");
    } else {
        let changes = diff["differences"].as_array().unwrap();
        assert_eq!(changes.len(), 1, "{context}");
        assert_eq!(changes[0]["id"], "0001", "{context}");
        assert_eq!(changes[0]["kind"], "changed", "{context}");
        assert_eq!(
            changes[0]["fields"],
            json!(["stdout_sha256", "trace_sha256"]),
            "{context}"
        );
    }
}

#[test]
fn inspect_monitored_limits_without_a_guest() {
    let root = std::env::temp_dir().join(format!("tera-ceilings-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let tmp = Scratch(root);
    let dir = tmp.0.join("0001");
    write_trial(
        &dir,
        json!({"command":["/bin/demo"],"monitor":true,"config":{"timeout_ms":3000,
               "limits":{"memory_bytes":67108864}},"expect":{"exit":0}}),
        json!({"exit":0,"matched":true,"changes":{},"contents":{}}),
        "",
    );
    let path = tmp.0.to_str().unwrap();
    let sample = |time, value: &str| {
        json!({"elapsed_us":time,"ceilings":{
        "memory.max":{"effective":value,"ancestor":value != "67108864"}}})
    };
    let first = sample(0, "67108864");
    let last = sample(20000, "67108864");
    let run = |samples: Value, truncated: bool, code, outcome: &str| {
        let file = json!({"samples":samples,"truncated":truncated}).to_string();
        fs::write(dir.join("samples.json"), &file).unwrap();
        let summary = json!({"format_version":3,"case_count":1,"matched":true,"trials":[{
            "id":"0001","matched":true,"origin":origin("demo", "base"),"samples_sha256":hash(&file)}]});
        fs::write(tmp.0.join("summary.json"), summary.to_string()).unwrap();
        let result = terra(&["scenario", "limits", path]);
        assert_eq!(result.status.code(), Some(code), "{result:?}");
        let report: Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(report["outcome"], outcome);
        assert_eq!(report["checks"][0]["property"], "memory.max");
        let strict = terra(&[
            "scenario",
            "compare",
            "--regressions-only",
            "--same-inputs",
            path,
            path,
        ]);
        assert_eq!(
            strict.status.code(),
            Some(if code == 0 { 0 } else { 2 }),
            "{strict:?}"
        );
        report
    };
    run(json!([first, last]), false, 0, "matched");
    run(json!([first]), false, 2, "unknown");
    run(json!([]), false, 2, "unknown");
    run(json!([first, last]), true, 2, "unknown");
    let legacy = run(
        json!([{"elapsed_us":0},{"elapsed_us":1}]),
        false,
        2,
        "unknown",
    );
    assert_eq!(legacy["checks"][0]["missing"], 2);
    let changed = run(
        json!([first, sample(10000, "33554432"), last]),
        false,
        1,
        "different",
    );
    assert_eq!(
        changed["checks"][0]["first_difference"],
        json!({"elapsed_us":10000,"effective":"33554432","ancestor":true})
    );
    run(json!([first, sample(10000, "max")]), true, 1, "different");
    fs::write(dir.join("samples.json"), b"{}").unwrap();
    let bad = terra(&["scenario", "limits", path]);
    assert_eq!(bad.status.code(), Some(2));
    assert!(bad.stdout.is_empty());
}

#[test]
fn compare_input_evidence_in_both_directions() {
    use Variant::*;
    let root = std::env::temp_dir().join(format!("tera-inputs-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let tmp = Scratch(root);
    let fixture = |name: &str, variant| {
        let root = tmp.0.join(name);
        write_report(&root, variant);
        // An invalid individual artifact must not pass as a pairwise conflict.
        let path = root.to_str().unwrap();
        let check = terra(&["scenario", "compare", path, path]);
        assert!(check.status.success(), "{variant:?}: {check:?}");
        root
    };
    let single = fixture("single", Same);
    let siblings = fixture("siblings", Sibling("other"));
    let modes: [&[&str]; 3] = [
        &[],
        &["--regressions-only"],
        &["--regressions-only", "--same-inputs"],
    ];
    // Exit codes: ordinary comparison, regressions only, same inputs.
    let matrix = [
        (Same, [0, 0, 0], None),
        (Application, [1, 0, 0], Some("application")),
        (ChangedInputs, [1, 0, 2], Some("inputs")),
        (Legacy, [0, 0, 2], Some("unknown")),
        (LegacyChangedInputs, [1, 0, 2], Some("unknown")),
        (Conflict("/data/value"), [2, 2, 2], None),
        (Conflict("/lib/conc-test.so"), [2, 2, 2], None),
        (Conflict("/lib/ld-musl-aarch64.so.1"), [2, 2, 2], None),
        (Sibling("new other"), [2, 2, 2], None),
    ];
    for (i, (variant, codes, field)) in matrix.into_iter().enumerate() {
        let before = if matches!(variant, Sibling(_)) {
            &siblings
        } else {
            &single
        };
        let after = fixture(&i.to_string(), variant);
        for (left, right) in [(before, &after), (&after, before)] {
            for (flags, code) in modes.into_iter().zip(codes) {
                let mut args = vec!["scenario", "compare"];
                args.extend_from_slice(flags);
                args.extend([left.to_str().unwrap(), right.to_str().unwrap()]);
                let output = terra(&args);
                let context = format!("{variant:?} {args:?}: {output:?}");
                assert_eq!(output.status.code(), Some(code), "{context}");
                if code == 2 {
                    let reason = if codes[0] == 2 {
                        "inconsistent file evidence for identical inputs"
                    } else {
                        "input or environment changed or unknown"
                    };
                    assert!(output.stdout.is_empty(), "{context}");
                    assert!(
                        String::from_utf8_lossy(&output.stderr).contains(reason),
                        "{context}"
                    );
                } else {
                    check_diff(&output.stdout, field, codes[0] == 0, &context);
                }
            }
        }
    }
}

#[path = "compare_reports.rs"]
mod reports;
