//! Resident scenarios select the exchange, required input and stop method.
//! The runtime owns deadlines, isolation, observation, signalling and recovery.
mod assertions;
pub(crate) mod http;
mod stdio;
use super::invalid;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    io::{self, Read},
    path::Path,
};
pub(super) use stdio::Stdio;

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Protocol {
    OfflineService,
    OfflineLlm,
    #[serde(rename = "offline-http")]
    Http,
    #[serde(rename = "live-http")]
    LiveHttp,
}

#[derive(Clone, Copy)]
pub(super) enum Transport {
    Stdio(Stdio),
    Http,
}

impl Protocol {
    pub(super) fn transport(self) -> Transport {
        match self {
            Self::OfflineService => Transport::Stdio(stdio::SERVICE),
            Self::OfflineLlm => Transport::Stdio(stdio::INFERENCE),
            Self::Http | Self::LiveHttp => Transport::Http,
        }
    }

    pub(super) fn socket(self) -> bool {
        matches!(self.transport(), Transport::Http)
    }

    pub(super) fn live(self) -> bool {
        matches!(self, Self::LiveHttp)
    }

    pub(super) fn expected_exit(self) -> u8 {
        if self.live() {
            return 0;
        }
        match self.transport() {
            Transport::Http => 137,
            Transport::Stdio(_) => 0,
        }
    }

    pub(super) fn validate(self, case: &super::Case) -> io::Result<()> {
        if self.live() {
            if case.config.exchange.is_none() {
                return Err(invalid("live-http requires exchange configuration"));
            }
            if case.config.listen().is_none() {
                return Err(invalid("live-http requires exact listener configuration"));
            }
        }
        if self.requires_input()
            && (case.command.len() != 1
                || case.config.limits.pids != Some(1)
                || case.config.access.as_ref().is_none_or(|a| {
                    a.write.iter().any(|p| {
                        !p.starts_with("/out")
                            || p.components().any(|c| c == std::path::Component::ParentDir)
                    })
                }))
        {
            return Err(invalid("offline-llm requires a single process without arguments and writes only under /out"));
        }
        Ok(())
    }

    fn requires_input(self) -> bool {
        matches!(self, Self::OfflineLlm)
    }

    #[cfg(target_os = "linux")]
    pub(super) fn validate_files(self, base: &Path) -> io::Result<()> {
        if self.requires_input() {
            let size = crate::trusted::file(&base.join("input/model.bin"))?
                .metadata()?
                .len();
            if !matches!(size, 60816028 | 167020572) {
                return Err(invalid("unexpected registered input size"));
            }
        }
        Ok(())
    }

    pub(super) fn validate_origin(self, origin: &crate::provenance::Origin) -> io::Result<()> {
        if self.requires_input()
            && !matches!(
                origin.model_digest(),
                Some(
                    "cd590644d963867a2b6e5a1107f51fad663c41d79c149fbecbbb1f95fa81f49a"
                        | "9f65a1000e17d0bc167dd6332e0ce5119a0222a3d920cead5bce413bfab2ee7b"
                )
            )
        {
            return Err(invalid("offline-llm requires a pinned model"));
        }
        Ok(())
    }
}

pub(crate) fn required_open(case: &Value) -> Option<&[u8]> {
    let protocol = Protocol::deserialize(&case["lifecycle"]).ok()?;
    if protocol.requires_input() {
        return Some(b"/input/model.bin");
    }
    case["config"]["exchange"]["require_open"]
        .as_str()
        .map(str::as_bytes)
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
    fn ordered(&self) -> bool {
        let stages = [
            self.ready,
            self.requested,
            self.response_valid,
            self.waited,
            self.stop_sent,
            self.stopped,
        ];
        !stages.windows(2).any(|pair| !pair[0] && pair[1])
    }

    fn consistent(&self, protocol: Stdio, output: &[u8], exit_ok: bool) -> bool {
        let response = protocol.response(false);
        let final_output = protocol.response(true);
        self.descendants.is_none()
            && self.ordered()
            && (!self.ready || output.starts_with(protocol.ready))
            && (!self.response_valid
                || output
                    .get(..response.len())
                    .is_some_and(|s| protocol.valid_prefix(response, s)))
            && (!self.stopped
                || (exit_ok
                    && output.len() == final_output.len()
                    && protocol.valid_prefix(final_output, output)))
    }
}

pub(super) fn verify(dir: &Path, result: &Value, protocol: Option<Protocol>) -> io::Result<bool> {
    if protocol.is_some_and(Protocol::live) {
        return if result.get("service").is_none() {
            Ok(true)
        } else {
            Err(invalid("unexpected verifier receipt on live main"))
        };
    }
    match (protocol.map(Protocol::transport), result.get("service")) {
        (None, None) => Ok(true),
        (Some(Transport::Http), Some(saved)) => {
            let stop: Value = crate::artifact::read_json(&dir.join("execution.json"))?;
            verify_http(saved, &stop, &result["exit"])
        }
        (Some(Transport::Stdio(protocol)), Some(saved)) => {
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
    if stop["http"] != *saved
        || serde_json::to_value(&r)? != *saved
        || !r.ordered()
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
    let service = stdio::SERVICE;
    assert!(receipt.consistent(service, transcript, true));
    assert!(!receipt.consistent(service, transcript, false));
    assert!(!receipt.consistent(service, b"READY\nERROR\nSTOPPED\n", true));
    assert!(!receipt.consistent(stdio::INFERENCE, transcript, true));
    receipt.waited = false;
    assert!(!receipt.consistent(service, transcript, true));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_http_roundtrip() {
        let serialized = serde_json::to_string(&Protocol::LiveHttp).unwrap();
        assert_eq!(serialized, "\"live-http\"");
        let deserialized: Protocol = serde_json::from_str("\"live-http\"").unwrap();
        assert!(matches!(deserialized, Protocol::LiveHttp));
    }

    #[test]
    fn live_http_distinguished_from_offline_http() {
        let live = Protocol::LiveHttp;
        let offline = Protocol::Http;
        assert!(live.live());
        assert!(!offline.live());
        assert!(live.socket());
        assert!(offline.socket());
    }

    #[test]
    fn live_http_expected_exit_zero() {
        assert_eq!(Protocol::LiveHttp.expected_exit(), 0);
        assert_eq!(Protocol::Http.expected_exit(), 137);
    }

    #[test]
    fn live_http_no_service_receipt() {
        use serde_json::json;
        let result_no_service = json!({});
        let result_with_service = json!({"service": {"some": "data"}});
        // No service key: Ok(true)
        let ok = super::super::service::verify(
            std::path::Path::new("/nonexistent"),
            &result_no_service,
            Some(Protocol::LiveHttp),
        );
        assert!(ok.unwrap());
        // With service key: Err
        let err = super::super::service::verify(
            std::path::Path::new("/nonexistent"),
            &result_with_service,
            Some(Protocol::LiveHttp),
        );
        assert!(err.is_err());
    }
}
