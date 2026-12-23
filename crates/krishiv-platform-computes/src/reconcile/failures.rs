// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a compute's failed members count as: a wait for a user, a log writer's loss or a crash.

use jiff::{SignedDuration, Timestamp};

use super::Policy;
use crate::claims::{MemberRow, RECENT, StartCause};
use crate::member::{MemberState, StateReason};

/// Whether the member failed waiting for a user of `compute.local_users`: a timed-out wait, or a start that
/// found the range used up with no user being freed. Neither is a crash.
fn waited_out(m: &MemberRow) -> bool {
    m.state == MemberState::Failed
        && m.state_reason.as_deref() == Some(StateReason::LocalUsersExhausted.as_str())
}

/// A member ended by its log writer's loss.
fn writer_lost(m: &MemberRow) -> bool {
    m.state == MemberState::Failed
        && m.state_reason.as_deref() == Some(StateReason::LogWriterLost.as_str())
}

/// When the newest member ended by its writer's loss: how many of the compute's members did so within [`RECENT`]
/// since the newest start the restart policy did not make itself (at least the newest, not only trailing ones).
/// As the crash count, it starts again at a person's `:start`, which lifts the `CrashLoop`.
pub(super) fn writer_losses(members: &[MemberRow], now: Timestamp) -> Option<usize> {
    if !members.last().is_some_and(writer_lost) {
        return None;
    }
    let recent = recent(members, now);
    let from = recent
        .iter()
        .rposition(|m| {
            !matches!(
                m.start_cause,
                StartCause::CrashRestart | StartCause::PlatformReplace
            )
        })
        .unwrap_or(0);
    Some(
        recent[from..]
            .iter()
            .filter(|m| writer_lost(m))
            .count()
            .max(1),
    )
}

/// The live members and those that ended within [`RECENT`], oldest first: the snapshot also reads older final
/// members whose object or user is still to be removed.
fn recent(members: &[MemberRow], now: Timestamp) -> Vec<&MemberRow> {
    let since = now.checked_sub(RECENT).unwrap_or(Timestamp::MIN);
    members
        .iter()
        .filter(|m| m.state.is_live() || m.updated_at >= since)
        .collect()
}

/// When the newest member failed waiting for a user, at any age (the snapshot always reads the newest): its cause
/// (a start made again keeps it), how many waits in a row ended so within [`RECENT`] (at least the newest), and
/// when the newest ended.
pub(super) fn user_waits(
    members: &[MemberRow],
    now: Timestamp,
) -> Option<(StartCause, usize, Timestamp)> {
    let newest = members.last()?;
    if !waited_out(newest) {
        return None;
    }
    let waits = recent(members, now)
        .iter()
        .rev()
        .take_while(|m| waited_out(m))
        .count()
        .max(1);
    Some((newest.start_cause, waits, newest.updated_at))
}

/// The crash backoff's wait before the start after `n` failures (the last one past the list).
pub(super) fn backoff(policy: &Policy, n: usize) -> SignedDuration {
    policy
        .crash_backoff
        .get(n)
        .or(policy.crash_backoff.last())
        .copied()
        .unwrap_or(SignedDuration::ZERO)
}

/// The trailing crash restarts of a compute with no live member: how many crash restarts followed the last
/// member that was not one, and when the newest member ended. `None` when the newest member did not fail.
///
/// Only members that are live or ended within [`RECENT`] count, and a member that failed waiting for a user or
/// ended by its log writer's loss is left out ([`user_waits`] bounds it, [`writer_losses`] bounds it).
pub(super) fn crash_chain(members: &[MemberRow], now: Timestamp) -> Option<(usize, Timestamp)> {
    let members: Vec<&MemberRow> = recent(members, now)
        .into_iter()
        .filter(|m| !waited_out(m) && !writer_lost(m))
        .collect();
    let newest = members.last()?;
    if newest.state != MemberState::Failed {
        return None;
    }
    let restarts = members
        .iter()
        .rev()
        .take_while(|m| m.state == MemberState::Failed && m.start_cause == StartCause::CrashRestart)
        .count();
    Some((restarts, newest.updated_at))
}
