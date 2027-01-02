//! Declarative local HTTP exchange. No command, host, port or arbitrary
//! headers are supplied by an exchange. Only hashes go into saved requests.
use super::assertions::{self, Assertion};
use crate::artifact::valid_digest;
use serde::{Deserialize, Serialize};
#[cfg(target_os = "linux")]
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Exchange {
    path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    response_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    post_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ready_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    require_open: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    assertions: Vec<Assertion>,
}

fn resource(path: &str) -> bool {
    path.len() <= 256
        && path.starts_with('/')
        && path[1..].split('/').all(|p| {
            !matches!(p, "" | "." | "..")
                && p.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
}

impl Exchange {
    #[cfg(target_os = "linux")]
    pub(crate) fn is_post(&self) -> bool {
        self.post_sha256.is_some()
    }

    pub(crate) fn valid(&self) -> bool {
        if !resource(&self.path) {
            return false;
        }
        match (&self.response_sha256, &self.post_sha256) {
            (Some(hash), None) => {
                valid_digest(hash)
                    && self.ready_path.is_none()
                    && self.require_open.is_none()
                    && self.assertions.is_empty()
            }
            (None, Some(hash)) => {
                valid_digest(hash)
                    && self.ready_path.as_deref().is_some_and(resource)
                    && self
                        .require_open
                        .as_deref()
                        .is_some_and(|p| p.starts_with("/input/") && resource(p))
                    && assertions::valid(&self.assertions)
            }
            _ => false,
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn required_file(&self) -> Option<&str> {
        self.require_open.as_deref()
    }
}

#[cfg(target_os = "linux")]
impl Default for Exchange {
    fn default() -> Self {
        Self {
            path: "/index.html".into(),
            response_sha256: Some(crate::artifact::hex(&Sha256::digest(b"ok\n"))),
            post_sha256: None,
            ready_path: None,
            require_open: None,
            assertions: Vec::new(),
        }
    }
}

#[cfg(target_os = "linux")]
impl Exchange {
    fn get(path: &str) -> Vec<u8> {
        format!("GET {path} HTTP/1.0\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n").into_bytes()
    }

    pub(crate) fn readiness(&self) -> Option<Vec<u8>> {
        self.ready_path.as_deref().map(Self::get)
    }

    pub(crate) fn request(&self, base: &std::path::Path) -> std::io::Result<Vec<u8>> {
        use std::io::{self, Read};
        let Some(hash) = &self.post_sha256 else {
            return Ok(Self::get(&self.path));
        };
        // Never follow a symlink out of the registered input directory.
        if !base.join("input").symlink_metadata()?.is_dir() {
            return Err(io::Error::other("invalid request directory"));
        }
        let mut body = Vec::new();
        crate::artifact::input(&base.join("input/request.json"))?
            .take(4097)
            .read_to_end(&mut body)?;
        if body.len() > 4096
            || crate::artifact::hex(&Sha256::digest(&body)) != *hash
            || !serde_json::from_slice::<serde_json::Value>(&body).is_ok_and(|v| v.is_object())
        {
            return Err(io::Error::other("invalid registered request"));
        }
        let mut bytes = format!("POST {} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", self.path, body.len()).into_bytes();
        bytes.extend(body);
        Ok(bytes)
    }

    pub(crate) fn accepts(&self, body: &[u8]) -> bool {
        match &self.response_sha256 {
            Some(hash) => crate::artifact::hex(&Sha256::digest(body)) == *hash,
            None => assertions::accepts(&self.assertions, body),
        }
    }

    pub(crate) fn hold(&self) -> std::time::Duration {
        std::time::Duration::from_millis(80)
    }
}

#[test]
fn post_requires_a_readiness_probe_input_and_checks_instead_of_a_get_digest() {
    use serde_json::json;
    let spec = json!({"path":"/query","ready_path":"/ready","post_sha256":"0".repeat(64),
        "require_open":"/input/data","assertions":[{"kind":"nonempty","field":"result"}]});
    let valid = |value| serde_json::from_value::<Exchange>(value).is_ok_and(|e| e.valid());
    assert!(valid(spec.clone()));
    for key in [
        "path",
        "ready_path",
        "post_sha256",
        "require_open",
        "assertions",
    ] {
        let mut bad = spec.clone();
        bad.as_object_mut().unwrap().remove(key);
        assert!(!valid(bad));
    }
    for (key, value) in [
        ("path", "/query?msg"),
        ("ready_path", "//peer"),
        ("post_sha256", "bad"),
        ("require_open", "/input/../data"),
        ("require_open", "/out/data"),
        ("response_sha256", "0".repeat(64).as_str()),
        ("body", "not saved"),
    ] {
        let mut bad = spec.clone();
        bad[key] = json!(value);
        assert!(!valid(bad));
    }
}

#[test]
fn exchange_is_only_a_bounded_resource_and_body_digest() {
    let mut e = Exchange {
        path: "/status/ready.txt".into(),
        response_sha256: Some("0".repeat(64)),
        post_sha256: None,
        ready_path: None,
        require_open: None,
        assertions: Vec::new(),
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
    e.response_sha256 = Some("bad".into());
    assert!(!e.valid());
}
