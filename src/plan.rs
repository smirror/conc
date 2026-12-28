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
    pub fn load(file: &Path) -> io::Result<Self> {
        let config: Self = serde_json::from_slice(&fs::read(file)?)?;
        if config.scratch_bytes == Some(0)
            || config.timeout_ms == Some(0)
            || config.service.as_ref().is_some_and(|s| s.port == 0)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "scratch size, timeout and port must be positive",
            ));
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
        "pid,uts,mnt,ipc".into(),
        "プロセス、ホスト名、マウント、IPC を分離する",
    );
    add(
        "pivot_root",
        request.rootfs.display().to_string(),
        "ホストのルートを切り離す",
    );
    add("mount", "/proc".into(), "新しい PID 名前空間だけを表示する");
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
