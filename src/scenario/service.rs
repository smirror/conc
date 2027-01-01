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
}

impl Receipt {
    fn consistent(&self, output: &[u8], exit_ok: bool) -> bool {
        let stages = [
            self.ready,
            self.requested,
            self.response_valid,
            self.waited,
            self.stop_sent,
            self.stopped,
        ];
        !stages.windows(2).any(|pair| !pair[0] && pair[1])
            && (!self.ready || output.starts_with(b"READY\n"))
            && (!self.response_valid || output.starts_with(b"READY\nOK\n"))
            && (!self.stopped || (exit_ok && output == b"READY\nOK\nSTOPPED\n"))
    }
}

pub(super) fn verify(dir: &Path, result: &Value, protocol: Option<Protocol>) -> io::Result<bool> {
    match (protocol, result.get("service")) {
        (None, None) => Ok(true),
        (Some(Protocol::OfflineService), Some(saved)) => {
            let receipt: Receipt = serde_json::from_value(saved.clone())?;
            let mut output = Vec::new();
            crate::artifact::input(&dir.join("stdout"))?
                .take(64)
                .read_to_end(&mut output)?;
            if !receipt.consistent(&output, result["exit"] == 0) {
                return Err(invalid("contradictory service evidence"));
            }
            Ok(receipt.stopped)
        }
        _ => Err(invalid("unexpected or missing service evidence")),
    }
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
    };
    let transcript = b"READY\nOK\nSTOPPED\n";
    assert!(receipt.consistent(transcript, true));
    assert!(!receipt.consistent(transcript, false));
    assert!(!receipt.consistent(b"READY\nERROR\nSTOPPED\n", true));
    receipt.waited = false;
    assert!(!receipt.consistent(transcript, true));
}
