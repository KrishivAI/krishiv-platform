// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The workspace's usage: `GET /api/v1/w/{ws}/usage?group_by=&from=&to=`, the Usage page's totals and its tables.
//!
//! **Two sources** ([`krishiv_platform_store::records::usage`]): the queries that ended in the range, with their own
//! figures, and the running time of the computes in the hours that start in it. The hours are kept
//! [`HOURS_KEPT_DAYS`] days. A range that starts earlier has `basis: "queries"` and no figure of hours: a part of them
//! would look like the whole.
//!
//! **Who sees what:** an admin of the workspace (`manage` on it, asked of the [`HoldsCheck`]: a question, never a
//! recorded decision) sees everything; any other member only the queries they ran or acted in, and the idle and not
//! attributed time of the computes their teams own. The answer's `scope` says which (`workspace` or `own`).
//!
//! **Cost** is worked out at read time from the operator's rates of today (the private `cost` module).
//!
//! **Parameters:** `group_by` is a comma list of `person`, `agent`, `job`, `compute`, `day`, `team` and one `tag:<key>`
//! (none: totals only); `from` and `to` are RFC 3339 times, `[from, to)`, by default the 30 days before now; the
//! range is at most [`MAX_RANGE_DAYS`] days. An admin's read of a whole year scans every daily partition of
//! `query_history` in it, and costs one request point like every read ([`crate::limits`]).

mod cost;

use krishiv_platform_types::Currency;
use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Extension;
use axum::extract::Path;
use jiff::{RoundMode, SignedDuration, Timestamp, TimestampRound, Unit};
use krishiv_platform_store::Store;
use krishiv_platform_store::clock::Clock;
use krishiv_platform_store::cost_tags::is_key;
use krishiv_platform_store::records::usage::{
    self, GroupKind, Grouping, HOURS_KEPT_DAYS, Own, Reach, UsageFigures, UsageGroup,
};
use krishiv_platform_types::{
    ApiError, ComputeId, ErrorCode, FieldProblem, PersonId, PlatformId, ServicePrincipalId, TeamId,
    WorkspaceId,
};
use serde::{Deserialize, Serialize, Serializer};
use uuid::Uuid;

use crate::access::HoldsCheck;
use crate::caller::Caller;
use crate::db::store_error;
use crate::extract::{ApiJson, ApiQuery};
use crate::openapi::{Answer, Doc, schema};
use crate::respond::HttpError;
use crate::route::{Audit, Credential, Method, RouteEntry, TextParam};
use crate::router::{ApiRouter, MountError};

pub use krishiv_platform_store::records::usage::GROUP_LIMIT;

/// The default range: the days before `to`.
pub const DEFAULT_RANGE_DAYS: i64 = 30;

/// The longest range one call reads.
pub const MAX_RANGE_DAYS: i64 = 366;

/// No hour is final sooner after its end.
const FINAL_AFTER: SignedDuration = SignedDuration::from_hours(2);

/// `GET /api/v1/w/{ws}/usage`.
pub static GET_USAGE: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/usage",
    Credential::Needs {
        verb: "use",
        resource_kind: "workspace",
    },
    Audit::ReadNotRecorded,
)
.phase(1)
.text_query(USAGE_PARAMS)
.doc(Doc {
    operation_id: "get_usage",
    summary: "The workspace's usage in a range: its queries, compute-hours, core-hours and cost, in total \
              and by person, agent, job, compute, day, team or a cost tag.",
    request: None,
    answers: &[Answer::json(
        200,
        "The usage the caller may see.",
        schema::<UsageBody>,
    )],
});

/// `GET_USAGE`'s query parameters, as the documents write them (all three optional).
const USAGE_PARAMS: &[TextParam] = &[
    TextParam {
        name: "group_by",
        description: "A comma list of `person`, `agent`, `job`, `compute`, `day`, `team` and one `tag:<key>` of a cost \
                      tag: the groups the answer holds besides the totals; absent, totals only. `team` and \
                      `tag:<key>` need a range that starts in the last 35 days.",
        values: &[],
        format: None,
    },
    TextParam {
        name: "from",
        description: "The range's start (RFC 3339, inclusive); absent, 30 days before `to`. At most 366 days \
                      before `to`.",
        values: &[],
        format: Some("date-time"),
    },
    TextParam {
        name: "to",
        description: "The range's end (RFC 3339, exclusive); absent, now.",
        values: &[],
        format: Some("date-time"),
    },
];

/// The usage resource's entries, which every public table includes.
#[must_use]
pub fn usage_entries() -> Vec<&'static RouteEntry> {
    vec![&GET_USAGE]
}

/// What the running time `sizes` (microseconds by compute size) costs at `rates`, rounded down as [`GET_USAGE`] rounds
/// it; `None` without a rate for each size that ran.
#[must_use]
pub fn cost_of(rates: &BTreeMap<String, u64>, sizes: &BTreeMap<String, i64>) -> Option<i64> {
    cost::price(rates, sizes, std::iter::empty()).total
}

/// The query parameters.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UsageQuery {
    /// Comma list of `person`, `agent`, `job`, `compute`, `day`, `team`, `tag:<key>`.
    #[serde(default)]
    pub group_by: Option<String>,
    /// RFC 3339; by default `to` less [`DEFAULT_RANGE_DAYS`] days.
    #[serde(default)]
    pub from: Option<String>,
    /// RFC 3339, exclusive; by default now.
    #[serde(default)]
    pub to: Option<String>,
}

/// What the figures are counted from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum UsageBasis {
    /// The queries only: the range starts before the oldest hour that is kept.
    Queries,
    /// The queries, and the computes' running time by the hour.
    Hours,
}

/// Whose queries the answer holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum UsageScope {
    /// Every query of the workspace (an admin).
    Workspace,
    /// The caller's own queries.
    Own,
}

/// How idle time is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum IdleBasis {
    /// From the queries' records: time that was read to its end and in which no query ran.
    Inferred,
}

/// What a group's keys stand for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Every key has a value.
    Value,
    /// A key has none: no job, no agent, no team, not tagged.
    None,
    /// The values of the tag that are past the month's limit and count together.
    Other,
    /// Time in which no query ran; in groups by person, agent or job.
    Idle,
    /// Time of which it is not known who used it; in groups by person, agent or job.
    NotAttributed,
}

impl From<GroupKind> for Kind {
    fn from(kind: GroupKind) -> Self {
        match kind {
            GroupKind::Value => Self::Value,
            GroupKind::Nothing => Self::None,
            GroupKind::Other => Self::Other,
            GroupKind::Idle => Self::Idle,
            GroupKind::NotAttributed => Self::NotAttributed,
        }
    }
}

/// The figures of a group or of the range.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, utoipa::ToSchema)]
pub struct Figures {
    /// The queries that ended.
    pub queries: i64,
    /// Their wall time, in nanoseconds.
    pub wall_ns: i64,
    /// Their CPU time, in nanoseconds.
    pub cpu_ns: i64,
    /// The bytes they scanned.
    pub bytes_scanned: i64,
    /// The computes' running time, in hours, also the part that costs nothing. Null when `basis` is `queries`. Below
    /// zero when a correction takes more from a group than the range has of it.
    #[schema(value_type = Option<f64>)]
    pub compute_hours: Option<f64>,
    /// The running time that costs, times the cores of each size. Null also when the cores of one of its sizes are not
    /// known (`cores_missing_sizes`).
    #[schema(value_type = Option<f64>)]
    pub core_hours: Option<f64>,
    /// Its cost at today's rates, in the smallest unit of the operator's currency. Null also when a size that ran in
    /// the range has no rate (`cost_missing_sizes`).
    #[schema(value_type = Option<i64>)]
    pub cost: Option<i64>,
}

#[expect(
    clippy::cast_precision_loss,
    reason = "a figure for people; a year of a thousand computes is exact to the microsecond"
)]
fn hours_of(us: i64) -> f64 {
    us as f64 / 3_600_000_000.0
}

impl Figures {
    fn of(f: &UsageFigures, basis: UsageBasis, cost: Option<i64>) -> Self {
        let hours = basis == UsageBasis::Hours;
        Self {
            queries: f.queries,
            wall_ns: f.wall_ns,
            cpu_ns: f.cpu_ns,
            bytes_scanned: f.bytes_scanned,
            compute_hours: hours.then(|| hours_of(f.running_us)),
            core_hours: (hours && f.unknown_sizes.is_empty()).then(|| hours_of(f.core_us)),
            cost: cost.filter(|_| hours),
        }
    }
}

/// One group: a key is null when the answer is not grouped by it or the group has none; `kind` says why.
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
pub struct Group {
    /// What the keys stand for.
    pub kind: Kind,
    /// The principal's id (`usr_...`, `sp_...`).
    pub person: Option<String>,
    /// The principal's name.
    pub person_name: Option<String>,
    /// The principal's kind (`person`, `service`, `agent`).
    pub person_kind: Option<String>,
    /// The agent's id: the actor when it is an agent, else the principal when it is one.
    pub agent: Option<String>,
    /// The agent's name.
    pub agent_name: Option<String>,
    /// The job's id.
    pub job: Option<String>,
    /// The compute (`cmp_...`).
    pub compute: Option<String>,
    /// The compute's name.
    pub compute_name: Option<String>,
    /// The UTC day of the queries' end and of the hours, `YYYY-MM-DD`.
    pub day: Option<String>,
    /// The id of the team that owns the compute or job (`team_...`).
    pub team: Option<String>,
    /// The team's name; null also when the team is gone.
    pub team_name: Option<String>,
    /// The value of the cost tag.
    pub tag: Option<String>,
    /// Its figures.
    #[serde(flatten)]
    pub figures: Figures,
}

impl Group {
    fn of(g: UsageGroup, basis: UsageBasis, cost: Option<i64>) -> Self {
        Self {
            kind: g.kind.into(),
            figures: Figures::of(&g.figures, basis, cost),
            person: g.person,
            person_name: g.person_name,
            person_kind: g.person_kind,
            agent: g.agent,
            agent_name: g.agent_name,
            job: g.job,
            compute: g.compute.map(public_compute),
            compute_name: g.compute_name,
            day: g.day,
            team: g.team.map(|id| TeamId::from_uuid(id).to_string()),
            team_name: g.team_name,
            tag: g.tag,
        }
    }
}

/// The history stores a compute's id as its UUID, every other answer writes `cmp_...`. Other text stays as it is.
fn public_compute(id: String) -> String {
    Uuid::try_parse(&id).map_or(id, |id| ComputeId::from_uuid(id).to_string())
}

/// The kinds of task whose queries carry their job: the platform writes the job on an SQL task's statements.
const METERED_TASK_KINDS: &[&str] = &["sql"];

/// Which work has its job on its time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct JobAttribution {
    /// The kinds of task whose queries carry their job. The time of every other kind counts under no job.
    pub task_kinds: Vec<String>,
}

/// A compute whose running time nobody measures.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct NotMetered {
    /// The compute (`cmp_...`).
    pub id: String,
    /// Its name.
    pub name: String,
}

/// What the engine of a registered compute reported of its own queries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct ReportedByCompute {
    /// The compute (`cmp_...`).
    pub id: String,
    /// Its name.
    pub name: String,
    /// The queries it reported that ended in the range.
    pub queries: i64,
    /// Their CPU time in nanoseconds, as reported. Null when no query has one.
    #[schema(value_type = Option<i64>)]
    pub cpu_ns: Option<i64>,
}

/// The answer of `GET /api/v1/w/{ws}/usage`.
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
pub struct UsageBody {
    /// The workspace (`ws_...`).
    pub workspace_id: String,
    /// The range's start (RFC 3339), inclusive.
    #[serde(serialize_with = "rfc3339")]
    #[schema(value_type = String, format = DateTime)]
    pub from: Timestamp,
    /// The range's end (RFC 3339), exclusive.
    #[serde(serialize_with = "rfc3339")]
    #[schema(value_type = String, format = DateTime)]
    pub to: Timestamp,
    /// The group keys, in the page's order (`day`, `person`, `agent`, `job`, `compute`, `team`, `tag:<key>`).
    pub group_by: Vec<String>,
    /// What the figures count.
    pub basis: UsageBasis,
    /// Whose queries are counted.
    pub scope: UsageScope,
    /// Compute-hours of the range, as in `totals`.
    #[schema(value_type = Option<f64>)]
    pub compute_hours: Option<f64>,
    /// Core-hours of the range, as in `totals`.
    #[schema(value_type = Option<f64>)]
    pub core_hours: Option<f64>,
    /// Cost of the range, as in `totals`. The groups' costs add up to it, those that were left out included.
    #[schema(value_type = Option<i64>)]
    pub cost: Option<i64>,
    /// What `cost` is in, as three capital letters; null when the operator set no currency.
    #[schema(value_type = Option<String>)]
    pub currency: Option<Currency>,
    /// Whether no hour of the range changes any more. A late record is then counted in a later hour.
    pub is_final: bool,
    /// How idle time is known.
    pub idle_basis: IdleBasis,
    /// The part of the queries' time, from 0 to 1, that was shared by wall time, since a query had no CPU figure. Null
    /// without such time.
    #[schema(value_type = Option<f64>)]
    pub wall_share: Option<f64>,
    /// Which work has its job on its time.
    pub job_attribution: JobAttribution,
    /// The cost tag keys with more values in a month than count by name; the rest is in the group of kind `other`.
    pub other_keys: Vec<String>,
    /// The registered computes, whose running time is in no figure; empty for a caller who is no admin.
    pub not_metered_computes: Vec<NotMetered>,
    /// What registered computes reported of their queries in the range. The platform did not check it: no other figure,
    /// total, cost or budget has it. Empty for a caller who is no admin.
    pub reported_by_computes: Vec<ReportedByCompute>,
    /// The sizes whose cores are not known, since no list has them.
    pub cores_missing_sizes: Vec<String>,
    /// The sizes that ran and have no rate.
    pub cost_missing_sizes: Vec<String>,
    /// The sums over everything in the range the caller may see, cut groups included.
    pub totals: Figures,
    /// The groups, by day, person, agent, job, compute, team then tag; empty with no `group_by`.
    pub groups: Vec<Group>,
    /// Whether groups past [`GROUP_LIMIT`] were left out (the totals still count them).
    pub truncated: bool,
}

fn rfc3339<S: Serializer>(at: &Timestamp, s: S) -> Result<S::Ok, S::Error> {
    s.collect_str(at)
}

fn bad(field: &str, problem: impl Into<String>) -> ApiError {
    ApiError::invalid_fields(
        "A field of the request is not accepted; `details` says which.",
        vec![FieldProblem {
            field: field.to_owned(),
            problem: problem.into(),
        }],
    )
}

/// The keys of `group_by`, and their names in the answer's order.
fn grouping_of(text: Option<&str>) -> Result<(Grouping, Vec<String>), ApiError> {
    let mut g = Grouping::default();
    for key in text.unwrap_or("").split(',').map(str::trim) {
        match key {
            "" => {}
            "person" => g.person = true,
            "agent" => g.agent = true,
            "job" => g.job = true,
            "compute" => g.compute = true,
            "day" => g.day = true,
            "team" => g.team = true,
            other if other.strip_prefix("tag:").is_some_and(is_key) => {
                let key = other["tag:".len()..].to_owned();
                if g.tag.as_ref().is_some_and(|tag| *tag != key) {
                    return Err(bad("group_by", "takes one `tag:<key>`"));
                }
                g.tag = Some(key);
            }
            other => {
                return Err(bad(
                    "group_by",
                    format!(
                        "`{other}` is not one of person, agent, job, compute, day, team, tag:<key>"
                    ),
                ));
            }
        }
    }
    let mut names: Vec<String> = [
        (g.day, "day"),
        (g.person, "person"),
        (g.agent, "agent"),
        (g.job, "job"),
        (g.compute, "compute"),
        (g.team, "team"),
    ]
    .into_iter()
    .filter(|(on, _)| *on)
    .map(|(_, name)| name.to_owned())
    .collect();
    names.extend(g.tag.iter().map(|key| format!("tag:{key}")));
    Ok((g, names))
}

/// A bound of the range, up to the next whole microsecond. The store holds whole microseconds and cuts the rest of
/// a bound off, which would count a record just before `from` and leave out one just before `to`.
fn time_of(field: &str, text: &str) -> Result<Timestamp, ApiError> {
    text.parse::<Timestamp>()
        .and_then(micro_up)
        .map_err(|_| bad(field, "is not an RFC 3339 time with an offset"))
}

/// `t` up to the next whole microsecond (unchanged when it is one).
fn micro_up(t: Timestamp) -> Result<Timestamp, jiff::Error> {
    t.round(
        TimestampRound::new()
            .smallest(Unit::Microsecond)
            .mode(RoundMode::Ceil),
    )
}

/// `[from, to)`: the defaults, and the refusals of an empty, reversed or too long range.
fn range_of(query: &UsageQuery, now: Timestamp) -> Result<(Timestamp, Timestamp), ApiError> {
    // Rounded like a given bound, so the defaults are not cut off by the store either.
    let now = micro_up(now).map_err(|_| bad("to", "is too late"))?;
    let to = query
        .to
        .as_deref()
        .map(|t| time_of("to", t))
        .transpose()?
        .unwrap_or(now);
    let from = match query.from.as_deref() {
        Some(f) => time_of("from", f)?,
        None => to
            .checked_sub(SignedDuration::from_hours(DEFAULT_RANGE_DAYS * 24))
            .map_err(|_| bad("to", "is too early"))?,
    };
    if from >= to {
        return Err(bad("from", "must be before `to`"));
    }
    if to.duration_since(from) > SignedDuration::from_hours(MAX_RANGE_DAYS * 24) {
        return Err(bad(
            "from",
            format!("is at most {MAX_RANGE_DAYS} days before `to`"),
        ));
    }
    Ok((from, to))
}

/// The usage resource: the store, the clock and the question that says who is an admin of the workspace.
#[derive(Clone)]
pub struct Usage {
    store: Store,
    clock: Arc<dyn Clock>,
    admin: Arc<dyn HoldsCheck>,
    rates: Arc<BTreeMap<String, u64>>,
    currency: Option<Currency>,
}

impl std::fmt::Debug for Usage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Usage").finish_non_exhaustive()
    }
}

impl Usage {
    /// Over `store`; `admin` is asked whether the caller holds `manage` on the workspace (not recorded).
    #[must_use]
    pub fn new(store: Store, clock: Arc<dyn Clock>, admin: Arc<dyn HoldsCheck>) -> Self {
        Self {
            store,
            clock,
            admin,
            rates: Arc::default(),
            currency: None,
        }
    }

    /// With the operator's cost of an hour of each size, in the smallest unit of their currency; a size without one is
    /// left out.
    #[must_use]
    pub fn rates(mut self, rates: BTreeMap<String, u64>) -> Self {
        self.rates = Arc::new(rates);
        self
    }

    /// With the currency those costs are in, which the answer names.
    #[must_use]
    pub fn currency(mut self, currency: Option<Currency>) -> Self {
        self.currency = currency;
        self
    }

    /// Whether `caller` administers the workspace `ws` (`ws_text` as the path has it); an error (the question
    /// could not be answered) is the answer.
    async fn is_admin(&self, caller: &Caller, ws_text: &str) -> Result<bool, ApiError> {
        let params = [("ws".to_owned(), ws_text.to_owned())];
        self.admin
            .holds(caller, "manage", "workspace", &params)
            .await
    }

    /// The usage `caller` may see in the workspace `ws` (`ws_text` as the path has it).
    ///
    /// # Errors
    /// `400 invalid_request` for a bad parameter; `500` when the store refuses.
    pub async fn read(
        &self,
        caller: &Caller,
        ws: WorkspaceId,
        ws_text: &str,
        query: &UsageQuery,
    ) -> Result<UsageBody, ApiError> {
        let (grouping, group_by) = grouping_of(query.group_by.as_deref())?;
        let now = self.clock.now();
        let (from, to) = range_of(query, now)?;
        let oldest = now
            .checked_sub(SignedDuration::from_hours(HOURS_KEPT_DAYS * 24))
            .map_err(|_| bad("from", "is too early"))?;
        let basis = if from >= oldest {
            UsageBasis::Hours
        } else {
            UsageBasis::Queries
        };
        if basis == UsageBasis::Queries && (grouping.team || grouping.tag.is_some()) {
            return Err(bad(
                "from",
                format!("is at most {HOURS_KEPT_DAYS} days ago for groups by team or tag"),
            ));
        }
        let admin = self.is_admin(caller, ws_text).await?;
        // A principal's public id is `usr_...` for a person and `sp_...` for a service principal (an agent's
        // principal too); the caller's uuid is one of them.
        let ids = [
            PersonId::from_uuid(caller.principal_id).to_string(),
            ServicePrincipalId::from_uuid(caller.principal_id).to_string(),
        ];
        let reach = Reach {
            from,
            to,
            own: (!admin).then_some(Own {
                ids: &ids,
                principal: caller.principal_id,
            }),
            hours: basis == UsageBasis::Hours,
        };
        let mut tx = self
            .store
            .workspace(caller.org_id, ws.as_uuid())
            .await
            .map_err(store_error)?;
        let read = usage::usage(&mut tx, reach, &grouping)
            .await
            .map_err(store_error)?;
        let (not_metered, reported) = if admin {
            (
                usage::not_metered(&mut tx).await.map_err(store_error)?,
                usage::reported(&mut tx, from, to)
                    .await
                    .map_err(store_error)?,
            )
        } else {
            (Vec::new(), Vec::new())
        };
        tx.rollback().await.map_err(store_error)?;
        let priced = cost::price(
            &self.rates,
            &read.totals.sizes,
            read.groups.iter().map(|g| &g.figures.sizes),
        );
        let totals = Figures::of(&read.totals, basis, priced.total);
        let ended = to.duration_since(now) <= -FINAL_AFTER;
        Ok(UsageBody {
            workspace_id: ws.to_string(),
            from,
            to,
            group_by,
            basis,
            scope: if admin {
                UsageScope::Workspace
            } else {
                UsageScope::Own
            },
            compute_hours: totals.compute_hours,
            core_hours: totals.core_hours,
            cost: totals.cost,
            currency: self.currency,
            is_final: ended && !read.is_open,
            idle_basis: IdleBasis::Inferred,
            wall_share: (read.attributed_us > 0)
                .then(|| hours_of(read.by_wall_us) / hours_of(read.attributed_us)),
            job_attribution: JobAttribution {
                task_kinds: METERED_TASK_KINDS.iter().map(|&k| k.to_owned()).collect(),
            },
            other_keys: read.other_keys,
            not_metered_computes: not_metered
                .into_iter()
                .map(|(id, name)| NotMetered {
                    id: ComputeId::from_uuid(id).to_string(),
                    name,
                })
                .collect(),
            reported_by_computes: reported
                .into_iter()
                .map(|r| ReportedByCompute {
                    id: ComputeId::from_uuid(r.id).to_string(),
                    name: r.name,
                    queries: r.queries,
                    cpu_ns: r.cpu_ns,
                })
                .collect(),
            cores_missing_sizes: read.totals.unknown_sizes,
            cost_missing_sizes: priced.missing,
            totals,
            groups: read
                .groups
                .into_iter()
                .zip(priced.groups)
                .map(|(group, cost)| Group::of(group, basis, cost))
                .collect(),
            truncated: read.truncated,
        })
    }
}

fn workspace_of(text: &str) -> Result<WorkspaceId, ApiError> {
    text.parse::<WorkspaceId>()
        .map_err(|_| ApiError::not_found().with_cause(crate::not_a_workspace_id(text)))
}

fn signed_in(caller: Option<Extension<Caller>>) -> Result<Caller, ApiError> {
    caller
        .map(|Extension(c)| c)
        .ok_or_else(|| ApiError::new(ErrorCode::Unauthenticated, "Sign in to continue."))
}

/// Mounts [`GET_USAGE`] on `router`, answered from `usage`. The router needs the access check
/// ([`ApiRouter::access`]).
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`]; [`MountError::NoAccessCheck`] without the access check.
pub fn mount_usage<S>(router: ApiRouter<S>, usage: &Usage) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let usage = usage.clone();
    router.mount(
        &GET_USAGE,
        move |caller: Option<Extension<Caller>>,
              Path(ws): Path<String>,
              ApiQuery(query): ApiQuery<UsageQuery>| async move {
            let caller = signed_in(caller).map_err(HttpError)?;
            let id = workspace_of(&ws).map_err(HttpError)?;
            usage
                .read(&caller, id, &ws, &query)
                .await
                .map(ApiJson)
                .map_err(HttpError)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_usage_operation_documents_its_three_parameters() -> Result<(), String> {
        let table = crate::RouteTable::new(usage_entries()).map_err(|p| format!("{p:?}"))?;
        let doc = crate::openapi::document(&table, crate::openapi::Surface::Public)
            .map_err(|p| format!("{p:?}"))?;
        let parameters = doc["paths"]["/api/v1/w/{ws}/usage"]["get"]["parameters"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let names: Vec<&str> = parameters
            .iter()
            .filter_map(|p| p["name"].as_str())
            .collect();
        assert_eq!(names, ["ws", "group_by", "from", "to"]);
        for name in ["from", "to"] {
            let param = parameters
                .iter()
                .find(|p| p["name"] == name)
                .cloned()
                .unwrap_or_default();
            assert_eq!(param["schema"]["format"], "date-time", "{name}");
            assert_eq!(param["required"], false, "{name}");
        }
        let group_by = parameters
            .iter()
            .find(|p| p["name"] == "group_by")
            .cloned()
            .unwrap_or_default();
        assert!(group_by["schema"].get("enum").is_none(), "{group_by}");
        Ok(())
    }

    #[test]
    fn a_compute_of_the_history_has_the_id_of_the_computes_list() {
        let id = Uuid::from_u128(7);
        let public = ComputeId::from_uuid(id).to_string();
        assert!(public.starts_with("cmp_"));
        assert_eq!(public_compute(id.to_string()), public);
        for kept in [public.as_str(), "c1", ""] {
            assert_eq!(public_compute(kept.to_owned()), kept);
        }
    }

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap_or(Timestamp::UNIX_EPOCH)
    }

    fn q(group_by: Option<&str>, from: Option<&str>, to: Option<&str>) -> UsageQuery {
        UsageQuery {
            group_by: group_by.map(str::to_owned),
            from: from.map(str::to_owned),
            to: to.map(str::to_owned),
        }
    }

    #[test]
    fn group_by_takes_the_keys_in_the_answers_order() -> Result<(), ApiError> {
        let (g, names) = grouping_of(Some("compute, person,day,"))?;
        assert!(g.person && g.compute && g.day && !g.job && !g.agent);
        assert_eq!(names, ["day", "person", "compute"]);
        let (g, names) = grouping_of(None)?;
        assert!(!g.any());
        assert!(names.is_empty());
        let (g, names) = grouping_of(Some("tag:project,team,tag:project"))?;
        assert!(g.team && g.any());
        assert_eq!(g.tag.as_deref(), Some("project"));
        assert_eq!(names, ["team", "tag:project"]);
        for refused in [
            "teams",
            "tag:",
            "tag:Project",
            "tag:tag:project",
            "tag:a,tag:b",
        ] {
            let e = grouping_of(Some(refused)).err();
            assert_eq!(
                e.map(|e| e.code()),
                Some(ErrorCode::InvalidRequest),
                "{refused}"
            );
        }
        Ok(())
    }

    #[test]
    fn the_default_range_is_rounded_up_to_whole_microseconds() -> Result<(), ApiError> {
        let now = at("2026-12-04T00:00:00.000000001Z");
        let (from, to) = range_of(&q(None, None, None), now)?;
        assert_eq!(
            (from, to),
            (
                at("2026-11-04T00:00:00.000001Z"),
                at("2026-12-04T00:00:00.000001Z")
            )
        );
        Ok(())
    }

    #[test]
    fn the_range_defaults_to_the_last_thirty_days() -> Result<(), ApiError> {
        let now = at("2026-12-04T00:00:00Z");
        let (from, to) = range_of(&q(None, None, None), now)?;
        assert_eq!((from, to), (at("2026-11-04T00:00:00Z"), now));
        let (from, to) = range_of(&q(None, None, Some("2026-02-01T00:00:00+01:00")), now)?;
        assert_eq!(
            (from, to),
            (at("2026-01-01T23:00:00Z"), at("2026-01-31T23:00:00Z"))
        );
        Ok(())
    }

    #[test]
    fn a_bound_between_two_microseconds_goes_up() -> Result<(), ApiError> {
        let now = at("2026-12-04T00:00:00Z");
        let range = |from, to| range_of(&q(None, Some(from), Some(to)), now);
        assert_eq!(
            range(
                "2026-12-01T00:00:00.000000001Z",
                "2026-12-02T00:00:00.000001999Z"
            )?,
            (
                at("2026-12-01T00:00:00.000001Z"),
                at("2026-12-02T00:00:00.000002Z")
            )
        );
        // Before 1970 too; a whole microsecond stays.
        assert_eq!(
            range(
                "1969-12-30T23:59:59.999998001Z",
                "1969-12-31T23:59:59.999999Z"
            )?,
            (
                at("1969-12-30T23:59:59.999999Z"),
                at("1969-12-31T23:59:59.999999Z")
            )
        );
        // Two bounds inside one microsecond hold no record.
        let e = range(
            "2026-12-01T00:00:00.000000001Z",
            "2026-12-01T00:00:00.000000002Z",
        )
        .err();
        assert_eq!(e.map(|e| e.code()), Some(ErrorCode::InvalidRequest));
        Ok(())
    }

    #[test]
    fn a_reversed_long_or_bad_range_is_refused() {
        let now = at("2026-12-04T00:00:00Z");
        for (from, to) in [
            (Some("2026-12-04T00:00:00Z"), Some("2026-12-04T00:00:00Z")),
            (Some("2026-12-05T00:00:00Z"), None),
            (Some("2025-12-01T00:00:00Z"), None),
            (Some("yesterday"), None),
            (None, Some("2026-12-04")),
        ] {
            let e = range_of(&q(None, from, to), now).err();
            assert_eq!(
                e.map(|e| e.code()),
                Some(ErrorCode::InvalidRequest),
                "{from:?} {to:?}"
            );
        }
        assert!(range_of(&q(None, Some("2025-12-03T00:00:00Z"), None), now).is_ok());
    }

    #[test]
    fn a_figure_of_hours_is_null_when_it_is_not_known() {
        let mut f = UsageFigures {
            running_us: 5_400_000_000,
            core_us: 43_200_000_000,
            ..UsageFigures::default()
        };
        let shown = |f: &UsageFigures, basis| {
            let f = Figures::of(f, basis, Some(7));
            (f.compute_hours, f.core_hours, f.cost)
        };
        assert_eq!(
            shown(&f, UsageBasis::Hours),
            (Some(1.5), Some(12.0), Some(7))
        );
        assert_eq!(shown(&f, UsageBasis::Queries), (None, None, None));
        f.unknown_sizes = vec!["gone".to_owned()];
        assert_eq!(shown(&f, UsageBasis::Hours), (Some(1.5), None, Some(7)));
    }
}
