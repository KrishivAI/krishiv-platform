// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The pass's steps of a replace ([`crate::replace`]): the member started beside the serving one, the platform's
//! test and the switch, and the old member serving again when the new one is gone. Each is one fenced transaction,
//! so a `platformd` restart between two steps only makes the next plan decide again from the rows.

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::StoreError;
use uuid::Uuid;

use super::{ACTIVITY_BOUND, BEFORE_SWITCH_BOUND, Executor, Specs, Step};
use crate::backend::ComputeBackend;
use crate::claims::{ComputeClaim, MemberRow, NewMember, Snapshot, StartCause, Switch};
use crate::member::MemberEvent;

impl<B, S, C> Executor<'_, B, S, C>
where
    B: ComputeBackend,
    S: Specs,
    C: Fn() -> Timestamp + Send + Sync,
{
    /// Starts the member beside the serving one: the start slot, then the row with `accepts_new` false, so the old
    /// member serves throughout and the new one takes no session before the switch. A start that waits in the queue
    /// leaves the old member serving; the pass that frees the slot plans this again.
    pub(super) async fn start_beside(
        &self,
        claim: &ComputeClaim,
        snap: &Snapshot,
    ) -> Result<Step, StoreError> {
        let Some(mut f) = self.fence(claim).await? else {
            return Ok(Step::Lost);
        };
        let now = (self.clock)();
        let cause = StartCause::Upgrade;
        if !f.take_slot(cause, now).await? {
            f.commit().await?;
            return Ok(Step::Queued);
        }
        let id = Uuid::now_v7();
        f.insert_member(
            &NewMember {
                id,
                size: snap.compute.size.clone(),
                start_cause: cause,
                accepts_new: false,
                admin_trust: self.specs.admin_trust(),
                created_at: now,
            },
            None,
        )
        .await?;
        if let Some(version) = &snap.wanted_engine {
            f.record_engine(id, version).await?;
        }
        f.event(
            &snap.compute.name,
            Some(id),
            "MemberCreated",
            &format!(
                "member created ({cause}) beside the serving one; it takes sessions after the test"
            ),
            now,
        )
        .await?;
        let waited = f.waited(now).await?;
        f.commit().await?;
        self.count_wait(waited);
        self.admitted(&claim.key, snap).await;
        Ok(Step::Soon(SignedDuration::ZERO))
    }

    /// The test of the member started beside, then the switch. A failed test (or none within [`ACTIVITY_BOUND`])
    /// stops the new member, which has no session to drain, and leaves the old one serving; the next plan reads the
    /// ended attempt and holds ([`crate::replace::Hold::AttemptFailed`]). The switch writes the swap of
    /// `accepts_new`, the old member's drain and both billing cuts in one transaction.
    pub(super) async fn test_and_switch(
        &self,
        claim: &ComputeClaim,
        snap: &Snapshot,
        new: &MemberRow,
        old: &MemberRow,
    ) -> Result<Step, StoreError> {
        let call = tokio::time::timeout(
            ACTIVITY_BOUND,
            self.specs.probe(&claim.key, &snap.compute, new),
        );
        let Some(answer) = self.guarded(claim, call).await? else {
            return Ok(Step::Lost);
        };
        let failure = match answer {
            Ok(Ok(())) => None,
            Ok(Err(e)) => Some(e.to_string()),
            Err(_) => Some(format!("no answer within {} s", ACTIVITY_BOUND.as_secs())),
        };
        if let Some(why) = failure {
            return self.abandon(claim, snap, new, &why).await;
        }
        let asked = tokio::time::timeout(
            BEFORE_SWITCH_BOUND,
            self.specs.before_switch(&claim.key, new),
        );
        // Whatever it found, and also when its time ran out, the switch goes on.
        if self.guarded(claim, asked).await?.is_none() {
            return Ok(Step::Lost);
        }
        let Some(mut f) = self.fence(claim).await? else {
            return Ok(Step::Lost);
        };
        let now = (self.clock)();
        let switched = f
            .switch(&Switch {
                new,
                old,
                compute_name: &snap.compute.name,
                at: now,
            })
            .await?;
        if !switched {
            // Not as the plan saw it (a crash, a drain): the next pass decides again.
            return Ok(Step::DueNow);
        }
        f.event(
            &snap.compute.name,
            Some(new.id),
            "UpgradeSwitched",
            &format!(
                "member {} takes new sessions; member {} drains",
                new.id, old.id
            ),
            now,
        )
        .await?;
        f.commit().await?;
        Ok(Step::DueNow)
    }

    async fn abandon(
        &self,
        claim: &ComputeClaim,
        snap: &Snapshot,
        new: &MemberRow,
        why: &str,
    ) -> Result<Step, StoreError> {
        let Some(mut f) = self.fence(claim).await? else {
            return Ok(Step::Lost);
        };
        f.event(
            &snap.compute.name,
            Some(new.id),
            "UpgradeFailed",
            &format!("the test of the new member failed: {why}; the old member serves on"),
            (self.clock)(),
        )
        .await?;
        f.commit().await?;
        // No session ever reached it, so it stops at once.
        self.stop_now(claim, snap, new).await
    }

    /// The old member serves again: the new one ended while it drained. `ResumeServing` is refused once the stop
    /// reached the old member's engine; it then ends as any drain, and the compute starts a member as usual.
    pub(super) async fn resume_old(
        &self,
        claim: &ComputeClaim,
        snap: &Snapshot,
        old: &MemberRow,
    ) -> Result<Step, StoreError> {
        self.commit_event(
            claim,
            snap,
            old,
            MemberEvent::ResumeServing,
            None,
            "serving again: the member that replaced it ended",
        )
        .await
    }
}
