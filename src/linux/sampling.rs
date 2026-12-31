//! Bounded, single-threaded sampling as part of the existing child wait loop.
use super::{group::Group, verify::ceiling};
use crate::{compare::limits::Reading, plan::Limits, report::SAMPLE_CAP};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    fs, io,
    path::Path,
    time::{Duration, Instant},
};

const INTERVAL: Duration = Duration::from_millis(20);

#[derive(Serialize)]
struct Sample {
    elapsed_us: u128,
    cpu_usage_us: Option<u64>,
    memory_bytes: Option<u64>,
    rchar_bytes: Option<u64>,
    wchar_bytes: Option<u64>,
    ceilings: BTreeMap<&'static str, Option<Reading>>,
}

// The wait loop owns the lifetime. Hitting the cap is different from simply
// reaping the workload after the last sample (even when exactly at capacity).
struct Window {
    start: Instant,
    next: Option<Instant>,
}

impl Window {
    fn due(&mut self, now: Instant, count: usize) -> bool {
        if !self.next.is_some_and(|at| now >= at) {
            return false;
        }
        if count >= SAMPLE_CAP {
            self.next = None;
            return false;
        }
        self.next = Some(now + INTERVAL);
        true
    }
}

// The cgroup and the direct workload PID are different scopes. A helper or
// scenario client is never substituted for the workload as an I/O source.
struct Sources<'a> {
    group: Option<&'a Group>,
    limits: &'a Limits,
}

pub(super) struct Sampler<'a> {
    sources: Sources<'a>,
    window: Window,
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
            sources: Sources { group, limits },
            window: Window {
                start,
                next: Some(start),
            },
            samples: Vec::new(),
        }
    }
    pub fn tick(&mut self, pid: libc::pid_t) -> Option<Instant> {
        if self.window.due(Instant::now(), self.samples.len()) {
            self.samples
                .push(self.sources.capture(pid, self.window.start));
        }
        self.window.next
    }
    pub fn save(self, path: &Path) -> io::Result<()> {
        let report = serde_json::json!({"interval_ms":INTERVAL.as_millis(),"truncated":self.window.next.is_none(),
            "sources":{"cpu_usage_us":"cgroup cpu.stat usage_usec","memory_bytes":"cgroup memory.current",
                       "rchar_bytes":"/proc/PID/io rchar","wchar_bytes":"/proc/PID/io wchar"},"samples":self.samples});
        Ok(serde_json::to_writer(fs::File::create_new(path)?, &report)?)
    }
}

impl Sources<'_> {
    fn capture(&self, pid: libc::pid_t, start: Instant) -> Sample {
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
        Sample {
            elapsed_us: start.elapsed().as_micros(),
            cpu_usage_us: read("cpu.stat").and_then(|s| field(&s, "usage_usec ")),
            memory_bytes: read("memory.current").and_then(|s| s.trim().parse().ok()),
            rchar_bytes: field(&io, "rchar:"),
            wchar_bytes: field(&io, "wchar:"),
            ceilings: self
                .limits
                .controls()
                .map(|(k, _)| (k, measure(k)))
                .collect(),
        }
    }
}

#[test]
fn truncation_requires_a_missed_tick_not_just_a_full_buffer() {
    let start = Instant::now();
    let mut window = Window {
        start,
        next: Some(start),
    };
    assert!(window.due(start, SAMPLE_CAP - 1));
    assert!(!window.due(start, SAMPLE_CAP));
    assert_eq!(window.next, Some(start + INTERVAL));
    assert!(!window.due(start + INTERVAL, SAMPLE_CAP));
    assert!(window.next.is_none());
    assert!(!window.due(start + INTERVAL * 2, SAMPLE_CAP));
}
