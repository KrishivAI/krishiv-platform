// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Bindings: why a compute holds a connection, and which of its secrets it may receive for that. The binding decides
//! the slots, never the request: whoever releases a secret asks [`BindingKind::may_have`] about the slot that was
//! asked for, refuses when it says no, and records the refusal.

use super::check::SecretSlot;

/// Why a compute holds a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindingKind {
    /// A statement that reads through the connection.
    Statement,
    /// A test of the connection.
    Test,
    /// A listing of what is behind the connection.
    Listing,
    /// One attempt of an ingest task.
    IngestAttempt,
    /// One update of a pipeline, for as long as it runs.
    PipelineUpdate {
        /// Whether the pipeline has a source that follows changes on this connection.
        follows_changes: bool,
    },
    /// One round of the monitor of replication slots.
    SlotCheck,
    /// The drop of a replication slot that a pipeline made.
    SlotDrop,
    /// The check of a source before a change stream: it asks what the role that follows changes may do, as that role.
    SetupCheck,
}

impl BindingKind {
    /// Whether a compute with this binding may receive the secret of `slot`.
    #[must_use]
    pub fn may_have(self, slot: &SecretSlot) -> bool {
        !slot.follows_changes
            || matches!(
                self,
                Self::PipelineUpdate {
                    follows_changes: true
                } | Self::SlotDrop
                    | Self::SetupCheck
            )
    }
}

#[cfg(test)]
mod tests {
    use super::BindingKind;
    use crate::connections::check::Manifest;

    fn released(kind: BindingKind) -> Vec<&'static str> {
        Manifest::of("postgres")
            .into_iter()
            .flat_map(|manifest| manifest.secrets)
            .filter(|slot| kind.may_have(slot))
            .map(|slot| slot.name)
            .collect()
    }

    #[test]
    fn only_work_that_follows_changes_receives_the_replication_password() {
        for kind in [
            BindingKind::Statement,
            BindingKind::Test,
            BindingKind::Listing,
            BindingKind::IngestAttempt,
            BindingKind::PipelineUpdate {
                follows_changes: false,
            },
            BindingKind::SlotCheck,
        ] {
            assert_eq!(released(kind), ["password"], "{kind:?}");
        }
        for kind in [
            BindingKind::PipelineUpdate {
                follows_changes: true,
            },
            BindingKind::SlotDrop,
            BindingKind::SetupCheck,
        ] {
            assert_eq!(
                released(kind),
                ["password", "replication_password"],
                "{kind:?}"
            );
        }
    }
}
