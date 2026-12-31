use super::*;
use serde_json::json;

const SAMPLE: &str = "42 sample=ab\n";
const SAVED: &str = "saved 42 sample=ab\n";

fn write(size: u64, result: i64, injected: bool) -> Event {
    Event::Write {
        size,
        result,
        injected,
    }
}

fn success() -> Trace {
    let mut initial = Hashes::from([(TEMP.into(), None), ("/data/attempt".into(), None)]);
    for path in BINARIES.into_iter().chain(["/data/value"]) {
        initial.insert(path.into(), Some(hash(path)));
    }
    Trace {
        format: FORMAT.into(),
        initial,
        target: Target::Temp,
        scenario: None,
        events: vec![
            Event::Clock { seconds: 42 },
            Event::Rand { byte: 0xab },
            write(6, 6, false),
            write(13, 13, false),
        ],
        code: 0,
        output: Hashes::from([
            ("/data/value".into(), Some(hash(SAVED))),
            ("/data/attempt".into(), Some(hash(SAMPLE))),
            (TEMP.into(), None),
        ]),
    }
}

#[test]
fn diff_requires_exact_paths_kinds_and_contents() {
    let mut trace = success();
    let diff = json!({
        "changes": {"data/value":"modified", "data/attempt":"added"},
        "contents": {"data/value":hash(SAVED), "data/attempt":hash(SAMPLE)}
    });
    assert!(trace.matches_diff(&diff));
    for (section, path, value) in [
        ("changes", "data/value", "added"),
        ("changes", "data/attempt", "modified"),
        ("changes", "data/value.tmp", "deleted"),
        ("changes", "/data/value", "modified"),
        ("contents", "data/value", &hash(SAMPLE)),
        ("contents", "data/value.tmp", &hash("")),
    ] {
        let mut other = diff.clone();
        other[section][path] = json!(value);
        assert!(!trace.matches_diff(&other), "{other}");
    }
    for section in ["changes", "contents"] {
        let mut incomplete = diff.clone();
        incomplete[section]
            .as_object_mut()
            .unwrap()
            .remove("data/attempt");
        assert!(!trace.matches_diff(&incomplete));
    }
    trace.output.insert("/other".into(), None);
    assert!(!trace.matches_diff(&diff));
    trace.output.remove("/other");
    trace.output.remove(TEMP);
    assert!(!trace.matches_diff(&diff));
    trace.output.insert("/other".into(), None);
    assert!(!trace.matches_diff(&diff));
}

#[test]
fn only_success_can_report_metadata_changes_to_the_old_value() {
    let mut trace = success();
    for (path, value) in &mut trace.output {
        value.clone_from(&trace.initial[path]);
    }
    let metadata =
        json!({"changes":{"data/value":"modified"},"contents":{"data/value":hash("/data/value")}});
    assert!(trace.matches_diff(&metadata));
    trace.code = 1;
    assert!(!trace.matches_diff(&metadata));
    let empty = json!({"changes":{},"contents":{}});
    assert!(trace.matches_diff(&empty));
    trace.output.insert(TEMP.into(), Some(hash("saved ")));
    assert!(!trace.matches_diff(&empty));
    assert!(trace.matches_diff(
        &json!({"changes":{"data/value.tmp":"added"},"contents":{"data/value.tmp":hash("saved ")}})
    ));
}

#[test]
fn capture_binds_inputs_order_fixture_and_final_files() {
    let valid = |t: &Trace| t.matches_capture(42, 0xab, None, 0);
    let mut trace = success();
    assert!(valid(&trace));
    assert!(!trace.matches_capture(43, 0xab, None, 0));
    assert!(!trace.matches_capture(42, 0xaa, None, 0));
    assert!(!trace.matches_capture(42, 0xab, None, 1));
    trace.format = "unknown".into();
    assert!(!valid(&trace));
    trace.format = FORMAT.into();
    trace.events.swap(0, 1);
    assert!(!valid(&trace));
    trace.events.swap(0, 1);
    trace.events.pop();
    assert!(!valid(&trace));
    for path in FILES {
        let mut trace = success();
        trace.output.insert(path.into(), Some(hash("wrong")));
        assert!(!valid(&trace), "{path}");
    }
    for path in BINARIES.into_iter().chain(FILES) {
        let mut trace = success();
        trace.initial.insert(path.into(), Some("invalid".into()));
        assert!(!valid(&trace), "{path}");
    }
}

fn rule(fault: Fault) -> Scenario {
    Scenario {
        target: Target::Temp,
        nth_write: 2.try_into().unwrap(),
        count: 1.try_into().unwrap(),
        fault,
    }
}

#[test]
fn injected_enospc_binds_errno_count_exit_and_preserved_value() {
    let mut trace = success();
    let fault = Some(rule(Fault::Enospc));
    let valid = |t: &Trace| t.matches_capture(42, 0xab, fault, 1);
    trace.scenario = fault;
    trace.code = 28;
    trace.events[3] = write(13, -28, true);
    trace
        .output
        .insert("/data/value".into(), trace.initial["/data/value"].clone());
    assert!(valid(&trace));
    assert!(!trace.matches_capture(42, 0xab, None, 1));
    assert!(!trace.matches_capture(42, 0xab, fault, 0));
    for bad in [
        write(13, -5, true),
        write(13, -28, false),
        write(12, -28, true),
    ] {
        trace.events[3] = bad;
        assert!(!valid(&trace));
    }
    trace.events[3] = write(13, -28, true);
    trace.code = 1;
    assert!(!valid(&trace));
    trace.code = 28;
    trace.output.insert("/data/value".into(), Some(hash(SAVED)));
    assert!(!valid(&trace));
}

#[test]
fn injected_short_write_requires_exact_retry_and_exhausts_budget() {
    let mut trace = success();
    trace.scenario = Some(rule(Fault::ShortWrite));
    let valid = |t: &Trace| t.matches_capture(42, 0xab, t.scenario, 1);
    trace.events[3] = write(13, 1, true);
    assert!(!valid(&trace));
    trace.events.push(write(12, 12, false));
    assert!(valid(&trace));
    trace.events[4] = write(13, 13, false);
    assert!(!valid(&trace));
    trace.events[4] = write(12, 1, true);
    trace.events.push(write(11, 11, false));
    assert!(!trace.matches_capture(42, 0xab, trace.scenario, 2));
    trace.scenario.as_mut().unwrap().count = 2.try_into().unwrap();
    assert!(trace.matches_capture(42, 0xab, trace.scenario, 2));
}
