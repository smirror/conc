//! Saved report compatibility. Reader versions are independent of the writer's current version.
use super::{invalid, Entry, Key, Report, Trial};
use crate::scenario::valid_name;
use serde::Deserialize;
use serde_json::Value;
use std::io;

#[derive(Deserialize)]
pub(super) struct Summary {
    #[serde(default = "legacy_version")]
    format_version: usize,
    #[serde(default)]
    case_count: usize,
    matched: bool,
    trials: Vec<Trial>,
}

fn legacy_version() -> usize {
    1
}

struct Layout {
    width: usize,
    allows_names: bool,
    requires_origin: bool,
}

impl Summary {
    fn layout(&self) -> io::Result<Layout> {
        let count = self.trials.len();
        if !(1..=256).contains(&count) || self.matched != self.trials.iter().all(|t| t.matched) {
            return Err(invalid("inconsistent scenario summary"));
        }
        match (self.format_version, self.case_count) {
            (1, 0) => Ok(Layout {
                width: count,
                allows_names: false,
                requires_origin: false,
            }),
            (2 | 3, width) if width > 0 && count.is_multiple_of(width) => Ok(Layout {
                width,
                allows_names: true,
                requires_origin: self.format_version == 3,
            }),
            _ => Err(invalid("unsupported format_version or invalid case_count")),
        }
    }
}

pub(super) fn normalize(
    mut summary: Summary,
    mut load: impl FnMut(&Trial) -> io::Result<Entry>,
) -> io::Result<Report> {
    let layout = summary.layout()?;
    let width = layout.width;
    // Trial directories always use the numeric id, never a user-provided name.
    summary.trials.sort_by(|a, b| a.id.cmp(&b.id));
    let mut entries = Report::new();
    let mut first = Vec::new();
    let mut named = None;
    for (i, trial) in summary.trials.iter().enumerate() {
        if layout.requires_origin != trial.origin.is_some()
            || trial.origin.as_ref().is_some_and(|o| !o.validate())
        {
            return Err(invalid("missing or invalid origin"));
        }
        let id = &trial.id;
        if *id != format!("{:04}", i + 1) {
            return Err(invalid("expected unique consecutive four-digit trial IDs"));
        }
        let entry = load(trial).map_err(|e| invalid(&format!("trial {id}: {e}")))?;
        let name = entry.case.get("name");
        if named
            .replace(name.is_some())
            .is_some_and(|prev| prev != name.is_some())
        {
            return Err(invalid("mixed named and unnamed cases"));
        }
        let key = match name {
            None => Key::Position(id.clone()),
            Some(Value::String(s)) if layout.allows_names && valid_name(s) => {
                Key::Named(s.clone(), i / width + 1)
            }
            _ => return Err(invalid("invalid or unversioned case name")),
        };
        if i < width {
            first.push(entry.case.clone());
        } else if first[i % width] != entry.case {
            return Err(invalid("inconsistent repeated case"));
        }
        if entries.insert(key, entry).is_some() {
            return Err(invalid("duplicate case name and repetition"));
        }
    }
    Ok(entries)
}
