//! Bounded verification of the synthetic stdio protocol. The verifier is not
//! the workload; its requests never appear as target network operations.
use super::invalid;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    io::{self, Read},
    path::Path,
};

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Protocol {
    OfflineService,
    OfflineLlm,
    #[serde(rename = "offline-http")]
    Http,
}

impl Protocol {
    // Templates bound both live reads and saved evidence. Each # is a
    // lowercase hex digit. Each complete prediction must be in vocabulary.
    pub(super) fn response(self, stopped: bool) -> &'static [u8] {
        match (self, stopped) {
            (Self::Http, _) => unreachable!("HTTP has no stdio transcript"),
            (Self::OfflineService, false) => b"READY\nOK\n",
            (Self::OfflineService, true) => b"READY\nOK\nSTOPPED\n",
            (Self::OfflineLlm, false) => b"READY\nINFER\n########################\n",
            (Self::OfflineLlm, true) => b"READY\nINFER\n########################\nSTOPPED\n",
        }
    }
}

pub(super) fn valid_prefix(expected: &[u8], actual: &[u8]) -> bool {
    let mut id = 0u32;
    let mut digits = 0;
    actual.len() <= expected.len()
        && expected.iter().zip(actual).all(|(&want, &byte)| {
            if want != b'#' {
                return byte == want;
            }
            let digit = match byte {
                b'0'..=b'9' => byte - b'0',
                b'a'..=b'f' => byte - b'a' + 10,
                _ => return false,
            };
            id = (id << 4) | u32::from(digit);
            digits += 1;
            if digits == 8 {
                if id >= 32000 {
                    return false;
                }
                id = 0;
                digits = 0;
            }
            true
        })
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Receipt {
    pub ready: bool,
    pub requested: bool,
    pub response_valid: bool,
    pub waited: bool,
    pub stop_sent: bool,
    pub stopped: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub descendants: Option<bool>,
}

impl Receipt {
    fn consistent(&self, protocol: Protocol, output: &[u8], exit_ok: bool) -> bool {
        let response = protocol.response(false);
        let final_output = protocol.response(true);
        let stages = [
            self.ready,
            self.requested,
            self.response_valid,
            self.waited,
            self.stop_sent,
            self.stopped,
        ];
        self.descendants.is_none()
            && !stages.windows(2).any(|pair| !pair[0] && pair[1])
            && (!self.ready || output.starts_with(b"READY\n"))
            && (!self.response_valid
                || output
                    .get(..response.len())
                    .is_some_and(|s| valid_prefix(response, s)))
            && (!self.stopped
                || (exit_ok
                    && output.len() == final_output.len()
                    && valid_prefix(final_output, output)))
    }
}

pub(super) fn verify(dir: &Path, result: &Value, protocol: Option<Protocol>) -> io::Result<bool> {
    match (protocol, result.get("service")) {
        (None, None) => Ok(true),
        (Some(Protocol::Http), Some(saved)) => {
            // The supervisor, not the workload, supplies the HTTP receipt.
            // Verify the stop against the wait result, not just exit 137.
            let stop: Value = crate::artifact::read_json(&dir.join("execution.json"))?;
            verify_http(saved, &stop, &result["exit"])
        }
        (Some(protocol), Some(saved)) => {
            let receipt: Receipt = serde_json::from_value(saved.clone())?;
            let mut output = Vec::new();
            crate::artifact::input(&dir.join("stdout"))?
                .take(64)
                .read_to_end(&mut output)?;
            if !receipt.consistent(protocol, &output, result["exit"] == 0) {
                return Err(invalid("contradictory service evidence"));
            }
            Ok(receipt.stopped)
        }
        _ => Err(invalid("unexpected or missing service evidence")),
    }
}

fn verify_http(saved: &Value, stop: &Value, exit: &Value) -> io::Result<bool> {
    let r: Receipt = serde_json::from_value(saved.clone())?;
    let stages = [
        r.ready,
        r.requested,
        r.response_valid,
        r.waited,
        r.stop_sent,
        r.stopped,
    ];
    if stop["http"] != *saved
        || serde_json::to_value(&r)? != *saved
        || stages.windows(2).any(|pair| !pair[0] && pair[1])
        || r.waited != r.descendants.is_some()
        || (r.stopped
            && (*exit != 137
                || stop["signal"] != 9
                || stop["timed_out"] != false
                || stop["injected"] != false
                || stop["oom_kill"] != 0))
    {
        return Err(invalid("contradictory HTTP evidence"));
    }
    Ok(r.stopped && r.descendants == Some(false))
}

#[test]
fn http_requires_a_confirmed_stop_after_the_exchange() {
    use serde_json::json;
    let receipt = json!({"ready":true,"requested":true,"response_valid":true,"waited":true,
        "stop_sent":true,"stopped":true,"descendants":false});
    let stop = json!({"http":receipt,"signal":9,"timed_out":false,"injected":false,"oom_kill":0});
    assert!(verify_http(&receipt, &stop, &json!(137)).unwrap());
    for (key, value) in [
        ("signal", json!(null)),
        ("oom_kill", json!(1)),
        ("timed_out", json!(true)),
    ] {
        let mut bad = stop.clone();
        bad[key] = value;
        assert!(verify_http(&receipt, &bad, &json!(137)).is_err());
    }
    let mut bad = stop;
    bad["http"]["requested"] = false.into();
    assert!(verify_http(&receipt, &bad, &json!(137)).is_err());
    assert!(verify_http(&bad["http"], &bad, &json!(137)).is_err());
}

#[test]
fn receipt_cannot_skip_wait_or_claim_a_different_response() {
    let mut receipt = Receipt {
        ready: true,
        requested: true,
        response_valid: true,
        waited: true,
        stop_sent: true,
        stopped: true,
        descendants: None,
    };
    let transcript = b"READY\nOK\nSTOPPED\n";
    let service = Protocol::OfflineService;
    assert!(receipt.consistent(service, transcript, true));
    assert!(!receipt.consistent(service, transcript, false));
    assert!(!receipt.consistent(service, b"READY\nERROR\nSTOPPED\n", true));
    assert!(!receipt.consistent(Protocol::OfflineLlm, transcript, true));
    receipt.waited = false;
    assert!(!receipt.consistent(service, transcript, true));
}

#[test]
fn inference_requires_three_in_range_predictions() {
    let expected = Protocol::OfflineLlm.response(false);
    let example = b"READY\nINFER\n0000000000007cff00000002\n";
    assert_eq!(expected.len(), example.len());
    for end in 0..=example.len() {
        assert!(valid_prefix(expected, &example[..end]));
    }
    for bad in [b"00007d00", b"ffffffff", b"0000abcd", b"0000000G"] {
        let mut bytes = *example;
        bytes[28..36].copy_from_slice(bad);
        assert!(!valid_prefix(expected, &bytes));
    }
}
