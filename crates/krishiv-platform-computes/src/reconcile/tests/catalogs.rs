// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The plan of a replacement for a new catalog.

use super::*;

#[test]
fn catalogs_are_compared_only_on_a_lone_settled_member() {
    let mut m = member(1, MemberState::Running, StartCause::Start, 0);
    m.backend_ref = Some(crate::backend::BackendRef::from_object(
        serde_json::Map::new(),
    ));
    let compares = |s: &Snapshot| {
        plan(s, at(1), &Policy::default())
            .actions
            .iter()
            .any(|a| matches!(a, Action::TakeCatalogs(_)))
    };
    let lone = snap(RUN, vec![m.clone()], None);
    assert!(compares(&lone));
    assert!(!compares(&snap(STOP, vec![m.clone()], None)));
    assert!(!compares(&snap(
        RUN,
        vec![m.clone()],
        Some(StartCause::Restart)
    )));
    assert!(!compares(&Snapshot {
        start_turn: Some(1),
        ..lone
    }));
    // At the end of its idle time it stops; the next start declares the catalog.
    let mut idle = snap(
        RUN,
        vec![MemberRow {
            idle_since: Some(at(0)),
            ..m.clone()
        }],
        None,
    );
    idle.compute.idle_timeout = Some(SignedDuration::from_secs(1));
    assert!(!compares(&idle));
    idle.compute.idle_timeout = Some(SignedDuration::from_secs(2));
    assert!(compares(&idle));
    let closed = MemberRow {
        accepts_new: false,
        ..m.clone()
    };
    assert!(!compares(&snap(RUN, vec![closed], None)));
    let second = MemberRow {
        id: Uuid::from_u128(2),
        ..m.clone()
    };
    assert!(!compares(&snap(RUN, vec![m, second], None)));
}

#[test]
fn a_replacement_by_the_platform_goes_the_way_of_a_restart() {
    let m = member(1, MemberState::Running, StartCause::Start, 0);
    let actions = |cause: StartCause, turn: Option<i64>| {
        let s = Snapshot {
            start_turn: turn,
            ..snap(RUN, vec![m.clone()], Some(cause))
        };
        plan(&s, at(1), &Policy::default()).actions
    };
    // The member serves until the slot is there, then drains.
    assert_eq!(
        actions(StartCause::PlatformReplace, None),
        [
            Action::Observe(m.id),
            Action::TakeSlot {
                cause: StartCause::PlatformReplace
            }
        ]
    );
    assert_eq!(
        actions(StartCause::PlatformReplace, Some(1)),
        actions(StartCause::Restart, Some(1))
    );
}
