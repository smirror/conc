//! Save adapter wire format shared by offline report validation and Linux replay.
use crate::fault::{string_enum, Fault, Scenario, Target};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub(crate) const FORMAT: &str = "conc.save.v2";
pub(crate) const PROGRAM: &str = "/bin/save";
pub(crate) const BINARIES: [&str; 3] = [PROGRAM, "/lib/conc-test.so", "/lib/ld-musl-aarch64.so.1"];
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

    // Recording requires a clean fixture, even if a later open fails.
    // All these paths must be represented, including absent files as null.
    pub fn clean_start(initial: &Hashes) -> bool {
        initial.len() == FILES.len() + BINARIES.len()
            && initial.get(TEMP) == Some(&None)
            && initial.get("/data/attempt") == Some(&None)
            && BINARIES.into_iter().chain(["/data/value"]).all(|file| {
                initial
                    .get(file)
                    .and_then(Option::as_deref)
                    .is_some_and(crate::artifact::valid_digest)
            })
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

    // The supported save.c fixture reads the two inputs once, in order.
    // Only writes to the selected inode reach the adapter's event stream.
    pub fn matches_capture(
        &self,
        seconds: u32,
        byte: u8,
        fault: Option<Scenario>,
        fired: u64,
    ) -> bool {
        let [Event::Clock { seconds: t }, Event::Rand { byte: b }, writes @ ..] =
            self.events.as_slice()
        else {
            return false;
        };
        if !self.supported() || self.scenario != fault || *t != seconds || *b != byte {
            return false;
        }
        if !Self::clean_start(&self.initial) || !matches!(self.code, 0 | 1 | 28) {
            return false;
        }
        let sample = format!("{seconds} sample={byte:02x}\n");
        // Success implies both complete writes and rename. Even on failure,
        // reaching a temp write implies that the attempt was fully written.
        let digest = |text: &str| Some(crate::artifact::hex(&Sha256::digest(text)));
        if self.code == 0 {
            if self.output.get(TEMP) != Some(&None)
                || self.output.get("/data/value") != Some(&digest(&format!("saved {sample}")))
            {
                return false;
            }
        } else if !self.preserved() {
            return false;
        }
        let line = sample.len() as u64;
        let requests: &[u64] = match self.target {
            Target::Attempt => &[line],
            Target::Temp => &[6, line], // "saved " then the sample line
            Target::Value => &[],       // replaced by rename, not write
        };
        if !self.matches_writes(writes, requests, fired) {
            return false;
        }
        let attempt = self.output.get("/data/attempt");
        match (self.target, writes.last()) {
            // The validated final request tells us how much of this ASCII
            // line made it to disk, including any preceding short writes.
            (Target::Attempt, Some(Event::Write { size, result, .. })) => {
                let written = line - size + (*result).max(0) as u64;
                attempt == Some(&digest(&sample[..written as usize]))
            }
            (Target::Temp, Some(_)) => attempt == Some(&digest(&sample)),
            _ => self.code == 1 || attempt == Some(&digest(&sample)),
        }
    }

    fn matches_writes(&self, writes: &[Event], requests: &[u64], fired: u64) -> bool {
        // An open can fail before any selected write. A successful save
        // cannot omit one.
        if writes.is_empty() {
            let open_failed = self.code == 1
                && (self.target != Target::Attempt
                    || self.output.get("/data/attempt") == Some(&None));
            return fired == 0 && (requests.is_empty() || open_failed);
        }
        let mut requests = requests.iter().copied();
        let mut left = requests.next();
        let mut injections = 0;
        for (i, event) in writes.iter().enumerate() {
            let Event::Write {
                size,
                result,
                injected,
            } = *event
            else {
                return false;
            };
            if Some(size) != left {
                return false;
            }
            // adapter.c counts attempts, including retries. A one-byte tail
            // advances the position but does not spend a short-write token.
            let fire = self.scenario.filter(|rule| {
                i + 1 >= rule.nth_write.get() as usize
                    && injections < u64::from(rule.count.get())
                    && (rule.fault != Fault::ShortWrite || size > 1)
            });
            if injected != fire.is_some() {
                return false;
            }
            if let Some(rule) = fire {
                injections += 1;
                // Negative Linux errno values on the wire, not host errno.
                match (rule.fault, result) {
                    (Fault::ShortWrite, 1) => {
                        left = Some(size - 1);
                        continue;
                    }
                    (Fault::Enospc, -28) | (Fault::Eio, -5) => (),
                    _ => return false,
                }
            }
            // Ordinary partial writes and errors are not retried by save.c.
            if result != size as i64 {
                let code = if self.target == Target::Temp && result == -28 {
                    28
                } else {
                    1
                };
                return (-4095..size as i64).contains(&result)
                    && self.code == code
                    && i + 1 == writes.len()
                    && injections == fired;
            }
            left = requests.next();
        }
        left.is_none() && injections == fired && !(self.target == Target::Temp && self.code == 28)
    }
}
