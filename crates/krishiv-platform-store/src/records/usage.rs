// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The workspace's usage: per group of person, agent, job, compute, team, cost tag and UTC day
//!
//! - the queries that ended in a range, with their own figures, from `query_history`; a platform row of a lost member
//!   has null usage columns and counts as one query with zero time;
//! - the running time of the hours that start in the range, from `usage_hours`, idle and not attributed time included.
//!
//! **One snapshot for the figures:** the groups and the totals come from one `SELECT` (the totals are window sums over
//! every group before the cut), so the totals stay exact when the groups are cut at [`GROUP_LIMIT`]. The notes
//! ([`Usage::other_keys`], [`Usage::is_open`]) are a statement before it with a snapshot of its own: a split in between
//! can be in the figures and not in the notes.
//!
//! **Who is read:** [`Own`] names the caller when they are no admin of the workspace: a row is theirs when they are its
//! principal or its actor (as the query routes' visibility), and they also see the time without a query of
//! the computes that their teams own. `None` reads every row of the workspace (an admin). Row security keeps the read
//! inside the transaction's workspace.
//!
//! **A query's team and tags** are those its time was charged under: of its newest row in `usage_hours`. A query without
//! one (its compute is registered, or its hour is not split yet) has none. So has a query whose only row is a correction
//! that landed in an hour of another compute, which has that compute's id: its time is in its team's and tag's group,
//! the query itself counts under none.

use std::collections::BTreeMap;

use jiff::Timestamp;
use sqlx::Row;
use sqlx::postgres::PgRow;
use sqlx::types::Json;
use uuid::Uuid;

use crate::{StoreError, TenantTx};

/// The most groups one answer holds; the rest are cut ([`Usage::truncated`]) and still counted in the totals.
pub const GROUP_LIMIT: usize = 1_000;

/// How long `usage_hours` keeps an hour, in days.
pub const HOURS_KEPT_DAYS: i64 = 35;

/// What the rows are grouped by; no field set is one total and no group.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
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
    /// By the UTC day of `ended_at`, and of the hour.
    pub day: bool,
    /// By the owner team that the time was charged to.
    pub team: bool,
    /// By the value of this cost tag key.
    pub tag: Option<String>,
}

impl Grouping {
    /// Whether any key is set.
    #[must_use]
    pub const fn any(&self) -> bool {
        self.person
            || self.agent
            || self.job
            || self.compute
            || self.day
            || self.team
            || self.tag.is_some()
    }
}

/// A caller who is no admin of the workspace.
#[derive(Debug, Clone, Copy)]
pub struct Own<'a> {
    /// Their public ids, as the records name them.
    pub ids: &'a [String],
    /// Their principal, as `team_members` names it.
    pub principal: Uuid,
}

/// What a read covers.
#[derive(Debug, Clone, Copy)]
pub struct Reach<'a> {
    /// The range's start, inclusive.
    pub from: Timestamp,
    /// The range's end, exclusive.
    pub to: Timestamp,
    /// The caller, when they see only what is theirs.
    pub own: Option<Own<'a>>,
    /// Whether the hours are read too; they are not when part of them is deleted.
    pub hours: bool,
}

/// The figures of a group or of the whole range.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsageFigures {
    /// How many queries ended in it.
    pub queries: i64,
    /// Their wall time, in nanoseconds.
    pub wall_ns: i64,
    /// Their CPU time, in nanoseconds.
    pub cpu_ns: i64,
    /// The bytes they scanned.
    pub bytes_scanned: i64,
    /// The running time, in microseconds. Below zero when a correction takes more from a group than it has.
    pub running_us: i64,
    /// The part of it that costs, times the cores of its sizes, without the sizes whose cores are not known.
    pub core_us: i64,
    /// The part of it that costs, by size.
    pub sizes: BTreeMap<String, i64>,
    /// The sizes in it whose cores are not known.
    pub unknown_sizes: Vec<String>,
}

/// What a group's keys stand for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GroupKind {
    /// Every key has a value.
    #[default]
    Value,
    /// A key has none: no job, no agent, no team, not tagged.
    Nothing,
    /// The values of the tag that are past the month's limit and count together.
    Other,
    /// Time in which no query ran, in groups by person, agent or job.
    Idle,
    /// Time of which it is not known who used it, in groups by person, agent or job.
    NotAttributed,
}

impl GroupKind {
    fn of(word: &str) -> Self {
        match word {
            "none" => Self::Nothing,
            "other" => Self::Other,
            "idle" => Self::Idle,
            "not_attributed" => Self::NotAttributed,
            _ => Self::Value,
        }
    }
}

/// One group: its keys (null when not grouped by it, or when the rows have none) and its figures.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsageGroup {
    /// What the keys stand for.
    pub kind: GroupKind,
    /// The principal's id (`usr_...`, `sp_...`).
    pub person: Option<String>,
    /// The principal's name, as the group's latest row has it.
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
    /// The owner team.
    pub team: Option<Uuid>,
    /// Its name today; null when the team is gone.
    pub team_name: Option<String>,
    /// The tag's value.
    pub tag: Option<String>,
    /// Its figures.
    pub figures: UsageFigures,
}

/// The answer: the totals of the range, its groups in key order (day, person, agent, job, compute, team, tag) and
/// whether groups past [`GROUP_LIMIT`] were cut.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Usage {
    /// The sums over every row of the range the caller may read.
    pub totals: UsageFigures,
    /// The groups; empty when [`Grouping::any`] is false.
    pub groups: Vec<UsageGroup>,
    /// Whether there were more than [`GROUP_LIMIT`] groups.
    pub truncated: bool,
    /// The running time that queries were charged for, in microseconds.
    pub attributed_us: i64,
    /// The part of it that was shared by wall time, since a query had no CPU figure.
    pub by_wall_us: i64,
    /// The cost tag keys that have values which count together, in the range's hours.
    pub other_keys: Vec<String>,
    /// Whether an hour of the range can still change.
    pub is_open: bool,
}

/// The hours `u` that the read covers: `$1` and `$2` the range, `$3` and `$4` the caller, `$5` whether hours are read.
macro_rules! hours {
    () => {
        "usage_hours u WHERE $5 \
           AND u.hour_start >= timestamptz 'epoch' + $1 * interval '1 microsecond' \
           AND u.hour_start < timestamptz 'epoch' + $2 * interval '1 microsecond' \
           AND ($3::text[] IS NULL OR u.principal_id = ANY ($3) OR u.actor_id = ANY ($3) \
                OR (u.query_id IS NULL AND u.owner_team_id IN ( \
                    SELECT t.team_id FROM active_teams_of($4) t)))"
    };
}

/// `r` has a row for each query and each hour row, `k` gives it its keys, `s` sums by key and size, `g` by key.
const USAGE: &str = concat!(
    "WITH charged AS ( \
         SELECT DISTINCT ON (compute_id, session_id, query_id) compute_id, session_id, query_id, owner_team_id, \
                cost_tags \
         FROM usage_hours \
         WHERE ($11 OR $12::text IS NOT NULL) AND query_id IS NOT NULL \
           AND hour_start >= date_trunc('hour', timestamptz 'epoch' + $1 * interval '1 microsecond', 'UTC') \
           AND (hour_start < timestamptz 'epoch' + $2 * interval '1 microsecond' OR corrects_hour_start IS NOT NULL) \
         ORDER BY compute_id, session_id, query_id, coalesce(corrects_hour_start, hour_start) DESC \
     ), r AS ( \
         SELECT q.ended_at AS at, 'query' AS attribution, q.principal_id, q.principal_name, q.principal_kind, \
                q.actor_id, q.actor_name, q.actor_kind, q.job_id, q.compute_id, q.compute_name, \
                c.owner_team_id AS team, c.cost_tags ->> $12 AS tag, 1 AS queries, coalesce(q.wall_ns, 0) AS wall_ns, \
                coalesce(q.cpu_ns, 0) AS cpu_ns, coalesce(q.bytes_scanned, 0) AS bytes_scanned, NULL AS size, \
                NULL::integer AS cores, 0::bigint AS running_us, 0::bigint AS costs_us, 0::bigint AS by_wall_us \
         FROM query_history q LEFT JOIN charged c USING (compute_id, session_id, query_id) \
         WHERE q.reported_by = 'platform' AND q.ended_at >= timestamptz 'epoch' + $1 * interval '1 microsecond' \
           AND q.ended_at < timestamptz 'epoch' + $2 * interval '1 microsecond' \
           AND ($3::text[] IS NULL OR q.principal_id = ANY ($3) OR q.actor_id = ANY ($3)) \
         UNION ALL \
         SELECT u.hour_start, u.attribution, u.principal_id, u.principal_name, u.principal_kind, u.actor_id, \
                u.actor_name, u.actor_kind, u.job_id, u.compute_id, u.compute_name, u.owner_team_id, \
                u.cost_tags ->> $12, 0, 0, 0, 0, CASE WHEN u.billable THEN u.compute_size END, u.size_cores, \
                u.quantity_us, CASE WHEN u.billable THEN u.quantity_us ELSE 0 END, u.wall_us \
         FROM ",
    hours!(),
    "), k AS ( \
         SELECT r.*, \
                CASE WHEN ($6 OR $7 OR $8) AND attribution IN ('idle', 'not_attributed') THEN attribution \
                     WHEN tag = '' THEN 'other' \
                     WHEN ($6 AND principal_id IS NULL) OR ($7 AND a.id IS NULL) OR ($8 AND job_id IS NULL) \
                       OR ($11 AND team IS NULL) OR ($12::text IS NOT NULL AND tag IS NULL) THEN 'none' \
                     ELSE 'value' END AS kind, \
                CASE WHEN $6 THEN principal_id END AS g_person, CASE WHEN $7 THEN a.id END AS g_agent, \
                a.name AS agent_name, CASE WHEN $8 THEN job_id END AS g_job, \
                CASE WHEN $9 THEN compute_id END AS g_compute, \
                CASE WHEN $10 THEN to_char(at AT TIME ZONE 'UTC', 'YYYY-MM-DD') END AS g_day, \
                CASE WHEN $11 THEN team END AS g_team, nullif(tag, '') AS g_tag \
         FROM r CROSS JOIN LATERAL ( \
             SELECT CASE WHEN actor_kind = 'agent' THEN actor_id \
                         WHEN principal_kind = 'agent' THEN principal_id END AS id, \
                    CASE WHEN actor_kind = 'agent' THEN actor_name \
                         WHEN principal_kind = 'agent' THEN principal_name END AS name) a \
     ), s AS ( \
         SELECT g_day, g_person, g_agent, g_job, g_compute, g_team, g_tag, kind, size, \
                sum(queries) AS queries, sum(wall_ns) AS wall_ns, sum(cpu_ns) AS cpu_ns, \
                sum(bytes_scanned) AS bytes_scanned, sum(running_us) AS running_us, sum(costs_us) AS costs_us, \
                coalesce(sum(costs_us::numeric * cores), 0) AS core_us, \
                coalesce(bool_or(size IS NOT NULL AND cores IS NULL), false) AS unknown, \
                sum(running_us) FILTER (WHERE attribution IN ('query', 'late_correction')) AS attributed_us, \
                sum(by_wall_us) AS by_wall_us, \
                max(at) FILTER (WHERE principal_name IS NOT NULL) AS person_at, \
                (array_agg(principal_name ORDER BY at DESC) FILTER (WHERE principal_name IS NOT NULL))[1] AS person_name, \
                max(at) FILTER (WHERE principal_kind IS NOT NULL) AS kind_at, \
                (array_agg(principal_kind ORDER BY at DESC) FILTER (WHERE principal_kind IS NOT NULL))[1] AS person_kind, \
                max(at) FILTER (WHERE agent_name IS NOT NULL) AS agent_at, \
                (array_agg(agent_name ORDER BY at DESC) FILTER (WHERE agent_name IS NOT NULL))[1] AS agent_name, \
                max(at) FILTER (WHERE compute_name IS NOT NULL) AS compute_at, \
                (array_agg(compute_name ORDER BY at DESC) FILTER (WHERE compute_name IS NOT NULL))[1] AS compute_name \
         FROM k GROUP BY 1, 2, 3, 4, 5, 6, 7, 8, 9 \
     ), g AS ( \
         SELECT g_day, g_person, g_agent, g_job, g_compute, g_team, g_tag, kind, \
                sum(queries) AS queries, sum(wall_ns) AS wall_ns, sum(cpu_ns) AS cpu_ns, \
                sum(bytes_scanned) AS bytes_scanned, sum(running_us) AS running_us, sum(core_us) AS core_us, \
                sum(attributed_us) AS attributed_us, sum(by_wall_us) AS by_wall_us, \
                coalesce(jsonb_object_agg(size, costs_us::bigint) FILTER (WHERE size IS NOT NULL), '{}') AS sizes, \
                coalesce(array_agg(size ORDER BY size) FILTER (WHERE unknown), '{}') AS unknown_sizes, \
                (array_agg(person_name ORDER BY person_at DESC NULLS LAST))[1] AS person_name, \
                (array_agg(person_kind ORDER BY kind_at DESC NULLS LAST))[1] AS person_kind, \
                (array_agg(agent_name ORDER BY agent_at DESC NULLS LAST))[1] AS agent_name, \
                (array_agg(compute_name ORDER BY compute_at DESC NULLS LAST))[1] AS compute_name \
         FROM s GROUP BY 1, 2, 3, 4, 5, 6, 7, 8 \
     ) \
     SELECT g_day, g_person, g_agent, g_job, g_compute, g_team, g_tag, kind, \
            CASE WHEN $6 THEN person_name END AS person_name, CASE WHEN $6 THEN person_kind END AS person_kind, \
            CASE WHEN $7 THEN agent_name END AS agent_name, CASE WHEN $9 THEN compute_name END AS compute_name, \
            (SELECT p.name FROM principals p WHERE p.id = g_team AND p.kind = 'team') AS team_name, \
            queries::bigint AS queries, wall_ns::bigint AS wall_ns, cpu_ns::bigint AS cpu_ns, \
            bytes_scanned::bigint AS bytes_scanned, running_us::bigint AS running_us, core_us::bigint AS core_us, \
            sizes, unknown_sizes, \
            (sum(queries) OVER ())::bigint AS total_queries, (sum(wall_ns) OVER ())::bigint AS total_wall_ns, \
            (sum(cpu_ns) OVER ())::bigint AS total_cpu_ns, \
            (sum(bytes_scanned) OVER ())::bigint AS total_bytes_scanned, \
            (sum(running_us) OVER ())::bigint AS total_running_us, (sum(core_us) OVER ())::bigint AS total_core_us, \
            coalesce(sum(attributed_us) OVER (), 0)::bigint AS attributed_us, \
            (sum(by_wall_us) OVER ())::bigint AS by_wall_us, \
            (SELECT coalesce(jsonb_object_agg(size, us), '{}') FROM ( \
                 SELECT size, sum(costs_us)::bigint AS us FROM s WHERE size IS NOT NULL GROUP BY size) t) AS total_sizes, \
            (SELECT coalesce(array_agg(DISTINCT size ORDER BY size), '{}') FROM s WHERE unknown) AS total_unknown_sizes \
     FROM g \
     ORDER BY g_day, g_person, g_agent, g_job, g_compute, g_team, g_tag, kind \
     LIMIT $13"
);

/// The tag keys with values that count together (an empty value, [`crate::cost_tag_values::OTHER`]), and whether an
/// hour of the range is provisional.
const NOTES: &str = concat!(
    "SELECT (SELECT coalesce(array_agg(DISTINCT t.key ORDER BY t.key), '{}') \
             FROM (SELECT u.cost_tags FROM ",
    hours!(),
    ") h CROSS JOIN LATERAL jsonb_each_text(h.cost_tags) t WHERE t.value = '') AS other_keys, \
            EXISTS (SELECT 1 FROM usage_hour_state s WHERE $5 AND s.state = 'provisional' \
                    AND s.hour_start >= timestamptz 'epoch' + $1 * interval '1 microsecond' \
                    AND s.hour_start < timestamptz 'epoch' + $2 * interval '1 microsecond') AS is_open"
);

fn figures_of(row: &PgRow, total: bool) -> Result<UsageFigures, sqlx::Error> {
    let name = |column: &str| {
        if total {
            format!("total_{column}")
        } else {
            column.to_owned()
        }
    };
    let number = |column: &str| row.try_get::<i64, _>(name(column).as_str());
    Ok(UsageFigures {
        queries: number("queries")?,
        wall_ns: number("wall_ns")?,
        cpu_ns: number("cpu_ns")?,
        bytes_scanned: number("bytes_scanned")?,
        running_us: number("running_us")?,
        core_us: number("core_us")?,
        sizes: row.try_get::<Json<_>, _>(name("sizes").as_str())?.0,
        unknown_sizes: row.try_get(name("unknown_sizes").as_str())?,
    })
}

fn group_of(row: &PgRow) -> Result<UsageGroup, sqlx::Error> {
    Ok(UsageGroup {
        kind: GroupKind::of(row.try_get("kind")?),
        person: row.try_get("g_person")?,
        person_name: row.try_get("person_name")?,
        person_kind: row.try_get("person_kind")?,
        agent: row.try_get("g_agent")?,
        agent_name: row.try_get("agent_name")?,
        job: row.try_get("g_job")?,
        compute: row.try_get("g_compute")?,
        compute_name: row.try_get("compute_name")?,
        day: row.try_get("g_day")?,
        team: row.try_get("g_team")?,
        team_name: row.try_get("team_name")?,
        tag: row.try_get("g_tag")?,
        figures: figures_of(row, false)?,
    })
}

/// The usage of the transaction's workspace in `reach`, grouped by `grouping`.
///
/// # Errors
/// A database refusal (a sum past `i64` included).
pub async fn usage(
    tx: &mut TenantTx,
    reach: Reach<'_>,
    grouping: &Grouping,
) -> Result<Usage, StoreError> {
    // One more than the limit, to see whether there are more.
    let fetch = i64::try_from(GROUP_LIMIT + 1).unwrap_or(i64::MAX);
    let ids = reach.own.map(|own| own.ids);
    let principal = reach.own.map(|own| own.principal);
    let (from, to) = (reach.from.as_microsecond(), reach.to.as_microsecond());
    let notes = sqlx::query(NOTES)
        .bind(from)
        .bind(to)
        .bind(ids)
        .bind(principal)
        .bind(reach.hours)
        .fetch_one(&mut **tx)
        .await?;
    let notes = Usage {
        other_keys: notes.try_get("other_keys")?,
        is_open: notes.try_get("is_open")?,
        ..Usage::default()
    };
    let rows = sqlx::query(USAGE)
        .bind(from)
        .bind(to)
        .bind(ids)
        .bind(principal)
        .bind(reach.hours)
        .bind(grouping.person)
        .bind(grouping.agent)
        .bind(grouping.job)
        .bind(grouping.compute)
        .bind(grouping.day)
        .bind(grouping.team)
        .bind(grouping.tag.as_deref())
        .bind(fetch)
        .fetch_all(&mut **tx)
        .await?;
    let Some(first) = rows.first() else {
        return Ok(notes);
    };
    let groups = if grouping.any() {
        rows.iter()
            .take(GROUP_LIMIT)
            .map(group_of)
            .collect::<Result<_, _>>()?
    } else {
        Vec::new()
    };
    Ok(Usage {
        totals: figures_of(first, true)?,
        truncated: grouping.any() && rows.len() > GROUP_LIMIT,
        groups,
        attributed_us: first.try_get("attributed_us")?,
        by_wall_us: first.try_get("by_wall_us")?,
        ..notes
    })
}

/// What the runs `$1` (uuids) with the public ids `$2` were charged, by run and size. A job compute is its run's whole:
/// idle and unattributed time too. On any other compute a run has the time of its queries.
///
/// A late correction is a pair on whichever compute it lands, the query's time and as much less unattributed time, so on
/// a job compute it adds nothing to the whole. The query's row counts for its run unless the query ran on the run's own
/// compute (`corrects_compute_id`), whose hours hold the time already. A correction that does not name that compute was
/// written before the column was, and is left out: a cost is never counted twice.
const RUN_SIZES: &str = "\
    WITH r AS (SELECT * FROM unnest($1::uuid[], $2::text[]) AS r (run, public)) \
    SELECT x.run, x.compute_size, sum(x.quantity_us)::bigint AS us FROM ( \
        SELECT r.run, u.compute_size, u.quantity_us FROM r \
            JOIN computes c ON c.job_run_id = r.run \
            JOIN usage_hours u ON u.compute_id = c.id::text \
            WHERE u.billable \
        UNION ALL \
        SELECT r.run, u.compute_size, u.quantity_us FROM r \
            JOIN usage_hours u ON u.job_run_id = r.public \
            WHERE u.billable \
              AND (u.attribution <> 'late_correction' OR u.corrects_compute_id IS NOT NULL) \
              AND NOT EXISTS (SELECT 1 FROM computes c WHERE c.job_run_id = r.run \
                  AND c.id::text = coalesce(u.corrects_compute_id, u.compute_id))) x \
    GROUP BY x.run, x.compute_size HAVING sum(x.quantity_us) <> 0";

/// The billable running time of each of the job runs `runs` (its uuid and its public id), in microseconds by compute
/// size. A run that nothing was charged to is absent.
///
/// # Errors
/// A database refusal.
pub async fn run_sizes(
    tx: &mut TenantTx,
    runs: &[(Uuid, String)],
) -> Result<BTreeMap<Uuid, BTreeMap<String, i64>>, StoreError> {
    let (ids, public): (Vec<Uuid>, Vec<String>) = runs.iter().cloned().unzip();
    let rows: Vec<(Uuid, String, i64)> = sqlx::query_as(RUN_SIZES)
        .bind(ids)
        .bind(public)
        .fetch_all(&mut **tx)
        .await?;
    let mut sizes: BTreeMap<Uuid, BTreeMap<String, i64>> = BTreeMap::new();
    for (run, size, us) in rows {
        sizes.entry(run).or_default().insert(size, us);
    }
    Ok(sizes)
}

/// The computes the workspace registered and does not run, by name: id and name. Nobody measures their running time.
///
/// # Errors
/// A database refusal.
pub async fn not_metered(tx: &mut TenantTx) -> Result<Vec<(Uuid, String)>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT id, name FROM computes WHERE backend = 'registered' AND deleted_at IS NULL ORDER BY name_key, id",
    )
    .fetch_all(&mut **tx)
    .await?)
}

/// What the engine of one registered compute reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reported {
    /// The compute.
    pub id: Uuid,
    /// Its name.
    pub name: String,
    /// The queries it reported.
    pub queries: i64,
    /// Their CPU time in nanoseconds, no more than `i64::MAX`; `None` when none of them has one.
    pub cpu_ns: Option<i64>,
}

/// What the registered computes reported of the queries that ended from `from` until before `to`, by name. The platform
/// did not check it, so no figure of [`usage`] has it.
///
/// # Errors
/// A database refusal.
pub async fn reported(
    tx: &mut TenantTx,
    from: Timestamp,
    to: Timestamp,
) -> Result<Vec<Reported>, StoreError> {
    let rows: Vec<(Uuid, String, i64, Option<i64>)> = sqlx::query_as(
        "SELECT c.id, c.name, q.queries, q.cpu_ns \
         FROM (SELECT compute_id, count(*) AS queries, CASE WHEN sum(cpu_ns) IS NOT NULL THEN least(sum(cpu_ns), 9223372036854775807)::bigint END \
                 AS cpu_ns FROM query_history \
               WHERE reported_by = 'compute' AND ended_at >= timestamptz 'epoch' + $1 * interval '1 microsecond' \
                 AND ended_at < timestamptz 'epoch' + $2 * interval '1 microsecond' \
               GROUP BY compute_id) q \
         JOIN computes c ON c.id::text = q.compute_id \
         ORDER BY c.name_key, c.id",
    )
    .bind(from.as_microsecond())
    .bind(to.as_microsecond())
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, name, queries, cpu_ns)| Reported {
            id,
            name,
            queries,
            cpu_ns,
        })
        .collect())
}
