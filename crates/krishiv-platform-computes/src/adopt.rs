// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! What `platformd` does with each member row at start.
//!
//! The loop adopts every member that the backend's `list` returns and whose `observe` finds alive with the
//! expected member id in its identity report, keeping the row's state. A `pending` row with no object yet is left
//! to the next pass, which creates the object idempotently, so it never counts toward the crash loop. Every other
//! live member is marked `failed`, and an open interval is closed at `last_seen_at`, never at the restart time.

pub use krishiv_platform_compute_backend::ObjectSeen;

use crate::member::MemberState;

/// The decision for one member row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Adoption {
    /// The row is final; nothing to do.
    Final,
    /// Adopted, keeping the row's state: a `draining` member keeps draining to its grace, a `starting` member
    /// stays under its start timeout (only `starting → running` reads `/readyz`).
    Keep,
    /// A `pending` row with no object: the next pass creates it. Not a crash.
    LeaveToNextPass,
    /// Mark the member `failed`.
    MarkFailed {
        /// The member had an open running interval: close it at `last_seen_at`.
        close_interval_at_last_seen: bool,
    },
}

/// Decides what happens to a member row found at `platformd` start.
#[must_use]
pub const fn adopt(state: MemberState, seen: ObjectSeen) -> Adoption {
    if state.is_final() {
        return Adoption::Final;
    }
    match (state, seen) {
        (_, ObjectSeen::AliveAsThisMember) => Adoption::Keep,
        (MemberState::Pending, ObjectSeen::NotListed) => Adoption::LeaveToNextPass,
        _ => Adoption::MarkFailed {
            close_interval_at_last_seen: matches!(
                state,
                MemberState::Running | MemberState::Draining
            ),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEEN: [ObjectSeen; 4] = [
        ObjectSeen::NotListed,
        ObjectSeen::Dead,
        ObjectSeen::AliveAsThisMember,
        ObjectSeen::AliveAsAnother,
    ];

    #[test]
    fn alive_with_our_id_keeps_its_state() {
        for state in MemberState::ALL.into_iter().filter(|s| s.is_live()) {
            assert_eq!(
                adopt(state, ObjectSeen::AliveAsThisMember),
                Adoption::Keep,
                "{state}"
            );
        }
    }

    #[test]
    fn a_pending_row_without_an_object_waits_for_the_next_pass() {
        assert_eq!(
            adopt(MemberState::Pending, ObjectSeen::NotListed),
            Adoption::LeaveToNextPass
        );
        // A pending row whose object is listed but dead did start once: it failed.
        assert_eq!(
            adopt(MemberState::Pending, ObjectSeen::Dead),
            Adoption::MarkFailed {
                close_interval_at_last_seen: false
            }
        );
    }

    #[test]
    fn dead_members_fail_and_only_serving_ones_close_an_interval() {
        for state in [MemberState::Queued, MemberState::Starting] {
            for seen in [
                ObjectSeen::NotListed,
                ObjectSeen::Dead,
                ObjectSeen::AliveAsAnother,
            ] {
                assert_eq!(
                    adopt(state, seen),
                    Adoption::MarkFailed {
                        close_interval_at_last_seen: false
                    },
                    "{state} {seen:?}"
                );
            }
        }
        for state in [MemberState::Running, MemberState::Draining] {
            for seen in [
                ObjectSeen::NotListed,
                ObjectSeen::Dead,
                ObjectSeen::AliveAsAnother,
            ] {
                assert_eq!(
                    adopt(state, seen),
                    Adoption::MarkFailed {
                        close_interval_at_last_seen: true
                    },
                    "{state} {seen:?}"
                );
            }
        }
    }

    #[test]
    fn final_rows_are_left_alone() {
        for state in [MemberState::Stopped, MemberState::Failed] {
            for seen in SEEN {
                assert_eq!(adopt(state, seen), Adoption::Final);
            }
        }
    }
}
