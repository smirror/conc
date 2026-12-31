//! One requested constraint, after input validation and before aggregation.
//! Callers select checks by property (the current check ID). Excluded checks
//! stay out of that set; only a selected check can lack evidence. Keep reasons
//! distinct here even when the audit format maps them to a single status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Decision {
    Match,
    ValueMismatch,
    MissingEvidence,
}

impl Decision {
    pub(crate) fn compare(requested: &str, observed: Option<&str>) -> Self {
        match observed {
            Some(value) if value == requested => Self::Match,
            Some(_) => Self::ValueMismatch,
            None => Self::MissingEvidence,
        }
    }

    pub(crate) fn audit_status(self) -> &'static str {
        match self {
            Self::Match => "match",
            Self::ValueMismatch => "different",
            Self::MissingEvidence => "unknown",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Decision;

    #[test]
    fn only_absent_evidence_is_unknown() {
        for (observed, reason, status) in [
            (Some("2"), Decision::Match, "match"),
            (Some("02"), Decision::ValueMismatch, "different"),
            (Some(""), Decision::ValueMismatch, "different"),
            (None, Decision::MissingEvidence, "unknown"),
        ] {
            let decision = Decision::compare("2", observed);
            assert_eq!(decision, reason);
            assert_eq!(decision.audit_status(), status);
        }
    }
}
