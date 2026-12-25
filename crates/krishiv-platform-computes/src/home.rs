// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The compute manager's part of the console's Home (`GET /api/v1/w/{ws}/home`, API1-6): the workspace's `default`
//! compute as the page shows it (its size and idle stop), and the caller's own recent statements. It reads in the
//! Home's workspace transaction and writes nothing.
//!
//! **The compute card has no `USE` check yet**: `computes.md` lists only the computes the caller may `USE`
//! (hidden means absent), but the grant tables are not on main, so `compute` is answered to every member of the
//! workspace until the access module decides `USE`; from then on only with `USE` on `default`, else `null`.
//!
//! **Recent statements** are the caller's own rows of `console_statements` of the origins `console` and `mcp`: both are
//! queries the person asked, and each id is a `stmt_...` id (`StatementId`). A table load is no query, and nobody
//! asked for the platform's own look at a view's plan, so neither is listed. Rows are removed an hour after their end,
//! so the list is the last hour's.

use jiff::Timestamp;
use krishiv_platform_api::Caller;
use krishiv_platform_api::home::{
    HomeBody, HomeCompute, HomeSection, RecentItem, RecentKind, SectionFuture,
};
use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_types::{PlatformId, StatementId};
use uuid::Uuid;

use crate::ParseError;
use crate::auto::Auto;
use crate::compute_state::{
    self, ComputeView, DesiredState, LastEnded, LiveMember, PageState, StopReason,
};
use crate::member::MemberState;

/// The compute Home shows: the workspace's live compute named `default`.
pub const DEFAULT_COMPUTE: &str = "default";

/// How many of the caller's statements Home asks for (the handler cuts the merged list to the same count).
pub const RECENT_STATEMENTS: i64 = 10;

/// A `registered` compute is `running` only while its last health answer is this fresh.
pub(crate) const REGISTERED_FRESH_SECONDS: f64 = 90.0;

/// The compute manager's Home section.
#[derive(Debug, Clone, Copy, Default)]
pub struct ComputesHome;

impl HomeSection for ComputesHome {
    fn fill<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        body: &'a mut HomeBody,
    ) -> SectionFuture<'a> {
        Box::pin(async move {
            body.compute = default_compute(tx, caller.org_id).await?;
            body.recent.extend(recent_statements(tx, caller).await?);
            Ok(())
        })
    }
}

/// The page's word for a state (the `Compute` object's `state`).
#[must_use]
pub const fn page_word(page: PageState) -> &'static str {
    match page {
        PageState::Gone => "gone",
        PageState::Stopping => "stopping",
        PageState::Upgrading => "upgrading",
        PageState::Running => "running",
        PageState::Starting => "starting",
        PageState::Queued => "queued",
        PageState::FailedRestarting => "failed_restarting",
        PageState::Failed => "failed",
        PageState::Stopped => "stopped",
    }
}

/// 's page state of a live compute that is not `registered`: its live members, and whether the newest ended
/// member failed (rows 7 and 8; a crash restart is due while the compute is still asked to run).
pub(crate) fn page_state(
    desired: DesiredState,
    stop_reason: Option<StopReason>,
    members: &[LiveMember],
    last_failed: bool,
) -> PageState {
    let last_ended = if last_failed {
        LastEnded::Failed {
            restart_due: desired == DesiredState::Running && stop_reason.is_none(),
        }
    } else {
        LastEnded::NotFailed
    };
    let view = ComputeView {
        deleted: false,
        desired,
        stop_reason,
        members,
        last_ended,
    };
    compute_state::derive(&view).page
}

pub(crate) fn parsed<T: std::str::FromStr<Err = ParseError>>(word: &str) -> Result<T, StoreError> {
    word.parse()
        .map_err(|e: ParseError| StoreError::Refused(format!("computes: {e}")))
}

async fn default_compute(
    tx: &mut TenantTx,
    org_id: Uuid,
) -> Result<Option<HomeCompute>, StoreError> {
    let Some(c) = sqlx::query!(
        "SELECT id, name, size, idle_timeout, mode, auto_bounds, pinned, auto_values, backend, desired_state, stop_reason, \
                coalesce(health_ok AND health_checked_at >= now() - make_interval(secs => $3), false) AS \"healthy!\" \
         FROM computes \
         WHERE org_id = $1 \
           AND workspace_id = nullif(current_setting('krishiv.workspace_id', true), '')::uuid \
           AND name_key = $2 AND deleted_at IS NULL",
        org_id,
        DEFAULT_COMPUTE,
        REGISTERED_FRESH_SECONDS,
    )
    .fetch_optional(&mut **tx)
    .await?
    else {
        return Ok(None);
    };
    let state = if c.backend == "registered" {
        // No members, so's table does not apply: the health check decides (CS3).
        if c.healthy { "running" } else { "unreachable" }
    } else {
        let members = sqlx::query!(
            "SELECT state, accepts_new FROM compute_members \
             WHERE org_id = $1 AND compute_id = $2 AND state NOT IN ('stopped', 'failed')",
            org_id,
            c.id,
        )
        .fetch_all(&mut **tx)
        .await?
        .into_iter()
        .map(|m| {
            Ok(LiveMember {
                state: parsed::<MemberState>(&m.state)?,
                accepts_new: m.accepts_new,
            })
        })
        .collect::<Result<Vec<_>, StoreError>>()?;
        let desired: DesiredState = parsed(&c.desired_state)?;
        let stop_reason: Option<StopReason> = c.stop_reason.as_deref().map(parsed).transpose()?;
        let last_failed = sqlx::query_scalar!(
            "SELECT state = 'failed' AS \"failed!\" FROM compute_members \
             WHERE org_id = $1 AND compute_id = $2 AND state IN ('stopped', 'failed') \
             ORDER BY updated_at DESC, id DESC LIMIT 1",
            org_id,
            c.id,
        )
        .fetch_optional(&mut **tx)
        .await?
        .unwrap_or(false);
        page_word(page_state(desired, stop_reason, &members, last_failed))
    };
    let auto = Auto::from_columns(&c.mode, &c.auto_bounds, &c.pinned, &c.auto_values)
        .map_err(|e| StoreError::Refused(format!("computes: {e}")))?;
    Ok(Some(HomeCompute {
        name: c.name,
        state: state.to_owned(),
        size: c.size,
        idle_timeout_seconds: auto.idle_timeout(c.idle_timeout.and_then(|s| u32::try_from(s).ok())),
    }))
}

async fn recent_statements(
    tx: &mut TenantTx,
    caller: &Caller,
) -> Result<Vec<RecentItem>, StoreError> {
    let rows = sqlx::query!(
        "SELECT id, state, \
                (extract(epoch FROM coalesce(finished_at, created_at)) * 1000000)::bigint AS \"at_us!\" \
         FROM console_statements \
         WHERE org_id = $1 \
           AND workspace_id = nullif(current_setting('krishiv.workspace_id', true), '')::uuid \
           AND owner_principal = $2 AND origin IN ('console', 'mcp') \
         ORDER BY coalesce(finished_at, created_at) DESC, id DESC LIMIT $3",
        caller.org_id,
        caller.principal_id,
        RECENT_STATEMENTS,
    )
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter()
        .map(|r| {
            let at = Timestamp::from_microsecond(r.at_us).map_err(|e| {
                StoreError::Refused(format!(
                    "computes: a statement's time is no valid time: {e}"
                ))
            })?;
            Ok(RecentItem {
                kind: RecentKind::Query,
                id: StatementId::from_uuid(r.id).to_string(),
                state: r.state,
                at,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_words_are_the_api_words() {
        let all = [
            (PageState::Gone, "gone"),
            (PageState::Stopping, "stopping"),
            (PageState::Upgrading, "upgrading"),
            (PageState::Running, "running"),
            (PageState::Starting, "starting"),
            (PageState::Queued, "queued"),
            (PageState::FailedRestarting, "failed_restarting"),
            (PageState::Failed, "failed"),
            (PageState::Stopped, "stopped"),
        ];
        for (page, word) in all {
            assert_eq!(page_word(page), word);
        }
    }
}
