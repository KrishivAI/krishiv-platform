// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The pass's [`Action::ApplyGroups`](crate::reconcile::Action::ApplyGroups) (T8 RT2-c): the compute's
//! resource-group document on a running member.
//!
//! The wanted document comes from [`Specs::resource_groups`]; its [`MemberGroups::stamp`] is compared with the member's
//! `groups_version`, so a member that holds it costs one store read and no call. On a difference the document is
//! written ([`Specs::apply_groups`], which compares the held content first) and then stamped. A member that replaces
//! another starts with no stamp, so it gets the document on its first running pass; a change of the compute's limits,
//! of Auto's value or of an agent's limits changes the version, so every running member gets it again.

use jiff::Timestamp;
use krishiv_platform_compute_backend::BackendError;
use krishiv_platform_store::StoreError;
use tokio::time::error::Elapsed;

use super::{ACTIVITY_BOUND, ComputeBackend, Executor, Specs, Step};
use crate::claims::{ComputeClaim, MemberRow, Snapshot};
use crate::resource_groups::MemberGroups;

/// What a bounded call answered, or the word its failure is counted under.
pub(super) fn answer<T>(
    called: Result<Result<T, BackendError>, Elapsed>,
) -> Result<T, &'static str> {
    match called {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(e)) => Err(e.class()),
        Err(_) => Err("timeout"),
    }
}

impl<B, S, C> Executor<'_, B, S, C>
where
    B: ComputeBackend,
    S: Specs,
    C: Fn() -> Timestamp + Send + Sync,
{
    /// Writes the compute's group document to the member when its version is not the stored one, then stamps it.
    /// Same guards as [`Self::renew_trust`]: each call bounded, the claim checked between the read and the write, a
    /// failure counted (`krishiv_platform_compute_group_errors_total`) and tried again on the next pass.
    pub(super) async fn apply_groups(
        &self,
        claim: &ComputeClaim,
        snap: &Snapshot,
        m: &MemberRow,
    ) -> Result<Step, StoreError> {
        if m.backend_ref.is_none() {
            return Ok(Step::Next);
        }
        let ask = tokio::time::timeout(
            ACTIVITY_BOUND,
            self.specs.resource_groups(&claim.key, &snap.compute, m),
        );
        let Some(asked) = self.guarded(claim, ask).await? else {
            return Ok(Step::Lost);
        };
        let groups: MemberGroups = match answer(asked) {
            Ok(Some(groups)) => groups,
            Ok(None) => return Ok(Step::Next),
            Err(reason) => {
                self.metrics.compute_group_error("read", reason);
                return Ok(Step::Next);
            }
        };
        let wanted = groups.stamp();
        if m.groups_version.as_deref() == Some(wanted.as_str()) {
            return Ok(Step::Next);
        }
        let Some(f) = self.fence(claim).await? else {
            return Ok(Step::Lost);
        };
        f.commit().await?;
        let write = tokio::time::timeout(
            ACTIVITY_BOUND,
            self.specs
                .apply_groups(&claim.key, &snap.compute, m, &groups.document),
        );
        let Some(written) = self.guarded(claim, write).await? else {
            return Ok(Step::Lost);
        };
        if let Err(reason) = answer(written) {
            // Unavailable, or the member went away: the observation of this pass or the next decides that.
            self.metrics.compute_group_error("write", reason);
            return Ok(Step::Next);
        }
        let Some(mut f) = self.fence(claim).await? else {
            return Ok(Step::Lost);
        };
        f.groups_applied(m.id, &wanted).await?;
        f.commit().await?;
        Ok(Step::Next)
    }
}
