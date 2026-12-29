//! Bounded, single-threaded sampling as part of the existing child wait loop.
use super::{group::Group, verify::ceiling};
use crate::{compare::limits::Reading, plan::Limits};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    fs, io,
    path::Path,
    time::{Duration, Instant},
};

const INTERVAL: Duration = Duration::from_millis(20);
const CAP: usize = 512;

#[derive(Serialize)]
struct Sample {
    elapsed_us: u128,
    cpu_usage_us: Option<u64>,
    memory_bytes: Option<u64>,
    rchar_bytes: Option<u64>,
    wchar_bytes: Option<u64>,
    ceilings: BTreeMap<&'static str, Option<Reading>>,
}

pub(super) struct Sampler<'a> {
    group: Option<&'a Group>,
    limits: &'a Limits,
    start: Instant,
    next: Instant,
    truncated: bool,
    samples: Vec<Sample>,
}

fn field(text: &str, prefix: &str) -> Option<u64> {
    text.lines()
        .find_map(|line| line.strip_prefix(prefix)?.trim().parse().ok())
}

impl<'a> Sampler<'a> {
    pub fn new(group: Option<&'a Group>, limits: &'a Limits) -> Self {
        let start = Instant::now();
        Self {
            group,
            limits,
            start,
            next: start,
            truncated: false,
            samples: Vec::new(),
        }
    }
    pub fn tick(&mut self, pid: libc::pid_t) -> Option<Instant> {
        let now = Instant::now();
        if now >= self.next {
            if self.samples.len() >= CAP {
                self.truncated = true;
                return None;
            }
            let read = |key: &str| fs::read_to_string(self.group?.0.join(key)).ok();
            let io = fs::read_to_string(format!("/proc/{pid}/io")).unwrap_or_default();
            // Follow the same hierarchy and CPU normalization as the launch
            // audit. Do not export host paths or confuse a read error with max.
            let measure = |key| {
                let group = &self.group?.0;
                let (effective, file) = ceiling(group, Path::new("/sys/fs/cgroup"), key).ok()?;
                Some(Reading {
                    effective,
                    ancestor: file.parent()? != group,
                })
            };
            self.samples.push(Sample {
                elapsed_us: self.start.elapsed().as_micros(),
                cpu_usage_us: read("cpu.stat").and_then(|s| field(&s, "usage_usec ")),
                memory_bytes: read("memory.current").and_then(|s| s.trim().parse().ok()),
                rchar_bytes: field(&io, "rchar:"),
                wchar_bytes: field(&io, "wchar:"),
                ceilings: self
                    .limits
                    .controls()
                    .map(|(k, _)| (k, measure(k)))
                    .collect(),
            });
            self.next = now + INTERVAL;
        }
        Some(self.next)
    }
    pub fn save(self, path: &Path) -> io::Result<()> {
        let report = serde_json::json!({"interval_ms":INTERVAL.as_millis(),"truncated":self.truncated,
            "sources":{"cpu_usage_us":"cgroup cpu.stat usage_usec","memory_bytes":"cgroup memory.current",
                       "rchar_bytes":"/proc/PID/io rchar","wchar_bytes":"/proc/PID/io wchar"},"samples":self.samples});
        Ok(serde_json::to_writer(fs::File::create_new(path)?, &report)?)
    }
}
