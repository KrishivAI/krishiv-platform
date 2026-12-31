// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The pass's steps of a member's drain: the graceful stop, what is left of its grace, and the kill at its end.

use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::StoreError;

use super::{Executor, Specs, Step, after, writer_lost_text};
use crate::backend::{BackendError, BackendRef, ComputeBackend, Observed};
use crate::claims::{ComputeClaim, KILL_REFUSED, MemberRow, STOP_SENT, Snapshot, StartCause};
use crate::compute_state::DesiredState;
use crate::member::{MemberEvent, MemberState};

impl<B, S, C> Executor<'_, B, S, C>
where
    B: ComputeBackend,
    S: Specs,
    C: Fn() -> Timestamp + Send + Sync,
{
    /// Stops a running member with a drain: `draining` first (it refuses new sessions, and the router reads it),
    /// then the backend's graceful stop ([`ComputeBackend::signal_stop`]), which is the engine's drain (E20: on
    /// `local` the `SIGTERM` the engine drains on). The drain of a compute that is to stop is never put off.
    pub(super) async fn drain(
        &self,
        claim: &ComputeClaim,
        snap: &Snapshot,
        m: &MemberRow,
    ) -> Result<Step, StoreError> {
        let runs_on = !snap.compute.deleted && snap.compute.desired == DesiredState::Running;
        if runs_on
            && snap.asked == Some(StartCause::PlatformReplace)
            && let Some(step) = self.replacement_put_off(claim, snap, m).await?
        {
            return Ok(step);
        }
        let step = self
            .commit_event(claim, snap, m, MemberEvent::Stop, None, "draining")
            .await?;
        if step != Step::Next {
            return Ok(step);
        }
        let Some(r) = m.backend_ref.clone() else {
            return Ok(Step::Next);
        };
        let mut row = m.clone();
        row.state = MemberState::Draining;
        row.accepts_new = false;
        row.state_reason = None;
        row.updated_at = (self.clock)();
        self.send_stop(claim, snap, &row, &r).await
    }

    /// What is left of the drain's grace, counted from the member's move into `draining` (its `updated_at`, which
    /// no write during the drain moves).
    fn grace_left(&self, m: &MemberRow) -> SignedDuration {
        after(m.updated_at, self.policy.drain_grace).duration_since((self.clock)())
    }

    /// Delivers the graceful stop ([`ComputeBackend::signal_stop`], which answers once it is delivered and waits
    /// for no grace), so a pass never waits out a drain. Delivered: recorded ([`STOP_SENT`]) and never sent again.
    /// Retryable: the next pass sends it. Refused for good (a backend with no graceful stop): an event, and it is
    /// recorded as sent, so the member is killed at the grace's end. No object: the next observation ends it.
    async fn send_stop(
        &self,
        claim: &ComputeClaim,
        snap: &Snapshot,
        m: &MemberRow,
        r: &BackendRef,
    ) -> Result<Step, StoreError> {
        let Some(answer) = self.guarded(claim, self.backend.signal_stop(r)).await? else {
            return Ok(Step::Lost);
        };
        match answer {
            Ok(()) => self.note_drain(claim, snap, m, STOP_SENT, None).await,
            Err(e) if e.is_retryable() => Ok(Step::Next),
            Err(BackendError::NotFound(_) | BackendError::ForeignRef { .. }) => Ok(Step::DueNow),
            Err(e) => {
                let message = format!("no graceful stop ({e}): killed at the grace's end");
                self.note_drain(claim, snap, m, STOP_SENT, Some(&message))
                    .await
            }
        }
    }

    /// Writes how far the member's stop went, with an event when `message` is given.
    async fn note_drain(
        &self,
        claim: &ComputeClaim,
        snap: &Snapshot,
        m: &MemberRow,
        word: &str,
        message: Option<&str>,
    ) -> Result<Step, StoreError> {
        let Some(mut f) = self.fence(claim).await? else {
            return Ok(Step::Lost);
        };
        f.note_drain(m.id, word).await?;
        if let Some(message) = message {
            f.event(
                &snap.compute.name,
                Some(m.id),
                "MemberStopRefused",
                message,
                (self.clock)(),
            )
            .await?;
        }
        f.commit().await?;
        Ok(Step::Next)
    }

    /// A draining member's pass: an ended process is `Drained`; a live one is seen, and gets the graceful stop
    /// when none was delivered yet, or the stop with no grace once the grace is over (the backend kills it). A kill
    /// refused for good is recorded once ([`KILL_REFUSED`], an event) and retried on the timer; a kill that ended it (or
    /// found it gone) makes the member due now, so the next observation writes `Drained`.
    pub(super) async fn drain_step(
        &self,
        claim: &ComputeClaim,
        snap: &Snapshot,
        m: &MemberRow,
        r: &BackendRef,
        o: &Observed,
    ) -> Result<Step, StoreError> {
        if !o.state.is_alive() {
            // A member `observe` ended because its log writer was gone is a writer loss, not a clean drain
            // (`sandboxes.md` 6.4; Fable 11fded480, finding 3).
            let (event, message) = match o.writer_lost {
                Some(lost) => (MemberEvent::WriterLost, writer_lost_text(m, lost)),
                None => (MemberEvent::Drained, "drained".to_owned()),
            };
            return self
                .commit_event(claim, snap, m, event, Some(o), &message)
                .await;
        }
        if self.mark_seen(claim, snap, m).await? == Step::Lost {
            return Ok(Step::Lost);
        }
        let word = m.state_reason.as_deref();
        if !matches!(word, Some(STOP_SENT | KILL_REFUSED)) {
            return self.send_stop(claim, snap, m, r).await;
        }
        if self.grace_left(m).is_positive() {
            return Ok(Step::Next);
        }
        let Some(killed) = self
            .guarded(claim, self.backend.stop(r, Duration::ZERO))
            .await?
        else {
            return Ok(Step::Lost);
        };
        match killed {
            // Ended (or gone since this pass's observation): the next pass's observation writes `Drained`.
            Ok(()) | Err(BackendError::NotFound(_) | BackendError::ForeignRef { .. }) => {
                Ok(Step::DueNow)
            }
            Err(e) if !e.is_retryable() && word != Some(KILL_REFUSED) => {
                let message = format!("the kill at the grace's end was refused: {e}");
                self.note_drain(claim, snap, m, KILL_REFUSED, Some(&message))
                    .await
            }
            _ => Ok(Step::Next),
        }
    }
}
