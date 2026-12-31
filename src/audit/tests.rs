use super::*;
use std::{fs, path::PathBuf};

fn matching(property: &str, value: &str) -> Value {
    json!({"property":property, "requested":value, "observed":value, "status":"match", "source":"fixture"})
}

fn receipt() -> Value {
    json!({"verified":true, "checks":[
        matching("pid", "isolated"), matching("uts", "isolated"),
        matching("mnt", "isolated"), matching("ipc", "isolated"),
        matching("rootfs", "selected"), matching("procfs", "true"),
        matching("timeout_ms", "500")
    ]})
}

fn config() -> Config {
    Config {
        timeout_ms: Some(500),
        ..Config::default()
    }
}

fn read_snapshot(report: &Value) -> io::Result<Value> {
    struct Fixture(PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
    let path = std::env::temp_dir().join(format!(
        "tera-audit-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    fs::create_dir(&path).unwrap();
    let fixture = Fixture(path);
    fs::write(fixture.0.join("audit.json"), report.to_string()).unwrap();
    snapshot(&fixture.0, &config())
}

#[test]
fn snapshot_recomputes_status_and_unknown_overrides_difference() {
    let mut report = receipt();
    let stable = read_snapshot(&report).unwrap();
    assert_eq!(stable["outcome"], "verified");
    assert_eq!(
        stable["checks"]["pid"],
        json!({"requested":"isolated", "observed":"isolated", "status":"match"})
    );
    report["checks"][0]["observed"] = json!("shared");
    report["verified"] = json!(false);
    assert!(read_snapshot(&report).is_err());
    report["checks"][0]["status"] = json!("different");
    assert_eq!(read_snapshot(&report).unwrap()["outcome"], "different");
    report["checks"][1]["observed"] = Value::Null;
    report["checks"][1]["status"] = json!("unknown");
    assert_eq!(read_snapshot(&report).unwrap()["outcome"], "unknown");
    report["checks"].as_array_mut().unwrap().swap(0, 1);
    assert_eq!(read_snapshot(&report).unwrap()["outcome"], "unknown");
    report["verified"] = json!(true);
    assert!(read_snapshot(&report).is_err());
}

#[test]
fn snapshot_rejects_incomplete_duplicate_and_unrequested_evidence() {
    let mut report = receipt();
    report["checks"].as_array_mut().unwrap().remove(0);
    assert!(read_snapshot(&report).is_err());
    for check in [matching("net", "isolated"), matching("uts", "isolated")] {
        let mut other = receipt();
        other["checks"].as_array_mut().unwrap().push(check);
        assert!(read_snapshot(&other).is_err());
    }
    let mut report = receipt();
    report["checks"][0] = matching("pid", "shared");
    assert!(read_snapshot(&report).is_err());
    report["checks"][0] = matching("pid", "isolated");
    report["checks"][0]["source"] = json!("");
    assert!(read_snapshot(&report).is_err());
}

fn check<'a>(report: &'a mut Value, property: &str) -> &'a mut Value {
    report["checks"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|c| c["property"] == property)
        .unwrap()
}

fn accepts(config: &Config, report: &Value) -> bool {
    verify_requests(config, &serde_json::from_value(report.clone()).unwrap()).is_ok()
}

#[test]
fn scratch_capacity_must_be_a_possible_rounding_of_the_original_request() {
    let mut config = config();
    config.scratch_bytes = Some(4097);
    let mut report = receipt();
    assert!(!accepts(&config, &report));
    let checks = report["checks"].as_array_mut().unwrap();
    checks.push(matching("scratch_bytes", "8192"));
    assert!(accepts(&config, &report)); // legacy receipt
    report["scratch_request"] = json!(4098);
    assert!(!accepts(&config, &report));
    report["scratch_request"] = json!(4097);
    *check(&mut report, "scratch_bytes") = matching("scratch_bytes", "65536");
    assert!(accepts(&config, &report));
    *check(&mut report, "scratch_bytes") = matching("scratch_bytes", "12288");
    assert!(!accepts(&config, &report));
}

#[test]
fn delay_verdict_requires_both_measurements_and_the_requested_fixture() {
    let config = serde_json::from_value::<Config>(json!({
        "timeout_ms":500, "access": {"rootless":true},
        "service":{"port":8080,"delay_ms":10,"dns":true,"dns_expect":"127.0.0.1"}
    }))
    .unwrap()
    .validated()
    .unwrap();
    let mut report = receipt();
    let checks = report["checks"].as_array_mut().unwrap();
    for key in ["CapBnd", "CapEff", "CapPrm", "CapInh", "CapAmb"] {
        checks.push(matching(key, "0000000000000000"));
    }
    checks.extend([
        matching("user", "isolated"),
        matching("access.read", "[]"),
        matching("access.write", "[]"),
        matching("access.execute", "[]"),
        matching("access.tcp", "127.0.0.1:8080"),
        matching("NoNewPrivs", "1"),
        matching("Seccomp", "2"),
        matching("net", "isolated"),
        matching("tcp.listener", "127.0.0.1:8080"),
        matching("service.behavior", "HTTP 200"),
        matching("service.dns", "127.0.0.1"),
        matching("service.delay_ms", "10"),
    ]);
    assert!(!accepts(&config, &report));
    report["http_delay"] = json!({"sleep_ms":10, "worker_us":10000, "client_us":10000});
    assert!(accepts(&config, &report));
    for (field, value, verdict) in [
        ("worker_us", 9999, "delay below minimum"),
        ("client_us", 9999, "delay below minimum"),
        ("sleep_ms", 11, "wrong fixture delay: 11"),
    ] {
        let mut other = report.clone();
        other["http_delay"][field] = json!(value);
        assert!(!accepts(&config, &other));
        check(&mut other, "service.delay_ms")["observed"] = json!(verdict);
        assert!(accepts(&config, &other));
    }
    check(&mut report, "service.dns")["observed"] = json!("not an IP");
    assert!(!accepts(&config, &report));
}
