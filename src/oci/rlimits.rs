//! Per-process limits applied only to the waiting OCI init.
use serde::Deserialize;
use std::{io, os::unix::net::UnixListener};

#[derive(Deserialize, PartialEq)]
#[serde(try_from = "String")]
enum Kind {
    Nofile,
    Core,
    Fsize,
    Memlock,
}

impl TryFrom<String> for Kind {
    type Error = &'static str;

    fn try_from(name: String) -> Result<Self, Self::Error> {
        match name.as_str() {
            "RLIMIT_NOFILE" => Ok(Self::Nofile),
            "RLIMIT_CORE" => Ok(Self::Core),
            "RLIMIT_FSIZE" => Ok(Self::Fsize),
            "RLIMIT_MEMLOCK" => Ok(Self::Memlock),
            _ => Err("unsupported process.rlimits type"),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Limit {
    #[serde(rename = "type")]
    kind: Kind,
    soft: u64,
    hard: u64,
}

pub(super) fn validate(limits: &[Limit]) -> io::Result<()> {
    for (i, limit) in limits.iter().enumerate() {
        if limit.soft > limit.hard || limits[..i].iter().any(|r| r.kind == limit.kind) {
            return Err(io::Error::other(
                "invalid or duplicate process.rlimits entry",
            ));
        }
    }
    Ok(())
}

pub(super) fn apply(limits: &[Limit], listener: &UnixListener) -> io::Result<()> {
    for limit in limits {
        let resource = match limit.kind {
            Kind::Nofile => libc::RLIMIT_NOFILE,
            Kind::Core => libc::RLIMIT_CORE,
            Kind::Fsize => libc::RLIMIT_FSIZE,
            Kind::Memlock => libc::RLIMIT_MEMLOCK,
        };
        let value = libc::rlimit {
            rlim_cur: limit.soft,
            rlim_max: limit.hard,
        };
        // Preserve the existing NOFILE policy. For byte limits, never use
        // init's pre-drop privileges to increase either inherited ceiling.
        if limit.kind != Kind::Nofile {
            let mut inherited = value;
            // SAFETY: getrlimit writes one live rlimit for this process.
            if unsafe { libc::getrlimit(resource, &mut inherited) } < 0 {
                return Err(io::Error::last_os_error());
            }
            if limit.soft > inherited.rlim_cur || limit.hard > inherited.rlim_max {
                return Err(io::Error::other("cannot raise inherited byte limits"));
            }
        }
        // SAFETY: a valid limit for this child only.
        if unsafe { libc::setrlimit(resource, &value) } < 0 {
            return Err(io::Error::last_os_error());
        }
        if limit.kind == Kind::Nofile {
            // Fail create before publishing a PID if accept() would have no
            // descriptor available for start under the new soft limit.
            drop(listener.try_clone()?);
        }
    }
    Ok(())
}
