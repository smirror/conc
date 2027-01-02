//! Exercise the public comparison contract with completed, host-only reports.
use super::{hash, origin, terra, write_report, write_trial, Scratch, Variant};
use serde_json::{json, Value};
use std::{fs, path::Path};

fn scratch(label: &str) -> Scratch {
    let root = std::env::temp_dir().join(format!("tera-compare-{label}-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    Scratch(root)
}

fn case() -> Value {
    json!({"command":["/bin/demo"],"config":{"timeout_ms":3000,"limits":{"memory_bytes":67108864}},"expect":{"exit":0}})
}

fn report(root: &Path, mut case: Value, exit: u8, audit: Option<(&str, Option<&str>)>) {
    let dir = root.join("0001");
    let matched = exit == 0;
    let mut trial = json!({"id":"0001","matched":matched,"origin":origin("demo","base")});
    let mut result = json!({"exit":exit,"matched":matched,"changes":{},"contents":{}});
    if let Some((outcome, memory)) = audit {
        case["audit"] = true.into();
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
            let observed = if key == "memory.max" {
                memory
            } else {
                Some(requested)
            };
            let status = if observed == Some(requested) {
                "match"
            } else {
                outcome
            };
            let mut check = json!({"requested":requested,"observed":observed,"status":status});
            checks[key] = check.clone();
            check["property"] = key.into();
            check["source"] = "fixture".into();
            receipt.push(check);
        }
        result["audit"] = json!({"outcome":outcome,"checks":checks});
        let file = json!({"verified":outcome=="verified","checks":receipt}).to_string();
        trial["audit_sha256"] = hash(&file).into();
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("audit.json"), file).unwrap();
    }
    write_trial(&dir, case, result, "");
    let summary = json!({"format_version":3,"case_count":1,"matched":matched,"trials":[trial]});
    fs::write(root.join("summary.json"), summary.to_string()).unwrap();
}

fn compare(left: &Path, right: &Path, gate: bool, code: i32, expected: Value) {
    let mut args = vec!["scenario", "compare"];
    if gate {
        args.push("--regressions-only");
    }
    args.extend([left.to_str().unwrap(), right.to_str().unwrap()]);
    let output = terra(&args);
    assert_eq!(output.status.code(), Some(code), "{args:?}: {output:?}");
    if code == 2 {
        assert!(output.stdout.is_empty());
        assert_eq!(
            String::from_utf8(output.stderr).unwrap(),
            format!("{}\n", expected.as_str().unwrap())
        );
    } else {
        assert!(output.stderr.is_empty());
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stdout).unwrap(),
            expected,
            "{args:?}"
        );
    }
}

fn diff(differences: Value, regressions: usize) -> Value {
    json!({"before_count":1,"after_count":1,"equal":differences==json!([]),
           "regressions":regressions,"differences":differences,"provenance":[]})
}

#[test]
fn exit_verdicts_and_changed_resource_request() {
    let tmp = scratch("exits");
    let pass = tmp.0.join("pass");
    let fail = tmp.0.join("fail");
    let limit = tmp.0.join("limit");
    report(&pass, case(), 0, None);
    report(&fail, case(), 7, None);
    let mut changed = case();
    changed["config"]["limits"]["memory_bytes"] = 33554432.into();
    report(&limit, changed, 0, None);
    for gate in [false, true] {
        for path in [&pass, &fail] {
            compare(path, path, gate, 0, diff(json!([]), 0));
        }
        for (a, b, kind, before, after, n) in [
            (&pass, &fail, "regression", 0, 7, 1),
            (&fail, &pass, "fixed", 7, 0, 0),
        ] {
            compare(
                a,
                b,
                gate,
                if gate && n == 0 { 0 } else { 1 },
                diff(
                    json!([{
                        "id":"0001","kind":kind,"before_exit":before,"after_exit":after,
                        "fields":["exit","matched"],"paths":[]
                    }]),
                    n,
                ),
            );
        }
    }
    compare(
        &pass,
        &limit,
        false,
        1,
        diff(
            json!([{"id":"0001","kind":"case_changed","fields":["config"]}]),
            0,
        ),
    );
    let reason =
        "different trial sets or case definitions; compare without --regressions-only for details";
    compare(&pass, &limit, true, 2, json!(reason));
}

#[test]
fn effective_memory_differs_or_is_unreadable() {
    let tmp = scratch("audit");
    let pass = tmp.0.join("pass");
    report(&pass, case(), 0, Some(("verified", Some("67108864"))));
    compare(&pass, &pass, true, 0, diff(json!([]), 0));
    for (status, observed, kind) in [
        ("different", Some("33554432"), "environment_changed"),
        ("unknown", None, "audit_unknown"),
    ] {
        let blocked = tmp.0.join(status);
        report(&blocked, case(), 125, Some((status, observed)));
        compare(
            &pass,
            &blocked,
            false,
            1,
            diff(
                json!([{"id":"0001","kind":kind,"checks":[{
                    "property":"memory.max",
                    "before":{"requested":"67108864","observed":"67108864","status":"match"},
                    "after":{"requested":"67108864","observed":observed,"status":status}
                }]}]),
                0,
            ),
        );
        let reason =
            "required audit failed or unknown; compare without --regressions-only for details";
        for (left, right) in [(&pass, &blocked), (&blocked, &blocked), (&blocked, &pass)] {
            compare(left, right, true, 2, json!(reason));
        }
    }
}

#[test]
fn legacy_reports_compare_with_format_three_without_claiming_known_inputs() {
    let tmp = scratch("versions");
    let current = tmp.0.join("current");
    report(&current, case(), 0, None);
    let failing = tmp.0.join("failing");
    report(&failing, case(), 7, None);
    for version in [None, Some(1), Some(2)] {
        let old = tmp.0.join(format!("legacy-{version:?}"));
        let mut saved = case();
        saved["expect"] = json!({"exit":0,"stdout":null,"fired_count":null});
        report(&old, saved, 0, None);
        let mut summary = json!({"matched":true,"trials":[{"id":"0001","matched":true}]});
        if let Some(v) = version {
            summary["format_version"] = v.into();
        }
        if version == Some(2) {
            summary["case_count"] = 1.into();
            summary["trials"][0]["origin"] = Value::Null;
        }
        fs::write(old.join("summary.json"), summary.to_string()).unwrap();
        let mut expected = diff(json!([]), 0);
        expected["provenance"] =
            json!([{"before_id":"0001","after_id":"0001","fields":["unknown"]}]);
        for (a, b) in [(&old, &current), (&current, &old)] {
            compare(a, b, false, 0, expected.clone());
        }
        let mut regression = diff(
            json!([{
                "id":"0001","kind":"regression","before_exit":0,"after_exit":7,
                "fields":["exit","matched"],"paths":[]
            }]),
            1,
        );
        regression["provenance"] = expected["provenance"].clone();
        compare(&old, &failing, true, 1, regression);
    }
}

#[test]
fn summary_layout_must_match_the_saved_version() {
    let tmp = scratch("layout");
    let root = &tmp.0;
    report(root, case(), 0, None);
    let path = root.join("summary.json");
    let mut summary: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let reject = |summary: &Value, reason: &str| {
        fs::write(&path, summary.to_string()).unwrap();
        compare(
            root,
            root,
            false,
            2,
            json!(format!("{}: {reason}", root.display())),
        );
    };
    for (version, width) in [(1, 1), (2, 0), (3, 2)] {
        summary["format_version"] = version.into();
        summary["case_count"] = width.into();
        reject(&summary, "unsupported format_version or invalid case_count");
    }
    summary["case_count"] = 1.into();
    summary["format_version"] = 2.into();
    reject(&summary, "missing or invalid origin");
    summary["format_version"] = 3.into();
    summary["trials"][0]["origin"] = Value::Null;
    reject(&summary, "missing or invalid origin");
}

#[test]
fn missing_or_corrupt_save_trace_fails_without_a_diff() {
    let tmp = scratch("trace");
    let good = tmp.0.join("good");
    let bad = tmp.0.join("bad");
    write_report(&good, Variant::Same);
    write_report(&bad, Variant::Same);
    compare(&good, &bad, false, 0, diff(json!([]), 0));

    let trace = bad.join("0001/trace.json");
    let reject = |reason: &str| {
        compare(
            &good,
            &bad,
            false,
            2,
            json!(format!("{}: trial 0001: {reason}", bad.display())),
        )
    };
    fs::remove_file(&trace).unwrap();
    reject(&fs::metadata(&trace).unwrap_err().to_string());
    fs::write(&trace, "{}").unwrap();
    reject("missing or inconsistent recording");
}

#[test]
fn incomplete_or_corrupt_reports_fail_without_a_diff() {
    let tmp = scratch("invalid");
    let good = tmp.0.join("good");
    let bad = tmp.0.join("bad");
    let write = |root: &Path| report(root, case(), 0, Some(("verified", Some("67108864"))));
    write(&good);
    let reject = |reason: &str| {
        compare(
            &good,
            &bad,
            false,
            2,
            json!(format!("{}: {reason}", bad.display())),
        )
    };
    let missing = fs::metadata(bad.join("summary.json"))
        .unwrap_err()
        .to_string();
    reject(&missing);
    for file in [
        "case.json",
        "config.json",
        "result.json",
        "stdout",
        "stderr",
        "audit.json",
    ] {
        write(&bad);
        fs::remove_file(bad.join("0001").join(file)).unwrap();
        reject(&format!("trial 0001: {missing}"));
    }
    for (file, reason) in [
        ("stdout", "stdout digest mismatch"),
        ("stderr", "stderr digest mismatch"),
        ("audit.json", "missing or inconsistent audit"),
        ("config.json", "incomplete or inconsistent case/result"),
    ] {
        write(&bad);
        fs::write(bad.join("0001").join(file), "{}").unwrap();
        reject(&format!("trial 0001: {reason}"));
    }
    write(&bad);
    let result = bad.join("0001/result.json");
    let mut forged: Value = serde_json::from_slice(&fs::read(&result).unwrap()).unwrap();
    forged["audit"]["checks"]["memory.max"]["observed"] = "1".into();
    fs::write(result, forged.to_string()).unwrap();
    reject("trial 0001: inconsistent audit result");
    let mut monitored = case();
    monitored["monitor"] = true.into();
    report(&bad, monitored, 0, Some(("verified", Some("67108864"))));
    reject(&format!("trial 0001: {missing}"));
    write(&bad);
    let path = bad.join("summary.json");
    let mut summary: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    summary["format_version"] = 99.into();
    fs::write(&path, summary.to_string()).unwrap();
    reject("unsupported format_version or invalid case_count");
    summary["format_version"] = 3.into();
    summary["trials"][0]
        .as_object_mut()
        .unwrap()
        .remove("origin");
    fs::write(&path, summary.to_string()).unwrap();
    reject("missing or invalid origin");
    fs::write(&path, "{").unwrap();
    reject("EOF while parsing an object at line 1 column 1");
}

fn check(root: &Path, options: &[&str], expected: &str) -> Value {
    let mut args = vec!["check", root.to_str().unwrap()];
    args.extend_from_slice(options);
    let out = terra(&args);
    let code = i32::from(expected != "PASS");
    assert_eq!(out.status.code(), Some(code), "{args:?}: {out:?}");
    assert!(out.stderr.is_empty());
    let verdict: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(verdict["status"], expected, "{args:?}: {verdict}");
    verdict
}

// Seal a completed run so legacy cleanup uncertainty cannot mask a false PASS.
fn observation_report(root: &Path, behavior: bool, exit: u8) {
    let dir = root.join("0001");
    let mut saved = case();
    saved["config"]["access"] = json!({"execute":["/bin"]});
    report(root, saved.clone(), exit, None);
    let summary = root.join("summary.json");
    let stop = json!({"signal":null,"timed_out":false,"oom_kill":null,"injected":false});
    fs::write(dir.join("execution.json"), stop.to_string()).unwrap();

    // Reuse the legacy projection for the shared stages; only preparation and
    // run identity differ. Cleanup is supplied by the final receipt.
    let out = terra(&["inspect", root.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let mut view: Value = serde_json::from_slice(&out.stdout).unwrap();
    let rows = view["events"].as_array_mut().unwrap();
    rows.pop();
    rows[0]["outcome"] = "ok".into();
    rows[0]["missing"] = Value::Null;
    let run = "000102030405060708090a0b0c0d0e0f";
    for row in rows.iter_mut() {
        row["run_id"] = run.into();
    }
    fs::write(dir.join("events.json"), serde_json::to_vec(rows).unwrap()).unwrap();
    let header = json!({"format_version":1,"run_id":run,"trial_count":1});
    let mut receipt = json!({"trial_id":"0001","matched":exit==0,"cleanup_ok":true});
    if behavior {
        saved["behavior"] = true.into();
        fs::write(dir.join("case.json"), saved.to_string()).unwrap();
        let activity = json!({"format_version":1,"gaps":["interrupted"],
            "events":[{"kind":"exec","actor":1}]})
        .to_string();
        receipt["behavior_sha256"] = hash(&activity).into();
        fs::write(dir.join("behavior.json"), activity).unwrap();
    }
    for name in ["case", "result", "events"] {
        let text = fs::read_to_string(dir.join(format!("{name}.json"))).unwrap();
        receipt[format!("{name}_sha256")] = hash(&text).into();
    }
    let end = json!({"format_version":1,"run_id":run,"complete":true,"trials":[receipt],
                     "summary_sha256":hash(&fs::read_to_string(summary).unwrap())});
    fs::write(root.join("run.json"), header.to_string()).unwrap();
    fs::write(root.join("run-end.json"), end.to_string()).unwrap();
}

#[test]
fn requested_observation_gap_survives_profile_selection() {
    let tmp = scratch("observation-gap");
    observation_report(&tmp.0, true, 0);
    check(&tmp.0, &[], "UNKNOWN");
    check(&tmp.0, &["--profile", "lifecycle"], "UNKNOWN");
    let mut strict = vec!["--profile", "strict", "--skip", "audit"];
    check(&tmp.0, &strict, "UNKNOWN");
    strict.extend(["--skip", "samples"]);
    check(&tmp.0, &strict, "UNKNOWN");
}

#[test]
fn expectation_failure_outweighs_observation_gap() {
    let tmp = scratch("observation-failure");
    observation_report(&tmp.0, true, 7);
    let verdict = check(&tmp.0, &[], "FAIL");
    assert!(verdict["checks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["check"] == "expectations" && row["status"] == "FAIL"));
}

#[test]
fn unrequested_observation_is_optional_but_legacy_cleanup_is_unknown() {
    let tmp = scratch("observation-optional");
    observation_report(&tmp.0, false, 0);
    check(&tmp.0, &[], "PASS");
    check(&tmp.0, &["--profile", "lifecycle"], "PASS");
    let legacy = tmp.0.join("legacy");
    report(&legacy, case(), 0, None);
    fs::copy(
        tmp.0.join("0001/execution.json"),
        legacy.join("0001/execution.json"),
    )
    .unwrap();
    check(&legacy, &[], "UNKNOWN");
}
