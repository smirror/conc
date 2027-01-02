use super::{decide, meta, unknown, Record};
use serde_json::json;
#[test]
fn shared_without_id_is_never_fresh() {
    let r = Record {
        status: "PASS",
        window: "main_execution",
        role: "main",
        coverage: "complete",
        version: Some("a".repeat(64)),
        generation: Some(2),
        ..unknown()
    };
    let (out, ok) = decide(&r, &r);
    assert!(!ok);
    assert_eq!(out["comparison"], "shared_history");
    assert_eq!(out["before"]["layer_history"], "carried");
    assert_eq!(out["layer"], "unknown");
}
#[test]
fn partial_cannot_hide_known_failure() {
    let a = Record {
        status: "FAIL",
        coverage: "partial",
        ..unknown()
    };
    let (out, ok) = decide(&a, &unknown());
    assert!(!ok);
    assert_eq!(out["status"], "FAIL");
    assert_eq!(out["comparison"], "unknown");
    assert_eq!(out["known_failure_before"], true);
}
#[test]
fn guard_both_unmarked_legacy_none() {
    assert!(meta::guard(&json!({}), &json!({})).is_none());
}

#[test]
fn guard_one_marked_scope_unknown() {
    let marked = json!({"clean_environment_sha256": "x".repeat(64)});
    assert_eq!(meta::guard(&marked, &json!({})), Some("scope_unknown"));
}

#[test]
fn guard_unequal_valid_env_version() {
    let sha_a = json!({"clean_environment_sha256": "a".repeat(64)});
    let sha_b = json!({"clean_environment_sha256": "b".repeat(64)});
    assert_eq!(meta::guard(&sha_a, &sha_b), Some("environment_version"));
}

#[test]
fn stamp_valid_main() {
    let v = json!({
        "role": "main",
        "selector": format!("name@{}", "a".repeat(64)),
        "generation": 1u64,
        "layer_dev": 2u64,
        "layer_ino": 3u64,
        "changes_scope": "shared_layer_snapshot"
    });
    let mut result = json!({"container_execution":v});
    assert!(meta::stamp(&result).is_some());
    assert_eq!(meta::guard(&result, &result), Some("shared_history"));
    result["container_execution"]["layer_id"] = json!("g".repeat(32));
    assert!(meta::stamp(&result).is_none());
    result["container_execution"]["layer_id"] = json!("0".repeat(32));
    assert!(meta::stamp(&result).is_some());
    result["clean_environment_sha256"] = json!("a".repeat(64));
    assert!(meta::stamp(&result).is_none());
}

#[test]
fn blocked_enforce_blocked_returns_true() {
    let journal = json!({
        "events": [
            {"trial_id":"0001","stage":"execute","outcome":"not_run"},
            {"trial_id":"0001","stage":"enforce","outcome":"blocked"},
            {"trial_id":"0001","stage":"observe","outcome":"ok","missing":null}
        ]
    });
    assert!(super::blocked(&journal));
    assert!(!super::blocked(
        &json!({"events":[{"stage":"enforce","outcome":"unknown"}]})
    ));
}

#[test]
fn observed_sole_ok_with_missing_null_or_absent() {
    let ok_null = json!({
        "events": [
            {"trial_id":"0001","stage":"observe","outcome":"ok","missing":null}
        ]
    });
    assert!(super::observed(&ok_null, "0001"));

    let ok_absent = json!({
        "events": [
            {"trial_id":"0001","stage":"observe","outcome":"ok"}
        ]
    });
    assert!(super::observed(&ok_absent, "0001"));

    let missing_usage = json!({
        "events": [
            {"trial_id":"0001","stage":"observe","outcome":"ok","missing":null},
            {"trial_id":"0001","stage":"observe","outcome":"ok","missing":"missing_usage"}
        ]
    });
    assert!(!super::observed(&missing_usage, "0001"));

    let wrong_trial = json!({
        "events": [
            {"trial_id":"0002","stage":"observe","outcome":"ok","missing":null}
        ]
    });
    assert!(!super::observed(&wrong_trial, "0001"));
    assert!(!super::observed(
        &json!({"events":[{"trial_id":"0001","stage":"observe","outcome":"ok","missing":"missing_usage"}]}),
        "0001"
    ));
    assert!(!super::observed(&json!({"events":[]}), "0001"));
}
