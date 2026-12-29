//! Assertions are evaluated against the collected branch diff. Spec paths
//! are identifiers, never host paths to open during or after a trial.
use super::invalid;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};
use std::{collections::BTreeSet, io};

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Added,
    Modified,
    Deleted,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Change {
    path: String,
    kind: Kind,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "parse"
    )]
    sha256: Option<String>,
}

// Missing means no assertion. Explicit null must not disable an assertion.
pub(super) fn parse<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

fn relative(path: &str) -> bool {
    !path.contains('\0') && !path.split('/').any(|s| matches!(s, "" | "." | ".."))
}

fn digest(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

// Contents is a partial map: a changed directory has no file bytes. Every
// entry that *is* present must describe a surviving path in the branch diff.
pub(super) fn verify_diff(report: &Value) -> io::Result<()> {
    let invalid_diff = || invalid("inconsistent branch diff");
    let changes = report["changes"].as_object().ok_or_else(invalid_diff)?;
    let contents = report["contents"].as_object().ok_or_else(invalid_diff)?;
    for (path, kind) in changes {
        if !relative(path) || !matches!(kind.as_str(), Some("added" | "modified" | "deleted")) {
            return Err(invalid_diff());
        }
    }
    for (path, entry) in contents {
        let link = entry.as_object().is_some_and(|obj| {
            obj.len() == 1
                && entry["link"]
                    .as_str()
                    .is_some_and(|target| !target.is_empty() && !target.contains('\0'))
        });
        if !matches!(
            changes.get(path).and_then(Value::as_str),
            Some("added" | "modified")
        ) || !(entry.as_str().is_some_and(digest) || link)
        {
            return Err(invalid_diff());
        }
    }
    Ok(())
}

pub(super) fn validate(changes: &[Change]) -> io::Result<()> {
    let mut paths = BTreeSet::new();
    for change in changes {
        if !relative(&change.path) || !paths.insert(&change.path) {
            return Err(invalid(
                "expect.changes requires unique relative paths without . or ..",
            ));
        }
        if let Some(hash) = &change.sha256 {
            if change.kind == Kind::Deleted || !digest(hash) {
                return Err(invalid(
                    "expect.changes.sha256: expected lowercase SHA-256 for an added or modified file",
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn compare(expected: &[Change], report: &Value) -> io::Result<Vec<Value>> {
    let mut actual = report["changes"]
        .as_object()
        .ok_or_else(|| invalid("invalid branch diff"))?
        .clone();
    let mut failures = Vec::new();
    for want in expected {
        let path = &want.path;
        let kind = actual.remove(path);
        if kind.as_ref() != Some(&json!(want.kind)) {
            failures
                .push(json!({"path":path,"property":"kind","expected":want.kind,"observed":kind}));
        } else if let Some(hash) = &want.sha256 {
            let got = &report["contents"][path];
            if got.as_str() != Some(hash.as_str()) {
                failures
                    .push(json!({"path":path,"property":"sha256","expected":hash,"observed":got}));
            }
        }
    }
    for (path, kind) in actual {
        failures.push(json!({"path":path,"property":"kind","expected":null,"observed":kind}));
    }
    Ok(failures)
}
