//! Multisets of verified v2 activity. Both input lists are independently
//! capped at 2048 by the readers. Keep every distinct key, even at the cap.
use serde_json::{json, Value};
use std::collections::BTreeMap;

type Counts = BTreeMap<String, (Value, [usize; 2])>;

pub(super) fn compare(before: &Value, after: &Value) -> Value {
    let mut counts = Counts::new();
    let mut denials = Counts::new();
    for (side, trial) in [before, after].into_iter().enumerate() {
        collect(trial, |event| {
            // An unrelated new sibling can shift the canonical owner index.
            // Compare refusals by role/depth and operation, not that index.
            if event["outcome"] == "denied" {
                let mut refusal = event.clone();
                refusal.as_object_mut().unwrap().remove("owner");
                denials
                    .entry(refusal.to_string())
                    .or_insert((refusal, [0; 2]))
                    .1[side] += 1;
            }
            counts.entry(event.to_string()).or_insert((event, [0; 2])).1[side] += 1;
        });
    }
    let mut result = json!({
        "changed": false, "added": [], "removed": [],
        "new_violations": [], "persistent_violations": [], "resolved_violations": []
    });
    for (event, [old, new]) in counts.into_values().chain(denials.into_values()) {
        let denied = event["outcome"] == "denied" && event.get("owner").is_none();
        let added = new.saturating_sub(old);
        let removed = old.saturating_sub(new);
        if old != new {
            result["changed"] = Value::Bool(true);
        }
        for (key, count) in [
            ("added", if denied { 0 } else { added }),
            ("removed", if denied { 0 } else { removed }),
            ("new_violations", if denied { added } else { 0 }),
            (
                "persistent_violations",
                if denied { old.min(new) } else { 0 },
            ),
            ("resolved_violations", if denied { removed } else { 0 }),
        ] {
            if count > 0 {
                result[key]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"event": event, "count": count}));
            }
        }
    }
    result
}

// Allowlist even within validated events. In particular a bind to port zero
// requests automatic allocation; it says nothing about the allocated port.
fn project(raw: &Value) -> Value {
    let mut event = json!({"kind": raw["kind"]});
    let fields: &[&str] = match raw["kind"].as_str().unwrap() {
        "network" => &[
            "action", "family", "protocol", "address", "port", "outcome", "basis",
        ],
        "file" => &["action", "path_id", "outcome"],
        "exit" => &["code", "signal"],
        "exec" | "exec_failed" | "spawn" | "replaced" => &[],
        _ => unreachable!("validated event kind"),
    };
    for &field in fields {
        event[field] = raw[field].clone();
    }
    if event["action"] == "bind" && event["port"] == 0 {
        event["port"] = Value::Null;
    }
    event
}

#[derive(Default)]
struct Node {
    children: Vec<u64>,
    // Flat, delimited subtree key. Move keys into the parent, never emit
    // them or recursively serialize a potentially very deep process tree.
    key: Vec<String>,
    depth: usize,
    owner: usize,
}

fn collect(trial: &Value, mut emit: impl FnMut(Value)) {
    let events = trial["behavior"]["events"].as_array().unwrap();
    let root = events[0]["actor"].as_u64().unwrap();
    let mut nodes = BTreeMap::from([(root, Node::default())]);
    let mut births = vec![root];
    let mut projected = Vec::with_capacity(events.len());
    for (index, raw) in events.iter().enumerate() {
        let actor = raw["actor"].as_u64().unwrap();
        let mut event = project(raw);
        // The v2 reader requires adjacent matching pairs. Count each rename
        // as one directed edge, not as two unrelated endpoint frequencies.
        if event["kind"] == "file" && event["action"] == "rename_to" {
            continue;
        }
        if event["kind"] == "file" && event["action"] == "rename_from" {
            event["action"] = json!("rename");
            event["to_path_id"] = events[index + 1]["path_id"].clone();
        }
        let depth = nodes[&actor].depth;
        if event["kind"] == "spawn" {
            let child = raw["child"].as_u64().unwrap();
            nodes.get_mut(&actor).unwrap().children.push(child);
            nodes.insert(
                child,
                Node {
                    depth: depth + 1,
                    ..Node::default()
                },
            );
            births.push(child);
        }
        if event["kind"] == "replaced" {
            let by = raw["by"].as_u64().unwrap();
            event["by_depth"] = json!(nodes[&by].depth);
            nodes
                .get_mut(&by)
                .unwrap()
                .key
                .push(format!("replaces:{depth}"));
        }
        nodes.get_mut(&actor).unwrap().key.push(event.to_string());
        projected.push((actor, event, raw));
    }

    // Sort siblings by their entire unordered activity, including descendants.
    // Depth alone would conflate two siblings splitting work with one doing it all.
    for actor in births.into_iter().rev() {
        let mut node = nodes.remove(&actor).unwrap();
        node.key.sort_unstable();
        node.children
            .sort_unstable_by(|a, b| nodes[a].key.cmp(&nodes[b].key));
        for child in &node.children {
            node.key.push("[".into());
            node.key.append(&mut nodes.get_mut(child).unwrap().key);
            node.key.push("]".into());
        }
        nodes.insert(actor, node);
    }
    // Owner is a canonical position within a generation, not the trace ID.
    let mut generation = vec![root];
    while !generation.is_empty() {
        let mut next = Vec::new();
        for (owner, actor) in generation.into_iter().enumerate() {
            let node = nodes.get_mut(&actor).unwrap();
            node.owner = owner;
            next.extend_from_slice(&node.children);
        }
        generation = next;
    }
    for (actor, mut event, raw) in projected {
        let node = &nodes[&actor];
        event["lineage"] = json!(if actor == root { "root" } else { "descendant" });
        event["depth"] = json!(node.depth);
        event["owner"] = json!(node.owner);
        if event["kind"] == "spawn" {
            event["child_owner"] = json!(nodes[&raw["child"].as_u64().unwrap()].owner);
        } else if event["kind"] == "replaced" {
            event["by_owner"] = json!(nodes[&raw["by"].as_u64().unwrap()].owner);
        }
        emit(event);
    }
    for change in trial["final_changes"].as_array().unwrap() {
        emit(
            json!({"kind": "final_change", "change": change["change"], "path_id": change["path_id"]}),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trial(events: Vec<Value>) -> Value {
        let mut all = vec![json!({"kind":"exec", "actor":1})];
        all.extend(events);
        all.push(json!({"kind":"exit", "actor":1, "code":0}));
        json!({"behavior":{"events":all}, "final_changes":[]})
    }

    fn attempt(port: u16) -> Value {
        json!({"kind":"network", "actor":1, "action":"connect", "family":"ipv4",
               "protocol":"tcp", "address":"127.0.0.1", "port":port,
               "outcome":"denied", "basis":"tcp_port"})
    }

    #[test]
    fn high_destination_ports_and_multiplicity() {
        let one = trial(vec![attempt(53000)]);
        let moved = compare(&one, &trial(vec![attempt(53001)]));
        assert_eq!(moved["resolved_violations"][0]["event"]["port"], 53000);
        assert_eq!(moved["new_violations"][0]["event"]["port"], 53001);
        let more = compare(&one, &trial(vec![attempt(53000); 3]));
        assert_eq!(more["added"][0]["count"], 2);
        assert_eq!(more["new_violations"][0]["count"], 2);
        assert_eq!(more["persistent_violations"][0]["count"], 1);
        assert_eq!(compare(&one, &one)["changed"], false);
    }

    #[test]
    fn siblings_are_unordered_but_ownership_matters() {
        let run = |a, b| {
            let mut first = attempt(80);
            first["actor"] = json!(a);
            let mut second = attempt(443);
            second["actor"] = json!(b);
            trial(vec![
                json!({"kind":"spawn","actor":1,"child":2}),
                json!({"kind":"spawn","actor":1,"child":3}),
                first,
                second,
                json!({"kind":"exit","actor":2,"code":0}),
                json!({"kind":"exit","actor":3,"code":0}),
            ])
        };
        assert_eq!(compare(&run(2, 3), &run(3, 2))["changed"], false);
        assert_eq!(compare(&run(2, 3), &run(2, 2))["changed"], true);
        assert_eq!(compare(&run(2, 3), &run(1, 3))["changed"], true);
    }

    #[test]
    fn inserting_a_sibling_does_not_resolve_an_existing_refusal() {
        let mut refusal = attempt(9001);
        refusal["actor"] = json!(2);
        let spawn = json!({"kind":"spawn","actor":1,"child":2});
        let a = trial(vec![spawn.clone(), refusal.clone()]);
        let b = trial(vec![
            spawn,
            json!({"kind":"spawn","actor":1,"child":3}),
            json!({"kind":"exec","actor":3}),
            refusal,
        ]);
        let diff = compare(&a, &b);
        assert_eq!(diff["new_violations"], json!([]));
        assert_eq!(diff["persistent_violations"][0]["count"], 1);
    }

    #[test]
    fn compare_rename_pairs_not_endpoint_counts() {
        let run = |pairs: [(&str, &str); 2]| {
            trial(pairs.into_iter().flat_map(|(from,to)| {
            [("rename_from",from),("rename_to",to)].map(|(action,path)|json!({"kind":"file","actor":1,"action":action,"path_id":path.repeat(64),"outcome":"ok"}))
        }).collect())
        };
        let original = run([("a", "c"), ("b", "d")]);
        let reordered = run([("b", "d"), ("a", "c")]);
        let swapped = run([("a", "d"), ("b", "c")]);
        assert_eq!(compare(&original, &reordered)["changed"], false);
        assert_eq!(compare(&original, &swapped)["changed"], true);
    }

    #[test]
    fn bind_noise_and_failed_calls_are_not_violations() {
        let mut bind = attempt(0);
        bind["action"] = json!("bind");
        bind["outcome"] = json!("failed");
        bind["basis"] = Value::Null;
        let clean = trial(vec![bind.clone()]);
        bind["source_port"] = json!(55001);
        bind["pid"] = json!(42);
        bind["payload"] = json!("private");
        let noisy = trial(vec![bind]);
        assert_eq!(compare(&clean, &noisy)["changed"], false);
        let diff = compare(&trial(vec![]), &noisy);
        assert_eq!(diff["new_violations"], json!([]));
        assert!(!diff.to_string().contains("private"));
    }

    #[test]
    fn file_and_final_path_ids_are_independent_and_not_sampled() {
        let mut before = trial(vec![json!({"kind":"file","actor":1,"action":"read",
            "path_id":"a".repeat(64),"outcome":"denied"})]);
        before["final_changes"] = Value::Array(
            (0..2048)
                .map(|i| json!({"change":"added", "path_id":format!("{i:064x}")}))
                .collect(),
        );
        let mut after = before.clone();
        after["final_changes"][2047]["path_id"] = json!("b".repeat(64));
        let diff = compare(&before, &after);
        assert_eq!(diff["added"][0]["event"]["path_id"], "b".repeat(64));
        assert_eq!(
            diff["persistent_violations"][0]["event"]["path_id"],
            "a".repeat(64)
        );
    }
}
