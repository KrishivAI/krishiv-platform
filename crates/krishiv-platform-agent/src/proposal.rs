// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A proposal: a change an agent asks for and a person decides on. It is applied as that person, so it never gives an
//! agent a right.

use serde::{Deserialize, Serialize};

/// The largest payload.
pub const PAYLOAD_MAX_BYTES: u64 = 1024 * 1024;

/// How long the same proposal filed again answers the open one.
pub const REPEAT_WINDOW_SECONDS: i64 = 600;

/// What a proposal changes. Another kind is refused with `KRISHIV_PROPOSAL_KIND_NOT_AVAILABLE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalKind {
    /// One call of an API operation that takes proposals.
    Api,
    /// A change to one file of a volume, against the version that was read.
    Diff,
}

/// Where a proposal stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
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
    /// Nobody decided in time.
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
            Self::Approved => &[Self::Applying],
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
    fn only_an_open_proposal_can_be_decided() {
        for state in ProposalState::ALL {
            for decision in [
                ProposalState::Approved,
                ProposalState::Rejected,
                ProposalState::Withdrawn,
                ProposalState::Expired,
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
