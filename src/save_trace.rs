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

// Progress on the selected inode only. The value itself is never written:
// when selected, neither the attempt nor the temp writes are on the tape.
enum Progress {
    Unobserved,
    NotOpened,
    Stopped(usize), // bytes written before an error or ordinary short write
    Complete,
}

fn hash(text: &str) -> String {
    crate::artifact::hex(&Sha256::digest(text))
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
        // save.c cannot change any other path or touch the old value on
        // failure. The adapter's private event log is removed before diff.
        self.output.len() == FILES.len()
            && changes.as_object().is_some_and(|diff| {
                diff.keys().all(|path| match path.as_str() {
                    "data/attempt" | "data/value.tmp" => true,
                    "data/value" => self.code == 0,
                    _ => false,
                })
            })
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
        let line = sample.len() as u64;
        let requests: &[u64] = match self.target {
            Target::Attempt => &[line],
            Target::Temp => &[6, line], // "saved " then the sample line
            Target::Value => &[],       // replaced by rename, not write
        };
        self.progress(writes, requests, fired)
            .is_some_and(|progress| self.matches_files(&sample, progress))
    }

    fn matches_files(&self, sample: &str, progress: Progress) -> bool {
        use Progress::*;
        let (Some(attempt), Some(temp)) = (self.output.get("/data/attempt"), self.output.get(TEMP))
        else {
            return false;
        };
        let saved = format!("saved {sample}");
        let full_attempt = *attempt == Some(hash(sample));
        if self.code == 0 {
            return matches!(progress, Complete | Unobserved)
                && full_attempt
                && temp.is_none()
                && self.output.get("/data/value") == Some(&Some(hash(&saved)));
        }
        if !self.preserved() {
            return false;
        }
        // save.c returns before opening temp if attempt did not finish.
        // Only the temp write error path can return 28.
        let before_temp = self.code == 1 && temp.is_none();
        match (self.target, progress) {
            (Target::Attempt, NotOpened) => before_temp && attempt.is_none(),
            (Target::Attempt, Stopped(n)) => before_temp && *attempt == Some(hash(&sample[..n])),
            (Target::Temp, NotOpened) => before_temp && possible_prefix(attempt, sample),
            // A write error triggers unlink. If unlink itself fails, only
            // the exact prefix written so far can remain. A later close or
            // rename error instead leaves the entire temp file in place.
            (Target::Temp, Stopped(n)) => {
                full_attempt && temp.as_ref().is_none_or(|h| *h == hash(&saved[..n]))
            }
            (Target::Temp, Complete) => {
                self.code == 1 && full_attempt && *temp == Some(hash(&saved))
            }
            (Target::Attempt, Complete) | (Target::Value, Unobserved) => {
                if !full_attempt {
                    return self.target == Target::Value
                        && before_temp
                        && possible_prefix(attempt, sample);
                }
                // No temp events: either of the two writes can fail with
                // ENOSPC before transferring bytes, or ordinary I/O can
                // leave a prefix. No short writes are injected here.
                if self.code == 28 {
                    temp.as_ref()
                        .is_none_or(|h| *h == hash("") || *h == hash("saved "))
                } else {
                    possible_prefix(temp, &saved)
                }
            }
            _ => false,
        }
    }

    fn progress(&self, writes: &[Event], requests: &[u64], fired: u64) -> Option<Progress> {
        if writes.is_empty() {
            return (fired == 0).then_some(if requests.is_empty() {
                Progress::Unobserved
            } else {
                Progress::NotOpened
            });
        }
        let mut requests = requests.iter().copied();
        let mut left = requests.next();
        let mut injections = 0;
        let mut written = 0;
        for (i, event) in writes.iter().enumerate() {
            let Event::Write {
                size,
                result,
                injected,
            } = *event
            else {
                return None;
            };
            if Some(size) != left {
                return None;
            }
            // adapter.c counts attempts, including retries. A one-byte tail
            // advances the position but does not spend a short-write token.
            let fire = self.scenario.filter(|rule| {
                i + 1 >= rule.nth_write.get() as usize
                    && injections < u64::from(rule.count.get())
                    && (rule.fault != Fault::ShortWrite || size > 1)
            });
            if injected != fire.is_some() {
                return None;
            }
            if let Some(rule) = fire {
                injections += 1;
                // Negative Linux errno values on the wire, not host errno.
                match (rule.fault, result) {
                    (Fault::ShortWrite, 1) => {
                        written += 1;
                        left = Some(size - 1);
                        continue;
                    }
                    (Fault::Enospc, -28) | (Fault::Eio, -5) => (),
                    _ => return None,
                }
            }
            // Ordinary partial writes and errors are not retried by save.c.
            if result != size as i64 {
                let code = if self.target == Target::Temp && result == -28 {
                    28
                } else {
                    1
                };
                return ((-4095..size as i64).contains(&result)
                    && self.code == code
                    && i + 1 == writes.len()
                    && injections == fired)
                    .then(|| Progress::Stopped(written + result.max(0) as usize));
            }
            written += size as usize;
            left = requests.next();
        }
        (left.is_none() && injections == fired).then_some(Progress::Complete)
    }
}

// Unselected writes aren't on the tape. These fixed ASCII records are at
// most 27 bytes long, so check all possible lengths of a partial write.
fn possible_prefix(file: &Option<String>, text: &str) -> bool {
    file.as_ref()
        .is_none_or(|h| (0..=text.len()).any(|n| *h == hash(&text[..n])))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod evidence_tests;
