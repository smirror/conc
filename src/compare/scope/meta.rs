use serde_json::Value;

pub(in crate::compare) struct Stamp {
    pub(in crate::compare) version: String,
    pub(in crate::compare) layer: Option<String>,
    pub(in crate::compare) generation: Option<u64>,
    pub(in crate::compare) role: &'static str,
    pub(in crate::compare) window: &'static str,
}

pub(in crate::compare) fn stamp(result: &Value) -> Option<Stamp> {
    let has_clean = result.get("clean_environment_sha256").is_some();
    let has_exec = result.get("container_execution").is_some();
    match (has_clean, has_exec) {
        (true, false) => {
            let digest = result["clean_environment_sha256"].as_str()?;
            if !crate::artifact::valid_digest(digest) {
                return None;
            }
            Some(Stamp {
                version: digest.to_owned(),
                layer: None,
                generation: None,
                role: "clean",
                window: "full_execution",
            })
        }
        (false, true) => {
            let meta = &result["container_execution"];
            let role = match meta["role"].as_str() {
                Some("main") => "main",
                Some("exec") => "exec",
                _ => return None,
            };
            let window = match role {
                "main" => "main_execution",
                _ => "extra_execution",
            };
            let selector = meta["selector"].as_str()?;
            let (name, digest) = selector.rsplit_once('@')?;
            if name.is_empty() || !crate::artifact::valid_digest(digest) {
                return None;
            }
            if meta["changes_scope"] != "shared_layer_snapshot" {
                return None;
            }
            let _layer_dev = meta["layer_dev"].as_u64()?;
            let layer_ino = meta["layer_ino"].as_u64()?;
            if layer_ino == 0 {
                return None;
            }
            let generation = meta["generation"].as_u64()?;
            if generation == 0 {
                return None;
            }
            let layer_id = match &meta["layer_id"] {
                Value::Null => None,
                Value::String(s)
                    if s.len() == 32
                        && s.bytes()
                            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()) =>
                {
                    Some(s.clone())
                }
                _ => return None,
            };
            Some(Stamp {
                version: digest.to_owned(),
                layer: layer_id,
                generation: Some(generation),
                role,
                window,
            })
        }
        _ => None,
    }
}

pub(in crate::compare) fn guard(a: &Value, b: &Value) -> Option<&'static str> {
    if [a, b].iter().all(|v| {
        v.get("container_execution").is_none() && v.get("clean_environment_sha256").is_none()
    }) {
        return None;
    }
    let (Some(sa), Some(sb)) = (stamp(a), stamp(b)) else {
        return Some("scope_unknown");
    };
    if sa.version != sb.version {
        return Some("environment_version");
    }
    if sa.role != sb.role {
        return Some("observation_window");
    }
    if sa.role != "clean" || sb.role != "clean" {
        return Some("shared_history");
    }
    None
}
