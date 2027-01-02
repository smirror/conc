//! Stdio exchange contracts shared by live supervision and saved evidence.
use std::time::Duration;

// Non-Linux readers only use transcript fields, not live pipe operations.
#[cfg_attr(not(target_os = "linux"), expect(dead_code))]
#[derive(Clone, Copy)]
pub(in crate::scenario) struct Stdio {
    pub(in crate::scenario) ready: &'static [u8],
    pub(in crate::scenario) request: &'static [u8],
    pub(in crate::scenario) stop: &'static [u8],
    pub(in crate::scenario) ready_timeout: Duration,
    pub(in crate::scenario) response_timeout: Duration,
    pub(in crate::scenario) stop_timeout: Duration,
    pub(in crate::scenario) hold: Duration,
    response: &'static [u8],
    stopped: &'static [u8],
}

pub(in crate::scenario) const SERVICE: Stdio = Stdio {
    ready: b"READY\n",
    request: b"REQUEST\n",
    stop: b"STOP\n",
    ready_timeout: Duration::from_secs(1),
    response_timeout: Duration::from_secs(1),
    stop_timeout: Duration::from_secs(1),
    hold: Duration::from_millis(80),
    response: b"READY\nOK\n",
    stopped: b"READY\nOK\nSTOPPED\n",
};

pub(in crate::scenario) const INFERENCE: Stdio = Stdio {
    response_timeout: Duration::from_secs(5),
    response: b"READY\nINFER\n########################\n",
    stopped: b"READY\nINFER\n########################\nSTOPPED\n",
    ..SERVICE
};

impl Stdio {
    pub(in crate::scenario) fn response(self, stopped: bool) -> &'static [u8] {
        if stopped {
            self.stopped
        } else {
            self.response
        }
    }

    // Each # is a lowercase hex digit. Each complete prediction must be in vocabulary.
    pub(in crate::scenario) fn valid_prefix(self, expected: &[u8], actual: &[u8]) -> bool {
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
}

#[test]
fn inference_requires_three_in_range_predictions() {
    let expected = INFERENCE.response(false);
    let example = b"READY\nINFER\n0000000000007cff00000002\n";
    assert_eq!(expected.len(), example.len());
    for end in 0..=example.len() {
        assert!(INFERENCE.valid_prefix(expected, &example[..end]));
    }
    for bad in [b"00007d00", b"ffffffff", b"0000abcd", b"0000000G"] {
        let mut bytes = *example;
        bytes[28..36].copy_from_slice(bad);
        assert!(!INFERENCE.valid_prefix(expected, &bytes));
    }
}
