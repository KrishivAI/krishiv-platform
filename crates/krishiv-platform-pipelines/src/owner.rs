// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Whether a pipeline may work with its owner's rights now. Every run, trigger, check and step of a deploy asks here.
//!
//! It may when whoever it works for owns it still, may act in the workspace, and has agreed to that: by making it, by
//! resuming it, or by its first deploy. The answer holds only as long as the pipeline's row is locked, so each step
//! asks again.

use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{ApiError, ErrorCode};
use uuid::Uuid;

use crate::checks::{not_found, sql_error};
use crate::pipelines::Row;
use crate::plan::stale;
use crate::seams::Subject;

/// The condition that the owner of the row `$p` of `pipelines` has not agreed to it yet: [`Row::waits_for_owner`].
macro_rules! waits_for_owner {
    ($p:literal) => {
        concat!(
            "(",
            $p,
            ".owner_unasked OR ",
            $p,
            ".engine_state IS NOT DISTINCT FROM 'awaiting_owner')"
        )
    };
}
pub(crate) use waits_for_owner;

/// The condition that the row `$p` of `pipelines` starts runs by itself: it is active, and its owner agreed.
macro_rules! starts_by_itself {
    ($p:literal) => {
        concat!(
            "(",
            $p,
            ".engine_state IS NOT DISTINCT FROM 'active' AND NOT ",
            $p,
            ".owner_unasked)"
        )
    };
}
pub(crate) use starts_by_itself;

/// The condition that the owner of the row `$p` of `pipelines` may act in its workspace: they are active, and a person is
/// also a member, by themselves or through a team. Only a connection of one workspace may ask, since the others may not
/// call the function.
macro_rules! owner_acts {
    ($p:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM principals a WHERE a.org_id = ",
            $p,
            ".org_id AND a.id = ",
            $p,
            ".owner_principal AND a.state = 'active' AND (a.kind <> 'person' OR EXISTS (SELECT 1 FROM \
             workspace_memberships_of(",
            $p,
            ".workspace_id, ",
            $p,
            ".owner_principal))))"
        )
    };
}
pub(crate) use owner_acts;

/// The owner for whom the row `$u` of `updates` was asked for. A server that does not write it leaves it to the job run,
/// which has the owner it was queued for; a continuous run is asked for by the owner.
///
/// It counts only when the engine works for the same one, because a server of the version before may start a run for
/// another. The engine's own word comes first. Without it, the ask that began the run must name that owner, which only a
/// server does that compared the two. A run that nothing has begun yet counts; one whose ask is without an answer does
/// when that ask names the owner. None when nothing says it.
macro_rules! run_owner {
    ($u:literal) => {
        concat!(
            "(SELECT o.id FROM (SELECT coalesce(",
            $u,
            ".owner_principal, (SELECT coalesce(jr.first_run_as, jr.run_as_principal) FROM runs jr \
             WHERE jr.org_id = ",
            $u,
            ".org_id AND jr.workspace_id = ",
            $u,
            ".workspace_id AND jr.id = ",
            $u,
            ".job_run_id), CASE WHEN ",
            $u,
            ".job_run_id IS NULL THEN ",
            $u,
            ".requested_by END) AS id) o WHERE CASE WHEN ",
            $u,
            ".engine_run_id IS NOT NULL AND ",
            $u,
            ".run_as IS NOT NULL THEN ",
            $u,
            ".run_as = o.id::text WHEN ",
            $u,
            ".engine_run_id IS NOT NULL THEN EXISTS (SELECT 1 FROM update_asks k WHERE k.org_id = ",
            $u,
            ".org_id AND k.workspace_id = ",
            $u,
            ".workspace_id AND k.update_id = ",
            $u,
            ".id AND k.engine_run_id = ",
            $u,
            ".engine_run_id AND k.owner_principal = o.id) \
             ELSE NOT EXISTS (SELECT 1 FROM update_asks k WHERE k.org_id = ",
            $u,
            ".org_id AND k.workspace_id = ",
            $u,
            ".workspace_id AND k.update_id = ",
            $u,
            ".id AND k.outcome = 'open' AND k.owner_principal IS DISTINCT FROM o.id) END)"
        )
    };
}
pub(crate) use run_owner;

impl Row {
    /// Whether it has an owner who has not agreed to it yet, by resuming it or by its first deploy.
    pub(crate) fn waits_for_owner(&self) -> bool {
        self.owner_unasked || self.engine_state.as_deref() == Some("awaiting_owner")
    }

    /// Whether it may work with the rights of `owner`. Nobody known is nobody who agreed.
    pub(crate) fn works_for(&self, owner: Option<Uuid>) -> bool {
        self.deleted_us.is_none()
            && owner == Some(self.owner)
            && self.owner_acts
            && !self.waits_for_owner()
    }
}

/// The refusal of work in the name of an owner who may not act in the workspace: [`Row::owner_acts`].
pub(crate) fn owner_inactive() -> ApiError {
    ApiError::new(
        ErrorCode::Conflict,
        "The owner of the pipeline is no longer active in this workspace, and its runs run as the owner.",
    )
}

/// Holds the pipeline and refuses a step of a deploy that may not go on in the name of `subject`'s owner: the pipeline
/// has another one since `subject` was read, its owner may not act in the workspace, or its owner has not agreed to it
/// and is not `by`, who asks for it now, if anybody does.
pub(crate) async fn deploys_for(
    tx: &mut TenantTx,
    subject: &Subject,
    by: Option<Uuid>,
) -> Result<(), ApiError> {
    let there: Option<(Uuid, bool, bool)> = sqlx::query_as(concat!(
        "SELECT p.owner_principal, ",
        waits_for_owner!("p"),
        ", ",
        owner_acts!("p"),
        " FROM pipelines p WHERE p.id = $1 AND p.deleted_at IS NULL FOR UPDATE"
    ))
    .bind(subject.pipeline_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(sql_error)?;
    let Some((owner, waits, acts)) = there else {
        return Err(not_found(&subject.name));
    };
    if owner != subject.owner || (waits && by != Some(owner)) {
        return Err(stale());
    }
    if !acts {
        return Err(owner_inactive());
    }
    Ok(())
}
