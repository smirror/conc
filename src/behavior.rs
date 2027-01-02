//! Closed, portable projection of observations. No task IDs from the kernel,
//! command lines, socket data or user-controlled strings cross this boundary.
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, io, net::IpAddr, path::Path};

const LIMIT: usize = 2048;
macro_rules! labels {
    ($name:ident { $($item:ident),+ }) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub(crate) enum $name { $($item),+ }
    };
}
labels!(Gap {
    Address,
    Descriptor,
    Unsupported,
    Interrupted,
    Truncated,
    Lineage,
    Path
});
labels!(FileAction {
    Read,
    Write,
    ReadWrite,
    Create,
    Inspect,
    Remove,
    RenameFrom,
    RenameTo,
    MakeDirectory,
    Truncate
});
labels!(Family { Ipv4, Ipv6 });
labels!(Protocol { Tcp, Udp, Unknown });
labels!(Action {
    Socket,
    Bind,
    Connect,
    Send,
    DnsQueryHeader
});
labels!(ResultKind {
    Ok,
    Denied,
    Failed,
    Pending
});
labels!(Basis {
    SocketFilter,
    TcpBind,
    TcpPort
});

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Event {
    Exec {
        actor: u32,
    },
    Replaced {
        actor: u32,
        by: u32,
    },
    ExecFailed {
        actor: u32,
    },
    Spawn {
        actor: u32,
        child: u32,
    },
    Exit {
        actor: u32,
        code: Option<u8>,
        signal: Option<u8>,
    },
    File {
        actor: u32,
        action: FileAction,
        path_id: Option<String>,
        outcome: ResultKind,
    },
    Network {
        actor: u32,
        action: Action,
        family: Family,
        protocol: Protocol,
        address: Option<IpAddr>,
        port: Option<u16>,
        outcome: ResultKind,
        basis: Option<Basis>,
    },
}

/// Terminal cgroup counters are independent of the periodic sampler. Missing
/// measurements stay null, including on a raw launch without resource limits.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Resources {
    pub(crate) cpu_total_us: Option<u64>,
    pub(crate) memory_peak_bytes: Option<u64>,
    pub(crate) sampled_max_bytes: Option<u64>,
    pub(crate) sample_count: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Report {
    format_version: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) resources: Option<Resources>,
    gaps: BTreeSet<Gap>,
    pub(crate) events: Vec<Event>,
}

impl Report {
    #[cfg(target_os = "linux")]
    pub(crate) fn new() -> Self {
        Self {
            format_version: 2,
            resources: None,
            gaps: BTreeSet::new(),
            events: Vec::new(),
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn gap(&mut self, gap: Gap) {
        self.gaps.insert(gap);
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn push(&mut self, event: Event) {
        if self.events.len() < LIMIT {
            self.events.push(event);
        } else {
            self.gap(Gap::Truncated);
        }
    }

    pub(crate) fn version(&self) -> u8 {
        self.format_version
    }

    pub(crate) fn complete(&self) -> bool {
        self.gaps.is_empty()
            && (self.format_version == 1
                || self.resources.as_ref().is_some_and(|r| {
                    r.cpu_total_us.is_some()
                        && r.memory_peak_bytes.is_some()
                        && r.sampled_max_bytes.is_some()
                }))
    }

    pub(crate) fn validate(&self) -> io::Result<()> {
        let invalid = || io::Error::other("invalid behavior record");
        match (self.format_version, &self.resources) {
            (1, None) if !self.gaps.contains(&Gap::Path) => (),
            (2, Some(r)) => {
                let impossible = r
                    .sampled_max_bytes
                    .zip(r.memory_peak_bytes)
                    .is_some_and(|(value, peak)| value > peak);
                if impossible
                    || r.sample_count as usize > crate::report::SAMPLE_CAP
                    || (r.sample_count == 0 && r.sampled_max_bytes.is_some())
                {
                    return Err(invalid());
                }
            }
            _ => return Err(invalid()),
        }
        if self.events.len() > LIMIT
            || !matches!(self.events.first(), Some(Event::Exec { actor: 1 }))
        {
            return Err(invalid());
        }
        let mut actors = BTreeSet::from([1]);
        let mut last = 1;
        let mut rename = None;
        for event in &self.events {
            match event {
                Event::File {
                    actor,
                    action: FileAction::RenameTo,
                    outcome,
                    ..
                } if rename.take() == Some((*actor, *outcome)) => (),
                Event::File {
                    action: FileAction::RenameTo,
                    ..
                } => return Err(invalid()),
                _ if rename.is_some() => return Err(invalid()),
                Event::File {
                    actor,
                    action: FileAction::RenameFrom,
                    outcome,
                    ..
                } => rename = Some((*actor, *outcome)),
                _ => (),
            }
            let valid = match *event {
                Event::Exec { actor } | Event::ExecFailed { actor } => actors.contains(&actor),
                Event::Replaced { actor, by } => actors.remove(&actor) && actors.contains(&by),
                Event::Spawn { actor, child } => {
                    last += 1;
                    actors.contains(&actor) && child == last && actors.insert(child)
                }
                Event::Exit {
                    actor,
                    code,
                    signal,
                } => {
                    actors.remove(&actor)
                        && matches!((code, signal), (Some(_), None) | (None, Some(1..=64)))
                }
                Event::File {
                    actor,
                    ref path_id,
                    outcome,
                    ..
                } => {
                    self.format_version == 2
                        && actors.contains(&actor)
                        && outcome != ResultKind::Pending
                        && match path_id {
                            Some(id) => crate::artifact::valid_digest(id),
                            None => self.gaps.contains(&Gap::Path),
                        }
                }
                Event::Network {
                    actor,
                    action,
                    family,
                    protocol,
                    address,
                    port,
                    outcome,
                    basis,
                } => {
                    actors.contains(&actor)
                        && address.is_some() == port.is_some()
                        && address.is_none_or(|ip| ip.is_ipv4() == (family == Family::Ipv4))
                        && (if action == Action::Socket {
                            address.is_none()
                        } else {
                            address.is_some() || self.gaps.contains(&Gap::Address)
                        })
                        && (action != Action::DnsQueryHeader
                            || (port == Some(53) && protocol == Protocol::Udp))
                        && match basis {
                            Some(Basis::SocketFilter) => {
                                outcome == ResultKind::Denied && action == Action::Socket
                            }
                            Some(rule @ (Basis::TcpPort | Basis::TcpBind)) => {
                                outcome == ResultKind::Denied
                                    && matches!(
                                        (rule, action),
                                        (Basis::TcpPort, Action::Connect)
                                            | (Basis::TcpBind, Action::Bind)
                                    )
                                    && protocol == Protocol::Tcp
                                    && port.is_some()
                            }
                            None => outcome != ResultKind::Denied,
                        }
                }
            };
            if !valid {
                return Err(invalid());
            }
        }
        if rename.is_some() && !(self.events.len() == LIMIT && self.gaps.contains(&Gap::Truncated))
        {
            return Err(invalid());
        }
        if self.gaps.is_empty() && !actors.is_empty() {
            return Err(invalid());
        }
        Ok(())
    }
}

pub(crate) fn cli(root: &Path) -> io::Result<u8> {
    let value = crate::journal::activity(root)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid behavior evidence"))?;
    println!("{value}");
    Ok(u8::from(value["complete"] != true))
}

#[test]
fn kernel_peak_is_not_a_substitute_for_sampling() {
    let mut report: Report = serde_json::from_str(
        r#"{"format_version":2,"gaps":[],"resources":{"cpu_total_us":10,"memory_peak_bytes":40,"sample_count":0},"events":[{"kind":"exec","actor":1},{"kind":"exit","actor":1,"code":0,"signal":null}]}"#,
    ).unwrap();
    assert!(report.validate().is_ok() && !report.complete());
    report.resources.as_mut().unwrap().sample_count = 1;
    assert!(report.validate().is_ok() && !report.complete());
    report.resources.as_mut().unwrap().sampled_max_bytes = Some(41);
    assert!(report.validate().is_err());
    report.resources.as_mut().unwrap().sampled_max_bytes = Some(17);
    assert!(report.validate().is_ok() && report.complete());
    report.events.insert(
        1,
        Event::File {
            actor: 1,
            action: FileAction::Read,
            path_id: Some("/not-an-id".into()),
            outcome: ResultKind::Ok,
        },
    );
    assert!(report.validate().is_err());
}

#[test]
fn incomplete_lineage_is_not_absence_of_attempts() {
    let mut report: Report = serde_json::from_str(
        r#"{"format_version":1,"gaps":[],"events":[{"kind":"exec","actor":1}]}"#,
    )
    .unwrap();
    assert!(report.validate().is_err());
    report.gaps.insert(Gap::Interrupted);
    assert!(report.validate().is_ok() && !report.complete());
    report.events.push(Event::Spawn { actor: 9, child: 2 });
    assert!(report.validate().is_err());
}
