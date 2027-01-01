use crate::artifact::hex;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const LIMIT: usize = 2048;

// verify_diff has checked the relative guest paths. Never resolve them on
// the host or include the accompanying contents map, even for symlinks.
pub(super) fn project(result: &Value) -> Option<Vec<Value>> {
    let changes = result["changes"].as_object()?;
    if changes.len() > LIMIT {
        return None;
    }
    let mut delta = Vec::with_capacity(changes.len());
    for (path, kind) in changes {
        let change = match kind.as_str()? {
            "added" => "added",
            "modified" => "modified",
            "deleted" => "removed",
            _ => return None,
        };
        let id = Sha256::new()
            .chain_update(b"/")
            .chain_update(path.as_bytes())
            .finalize();
        delta.push(json!({"change": change, "path_id": hex(&id)}));
    }
    // Do not reveal the lexical ordering of private names.
    delta.sort_unstable_by(|a, b| a["path_id"].as_str().cmp(&b["path_id"].as_str()));
    Some(delta)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_kind_and_absolute_guest_path_hash_survive() {
        let result = json!({
            "changes": {"private/é": "modified"},
            "contents": {"private/é": {"link": "private-target"}},
            "inspection_error": "private-error"
        });
        assert_eq!(
            project(&result).unwrap(),
            vec![json!({
                "change": "modified",
                "path_id": "501d7814ee7268f8b838610a1d44d02f9b242605a2b5f9166c56fe57928af950"
            })]
        );
        let removed = project(&json!({"changes": {"gone": "deleted"}})).unwrap();
        assert_eq!(removed[0]["change"], "removed");
    }

    #[test]
    fn unavailable_is_not_empty_or_truncated() {
        assert_eq!(project(&json!({})), None);
        let mut result = json!({"changes": {}});
        assert_eq!(project(&result), Some(vec![]));
        for i in 0..=LIMIT {
            result["changes"][i.to_string()] = json!("added");
        }
        assert_eq!(project(&result), None);
    }
}
