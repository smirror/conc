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
    Lineage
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

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Report {
    format_version: u8,
    gaps: BTreeSet<Gap>,
    pub(crate) events: Vec<Event>,
}

impl Report {
    #[cfg(target_os = "linux")]
    pub(crate) fn new() -> Self {
        Self {
            format_version: 1,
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

    pub(crate) fn complete(&self) -> bool {
        self.gaps.is_empty()
    }

    pub(crate) fn validate(&self) -> io::Result<()> {
        let invalid = || io::Error::other("invalid behavior record");
        if self.format_version != 1
            || self.events.len() > LIMIT
            || !matches!(self.events.first(), Some(Event::Exec { actor: 1 }))
        {
            return Err(invalid());
        }
        let mut actors = BTreeSet::from([1]);
        let mut last = 1;
        for event in &self.events {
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
        if self.complete() && !actors.is_empty() {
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
