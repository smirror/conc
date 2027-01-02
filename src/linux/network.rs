//! Launch policy only. Audit independently checks the requested configuration.
mod peer;
use super::{access, service};
use crate::plan::{Access, Config, Service};
use std::{io, net::Ipv4Addr, os::unix::net::UnixStream, time::Instant};

pub(super) const PEER: std::net::SocketAddrV4 =
    std::net::SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 2), 9001);

enum Routes {
    Inherit,
    Isolated,
}

// Handle both rights independently: a fixture never grants workload BIND.
pub(super) struct RestrictedTcp {
    pub connect: Option<u16>,
    pub bind: Option<u16>,
}

impl RestrictedTcp {
    pub const BIND: u64 = 1;
    pub const CONNECT: u64 = 2;
    pub const HANDLED: u64 = Self::BIND | Self::CONNECT;
}

pub(super) struct Policy<'a> {
    routes: Routes,
    bring_up_loopback: bool,
    fixture: Option<&'a Service>,
    probe_dns: bool,
    workload: Option<(&'a Access, RestrictedTcp)>,
}

impl<'a> Policy<'a> {
    pub fn new(config: &'a Config) -> Self {
        let fixture = config.service.as_ref();
        let workload = config.access.as_ref().map(|profile| {
            let tcp = RestrictedTcp {
                connect: fixture.map(|s| s.port),
                bind: profile.listen,
            };
            (profile, tcp)
        });
        Self {
            routes: if fixture.is_some() || workload.is_some() {
                Routes::Isolated
            } else {
                Routes::Inherit
            },
            bring_up_loopback: fixture.is_some()
                || workload.as_ref().is_some_and(|(_, tcp)| tcp.bind.is_some()),
            fixture,
            probe_dns: fixture.is_some_and(|s| s.dns_expect.is_some()),
            workload,
        }
    }

    pub fn clone_flags(&self) -> u64 {
        match self.routes {
            Routes::Inherit => 0,
            Routes::Isolated => libc::CLONE_NEWNET as u64,
        }
    }

    pub fn prepare(
        self,
        gate: &mut Option<UnixStream>,
        deadline: Option<Instant>,
    ) -> io::Result<(Option<Ipv4Addr>, Option<access::Receipt>)> {
        if self
            .workload
            .as_ref()
            .is_some_and(|(access, _)| access.synthetic_peer)
        {
            peer::start(gate)?;
        }
        if self.bring_up_loopback {
            service::loopback()?;
        }
        if let Some(spec) = self.fixture {
            service::start(spec, gate)?;
        }
        // Only the trusted launch child probes UDP, before the socket filter.
        // A missing or malformed reply leaves this check unknown, not HTTP.
        let dns_answer = if self.probe_dns {
            service::probe_dns(deadline).ok()
        } else {
            None
        };
        let receipt = self
            .workload
            .map(|(profile, tcp)| access::restrict(profile, tcp))
            .transpose()?;
        Ok((dns_answer, receipt))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inherited_routes_and_isolated_without_loopback_are_distinct() {
        let mut config = Config::default();
        let plain = Policy::new(&config);
        assert_eq!(plain.clone_flags(), 0);
        assert!(!plain.bring_up_loopback && plain.fixture.is_none() && !plain.probe_dns);
        assert!(plain.workload.is_none());

        config.access = Some(Access::default());
        let isolated = Policy::new(&config);
        assert_eq!(isolated.clone_flags(), libc::CLONE_NEWNET as u64);
        assert!(!isolated.bring_up_loopback && isolated.fixture.is_none() && !isolated.probe_dns);
        assert_eq!(isolated.workload.unwrap().1.connect, None);
    }

    #[test]
    fn workload_listener_has_isolated_loopback_without_connect() {
        let config = Config {
            access: Some(Access {
                listen: Some(9000),
                ..Access::default()
            }),
            ..Config::default()
        };
        let policy = Policy::new(&config);
        assert_eq!(policy.clone_flags(), libc::CLONE_NEWNET as u64);
        assert!(policy.bring_up_loopback && policy.fixture.is_none() && !policy.probe_dns);
        let tcp = policy.workload.unwrap().1;
        assert_eq!((tcp.bind, tcp.connect), (Some(9000), None));
    }

    #[test]
    fn fixture_listener_is_not_a_workload_bind_grant() {
        let mut config = Config {
            service: Some(Service {
                port: 9000,
                delay_ms: 0,
                disconnect: false,
                dns: true,
                dns_expect: None,
            }),
            ..Config::default()
        };
        let legacy = Policy::new(&config);
        assert_eq!(legacy.clone_flags(), libc::CLONE_NEWNET as u64);
        assert!(legacy.bring_up_loopback && legacy.fixture.unwrap().dns);
        assert!(!legacy.probe_dns && legacy.workload.is_none());

        config.access = Some(Access::default());
        let profile = config.access.as_ref().unwrap();
        assert!(profile.validate(config.service.as_ref()).is_err());
        config.service.as_mut().unwrap().dns = false;
        let http = Policy::new(&config);
        assert!(!http.probe_dns);
        let tcp = http.workload.unwrap().1;
        assert_eq!((tcp.bind, tcp.connect), (None, Some(9000)));

        let spec = config.service.as_mut().unwrap();
        spec.dns = true;
        spec.dns_expect = Some(Ipv4Addr::LOCALHOST);
        assert!(profile.validate(config.service.as_ref()).is_ok());
        let audited = Policy::new(&config);
        assert_eq!(audited.clone_flags(), libc::CLONE_NEWNET as u64);
        assert!(audited.bring_up_loopback && audited.fixture.unwrap().dns && audited.probe_dns);
        assert_eq!(audited.workload.unwrap().1.connect, Some(9000));
    }
}
