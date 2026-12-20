// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The compute manager's part of the workspace's health (OP-1 piece 4): `computes`, the workspace's live computes
//! counted by the state the console shows (the same derivation as Home's compute card, [`crate::home`]).
//!
//! - `running`: running. `stopped`: stopped. `failed`: failed, failed and restarting, or a registered compute whose
//!   health answer is not fresh (the page's `unreachable`). Starting, queued, stopping and upgrading computes are in
//!   none of the three.
//! - `failing` with the reason `compute_failed` when a compute failed and none runs; `attention` with that reason when
//!   one failed and another runs; else `ok`.
//!
//! The counts cover every live compute of the workspace, with no `USE` check (as Home's card until the access module
//! decides `USE`): numbers only, no names.

use std::collections::{BTreeMap, HashMap};

use krishiv_platform_api::health::{HealthPart, HealthState, PartFuture, PartReason, PartReport};
use krishiv_platform_store::{StoreError, TenantTx};
use uuid::Uuid;

use crate::compute_state::{DesiredState, LiveMember, PageState, StopReason};
use crate::home::{REGISTERED_FRESH_SECONDS, page_state, parsed};
use crate::member::MemberState;

/// The part's name.
pub const PART: &str = "computes";

/// The compute manager's health part.
#[derive(Debug, Clone, Copy, Default)]
pub struct ComputesHealth;

impl HealthPart for ComputesHealth {
    fn name(&self) -> &'static str {
        PART
    }

    fn read<'a>(&'a self, tx: &'a mut TenantTx, org_id: Uuid) -> PartFuture<'a> {
        Box::pin(async move {
            let counts = count_states(tx, org_id).await?;
            Ok(report(counts))
        })
    }
}

/// The three counts of the part.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ComputeCounts {
    /// Running computes.
    pub running: i64,
    /// Stopped computes.
    pub stopped: i64,
    /// Failed computes (also failed and restarting, and unreachable registered ones).
    pub failed: i64,
}

impl ComputeCounts {
    fn add(&mut self, page: Option<PageState>) {
        match page {
            Some(PageState::Running) => self.running += 1,
            Some(PageState::Stopped) => self.stopped += 1,
            Some(PageState::Failed | PageState::FailedRestarting) | None => self.failed += 1,
            Some(_) => {}
        }
    }
}

/// The part's report for `counts`.
#[must_use]
pub fn report(counts: ComputeCounts) -> PartReport {
    let (state, reason) = match (counts.failed, counts.running) {
        (0, _) => (HealthState::Ok, None),
        (_, 0) => (HealthState::Failing, Some(PartReason::ComputeFailed)),
        _ => (HealthState::Attention, Some(PartReason::ComputeFailed)),
    };
    let mut r = PartReport::new(PART, state);
    r.reason = reason;
    r.counts = BTreeMap::from([
        ("running".to_owned(), counts.running),
        ("stopped".to_owned(), counts.stopped),
        ("failed".to_owned(), counts.failed),
    ]);
    r
}

type ComputeRow = (Uuid, String, String, Option<String>, bool);

/// Counts the live computes of the transaction's workspace by their page state; three statements whatever the
/// number of computes. A registered compute has no members: its health answer decides, and an unreachable one
/// counts as failed (`None`).
async fn count_states(tx: &mut TenantTx, org_id: Uuid) -> Result<ComputeCounts, StoreError> {
    let computes: Vec<ComputeRow> = sqlx::query_as(
        "SELECT id, backend, desired_state, stop_reason, \
                coalesce(health_ok AND health_checked_at >= now() - make_interval(secs => $2), false) \
         FROM computes \
         WHERE org_id = $1 \
           AND workspace_id = nullif(current_setting('krishiv.workspace_id', true), '')::uuid \
           AND deleted_at IS NULL",
    )
    .bind(org_id)
    .bind(REGISTERED_FRESH_SECONDS)
    .fetch_all(&mut **tx)
    .await?;
    let ids: Vec<Uuid> = computes.iter().map(|c| c.0).collect();
    let live: Vec<(Uuid, String, bool)> = sqlx::query_as(
        "SELECT compute_id, state, accepts_new FROM compute_members \
         WHERE org_id = $1 AND compute_id = ANY($2) AND state NOT IN ('stopped', 'failed')",
    )
    .bind(org_id)
    .bind(&ids)
    .fetch_all(&mut **tx)
    .await?;
    let last_failed: Vec<(Uuid, bool)> = sqlx::query_as(
        "SELECT DISTINCT ON (compute_id) compute_id, state = 'failed' FROM compute_members \
         WHERE org_id = $1 AND compute_id = ANY($2) AND state IN ('stopped', 'failed') \
         ORDER BY compute_id, updated_at DESC, id DESC",
    )
    .bind(org_id)
    .bind(&ids)
    .fetch_all(&mut **tx)
    .await?;
    let mut members: HashMap<Uuid, Vec<LiveMember>> = HashMap::new();
    for (compute_id, state, accepts_new) in live {
        members.entry(compute_id).or_default().push(LiveMember {
            state: parsed::<MemberState>(&state)?,
            accepts_new,
        });
    }
    let last_failed: HashMap<Uuid, bool> = last_failed.into_iter().collect();
    let mut counts = ComputeCounts::default();
    for (id, backend, desired, stop_reason, healthy) in computes {
        let page = if backend == "registered" {
            healthy.then_some(PageState::Running)
        } else {
            let desired: DesiredState = parsed(&desired)?;
            let stop_reason: Option<StopReason> = stop_reason.as_deref().map(parsed).transpose()?;
            let members = members.get(&id).map_or(&[][..], Vec::as_slice);
            let failed = last_failed.get(&id).copied().unwrap_or(false);
            Some(page_state(desired, stop_reason, members, failed))
        };
        counts.add(page);
    }
    Ok(counts)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts(running: i64, stopped: i64, failed: i64) -> ComputeCounts {
        ComputeCounts {
            running,
            stopped,
            failed,
        }
    }

    #[test]
    fn a_failed_compute_is_failing_only_when_none_runs() {
        assert_eq!(report(counts(2, 1, 0)).state, HealthState::Ok);
        assert_eq!(report(counts(0, 0, 0)).state, HealthState::Ok);
        let r = report(counts(1, 0, 1));
        assert_eq!(
            (r.state, r.reason),
            (HealthState::Attention, Some(PartReason::ComputeFailed))
        );
        let r = report(counts(0, 3, 1));
        assert_eq!(
            (r.state, r.reason),
            (HealthState::Failing, Some(PartReason::ComputeFailed))
        );
    }

    #[test]
    fn page_states_count_into_three() {
        let mut c = ComputeCounts::default();
        for page in [
            Some(PageState::Running),
            Some(PageState::Stopped),
            Some(PageState::Failed),
            Some(PageState::FailedRestarting),
            None,
            Some(PageState::Starting),
            Some(PageState::Queued),
            Some(PageState::Stopping),
            Some(PageState::Upgrading),
            Some(PageState::Gone),
        ] {
            c.add(page);
        }
        assert_eq!(c, counts(1, 1, 3));
    }

    #[test]
    fn the_report_answers_three_counts() -> Result<(), serde_json::Error> {
        let v = serde_json::to_value(report(counts(2, 1, 0)))?;
        assert_eq!(
            v,
            serde_json::json!({"part": "computes", "state": "ok",
                               "counts": {"running": 2, "stopped": 1, "failed": 0}})
        );
        Ok(())
    }
}
