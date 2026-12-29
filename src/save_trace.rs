//! Save adapter wire format shared by offline report validation and Linux replay.
use crate::fault::{string_enum, Scenario, Target};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub(crate) const FORMAT: &str = "conc.save.v2";
pub(crate) const TEMP: &str = "/data/value.tmp";
pub(crate) const FILES: [&str; 3] = ["/data/value", "/data/attempt", TEMP];

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
pub(crate) enum Event {
    Clock {
        seconds: u32,
    },
    Rand {
        byte: u8,
    },
    Write {
        size: u64,
        result: i64,
        injected: bool,
    },
    Unexpected {
        request: char,
        size: u64,
    },
}

pub(crate) type Hashes = BTreeMap<String, Option<String>>;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Trace {
    pub format: String,
    pub initial: Hashes,
    #[serde(deserialize_with = "string_enum")]
    pub target: Target,
    pub scenario: Option<Scenario>,
    pub events: Vec<Event>,
    pub code: u8,
    pub output: Hashes,
}

impl Trace {
    pub fn supported(&self) -> bool {
        self.format == FORMAT && self.target == self.scenario.map_or(Target::Temp, |s| s.target)
    }

    pub fn injection(&self, fired: u64) -> &'static str {
        if fired > 0 {
            "fired"
        } else if self.scenario.is_some() {
            "not-fired"
        } else {
            "disabled"
        }
    }

    pub fn preserved(&self) -> bool {
        self.initial.get("/data/value") == self.output.get("/data/value")
    }

    // Trace paths are absolute fixture names, branch paths are relative.
    // Never resolve a report path on the host. Equal bytes can still have a
    // metadata-only change; a changed regular file always has a content hash.
    pub fn matches_diff(&self, result: &serde_json::Value) -> bool {
        let changes = &result["changes"];
        let contents = &result["contents"];
        self.output.len() == FILES.len()
            && FILES.iter().all(|&file| {
                let path = &file[1..];
                let (Some(before), Some(after)) = (self.initial.get(file), self.output.get(file))
                else {
                    return false;
                };
                let Some(kind) = changes.get(path) else {
                    return before == after && contents.get(path).is_none();
                };
                match (before, after) {
                    (None, None) => false,
                    (Some(_), None) => kind == "deleted" && contents.get(path).is_none(),
                    (_, Some(hash)) => {
                        let expected = if before.is_some() {
                            "modified"
                        } else {
                            "added"
                        };
                        kind == expected && contents[path] == *hash
                    }
                }
            })
    }

    // Both inputs are mandatory. A matching first read must not hide a
    // contradictory later event, even if stdout and trace.json agree.
    pub fn matches_capture(
        &self,
        seconds: u32,
        byte: u8,
        fault: Option<Scenario>,
        fired: u64,
    ) -> bool {
        if !self.supported() || self.scenario != fault {
            return false;
        }
        let (mut clock, mut random, mut injections) = (false, false, 0);
        for event in &self.events {
            match *event {
                Event::Clock { seconds: t } if t == seconds => clock = true,
                Event::Rand { byte: b } if b == byte => random = true,
                Event::Write { injected, .. } => injections += u64::from(injected),
                _ => return false,
            }
        }
        clock && random && injections == fired && (fault.is_some() || injections == 0)
    }
}
