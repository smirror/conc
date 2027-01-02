//! Declarative local HTTP exchange. No command, host, port or headers are
//! supplied by an exchange; those are controlled by the runtime.
use serde::{Deserialize, Serialize};
#[cfg(target_os = "linux")]
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Exchange {
    path: String,
    response_sha256: String,
}

impl Exchange {
    pub(crate) fn valid(&self) -> bool {
        self.path.len() <= 256
            && self.path.starts_with('/')
            && self.path[1..].split('/').all(|p| {
                !matches!(p, "" | "." | "..")
                    && p.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            })
            && crate::artifact::valid_digest(&self.response_sha256)
    }
}

#[cfg(target_os = "linux")]
impl Default for Exchange {
    fn default() -> Self {
        Self {
            path: "/index.html".into(),
            response_sha256: crate::artifact::hex(&Sha256::digest(b"ok\n")),
        }
    }
}

#[cfg(target_os = "linux")]
impl Exchange {
    pub(crate) fn request(&self) -> Vec<u8> {
        format!(
            "GET {} HTTP/1.0\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
            self.path
        )
        .into_bytes()
    }

    pub(crate) fn accepts(&self, body: &[u8]) -> bool {
        crate::artifact::hex(&Sha256::digest(body)) == self.response_sha256
    }

    pub(crate) fn hold(&self) -> std::time::Duration {
        std::time::Duration::from_millis(80)
    }
}

#[test]
fn exchange_is_only_a_bounded_resource_and_body_digest() {
    let mut e = Exchange {
        path: "/status/ready.txt".into(),
        response_sha256: "0".repeat(64),
    };
    assert!(e.valid());
    for path in [
        "/.",
        "/../x",
        "//peer",
        "http://example",
        "/a\r\nHost: example",
        "/x?a",
        "/x%20y",
    ] {
        e.path = path.into();
        assert!(!e.valid());
    }
    e.path = format!("/{}", "a".repeat(256));
    assert!(!e.valid());
    e.path = "/a".into();
    e.response_sha256 = "bad".into();
    assert!(!e.valid());
}
