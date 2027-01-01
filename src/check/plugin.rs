//! The report never selects code. Only a caller-supplied, local pin can
//! introduce a checker; no path or diagnostic from it enters the verdict.
use serde_json::Value;
use std::{io, path::Path};

#[cfg(target_os = "linux")]
mod linux;

pub(super) fn run(path: &Path, report: &Path, view: &Value) -> io::Result<Value> {
    #[cfg(target_os = "linux")]
    {
        linux::run(path, report, view).map_err(|_| io::Error::other("checker unavailable"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (path, report, view);
        Err(io::Error::other("checker requires Linux isolation"))
    }
}
