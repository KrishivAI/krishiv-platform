// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The pass's [`Action::ApplyGroups`](crate::reconcile::Action::ApplyGroups) (T8 RT2-c): the compute's
//! resource-group document on a running member.
//!
//! The wanted document comes from [`Specs::resource_groups`]; its [`version`] is compared with the member's
//! `groups_version`, so a member that holds it costs one store read and no call. On a difference the document is
//! written ([`Specs::apply_groups`], which compares the held content first) and then stamped. A member that replaces
//! another starts with no stamp, so it gets the document on its first running pass; a change of the compute's limits,
//! of Auto's value or of an agent's limits changes the version, so every running member gets it again.

use jiff::Timestamp;
use krishiv_platform_store::StoreError;

use super::{ACTIVITY_BOUND, ComputeBackend, Executor, Specs, Step};
use crate::claims::{ComputeClaim, MemberRow, Snapshot};
use crate::resource_groups::version;

impl<B, S, C> Executor<'_, B, S, C>
where
    B: ComputeBackend,
    S: Specs,
    C: Fn() -> Timestamp + Send + Sync,
{
    /// Writes the compute's group document to the member when its version is not the stored one, then stamps it.
    /// Same guards as [`Self::renew_trust`]: each call bounded, the claim checked between the read and the write, a
    /// failure tried again on the next pass.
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
        let Ok(Ok(Some(document))) = asked else {
            return Ok(Step::Next);
        };
        let wanted = version(&document);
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
                .apply_groups(&claim.key, &snap.compute, m, &document),
        );
        let Some(written) = self.guarded(claim, write).await? else {
            return Ok(Step::Lost);
        };
        let Ok(Ok(())) = written else {
            // Unavailable, or the member went away: the observation of this pass or the next decides that.
            return Ok(Step::Next);
        };
        let Some(mut f) = self.fence(claim).await? else {
            return Ok(Step::Lost);
        };
        f.groups_applied(m.id, &wanted).await?;
        f.commit().await?;
        Ok(Step::Next)
    }
}
