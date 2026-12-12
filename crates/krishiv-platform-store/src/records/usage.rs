// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The workspace's phase-1 usage read (row "Usage"; BI-T14's open part): `query_history`'s rows whose `ended_at`
//! lies in a range, summed per group of person, agent, job, compute and UTC day. Phase 1 has no compute-hours (no
//! `usage_hours` yet): the figures are the queries' own (`queries`, `wall_ns`, `cpu_ns`, `bytes_scanned`); a
//! platform row of a lost member has null usage columns and counts as one query with zero time.
//!
//! **One statement:** the groups and the totals come from one `SELECT` (the totals are window sums over every
//! group before the cut), so they are one snapshot and the totals stay exact when the groups are cut at
//! [`GROUP_LIMIT`].
//!
//! **Who is read:** `only` lists the caller's own principal ids (a member who is not an admin of the workspace):
//! a row is theirs when they are its principal or its actor (as the query routes' visibility, section 12). `None`
//! reads every row of the workspace (an admin). Row security keeps the read inside the transaction's workspace.

use jiff::Timestamp;

use crate::{StoreError, TenantTx};

/// The most groups one answer holds; the rest are cut ([`Usage::truncated`]) and still counted in the totals.
pub const GROUP_LIMIT: usize = 1_000;

/// What the rows are grouped by; no field set is one total and no group.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one switch per group key of the route's group_by list"
)]
pub struct Grouping {
    /// By the query's principal (`principal_id`).
    pub person: bool,
    /// By the agent: the actor when it is an agent, else the principal when it is one; null for other queries.
    pub agent: bool,
    /// By `job_id` (null for a query of no job).
    pub job: bool,
    /// By `compute_id`.
    pub compute: bool,
    /// By the UTC day of `ended_at`.
    pub day: bool,
}

impl Grouping {
    /// Whether any key is set.
    #[must_use]
    pub const fn any(self) -> bool {
        self.person || self.agent || self.job || self.compute || self.day
    }
}

/// The figures of a group or of the whole range.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UsageFigures {
    /// How many queries ended in it.
    pub queries: i64,
    /// Their wall time, in nanoseconds.
    pub wall_ns: i64,
    /// Their CPU time, in nanoseconds.
    pub cpu_ns: i64,
    /// The bytes they scanned.
    pub bytes_scanned: i64,
}

/// One group: its keys (null when not grouped by it, or when the rows have none) and its figures.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsageGroup {
    /// The principal's id (`usr_...`, `sp_...`).
    pub person: Option<String>,
    /// The principal's name, as the group's latest row (by `ended_at`) has it.
    pub person_name: Option<String>,
    /// The principal's kind (`person`, `service`, `agent`), as the group's latest row has it.
    pub person_kind: Option<String>,
    /// The agent's id.
    pub agent: Option<String>,
    /// The agent's name, as the group's latest row has it.
    pub agent_name: Option<String>,
    /// The job's id.
    pub job: Option<String>,
    /// The compute's id.
    pub compute: Option<String>,
    /// The compute's name, as the group's latest row has it.
    pub compute_name: Option<String>,
    /// The UTC day, `YYYY-MM-DD`.
    pub day: Option<String>,
    /// Its figures.
    pub figures: UsageFigures,
}

/// The answer: the totals of the range, its groups in key order (day, person, agent, job, compute) and whether
/// groups past [`GROUP_LIMIT`] were cut.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Usage {
    /// The sums over every row of the range the caller may read.
    pub totals: UsageFigures,
    /// The groups; empty when [`Grouping::any`] is false.
    pub groups: Vec<UsageGroup>,
    /// Whether there were more than [`GROUP_LIMIT`] groups.
    pub truncated: bool,
}

/// The usage of the transaction's workspace for the queries that ended in `[from, to)`, grouped by `grouping`;
/// only the rows whose principal or actor is one of `only` when it is given.
///
/// # Errors
/// A database refusal (a sum past `i64` included).
pub async fn usage(
    tx: &mut TenantTx,
    from: Timestamp,
    to: Timestamp,
    grouping: Grouping,
    only: Option<&[String]>,
) -> Result<Usage, StoreError> {
    // One more than the limit, to see whether there are more.
    let fetch = i64::try_from(GROUP_LIMIT + 1).unwrap_or(i64::MAX);
    let rows = sqlx::query!(
        r#"WITH g AS (
             SELECT
               CASE WHEN $3 THEN principal_id END AS person,
               CASE WHEN $3 THEN (array_agg(principal_name ORDER BY ended_at DESC)
                                  FILTER (WHERE principal_name IS NOT NULL))[1] END AS person_name,
               CASE WHEN $3 THEN (array_agg(principal_kind ORDER BY ended_at DESC)
                                  FILTER (WHERE principal_kind IS NOT NULL))[1] END AS person_kind,
               CASE WHEN $4 THEN CASE WHEN actor_kind = 'agent' THEN actor_id
                                      WHEN principal_kind = 'agent' THEN principal_id END END AS agent,
               CASE WHEN $4 THEN (array_agg(CASE WHEN actor_kind = 'agent' THEN actor_name
                                                 WHEN principal_kind = 'agent' THEN principal_name END
                                            ORDER BY ended_at DESC)
                                  FILTER (WHERE CASE WHEN actor_kind = 'agent' THEN actor_name
                                                     WHEN principal_kind = 'agent' THEN principal_name END
                                                IS NOT NULL))[1] END
                 AS agent_name,
               CASE WHEN $5 THEN job_id END AS job,
               CASE WHEN $6 THEN compute_id END AS compute,
               CASE WHEN $6 THEN (array_agg(compute_name ORDER BY ended_at DESC)
                                  FILTER (WHERE compute_name IS NOT NULL))[1] END AS compute_name,
               CASE WHEN $7 THEN to_char(ended_at AT TIME ZONE 'UTC', 'YYYY-MM-DD') END AS day,
               count(*) AS queries,
               coalesce(sum(wall_ns), 0) AS wall_ns,
               coalesce(sum(cpu_ns), 0) AS cpu_ns,
               coalesce(sum(bytes_scanned), 0) AS bytes_scanned
             FROM query_history
             WHERE ended_at >= 'epoch'::timestamptz + ($1::bigint || ' microseconds')::interval
               AND ended_at < 'epoch'::timestamptz + ($2::bigint || ' microseconds')::interval
               AND ($8::text[] IS NULL OR principal_id = ANY($8) OR actor_id = ANY($8))
             GROUP BY 1, 4, 6, 7, 9
           )
           SELECT person, person_name, person_kind, agent, agent_name, job, compute, compute_name, day,
                  queries AS "queries!",
                  wall_ns::bigint AS "wall_ns!",
                  cpu_ns::bigint AS "cpu_ns!",
                  bytes_scanned::bigint AS "bytes_scanned!",
                  (sum(queries) OVER ())::bigint AS "total_queries!",
                  (sum(wall_ns) OVER ())::bigint AS "total_wall_ns!",
                  (sum(cpu_ns) OVER ())::bigint AS "total_cpu_ns!",
                  (sum(bytes_scanned) OVER ())::bigint AS "total_bytes_scanned!"
           FROM g
           ORDER BY day, person, agent, job, compute
           LIMIT $9"#,
        from.as_microsecond(),
        to.as_microsecond(),
        grouping.person,
        grouping.agent,
        grouping.job,
        grouping.compute,
        grouping.day,
        only as Option<&[String]>,
        fetch,
    )
    .fetch_all(&mut **tx)
    .await?;
    let totals = rows
        .first()
        .map_or_else(UsageFigures::default, |r| UsageFigures {
            queries: r.total_queries,
            wall_ns: r.total_wall_ns,
            cpu_ns: r.total_cpu_ns,
            bytes_scanned: r.total_bytes_scanned,
        });
    if !grouping.any() {
        return Ok(Usage {
            totals,
            groups: Vec::new(),
            truncated: false,
        });
    }
    let truncated = rows.len() > GROUP_LIMIT;
    let groups = rows
        .into_iter()
        .take(GROUP_LIMIT)
        .map(|r| UsageGroup {
            person: r.person,
            person_name: r.person_name,
            person_kind: r.person_kind,
            agent: r.agent,
            agent_name: r.agent_name,
            job: r.job,
            compute: r.compute,
            compute_name: r.compute_name,
            day: r.day,
            figures: UsageFigures {
                queries: r.queries,
                wall_ns: r.wall_ns,
                cpu_ns: r.cpu_ns,
                bytes_scanned: r.bytes_scanned,
            },
        })
        .collect();
    Ok(Usage {
        totals,
        groups,
        truncated,
    })
}
