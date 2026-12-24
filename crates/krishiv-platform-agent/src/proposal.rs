// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A proposal: a change an agent asks for and a person decides on. It is applied as that person, so it never gives an
//! agent a right.

use serde::{Deserialize, Serialize};

/// The largest payload.
pub const PAYLOAD_MAX_BYTES: u64 = 1024 * 1024;

/// How long the same proposal filed again answers the open one.
pub const REPEAT_WINDOW_SECONDS: i64 = 600;

/// What makes two open proposals of one proposer the same. The arguments alone do not: pausing and deleting one job
/// have equal ones.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RepeatKey {
    /// What it changes.
    pub kind: ProposalKind,
    /// The operation's id or the file's.
    pub target: String,
    /// Of a diff, the version it was made against.
    pub base_version: Option<String>,
    /// The SHA-256 of the payload.
    pub payload_sha256: [u8; 32],
}

/// How long after its approval a proposal may still start. Past it, it expires: nobody expects last week's change.
pub const APPLY_WITHIN_SECONDS: i64 = 3600;

/// What a proposal changes. Another kind is refused with `KRISHIV_PROPOSAL_KIND_NOT_AVAILABLE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProposalKind {
    /// One call of an API operation that takes proposals.
    Api,
    /// A change to one file of a volume, against the version that was read.
    Diff,
}

/// Where a proposal stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProposalState {
    /// Waits for a person.
    Open,
    /// Accepted; no applier holds it yet.
    Approved,
    /// An applier holds its lease.
    Applying,
    /// Done.
    Applied,
    /// It could not be applied.
    Failed,
    /// A person said no.
    Rejected,
    /// Its proposer took it back.
    Withdrawn,
    /// Nobody decided in time, or no applier took it in time after the approval.
    Expired,
}

impl ProposalState {
    /// Every state.
    pub const ALL: [Self; 8] = [
        Self::Open,
        Self::Approved,
        Self::Applying,
        Self::Applied,
        Self::Failed,
        Self::Rejected,
        Self::Withdrawn,
        Self::Expired,
    ];

    /// The states it may move to. `Applying` to itself is another applier taking over an ended lease.
    #[must_use]
    pub const fn next(self) -> &'static [Self] {
        match self {
            Self::Open => &[
                Self::Approved,
                Self::Rejected,
                Self::Withdrawn,
                Self::Expired,
            ],
            Self::Approved => &[Self::Applying, Self::Expired],
            Self::Applying => &[Self::Applying, Self::Applied, Self::Failed],
            Self::Applied | Self::Failed | Self::Rejected | Self::Withdrawn | Self::Expired => &[],
        }
    }

    /// Whether it is over, and its payload object is removed.
    #[must_use]
    pub const fn is_final(self) -> bool {
        self.next().is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_operations_with_equal_arguments_are_two_proposals() {
        let key = |target: &str, base: Option<&str>| RepeatKey {
            kind: ProposalKind::Api,
            target: target.to_owned(),
            base_version: base.map(str::to_owned),
            payload_sha256: [7; 32],
        };
        assert_eq!(key("pause_job", None), key("pause_job", None));
        assert_ne!(key("pause_job", None), key("delete_job", None));
        assert_ne!(key("file", Some("1")), key("file", Some("2")));
    }

    #[test]
    fn only_an_open_proposal_can_be_decided() {
        for state in ProposalState::ALL {
            for decision in [
                ProposalState::Approved,
                ProposalState::Rejected,
                ProposalState::Withdrawn,
            ] {
                assert_eq!(
                    state.next().contains(&decision),
                    state == ProposalState::Open,
                    "{state:?} to {decision:?}"
                );
            }
        }
    }

    #[test]
    fn an_approval_ends_but_a_started_change_does_not_expire() {
        for state in ProposalState::ALL {
            assert_eq!(
                state.next().contains(&ProposalState::Expired),
                matches!(state, ProposalState::Open | ProposalState::Approved),
                "{state:?}"
            );
        }
    }

    #[test]
    fn nothing_is_applied_without_an_approval() {
        assert!(
            !ProposalState::Open
                .next()
                .contains(&ProposalState::Applying)
        );
        for state in ProposalState::ALL {
            assert_eq!(
                state.next().contains(&ProposalState::Applied),
                state == ProposalState::Applying
            );
        }
    }

    #[test]
    fn a_final_state_stays() {
        let over: Vec<_> = ProposalState::ALL
            .into_iter()
            .filter(|s| s.is_final())
            .collect();
        assert_eq!(
            over,
            [
                ProposalState::Applied,
                ProposalState::Failed,
                ProposalState::Rejected,
                ProposalState::Withdrawn,
                ProposalState::Expired
            ]
        );
    }
}
