// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The pass's [`Action::TakeCatalogs`](crate::reconcile::Action::TakeCatalogs): a running member that was started
//! before one of its workspace's catalogs was made gets a successor that declares it.
//!
//! The engine's declared catalogs are fixed when it starts ([`crate::catalog_settings`]), so a catalog made later needs
//! a new member. The member's row keeps the names it was started with; the pass compares them with
//! [`Specs::wanted_catalogs`] and, when one is missing and the member runs nothing, leaves the cause `platform_replace`
//! on the claim row. From there the replacement is a `:restart`'s: a start slot first, then the drain, then the new
//! member. A statement sent meanwhile waits for the new member.
//!
//! - **A member at work is left alone**: with an open statement, task, pipeline update or client session
//!   ([`Specs::open_work`]), or a query of any origin ([`Specs::activity`]), nothing is asked and the next pass looks
//!   again. The same look comes right before the drain, since the replacement may have waited for its start slot; with
//!   work it is put off. What the platform knows of is read last, so only a statement sent in the moment between that
//!   read and the drain can be refused, as at a restart.
//! - **It waits for the starts people ask for**: a replacement's entry in the start queue is ahead of theirs, so none is
//!   asked while any start waits, and the ask takes its slot or its place in the queue in the same transaction. The
//!   replacements for one new catalog take the free slots and about one more waits, or a few when passes run at the same
//!   moment. While the queue is never empty, no replacement is asked.
//! - **A compute that stops is not replaced**: at the end of its idle time nothing is asked, and any stop by the platform
//!   withdraws the ask. The next start declares the catalog anyway.
//! - **A dropped catalog replaces nothing**: the member's declaration then names nothing, and answers so.
//! - A member whose names are not known (from before they were recorded) is never replaced for them.

use jiff::Timestamp;
use krishiv_platform_store::StoreError;
use krishiv_platform_types::log::Cause;

use super::groups::answer;
use super::{ACTIVITY_BOUND, Activity, ComputeBackend, Executor, Specs, Step};
use crate::claims::{ComputeClaim, MemberRow, Snapshot, StartCause, starts_wait};

impl<B, S, C> Executor<'_, B, S, C>
where
    B: ComputeBackend,
    S: Specs,
    C: Fn() -> Timestamp + Send + Sync,
{
    /// Asks the replacement of `m` when it lacks a catalog of its workspace and runs nothing. A question that gets no
    /// answer leaves the member as it is until the next pass.
    pub(super) async fn take_catalogs(
        &self,
        claim: &ComputeClaim,
        snap: &Snapshot,
        m: &MemberRow,
    ) -> Result<Step, StoreError> {
        let ask = tokio::time::timeout(ACTIVITY_BOUND, self.specs.wanted_catalogs(&claim.key));
        let Some(asked) = self.guarded(claim, ask).await? else {
            return Ok(Step::Lost);
        };
        let wanted = match answer(asked) {
            Ok(Some(wanted)) => wanted,
            Ok(None) => return Ok(Step::Next),
            Err(reason) => {
                tracing::warn!(cause = %Cause::new(reason), "the workspace's catalogs for a running compute");
                return Ok(Step::Next);
            }
        };
        let Some(mut f) = self.fence(claim).await? else {
            return Ok(Step::Lost);
        };
        let declared = f.declared_catalogs(m.id).await?;
        f.commit().await?;
        let Some(declared) = declared else {
            return Ok(Step::Next);
        };
        if wanted.iter().all(|name| declared.contains(name)) {
            return Ok(Step::Next);
        }
        if starts_wait(self.store, (self.clock)()).await? {
            return Ok(Step::Next);
        }
        match self.at_work(claim, snap, m).await? {
            None => return Ok(Step::Lost),
            Some(true) => return Ok(Step::Next),
            Some(false) => {}
        }
        let Some(mut f) = self.fence(claim).await? else {
            return Ok(Step::Lost);
        };
        let written = f.ask_replace(snap.compute.generation).await?;
        if written {
            f.event(
                &snap.compute.name,
                Some(m.id),
                "CatalogsChanged",
                "a new catalog: the compute is to be replaced once nothing runs on it",
                (self.clock)(),
            )
            .await?;
        }
        // The slot in the same transaction: the next compute that lacks the catalog then sees whether this one waits.
        // One time for both: the wait is found by the time of the admission.
        let now = (self.clock)();
        let admitted = written && f.take_slot(StartCause::PlatformReplace, now).await?;
        let waited = if admitted { f.waited(now).await? } else { None };
        f.commit().await?;
        self.count_wait(waited);
        // Not written: a person's change came first, and the next pass plans from it.
        Ok(if written && !admitted {
            Step::Queued
        } else {
            Step::DueNow
        })
    }

    /// The last look before the drain of a replacement the platform asked itself, which may have waited for its start
    /// slot while the member served on: with work on the member the ask is withdrawn, and the next pass gives the slot
    /// back. `None`: the drain goes on.
    pub(super) async fn replacement_put_off(
        &self,
        claim: &ComputeClaim,
        snap: &Snapshot,
        m: &MemberRow,
    ) -> Result<Option<Step>, StoreError> {
        match self.at_work(claim, snap, m).await? {
            None => return Ok(Some(Step::Lost)),
            Some(false) => return Ok(None),
            Some(true) => {}
        }
        let Some(mut f) = self.fence(claim).await? else {
            return Ok(Some(Step::Lost));
        };
        // Not cleared: a person's restart or resize came meanwhile, and the next pass plans it.
        f.clear_asked(StartCause::PlatformReplace).await?;
        f.commit().await?;
        Ok(Some(Step::DueNow))
    }

    /// Whether a replacement of `m` now could cut work: what the engine reports ([`Specs::activity`]), then what the
    /// platform knows of ([`Specs::open_work`]), last since a statement is recorded before it is sent and the engine may
    /// take a while to answer. A question with no answer counts as work: the observation judges a
    /// member that does not answer. `None` when the claim is lost.
    async fn at_work(
        &self,
        claim: &ComputeClaim,
        snap: &Snapshot,
        m: &MemberRow,
    ) -> Result<Option<bool>, StoreError> {
        let poll = tokio::time::timeout(
            ACTIVITY_BOUND,
            self.specs.activity(&claim.key, &snap.compute, m),
        );
        let Some(polled) = self.guarded(claim, poll).await? else {
            return Ok(None);
        };
        if !matches!(answer(polled), Ok(Activity::Idle { .. })) {
            return Ok(Some(true));
        }
        let ask = tokio::time::timeout(ACTIVITY_BOUND, self.specs.open_work(&claim.key, m));
        let Some(open) = self.guarded(claim, ask).await? else {
            return Ok(None);
        };
        Ok(Some(answer(open).unwrap_or_else(|reason| {
            tracing::warn!(cause = %Cause::new(reason), "the open work of a running compute");
            true
        })))
    }
}
