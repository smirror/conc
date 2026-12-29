use super::*;

const SAMPLE: &str = "0 sample=00\n";

// Offline evidence only. Select a rule beyond the end so a negative result
// or partial write represents ordinary I/O rather than a scripted fault.
fn failed(target: Target, results: &[i64], attempt: Option<&str>, temp: Option<&str>) -> bool {
    let rule = Some(Scenario {
        target,
        nth_write: 3.try_into().unwrap(),
        count: 1.try_into().unwrap(),
        fault: Fault::Eio,
    });
    let mut initial = Hashes::new();
    for path in BINARIES.into_iter().chain(["/data/value"]) {
        initial.insert(path.into(), Some(hash(path)));
    }
    initial.insert("/data/attempt".into(), None);
    initial.insert(TEMP.into(), None);
    let output = Hashes::from([
        ("/data/value".into(), initial["/data/value"].clone()),
        ("/data/attempt".into(), attempt.map(hash)),
        (TEMP.into(), temp.map(hash)),
    ]);
    let mut events = vec![Event::Clock { seconds: 0 }, Event::Rand { byte: 0 }];
    for (i, &result) in results.iter().enumerate() {
        events.push(Event::Write {
            size: if target == Target::Temp && i == 0 {
                6
            } else {
                SAMPLE.len() as u64
            },
            result,
            injected: false,
        });
    }
    Trace {
        format: FORMAT.into(),
        initial,
        target,
        scenario: rule,
        events,
        code: 1,
        output,
    }
    .matches_capture(0, 0, rule, 0)
}

#[test]
fn attempt_stops_before_temp_open() {
    use Target::Attempt;
    assert!(failed(Attempt, &[], None, None));
    assert!(!failed(Attempt, &[], Some(""), None));
    assert!(failed(Attempt, &[2], Some("0 "), None));
    assert!(!failed(Attempt, &[2], Some("0 "), Some("")));
}

#[test]
fn temp_write_and_rename_failures_have_distinct_outputs() {
    use Target::Temp;
    let attempt = Some(SAMPLE);
    assert!(failed(Temp, &[6, -5], attempt, None));
    assert!(failed(Temp, &[6, -5], attempt, Some("saved ")));
    assert!(!failed(Temp, &[6, -5], attempt, Some("saved")));
    let complete = [6, SAMPLE.len() as i64];
    assert!(failed(
        Temp,
        &complete,
        attempt,
        Some(&format!("saved {SAMPLE}"))
    ));
    assert!(!failed(Temp, &complete, attempt, None));
}

#[test]
fn unobserved_writes_still_require_reachable_prefixes() {
    assert!(failed(Target::Temp, &[], Some("0 "), None));
    assert!(!failed(Target::Temp, &[], Some("x"), None));
    assert!(!failed(Target::Temp, &[], Some(SAMPLE), Some("")));
    assert!(failed(Target::Value, &[], Some(SAMPLE), Some("sav")));
    assert!(!failed(Target::Value, &[], Some("0 "), Some("sav")));
}
