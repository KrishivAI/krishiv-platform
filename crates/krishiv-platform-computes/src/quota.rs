// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The organization's limit on vCPUs running at once (`org_quotas`, PL7), checked in the transaction that admits a
//! start or a larger size. A compute counts while it should run (`desired_state = running`) or its start is in the
//! queue of starts, in every workspace of the organization; a `registered` compute runs on nobody's machines here and does
//! not count. No row is no limit.

use krishiv_platform_types::{ApiError, ErrorCode};
use serde_json::{Map, Value};

use crate::claims::ComputeKey;
use crate::start::AskError;

/// The class of the refusal at the limit.
pub const KRISHIV_COMPUTE_QUOTA_EXCEEDED: &str = "KRISHIV_COMPUTE_QUOTA_EXCEEDED";

/// The name of the quota in `org_quotas`.
pub const COMPUTE_VCPUS: &str = "compute_vcpus";

/// What a refusal at the limit says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Over {
    /// The organization's limit.
    pub limit: i64,
    /// The vCPUs of its other computes that run or are starting.
    pub used: i64,
    /// The vCPUs of the compute that was asked for.
    pub asked: i64,
}

impl Over {
    /// What the refusal says.
    #[must_use]
    pub fn message(&self) -> String {
        format!(
            "The compute needs {} vCPUs; {} of the organization's {} are in use (quota {COMPUTE_VCPUS}).",
            self.asked, self.used, self.limit
        )
    }

    /// The refusal's API error (PL5).
    #[must_use]
    pub fn error(&self) -> ApiError {
        let facts = Map::from_iter([
            ("quota".to_owned(), Value::from(COMPUTE_VCPUS)),
            ("limit".to_owned(), Value::from(self.limit)),
            ("used".to_owned(), Value::from(self.used)),
        ]);
        ApiError::new(ErrorCode::QuotaExceeded, self.message())
            .with_class(KRISHIV_COMPUTE_QUOTA_EXCEEDED, None)
            .with_facts(facts)
            .with_hint("Stop a compute, or ask an admin of the organization to raise the limit.")
    }
}

/// Refuses where `key`'s compute at `size` (its own when `None`) would take the organization past its limit. Two
/// starts in one organization wait for each other here, until the first one commits. Writes nothing.
pub(crate) async fn admit_vcpus(
    tx: &mut sqlx::PgConnection,
    key: &ComputeKey,
    size: Option<&str>,
) -> Result<(), AskError> {
    let Some(limit) = sqlx::query_scalar!(
        "SELECT limit_value FROM org_quotas WHERE org_id = $1 AND quota = $2 AND holder_id IS NULL",
        key.org_id,
        COMPUTE_VCPUS,
    )
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(());
    };
    sqlx::query_scalar!(
        "SELECT 1 AS \"locked!\" FROM pg_advisory_xact_lock(hashtextextended('org_vcpus:' || $1::text, 0))",
        key.org_id.to_string(),
    )
    .fetch_one(&mut *tx)
    .await?;
    // A statement of its own, after the lock: its snapshot has what the start before it committed.
    let row = sqlx::query!(
        "SELECT org_running_vcpus($3) AS \"used!\", c.backend <> 'registered' AS \"counted!\", \
             (SELECT vcpus FROM compute_size_vcpus s WHERE s.name = coalesce($4, c.size)) AS \"asked\", \
             (SELECT vcpus FROM compute_size_vcpus s WHERE s.name = c.size) AS \"held\", \
             org_running_vcpus(NULL) > org_running_vcpus($3) AS \"counts!\" \
         FROM computes c WHERE c.org_id = $1 AND c.workspace_id = $2 AND c.id = $3",
        key.org_id,
        key.workspace_id,
        key.compute_id,
        size,
    )
    .fetch_one(&mut *tx)
    .await?;
    if !row.counted {
        return Ok(());
    }
    // A size the table lacks cannot be counted: the largest number refuses it.
    let asked = row.asked.map_or(i64::MAX, i64::from);
    // A compute that counts already and gets no larger is never refused, also over a limit lowered since it started.
    // A resize of one that does not count asks for nothing: its next start is checked.
    let no_larger = row.held.is_some_and(|held| asked <= i64::from(held));
    if (row.counts && no_larger) || (!row.counts && size.is_some()) {
        return Ok(());
    }
    if row.used.saturating_add(asked) > limit {
        return Err(AskError::Quota(Over {
            limit,
            used: row.used,
            asked,
        }));
    }
    Ok(())
}
