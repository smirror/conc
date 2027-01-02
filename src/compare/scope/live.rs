use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    attempted: u8,
    sent: u8,
    accepted: u8,
    outcome: String,
    joined: bool,
    socket_closed: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LiveJson {
    format_version: u8,
    verification_mode: String,
    owns_target: bool,
    execution_role: String,
    report_name: String,
    count: u8,
    timeout_ms: u64,
    generation: u64,
    environment_sha256: String,
    status: String,
    receipt: Receipt,
    interrupted: bool,
    main_active_at_end: bool,
    observation_window: String,
    effects_reverted: bool,
    #[serde(rename = "layer_dev")]
    _layer_dev: u64,
    layer_ino: u64,
    layer_id: Option<String>,
}

pub(super) fn read(root: &std::path::Path) -> Option<super::Record> {
    let mut reader = crate::artifact::input(&root.join("live.json")).ok()?;
    let mut buf = Vec::new();
    std::io::Read::read_to_end(&mut std::io::Read::take(&mut reader, 16385), &mut buf).ok()?;
    if buf.len() > 16384 {
        return None;
    }

    let v: LiveJson = serde_json::from_slice(&buf).ok()?;

    if v.format_version != 1 {
        return None;
    }
    if v.verification_mode != "live" {
        return None;
    }
    if v.owns_target {
        return None;
    }
    if v.execution_role != "test_client" {
        return None;
    }
    if v.observation_window != "requests_only" {
        return None;
    }
    if v.effects_reverted {
        return None;
    }

    // Validate report_name: "live-" + 32 lowercase hex
    {
        let name = &v.report_name;
        if !name.starts_with("live-") {
            return None;
        }
        let hex_part = &name["live-".len()..];
        if hex_part.len() != 32
            || !hex_part
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        {
            return None;
        }
    }

    // Validate environment_sha256
    if !crate::artifact::valid_digest(&v.environment_sha256) {
        return None;
    }

    // Validate layer_id if present: 32 lowercase hex
    if let Some(ref lid) = v.layer_id {
        if lid.len() != 32
            || !lid
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        {
            return None;
        }
    }

    // Validate layer_ino > 0
    if v.layer_ino == 0 {
        return None;
    }

    // Validate generation > 0
    if v.generation == 0 {
        return None;
    }

    // Validate count 1..8
    if !(1..=8).contains(&v.count) {
        return None;
    }

    // Validate timeout_ms 1..2000
    if !(1..=2000).contains(&v.timeout_ms) {
        return None;
    }

    // Validate receipt outcome is a known constant
    let known_outcomes = [
        "verified",
        "mismatch",
        "worker_failed",
        "watch_failed",
        "interrupted",
        "stopping",
        "timeout",
        "setns_failed",
        "isolation_unconfirmed",
        "connect_failed",
        "nonblocking_failed",
        "write_failed",
        "oversize",
        "incomplete",
        "readiness_failed",
        "read_failed",
    ];
    if !known_outcomes.contains(&v.receipt.outcome.as_str()) {
        return None;
    }

    if matches!(
        v.receipt.outcome.as_str(),
        "worker_failed" | "watch_failed" | "setns_failed" | "isolation_unconfirmed"
    ) && v.receipt.joined
    {
        return None;
    }
    if matches!(
        v.receipt.outcome.as_str(),
        "connect_failed"
            | "nonblocking_failed"
            | "write_failed"
            | "oversize"
            | "incomplete"
            | "read_failed"
    ) && !v.receipt.joined
    {
        return None;
    }
    // Validate receipt flags
    if !v.receipt.socket_closed {
        return None;
    }

    // Validate counter relationships: accepted <= sent <= attempted <= count
    let count = v.count;
    let attempted = v.receipt.attempted;
    let sent = v.receipt.sent;
    let accepted = v.receipt.accepted;
    if !(accepted <= sent && sent <= attempted && attempted <= count) {
        return None;
    }
    if attempted.saturating_sub(accepted) > 1 {
        return None;
    }
    if sent.saturating_sub(accepted) > 1 {
        return None;
    }

    // Recompute status from stored fields; reject contradiction
    let recomputed_status: &'static str = if v.receipt.outcome == "mismatch" {
        "FAIL"
    } else if v.main_active_at_end
        && !v.interrupted
        && v.receipt.joined
        && v.receipt.socket_closed
        && v.receipt.outcome == "verified"
        && accepted == count
        && sent == count
        && attempted == count
    {
        "PASS"
    } else {
        "UNKNOWN"
    };

    if v.status != recomputed_status {
        return None;
    }

    if (!v.receipt.joined && attempted != 0)
        || (v.receipt.outcome == "verified" && (!v.receipt.joined || accepted != count))
        || (v.receipt.outcome == "readiness_failed" && (!v.receipt.joined || attempted != 0))
    {
        return None;
    }
    if recomputed_status == "FAIL" && (!v.receipt.joined || sent != accepted + 1) {
        return None;
    }
    let status = recomputed_status;
    let layer = v.layer_id;

    Some(super::Record {
        status,
        version: Some(v.environment_sha256),
        layer,
        generation: Some(v.generation),
        role: "test_client",
        window: "requests_only",
        coverage: if status == "UNKNOWN" || attempted < count {
            "partial"
        } else {
            "complete"
        },
        ..super::Record::default()
    })
}
