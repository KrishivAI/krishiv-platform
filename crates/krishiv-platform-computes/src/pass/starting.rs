// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! When a pass looks again at a member that is being started, and what a start that is tried again leaves.
//!
//! A member's start is three passes: its row is inserted, its object is created and started, and it is seen ready.
//! The loop's timer ([`crate::claims::TIMER`]) between them would add up to 10 s each, so a pass that moved a start
//! on says when the next one is worth it ([`Step::Soon`]): at once after the insert, [`FIRST_CHECK`] after the
//! backend accepted the start, and then a tenth of the time the start has taken so far, at most
//! [`IN_MOTION`]: a ready member is seen at most about a tenth later than it could be, and a slow start is not
//! asked ten times a second. Every other state waits for the timer or a notification.

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::StoreError;

use super::{Executor, MemberFailure, START_RETRIED, Specs, Step};
use crate::backend::{BackendError, ComputeBackend};
use crate::claims::{ComputeClaim, Fenced, MemberRow, Snapshot};
use crate::engine;
use crate::member::{MemberEvent, MemberState};
use crate::reconcile::IN_MOTION;

/// The first look at a member after the backend accepted its start, and the shortest wait between two looks.
pub(super) const FIRST_CHECK: SignedDuration = SignedDuration::from_millis(100);

/// The wait before the next look at a member whose start was accepted at `started`.
fn check_after(started: Option<Timestamp>, now: Timestamp) -> SignedDuration {
    started.map_or(IN_MOTION, |at| {
        (now.duration_since(at) / 10).clamp(FIRST_CHECK, IN_MOTION)
    })
}

/// `step` of a pass that moved a start on, which is looked at again after `by`.
pub(super) fn soon(step: Step, by: SignedDuration) -> Step {
    if step == Step::Next {
        Step::Soon(by)
    } else {
        step
    }
}

/// The event of a member that runs another engine version than its compute's setting names.
const ENGINE_NOT_IN_RELEASE: &str = "MemberEngineNotInRelease";

/// Records, once for a member (with the creation of its object), that it runs the shipped engine although its
/// compute's setting names a version this release does not have. It starts all the same: an upgrade must not leave
/// a compute that cannot start.
pub(super) async fn engine_told(
    f: &mut Fenced,
    snap: &Snapshot,
    m: &MemberRow,
    now: Timestamp,
) -> Result<(), StoreError> {
    let setting = &snap.compute.engine_setting;
    let Some(runs) = m.engine_version.as_deref() else {
        return Ok(());
    };
    if engine::meets(runs, setting) {
        return Ok(());
    }
    let text = format!("set to {setting}, runs {runs}: this release has no {setting}");
    f.event(
        &snap.compute.name,
        Some(m.id),
        ENGINE_NOT_IN_RELEASE,
        &text,
        now,
    )
    .await
}

impl<B, S, C> Executor<'_, B, S, C>
where
    B: ComputeBackend,
    S: Specs,
    C: Fn() -> Timestamp + Send + Sync,
{
    /// `step` of the observation of `m`: one that was `starting` is looked at again soon, whether it is not ready
    /// yet or its start has just ended (the pass after the end closes the person's operation).
    pub(super) fn observed(&self, m: &MemberRow, step: Step) -> Step {
        if m.state == MemberState::Starting {
            soon(step, check_after(m.started_at, (self.clock)()))
        } else {
            step
        }
    }

    pub(super) async fn start_error(
        &self,
        claim: &ComputeClaim,
        snap: &Snapshot,
        m: &MemberRow,
        e: &BackendError,
    ) -> Result<Step, StoreError> {
        if e.is_retryable() {
            // Tried again on the timer until the start timeout.
            (self.on_failure)(&MemberFailure {
                key: claim.key,
                compute_name: &snap.compute.name,
                member_id: m.id,
                reason: START_RETRIED,
                message: &e.to_string(),
            });
            let Some(mut f) = self.fence(claim).await? else {
                return Ok(Step::Lost);
            };
            let now = (self.clock)();
            if f.start_waits(&snap.compute.name, m.id, &e.to_string(), now)
                .await?
            {
                f.commit().await?;
            }
            return Ok(Step::Next);
        }
        self.commit_event(
            claim,
            snap,
            m,
            MemberEvent::StartFailed,
            None,
            &e.to_string(),
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_start_is_looked_at_after_a_tenth_of_its_time_between_the_first_check_and_a_second() {
        let at = |ms: i64| Timestamp::from_millisecond(ms).unwrap_or_default();
        for (now, wait) in [
            (0, 100),
            (999, 100),
            (3_000, 300),
            (10_000, 1_000),
            (90_000, 1_000),
        ] {
            assert_eq!(
                check_after(Some(at(0)), at(now)),
                SignedDuration::from_millis(wait),
                "{now} ms"
            );
        }
        // A clock that went back, and a row with no start time.
        assert_eq!(check_after(Some(at(500)), at(0)), FIRST_CHECK);
        assert_eq!(check_after(None, at(0)), IN_MOTION);
    }
}
