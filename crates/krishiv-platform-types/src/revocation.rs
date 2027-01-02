// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What an outbox event takes away: the one reader of the
//! events that end a right, for every module that runs something for a principal (the sandbox manager, the
//! scheduler, the kernel service).
//!
//! | Event | Answer |
//! |---|---|
//! | `principal.state_changed`, state `deactivated` or `removed` | [`Revocation::Ended`] |
//! | `principal.state_changed`, state `active` or `pending` | `None` |
//! | `principal.state_changed`, a state this release does not know, or data it cannot read | [`Revocation::Recheck`] of the organization |
//! | `membership.ended`, `grant.revoked`, `role.changed`, `policy.created`, `policy.deleted`, `policy.block_released`, `tag.assignment_changed`, `tag.deleted` | [`Revocation::Recheck`] of the event's workspace, or of the organization when it names none |
//! | `workspace.deleted` | [`Revocation::Recheck`] of that workspace, which is the event's subject |
//! | `team.member_removed` | [`Revocation::Recheck`] of the organization (a team's grants may be in any workspace) |
//! | any other | `None` |
//!
//! A `Recheck` names no principal: the subject of `role.changed` may be a team, so "only this principal" would miss
//! its members. Events arrive at least once; both answers are safe to act on twice. A reader told to reload (it may
//! have missed events) does what a `Recheck` of every organization says.

use serde_json::Value;
use uuid::Uuid;

/// What a consumer does about an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Revocation {
    /// The principal has no right any more, in any workspace: stop everything that runs as it.
    Ended {
        /// The organization.
        org_id: Uuid,
        /// The principal.
        principal_id: Uuid,
    },
    /// A right may be gone: ask the access decision again for what runs there, and stop what it refuses.
    Recheck {
        /// The organization.
        org_id: Uuid,
        /// The workspace, or every workspace of the organization.
        workspace_id: Option<Uuid>,
    },
}

impl Revocation {
    /// The kinds of event [`of_event`](Self::of_event) answers for: what a reader of the outbox asks for.
    pub const KINDS: [&'static str; 8] = [
        "principal.state_changed",
        "membership.ended",
        "grant.revoked",
        "role.changed",
        "tag.assignment_changed",
        "tag.deleted",
        "workspace.deleted",
        "team.member_removed",
    ];

    /// What the event `kind` takes away (see the module doc), `None` when it takes nothing. `subject_id` and `data`
    /// (JSON text) are the event's own.
    #[must_use]
    pub fn of_event(
        kind: &str,
        org_id: Uuid,
        workspace_id: Option<Uuid>,
        subject_id: Uuid,
        data: &str,
    ) -> Option<Self> {
        match kind {
            "principal.state_changed" => match state(data).as_deref() {
                Some("deactivated" | "removed") => Some(Self::Ended {
                    org_id,
                    principal_id: subject_id,
                }),
                Some("active" | "pending") => None,
                _ => Some(Self::Recheck {
                    org_id,
                    workspace_id: None,
                }),
            },
            "membership.ended"
            | "grant.revoked"
            | "role.changed"
            | "policy.created"
            | "policy.deleted"
            | "policy.block_released"
            | "tag.assignment_changed"
            | "tag.deleted" => Some(Self::Recheck {
                org_id,
                workspace_id,
            }),
            // An event of the organization: the workspace is its subject. Nobody may do anything in a deleted
            // workspace, so every question asked again there is refused.
            "workspace.deleted" => Some(Self::Recheck {
                org_id,
                workspace_id: Some(subject_id),
            }),
            "team.member_removed" => Some(Self::Recheck {
                org_id,
                workspace_id: None,
            }),
            _ => None,
        }
    }
}

fn state(data: &str) -> Option<String> {
    let data: Value = serde_json::from_str(data).ok()?;
    data.get("state")?.as_str().map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORG: Uuid = Uuid::from_u128(1);
    const WS: Uuid = Uuid::from_u128(2);
    const SUBJECT: Uuid = Uuid::from_u128(3);

    fn of(kind: &str, workspace: Option<Uuid>, data: &str) -> Option<Revocation> {
        Revocation::of_event(kind, ORG, workspace, SUBJECT, data)
    }

    const fn recheck(workspace_id: Option<Uuid>) -> Option<Revocation> {
        Some(Revocation::Recheck {
            org_id: ORG,
            workspace_id,
        })
    }

    #[test]
    fn a_lost_principal_ends_and_a_returning_one_does_not() {
        for state in ["deactivated", "removed"] {
            let data = format!(r#"{{"principal_id":"x","state":"{state}"}}"#);
            assert_eq!(
                of("principal.state_changed", None, &data),
                Some(Revocation::Ended {
                    org_id: ORG,
                    principal_id: SUBJECT,
                })
            );
        }
        for state in ["active", "pending"] {
            let data = format!(r#"{{"state":"{state}"}}"#);
            assert_eq!(of("principal.state_changed", None, &data), None);
        }
    }

    #[test]
    fn a_state_this_release_cannot_read_is_asked_again() {
        for data in [
            r#"{"state":"suspended"}"#,
            r#"{"state":1}"#,
            "{}",
            "not json",
            "",
        ] {
            assert_eq!(of("principal.state_changed", None, data), recheck(None));
        }
    }

    #[test]
    fn a_lost_right_is_asked_again_where_it_was() {
        for kind in [
            "membership.ended",
            "grant.revoked",
            "role.changed",
            "policy.created",
            "policy.deleted",
            "policy.block_released",
            "tag.assignment_changed",
            "tag.deleted",
        ] {
            assert_eq!(of(kind, Some(WS), "{}"), recheck(Some(WS)));
            assert_eq!(of(kind, None, "{}"), recheck(None));
        }
        // A team's grants may be in any workspace, whatever the event names.
        assert_eq!(of("team.member_removed", Some(WS), "{}"), recheck(None));
    }

    /// Its writer names no workspace: the deleted one is the subject.
    #[test]
    fn a_deleted_workspace_is_asked_again_alone() {
        assert_eq!(of("workspace.deleted", None, "{}"), recheck(Some(SUBJECT)));
    }

    #[test]
    fn every_listed_kind_is_answered() {
        for kind in Revocation::KINDS {
            assert!(of(kind, Some(WS), "{}").is_some(), "{kind}");
        }
        for kind in ["tag.assignment_changed", "tag.deleted"] {
            assert!(Revocation::KINDS.contains(&kind), "{kind}");
        }
    }

    #[test]
    fn other_events_take_nothing() {
        for kind in ["grant.changed", "run.finished", "principal.state", ""] {
            assert_eq!(of(kind, Some(WS), r#"{"state":"deactivated"}"#), None);
        }
    }
}
