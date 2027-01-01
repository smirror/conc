//! Event sources are portable. The launch contract describes existing scenario
//! responsibilities, not grants or probes of the host's Linux permissions.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Role {
    Environment,
    Enforcement,
    Observer,
    Scenario,
    Checker,
}

#[cfg(any(target_os = "linux", test))]
pub(super) fn preflight() -> std::io::Result<()> {
    pipeline::validate(&pipeline::BUILTINS)
}

mod pipeline {
    use super::Role;
    use crate::journal::model::Outcome;
    #[cfg(any(target_os = "linux", test))]
    use std::io;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Input {
        Config,
        Constraints,
        Target,
        Steps,
        FinalRecordAndExpectations,
    }

    // Each required output is an exclusive capability: two writers cannot
    // independently own the same evidence or cleanup result.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) enum Output {
        EnvironmentAndCleanup,
        ApplicationEvidence,
        ObservationsAndGaps,
        StepResults,
        ReasonedVerdict,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Permission {
        ManageOverlay,
        ApplyLinuxPolicy,
        ReadTargetState,
        ControlTrial,
        ReadEvidence,
    }

    // The named terra component owns both start and stop, including on error.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Owner {
        Coordinator,
        LinuxRuntime,
        TrialSupervisor,
    }

    // No pass variant: these describe why a required result cannot be used.
    // A target not launched is distinct from a launched target with gaps.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum NonPass {
        NotRun,
        Unknown,
        Error,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct Contract {
        input: Input,
        required: Output,
        permission: Permission,
        owner: Owner,
        // Failure of the primary operation. A later cleanup error belongs
        // to the cleanup record and cannot retroactively mark a trial NotRun.
        on_failure: NonPass,
    }

    impl Role {
        // Capture and offline reconstruction apply exactly the same policy.
        pub(in crate::journal) fn failure(self) -> Outcome {
            match self.contract().on_failure {
                NonPass::NotRun => Outcome::NotRun,
                NonPass::Unknown => Outcome::Unknown,
                NonPass::Error => Outcome::Error,
            }
        }

        fn contract(self) -> Contract {
            match self {
                Self::Environment => Contract {
                    input: Input::Config,
                    required: Output::EnvironmentAndCleanup,
                    permission: Permission::ManageOverlay,
                    owner: Owner::Coordinator,
                    on_failure: NonPass::NotRun,
                },
                Self::Enforcement => Contract {
                    input: Input::Constraints,
                    required: Output::ApplicationEvidence,
                    permission: Permission::ApplyLinuxPolicy,
                    owner: Owner::LinuxRuntime,
                    on_failure: NonPass::NotRun,
                },
                Self::Observer => Contract {
                    input: Input::Target,
                    required: Output::ObservationsAndGaps,
                    permission: Permission::ReadTargetState,
                    owner: Owner::LinuxRuntime,
                    on_failure: NonPass::Unknown,
                },
                Self::Scenario => Contract {
                    input: Input::Steps,
                    required: Output::StepResults,
                    permission: Permission::ControlTrial,
                    owner: Owner::TrialSupervisor,
                    on_failure: NonPass::Error,
                },
                Self::Checker => Contract {
                    input: Input::FinalRecordAndExpectations,
                    required: Output::ReasonedVerdict,
                    permission: Permission::ReadEvidence,
                    owner: Owner::Coordinator,
                    on_failure: NonPass::Error,
                },
            }
        }
    }

    #[cfg(any(target_os = "linux", test))]
    pub(super) const BUILTINS: [(Role, Output); 5] = [
        (Role::Environment, Output::EnvironmentAndCleanup),
        (Role::Enforcement, Output::ApplicationEvidence),
        (Role::Observer, Output::ObservationsAndGaps),
        (Role::Scenario, Output::StepResults),
        (Role::Checker, Output::ReasonedVerdict),
    ];

    #[cfg(any(target_os = "linux", test))]
    pub(super) fn validate(providers: &[(Role, Output)]) -> io::Result<()> {
        for role in [
            Role::Environment,
            Role::Enforcement,
            Role::Observer,
            Role::Scenario,
            Role::Checker,
        ] {
            let contract = role.contract();
            let mut claims = providers
                .iter()
                .filter(|&&(owner, output)| owner == role || output == contract.required);
            let (problem, reason) = match claims.next() {
                None => ("missing", "Excluded"),
                Some(&claim) if claim == (role, contract.required) && claims.next().is_none() => {
                    continue
                }
                Some(_) => ("conflicting", "Error"),
            };
            let Contract {
                input,
                required,
                owner,
                permission,
                on_failure,
            } = contract;
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "{problem} provider for {role:?}: {reason}; required {input:?} -> {required:?} \
                     (owner {owner:?}, permission {permission:?}, on failure {on_failure:?})"
                ),
            ));
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn builtin_sources_and_failure_boundaries() {
            super::super::preflight().unwrap();
            for ((role, output), (name, failure)) in BUILTINS.into_iter().zip([
                ("environment", NonPass::NotRun),
                ("enforcement", NonPass::NotRun),
                ("observer", NonPass::Unknown),
                ("scenario", NonPass::Error),
                ("checker", NonPass::Error),
            ]) {
                let value = serde_json::to_value(role).unwrap();
                assert_eq!(value, name);
                assert_eq!(serde_json::from_value::<Role>(value).unwrap(), role);
                assert_eq!(role.contract().required, output);
                assert_eq!(role.contract().on_failure, failure);
            }
        }

        #[test]
        fn no_required_role_can_be_excluded_or_have_two_writers() {
            for provider in BUILTINS {
                let mut chosen = BUILTINS.to_vec();
                chosen.retain(|p| *p != provider);
                let err = validate(&chosen).unwrap_err().to_string();
                assert!(err.contains("Excluded"));
                assert!(err.contains(&format!("{:?}", provider.1)));
                chosen.extend([provider; 2]);
                let err = validate(&chosen).unwrap_err().to_string();
                assert!(err.contains("conflicting"));
                assert!(err.contains("Error"));
            }
        }

        #[test]
        fn evidence_and_judgment_are_not_interchangeable() {
            let mut invalid = BUILTINS;
            invalid[2].1 = Output::ReasonedVerdict;
            invalid[4].1 = Output::ObservationsAndGaps;
            assert!(validate(&invalid).is_err());
            assert_eq!(
                Role::Checker.contract().permission,
                Permission::ReadEvidence
            );
        }
    }
}
