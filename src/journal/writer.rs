//! One writer in the coordinator, after each batch has joined. Never leave a
//! worker, cgroup or overlay behind because writing an artifact failed.
use super::{digest, events, invalid, roles, store, End, Header, Outcome, Receipt, VERSION};
use serde_json::Value;
use std::{io, path::Path};

pub(crate) struct Journal {
    pub(crate) clean_version: Option<String>,
    header: Header,
    trials: Vec<Receipt>,
}

impl Journal {
    pub(crate) fn start(root: &Path, trial_count: usize) -> io::Result<Self> {
        roles::preflight()?;
        let header = Header {
            format_version: VERSION,
            run_id: store::new_id()?,
            trial_count,
        };
        store::save(&root.join("run.json"), &header)?;
        Ok(Self {
            header,
            clean_version: None,
            trials: Vec::new(),
        })
    }

    // The expectation verdict is sealed before branch discard. The cleanup
    // receipt is added separately and never revises that observation.
    pub(crate) fn capture(
        &self,
        dir: &Path,
        case: &Value,
        result: &Value,
    ) -> io::Result<(String, Option<String>)> {
        let index = self.trials.len();
        if dir.file_name().and_then(|s| s.to_str()) != Some(format!("{:04}", index + 1).as_str()) {
            return Err(invalid());
        }
        let mut rows = events(
            dir,
            Some(&self.header.run_id),
            index,
            case,
            result,
            Outcome::Unknown,
        )?;
        let (behavior_sha256, _) =
            super::activity::load(dir, case, result).map_err(|_| invalid())?;
        rows.pop();
        let path = dir.join("events.json");
        store::save(&path, &rows)?;
        Ok((digest(&path)?, behavior_sha256))
    }

    pub(crate) fn recovered(
        &mut self,
        (events_sha256, behavior_sha256): (String, Option<String>),
        cleanup_ok: bool,
        matched: bool,
    ) {
        self.trials.push(Receipt {
            trial_id: format!("{:04}", self.trials.len() + 1),
            events_sha256,
            behavior_sha256,
            cleanup_ok,
            matched,
            samples_sha256: None,
            audit_sha256: None,
            case_sha256: String::new(),
            result_sha256: String::new(),
        });
    }

    pub(crate) fn finish(mut self, root: &Path, summary: Option<&Value>) -> io::Result<()> {
        let complete = summary.is_some();
        // Bind the final artifacts even for failed batches without a summary.
        for receipt in &mut self.trials {
            let dir = root.join(&receipt.trial_id);
            receipt.case_sha256 = digest(&dir.join("case.json"))?;
            receipt.result_sha256 = digest(&dir.join("result.json"))?;
            if !complete {
                receipt.samples_sha256 = super::optional_digest(&dir.join("samples.json"))?;
                receipt.audit_sha256 = super::optional_digest(&dir.join("audit.json"))?;
            }
        }
        let end = End {
            format_version: VERSION,
            run_id: self.header.run_id.clone(),
            complete,
            summary_sha256: summary
                .map(|value| {
                    use sha2::{Digest, Sha256};
                    Ok::<_, io::Error>(crate::artifact::hex(&Sha256::digest(serde_json::to_vec(
                        value,
                    )?)))
                })
                .transpose()?,
            trials: self.trials,
        };
        // No finalized trials (e.g. cancellation before launch) leaves only a
        // start marker. Such an interrupted report cannot be read as complete.
        if !complete && end.trials.is_empty() {
            return Ok(());
        }
        self.header.validate(&end)?;
        store::save(&root.join("run-end.json"), &end)
    }
}
