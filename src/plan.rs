use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    #[serde(default)]
    pub limits: Limits,
    pub scratch_bytes: Option<u64>,
    pub timeout_ms: Option<u32>,
    pub service: Option<Service>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "exchange"
    )]
    pub exchange: Option<crate::scenario::service::http::Exchange>,
    pub access: Option<Access>,
}

fn exchange<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<crate::scenario::service::http::Exchange>, D::Error> {
    // Require named fields without losing duplicate-key diagnostics.
    use crate::scenario::service::http::Exchange;
    struct Named;
    impl<'de> serde::de::Visitor<'de> for Named {
        type Value = Exchange;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a named HTTP exchange")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(self, map: A) -> Result<Exchange, A::Error> {
            Exchange::deserialize(serde::de::value::MapAccessDeserializer::new(map))
        }
    }
    d.deserialize_map(Named).map(Some)
}

#[test]
fn exchange_requires_named_fields() {
    for bad in [
        "null",
        r#"["/a","abc"]"#,
        r#"{"path":"/a","path":"/b","response_sha256":"abc"}"#,
    ] {
        assert!(serde_json::from_str::<Config>(&format!(r#"{{"exchange":{bad}}}"#)).is_err());
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Access {
    pub rootless: bool,
    // Only the private test peer, never a host route. Omit the default so
    // the canonical representation of existing cases stays unchanged.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub synthetic_peer: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub listen: Option<u16>,
    pub read: Vec<PathBuf>,
    pub write: Vec<PathBuf>,
    pub execute: Vec<PathBuf>,
}

impl Access {
    pub fn validate(&self, service: Option<&Service>) -> io::Result<()> {
        if let Some(port) = self.listen {
            if port < 1024 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "access.listen must be in 1024..=65535",
                ));
            }
            if service.is_some() || self.synthetic_peer || self.rootless {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "access.listen is incompatible with service, synthetic_peer or rootless",
                ));
            }
        }
        if service.is_some_and(|s| s.dns && s.dns_expect.is_none()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "access mode supports only the private TCP service, not UDP DNS; use dns_expect for a fixture audit",
            ));
        }
        for path in self.read.iter().chain(&self.write).chain(&self.execute) {
            if !path.is_absolute()
                || path == Path::new("/")
                || path.starts_with("/proc")
                || path
                    .components()
                    .any(|c| c == std::path::Component::ParentDir)
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("invalid access directory: {}", path.display()),
                ));
            }
        }
        Ok(())
    }
}

/// An isolated loopback fixture, never a connection to a host service.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Service {
    pub port: u16,
    #[serde(default)]
    pub delay_ms: u32,
    #[serde(default)]
    pub disconnect: bool,
    #[serde(default)]
    pub dns: bool,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "dns_expect"
    )]
    pub dns_expect: Option<std::net::Ipv4Addr>,
}

fn dns_expect<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<std::net::Ipv4Addr>, D::Error> {
    std::net::Ipv4Addr::deserialize(d).map(Some)
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Limits {
    pub parent: Option<PathBuf>,
    pub cpu_quota_us: Option<u64>,
    pub memory_bytes: Option<u64>,
    pub pids: Option<u64>,
}

impl Limits {
    pub fn controls(&self) -> impl Iterator<Item = (&'static str, u64)> {
        [
            ("cpu.max", self.cpu_quota_us),
            ("memory.max", self.memory_bytes),
            ("pids.max", self.pids),
        ]
        .into_iter()
        .filter_map(|(key, value)| value.map(|n| (key, n)))
    }

    pub fn parent(&self) -> &Path {
        self.parent
            .as_deref()
            .unwrap_or(Path::new("/sys/fs/cgroup"))
    }
}

impl Config {
    pub(crate) fn listen(&self) -> Option<u16> {
        self.access.as_ref()?.listen
    }

    pub(crate) fn validate_audit(&self, audit: bool) -> io::Result<()> {
        if !audit && self.access.as_ref().is_some_and(|a| a.listen.is_some()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "access.listen requires audit",
            ));
        }
        if !audit && self.access.as_ref().is_some_and(|a| a.synthetic_peer) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "synthetic peer requires audit",
            ));
        }
        if !audit
            && self
                .service
                .as_ref()
                .is_some_and(|s| s.dns_expect.is_some())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "service.dns_expect requires audit",
            ));
        }
        Ok(())
    }

    pub fn load(file: &Path) -> io::Result<Self> {
        let invalid = |e: io::Error| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{}: {e}", file.display()),
            )
        };
        let bytes = fs::read(file).map_err(invalid)?;
        let config: Self = serde_json::from_slice(&bytes).map_err(|e| invalid(e.into()))?;
        config.validated()
    }

    pub(crate) fn validated(self) -> io::Result<Self> {
        let config = self;
        if config
            .exchange
            .as_ref()
            .is_some_and(|e| config.listen().is_none() || !e.valid())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid private exchange",
            ));
        }
        if config.scratch_bytes == Some(0)
            || config.timeout_ms == Some(0)
            || config.service.as_ref().is_some_and(|s| s.port == 0)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "scratch size, timeout and port must be positive",
            ));
        }
        if config
            .service
            .as_ref()
            .is_some_and(|s| s.dns_expect.is_some() && (!s.dns || config.access.is_none()))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "service.dns_expect requires dns:true and access",
            ));
        }
        if let Some(access) = &config.access {
            access.validate(config.service.as_ref())?;
        }
        let limits = &config.limits;
        if limits.controls().any(|(_, n)| n == 0)
            || limits.cpu_quota_us.is_some_and(|n| n < 1000)
            || !limits.parent().starts_with("/sys/fs/cgroup")
            || limits
                .parent()
                .components()
                .any(|c| c == std::path::Component::ParentDir)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid cgroup v2 parent or limit",
            ));
        }
        Ok(config)
    }
}

#[derive(Serialize)]
struct Step {
    operation: &'static str,
    target: String,
    reason: &'static str,
}

pub fn show(request: &crate::Run, explain: bool) -> io::Result<()> {
    let mut steps = Vec::new();
    let mut add = |operation, target, reason| {
        steps.push(Step {
            operation,
            target,
            reason,
        })
    };
    let limits = &request.config.limits;
    for (key, value) in limits.controls() {
        let suffix = if key == "cpu.max" { " 100000" } else { "" };
        add(
            "cgroup",
            format!(
                "{}/conc-<pid>/{key} = {value}{suffix}",
                limits.parent().display()
            ),
            "起動時から子の資源消費を制限する",
        );
    }
    add(
        "clone3",
        match &request.config.access {
            Some(access) if access.rootless => "pid,uts,mnt,ipc,net,user",
            Some(_) => "pid,uts,mnt,ipc,net",
            None if request.config.service.is_some() => "pid,uts,mnt,ipc,net",
            None => "pid,uts,mnt,ipc",
        }
        .into(),
        "プロセス、ホスト名、マウント、IPC を分離する",
    );
    add("mount", "/proc".into(), "新しい PID 名前空間だけを表示する");
    add(
        "pivot_root",
        request.rootfs.display().to_string(),
        "ホストのルートを切り離す",
    );
    if let Some(bytes) = request.config.scratch_bytes {
        add(
            "tmpfs",
            format!("/scratch size={bytes}"),
            "書き込み容量を制限する",
        );
    }
    if let Some(service) = &request.config.service {
        add(
            "loopback",
            serde_json::to_string(service)?,
            "外部に接続しないネットワークで応答を制御する",
        );
    }
    if let Some(ms) = request.config.timeout_ms {
        add("deadline", format!("{ms}ms"), "期限を超えた実行を停止する");
    }
    if let Some(access) = &request.config.access {
        add("access",serde_json::to_string(access)?, "権限を明示したディレクトリと専用 TCP サービスだけに制限する。Landlock ABI 4 以上が必要");
    }
    add(
        "execve",
        request.command.display().to_string(),
        "シェルを介さず PID 1 として起動する",
    );
    if explain {
        for step in steps {
            println!("{} {}: {}", step.operation, step.target, step.reason);
        }
    } else {
        println!("{}", serde_json::to_string_pretty(&steps)?);
    }
    Ok(())
}

#[test]
fn listen_requires_an_exclusive_audited_port() {
    assert!(serde_json::json!(Access::default()).get("listen").is_none());
    let parse = |json: &str| {
        serde_json::from_str::<Config>(json)
            .map_err(io::Error::from)?
            .validated()
    };
    for json in [
        r#"{"access":{"listen":1023}}"#,
        r#"{"access":{"listen":65536}}"#,
        r#"{"access":{"listen":9000,"rootless":true}}"#,
        r#"{"access":{"listen":9000,"synthetic_peer":true}}"#,
        r#"{"access":{"listen":9000},"service":{"port":9001}}"#,
    ] {
        assert!(parse(json).is_err(), "{json}");
    }
    for port in [1024, 65535] {
        let config = parse(&serde_json::json!({"access":{"listen":port}}).to_string()).unwrap();
        assert!(config.validate_audit(false).is_err());
        assert!(config.validate_audit(true).is_ok());
    }
}
