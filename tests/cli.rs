use std::process::{Command, Output};

#[path = "cli/compare.rs"]
mod compare;
#[path = "cli/journal.rs"]
mod journal;

fn terra(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_terra"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn help_requires_no_privileges() {
    let output = terra(&["--help"]);
    assert!(output.status.success());
    let help = String::from_utf8_lossy(&output.stdout);
    assert!(help.starts_with("Usage: terra run ROOTFS [--config FILE] --"));
    assert!(help
        .lines()
        .skip(1)
        .all(|line| line.trim_start().starts_with("terra ")));
}

#[test]
fn closed_pipes_do_not_panic_or_mask_usage_errors() {
    let root = std::env::temp_dir().join(format!("tera-pipe-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let tmp = Scratch(root);
    let path = tmp.0.join("suite.json");
    std::fs::write(&path, include_bytes!("../examples/scratch.json")).unwrap();
    for args in [
        &["--help"][..],
        &["plan", "rootfs", "--", "/app"],
        &["scenario", "check", path.to_str().unwrap()],
    ] {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let result = Command::new(env!("CARGO_BIN_EXE_terra"))
            .args(args)
            .stdout(writer)
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(125), "{result:?}");
        assert!(!String::from_utf8_lossy(&result.stderr).contains("panicked"));
    }
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let result = Command::new(env!("CARGO_BIN_EXE_terra"))
        .stderr(writer)
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(2));
}

#[test]
fn planning_does_not_require_a_live_rootfs() {
    let output = terra(&["plan", "/does/not/exist", "--", "/app"]);
    assert!(output.status.success());
    let plan: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(plan[0]["operation"], "clone3");
    assert_eq!(plan[1]["target"], "/proc");
    assert_eq!(plan[2]["target"], "/does/not/exist");
    let explanation = terra(&["explain", "/does/not/exist", "--", "/app"]);
    assert!(explanation.status.success());
    assert!(String::from_utf8_lossy(&explanation.stdout).contains("execve /app:"));
}

#[test]
fn rejects_ambiguous_commands_before_setup() {
    for args in [
        &[][..],
        &["run", "rootfs", "--"],
        &["run", "rootfs", "/bin/sh"],
        &["run", "rootfs", "--", "sh"],
        &["run", "", "--", "/bin/sh"],
    ] {
        let output = terra(args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(output.stdout.is_empty());
    }
}

struct Scratch(std::path::PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn configuration_errors_are_not_runtime_failures() {
    let root = std::env::temp_dir().join(format!("tera-config-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let tmp = Scratch(root);
    let path = tmp.0.join("config.json");
    let file = path.to_str().unwrap();
    assert_eq!(terra(&["scenario", "check", file]).status.code(), Some(2));
    for config in [
        None,
        Some("{"),
        Some(r#"{"timeout_ms":"1"}"#),
        Some(r#"{"timeout_ms":0}"#),
        Some(r#"{"access":{"read":["relative"]}}"#),
        Some(r#"{"access":{},"service":{"port":80,"dns":true}}"#),
    ] {
        if let Some(text) = config {
            std::fs::write(&path, text).unwrap();
        }
        for verb in ["plan", "explain", "run"] {
            let result = terra(&[verb, "/", "--config", file, "--", "/app"]);
            assert_eq!(result.status.code(), Some(2), "{config:?} {result:?}");
            assert!(result.stdout.is_empty());
        }
    }
    std::fs::write(
        &path,
        r#"{"access":{},"service":{"port":80,"dns":true,"dns_expect":"127.0.0.1"}}"#,
    )
    .unwrap();
    let missing_audit = terra(&["run", "/", "--config", file, "--", "/app"]);
    assert_eq!(missing_audit.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&missing_audit.stderr).contains("dns_expect requires audit"));
}

#[test]
fn standalone_http_specs_cannot_register_a_post() {
    use serde_json::json;
    let root = std::env::temp_dir().join(format!("tera-http-spec-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let tmp = Scratch(root);
    let file = tmp.0.join("suite.json");
    let spec = file.to_str().unwrap();
    let mut suite = json!({"count":1,"parallel":1,"cases":[{
        "command":["/bin/service"], "expect":{"exit":137}, "lifecycle":"offline-http",
        "monitor":true, "audit":true, "behavior":true,
        "config":{"timeout_ms":2000,"limits":{"memory_bytes":67108864,"pids":12,"cpu_quota_us":100000},
            "access":{"read":["/input"],"execute":["/bin"],"listen":18084},
            "exchange":{"path":"/result","response_sha256":"0".repeat(64)}}
    }]});
    std::fs::write(&file, suite.to_string()).unwrap();
    let get = terra(&["scenario", "check", spec]);
    assert!(get.status.success(), "{get:?}");
    suite["cases"][0]["config"]["exchange"] = json!({
        "path":"/query", "ready_path":"/ready", "require_open":"/input/data",
        "post_sha256":"0".repeat(64), "assertions":[{"kind":"nonempty","field":"result"}]
    });
    std::fs::write(&file, suite.to_string()).unwrap();
    let mut results = vec![terra(&["scenario", "check", spec])];
    if cfg!(target_os = "linux") {
        results.push(terra(&[
            "scenario",
            "test",
            tmp.0.to_str().unwrap(),
            spec,
            spec,
        ]));
    }
    for result in results {
        assert_eq!(result.status.code(), Some(2), "{result:?}");
        assert!(
            String::from_utf8_lossy(&result.stderr)
                .contains("POST requires a managed input manifest"),
            "{result:?}"
        );
    }
}

#[test]
fn check_only_validates_spec() {
    use serde_json::{json, Value};
    use std::fs;
    let root = std::env::temp_dir().join(format!("tera-check-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let tmp = Scratch(root);
    let file = tmp.0.join("suite.json");
    let spec = include_str!("../examples/scratch.json");
    fs::write(&file, spec).unwrap();
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_terra"))
            .current_dir(&tmp.0)
            .args(["scenario", "check", "suite.json"])
            .output()
            .unwrap()
    };
    let good = run();
    assert!(good.status.success(), "{good:?}");
    let info: Value = serde_json::from_slice(&good.stdout).unwrap();
    assert_eq!(info["runtime_checked"], false);
    assert_eq!(info["trials"], 2);
    assert_eq!(fs::read_to_string(&file).unwrap(), spec);
    let mut empty: Value = serde_json::from_str(spec).unwrap();
    empty["cases"][1]["expect"]["stdout"] = json!("");
    fs::write(&file, empty.to_string()).unwrap();
    assert!(run().status.success());
    for (field, value, reason) in [
        ("expect", json!({"exit":125}), "expect.exit"),
        ("expect", json!({"exit":126}), "expect.exit"),
        ("expect", json!({"exit":127}), "expect.exit"),
        ("expect", json!({"exit":1,"stdout":null}), "expect.stdout"),
        ("expect", json!({"exit":1,"stdout":false}), "expect.stdout"),
        (
            "expect",
            json!({"exit":1,"fired_count":null}),
            "expect.fired_count",
        ),
        ("expect", json!({"exit":1,"changes":null}), "expect.changes"),
        (
            "expect",
            json!({"exit":1,"changes":[{"path":"x","kind":"added","sha256":null}]}),
            "sha256",
        ),
        ("parallel", json!(17), "parallel"),
        ("config", json!({}), "timeout_ms"),
        ("fault", json!({"fault":"unknown"}), "fault"),
        (
            "expect",
            json!({"exit":1,"changes":[{"path":"x","kind":"added"},{"path":"x","kind":"deleted"}]}),
            "expect.changes",
        ),
    ] {
        let mut suite: Value = serde_json::from_str(spec).unwrap();
        if field == "parallel" {
            suite[field] = value;
        } else {
            suite["cases"][1][field] = value;
        }
        fs::write(&file, suite.to_string()).unwrap();
        let bad = run();
        assert_eq!(bad.status.code(), Some(2), "{bad:?}");
        let error = String::from_utf8_lossy(&bad.stderr);
        assert!(
            error.contains(reason) && (field == "parallel" || error.contains("cases[1]")),
            "{error}"
        );
    }
    let mut suite: Value = serde_json::from_str(spec).unwrap();
    let config = &mut suite["cases"][0]["config"];
    config["service"] = json!({"port":9000,"delay_ms":25});
    fs::write(&file, suite.to_string()).unwrap();
    let missing = run();
    assert_eq!(missing.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&missing.stderr).contains("audit with service requires access"));
    suite["cases"][0]["config"]["access"] = json!({"execute":["/bin"]});
    fs::write(&file, suite.to_string()).unwrap();
    assert!(run().status.success());
    suite["cases"][0]["config"]["service"]["dns"] = true.into();
    fs::write(&file, suite.to_string()).unwrap();
    let dns = run();
    assert_eq!(dns.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&dns.stderr).contains("not UDP DNS"));
    suite["cases"][0]["config"]["service"]["dns_expect"] = json!("127.0.0.1");
    fs::write(&file, suite.to_string()).unwrap();
    assert!(run().status.success());
    for (path, value) in [
        ("/audit", json!(false)),
        ("/config/access", Value::Null),
        ("/config/service/dns", json!(false)),
        ("/config/service/dns_expect", json!("conc.test")),
        ("/config/service/dns_expect", json!("::1")),
        ("/config/service/dns_expect", json!("127.0.0.1:53")),
        ("/config/service/dns_expect", Value::Null),
    ] {
        let mut bad = suite.clone();
        *bad["cases"][0].pointer_mut(path).unwrap() = value;
        fs::write(&file, bad.to_string()).unwrap();
        let result = run();
        assert_eq!(result.status.code(), Some(2), "{result:?}");
        assert!(String::from_utf8_lossy(&result.stderr).contains("dns_expect"));
    }
    let case = &mut suite["cases"][0];
    case["audit"] = false.into();
    case["config"].as_object_mut().unwrap().remove("access");
    case["config"]["service"]
        .as_object_mut()
        .unwrap()
        .remove("dns_expect");
    fs::write(&file, suite.to_string()).unwrap();
    assert!(run().status.success());
    assert_eq!(fs::read_dir(&tmp.0).unwrap().count(), 1);
}

#[test]
fn compare_is_offline_and_does_not_execute_recorded_commands() {
    use serde_json::json;
    // Independent SHA-256 fixtures retain the original lowercase report format.
    const EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    const PRIVATE: &str = "66c279b1e928c2dd31a931998f6239872230eb459535a6ae9ccef3b5dcb8c99c";
    use std::fs;
    let root = std::env::temp_dir().join(format!("tera-compare-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let tmp = Scratch(root);
    let before = tmp.0.join("before");
    let after = tmp.0.join("after");
    let run = || {
        terra(&[
            "scenario",
            "compare",
            before.to_str().unwrap(),
            after.to_str().unwrap(),
        ])
    };
    let mut result = json!({"exit":0,"matched":true,"changes":{},"contents":{},
                            "stdout_sha256":EMPTY,"stderr_sha256":EMPTY});
    for (time, root) in [(1, &before), (999, &after)] {
        let dir = root.join("0001");
        fs::create_dir_all(&dir).unwrap();
        let summary = json!({"matched":true,"trials":[{"id":"0001","matched":true,"start_us":0,"end_us":time}]});
        let mut case =
            json!({"command":["/nonexistent/app"],"config":{"timeout_ms":100},"expect":{"exit":0}});
        if root == &before {
            // Historical case.json placeholders are equivalent to omission.
            case["expect"] = json!({"exit":0,"stdout":null,"fired_count":null});
        }
        fs::write(root.join("summary.json"), summary.to_string()).unwrap();
        fs::write(dir.join("case.json"), case.to_string()).unwrap();
        fs::write(dir.join("config.json"), case["config"].to_string()).unwrap();
        fs::write(dir.join("result.json"), result.to_string()).unwrap();
        for stream in ["stdout", "stderr"] {
            fs::write(dir.join(stream), b"").unwrap();
        }
    }
    assert!(run().status.success());
    let dir = after.join("0001");
    // No file assertions: consistency still applies to every observed entry.
    // Directories have no digest, and a symlink target is data, not a path to open.
    let mut codes = Vec::new();
    for (changes, contents, expected) in [
        (json!({"a":"modified"}), json!({"a":EMPTY}), 1),
        (
            json!({"d":"added","l":"modified"}),
            json!({"l":{"link":"../x"}}),
            1,
        ),
        (json!({"a":"deleted"}), json!({}), 1),
        (json!({}), json!({"a":EMPTY}), 2),
        (json!({"a":"deleted"}), json!({"a":EMPTY}), 2),
        (json!({"a":"unknown"}), json!({}), 2),
        (json!({"a":"added"}), json!({"a":"not-a-digest"}), 2),
        (json!({"a":"modified"}), json!({"a":{"link":null}}), 2),
        (json!({"../x":"added"}), json!({}), 2),
    ] {
        let mut altered = result.clone();
        altered["changes"] = changes;
        altered["contents"] = contents;
        fs::write(dir.join("result.json"), altered.to_string()).unwrap();
        let diff = run();
        codes.push((diff.status.code().unwrap(), expected));
        if diff.status.code() == Some(2) {
            assert!(diff.stdout.is_empty());
        }
    }
    assert!(
        codes.iter().all(|(got, want)| got == want),
        "diff (actual,expected): {codes:?}"
    );
    fs::write(dir.join("result.json"), result.to_string()).unwrap();
    fs::write(dir.join("stdout"), b"private text").unwrap();
    let invalid = run();
    assert_eq!(invalid.status.code(), Some(2));
    assert!(invalid.stdout.is_empty());
    result["stdout_sha256"] = PRIVATE.into();
    fs::write(dir.join("result.json"), result.to_string()).unwrap();
    let changed = run();
    assert_eq!(changed.status.code(), Some(1));
    let diff: serde_json::Value = serde_json::from_slice(&changed.stdout).unwrap();
    assert_eq!(diff["differences"][0]["fields"], json!(["stdout_sha256"]));
    assert!(!diff.to_string().contains("private text"));
    let gate = terra(&[
        "scenario",
        "compare",
        "--regressions-only",
        before.to_str().unwrap(),
        after.to_str().unwrap(),
    ]);
    assert!(gate.status.success());
    assert_eq!(gate.stdout, changed.stdout);
    assert_eq!(diff["regressions"], 0);
    for ids in [["0001", "0001"], ["0001", "../x"], ["0001", "0003"]] {
        let trials = ids.map(|id| json!({"id":id,"matched":true}));
        fs::write(
            after.join("summary.json"),
            json!({"matched":true,"trials":trials}).to_string(),
        )
        .unwrap();
        assert_eq!(run().status.code(), Some(2));
    }
}

#[test]
fn compare_recomputes_verdict_and_ignores_assertion_order() {
    use serde_json::json;
    use std::fs;
    let root = std::env::temp_dir().join(format!("tera-verdict-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let tmp = Scratch(root);
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_terra"))
            .current_dir(&tmp.0)
            .args([
                "scenario",
                "compare",
                "--regressions-only",
                "before",
                "after",
            ])
            .output()
            .unwrap()
    };
    let empty = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    let mut case = json!({"command":["/app"],"config":{"timeout_ms":1000},"expect":{"exit":0,"changes":[{"path":"a","kind":"added"},{"path":"b","kind":"added"}]}});
    let mut result = json!({"exit":0,"matched":true,"changes":{"a":"added","b":"added"},"contents":{"a":empty,"b":empty},"change_mismatches":[],"stdout_sha256":empty,"stderr_sha256":empty});
    let summary = |matched: bool| {
        json!({"format_version":2,"case_count":1,"matched":matched,"trials":[{"id":"0001","matched":matched}]}).to_string()
    };
    for name in ["before", "after"] {
        let report = tmp.0.join(name);
        let dir = report.join("0001");
        fs::create_dir_all(&dir).unwrap();
        fs::write(report.join("summary.json"), summary(true)).unwrap();
        fs::write(dir.join("config.json"), case["config"].to_string()).unwrap();
        fs::write(dir.join("case.json"), case.to_string()).unwrap();
        fs::write(dir.join("result.json"), result.to_string()).unwrap();
        for file in ["stdout", "stderr"] {
            fs::write(dir.join(file), b"").unwrap();
        }
    }
    let dir = tmp.0.join("after/0001");
    result["exit"] = 1.into();
    fs::write(dir.join("result.json"), result.to_string()).unwrap();
    let inconsistent = run();
    result["exit"] = 0.into();
    fs::write(dir.join("result.json"), result.to_string()).unwrap();
    case["expect"]["changes"].as_array_mut().unwrap().reverse();
    fs::write(dir.join("case.json"), case.to_string()).unwrap();
    let reordered = run();
    result["exit"] = 1.into();
    result["matched"] = false.into();
    fs::write(dir.join("result.json"), result.to_string()).unwrap();
    fs::write(tmp.0.join("after/summary.json"), summary(false)).unwrap();
    let regression = run();
    assert_eq!(
        [inconsistent, reordered, regression].map(|r| r.status.code()),
        [Some(2), Some(0), Some(1)]
    );
}

#[test]
fn never_falls_back_to_running_on_the_host() {
    let output = terra(&["run", "/", "--", "/bin/echo", "must not run"]);
    assert_eq!(output.status.code(), Some(125));
    assert!(output.stdout.is_empty());
    let message = String::from_utf8_lossy(&output.stderr);
    #[cfg(target_os = "linux")]
    assert!(message.contains("rootfs"));
    #[cfg(not(target_os = "linux"))]
    assert!(message.contains("Linux"));
}
