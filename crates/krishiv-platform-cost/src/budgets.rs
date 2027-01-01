// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A workspace's budgets: `GET` and `POST /api/v1/w/{ws}/budgets`, `GET`, `PATCH` and
//! `DELETE .../{budget}`, and `GET .../{budget}/status`. A budget alerts. One with
//! `on_exceeded: cancel_queries` also stops the running queries of its scope that the platform submitted, while it is
//! over its amount; it is no hard limit, since what a query uses is known some minutes later.
//!
//! **Who:** an admin of the workspace (`manage` on it) reads and changes all of them. A member reads those of the teams
//! they are in; any other is absent for them.
//!
//! **The scope and the unit are fixed at create.** The alerts that were sent are the budget's, so one that moved would
//! stay silent. A `PATCH` is a merge patch of the other fields; `null` is refused, since none of them can be absent.
//!
//! **Refused until it can work:** a job as scope (no job's time is metered yet) and `destination_ids` (there are no
//! notification destinations yet). `cancel_queries` is refused for a tag and a team: neither has queries to stop.

use krishiv_platform_types::Currency;
use std::sync::Arc;

use axum::Extension;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, RawQuery};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{Span, Timestamp};
use krishiv_platform_api::access::HoldsCheck;
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Audit, Caller, Credential, ETag, HttpError, IfMatch, Method,
    MountError, RouteEntry, VersionField, page,
};
use krishiv_platform_store::cost_tags::{self, MAX_VALUE_CHARS};
use krishiv_platform_store::records::audit::{Change, Object, RecordTable};
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::clock::Clock;
use krishiv_platform_types::names::nfc;
use krishiv_platform_types::{
    ApiError, BudgetId, ComputeId, ErrorCode, FieldProblem, JobId, PageSize, PageToken, PlatformId,
    TeamId, WorkspaceId,
};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Value, json};
use sqlx::Row as _;
use uuid::Uuid;

use crate::record::{failed, signed_in};
use crate::stop::{self, Ended};
use crate::watch::{self, HOUR, Key, Sizes};

/// The largest amount; the table has the same limit.
pub const MAX_AMOUNT: i64 = 5_000_000_000;
/// The most thresholds of one budget.
pub const MAX_THRESHOLDS: usize = 5;
/// The highest threshold, in percent.
pub const MAX_PERCENT: u16 = 1_000;
/// The thresholds of a budget that names none.
const DEFAULT_THRESHOLDS: [u16; 3] = [50, 80, 100];

const READ: Credential = Credential::Needs {
    verb: "use",
    resource_kind: "workspace",
};
const CHANGE: Credential = Credential::Needs {
    verb: "manage",
    resource_kind: "workspace",
};

/// What a budget counts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BudgetScope {
    /// All computes of the workspace.
    Workspace {},
    /// The computes that a team owns.
    Team {
        /// The team's id.
        id: String,
    },
    /// One compute.
    Compute {
        /// The compute's id.
        id: String,
    },
    /// One job. Refused at create: a budget on one job is not supported yet.
    Job {
        /// The job's id.
        id: String,
    },
    /// The time that a cost tag's value is charged.
    Tag {
        /// A declared key, or `query_tag`.
        key: String,
        /// The value.
        value: String,
    },
}

impl BudgetScope {
    /// The scope of a budget's row, which names it as `usage_day_sums` does.
    pub(crate) fn stored(dimension: &str, value: &str) -> Result<Self, StoreError> {
        let id = || value.parse::<Uuid>().map_err(decode);
        Ok(match dimension {
            "team" => Self::Team {
                id: TeamId::from_uuid(id()?).to_string(),
            },
            "compute" => Self::Compute {
                id: ComputeId::from_uuid(id()?).to_string(),
            },
            "job" => Self::Job {
                id: JobId::from_uuid(id()?).to_string(),
            },
            other => match other.strip_prefix("tag:") {
                Some(key) => Self::Tag {
                    key: key.to_owned(),
                    value: value.to_owned(),
                },
                None => Self::Workspace {},
            },
        })
    }
}

/// What kind of thing a new budget counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum BudgetScopeKind {
    /// All computes of the workspace.
    Workspace,
    /// The computes that a team owns.
    Team,
    /// One compute.
    Compute,
    /// One job. Refused at create: a budget on one job is not supported yet.
    Job,
    /// The time that a cost tag's value is charged.
    Tag,
}

/// What a new budget counts: the kind and the fields of that kind, no others. A request has one closed object where an
/// answer has [`BudgetScope`], whose kinds may grow.
#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BudgetScopeCreate {
    /// The kind.
    pub kind: BudgetScopeKind,
    /// The id of the team, compute or job; for these kinds only.
    #[serde(default, deserialize_with = "given")]
    #[schema(nullable = false)]
    pub id: Option<String>,
    /// A declared cost tag key, or `query_tag`; for `tag` only.
    #[serde(default, deserialize_with = "given")]
    #[schema(nullable = false)]
    pub key: Option<String>,
    /// The tag's value; for `tag` only.
    #[serde(default, deserialize_with = "given")]
    #[schema(nullable = false)]
    pub value: Option<String>,
}

impl BudgetScopeCreate {
    /// The scope, when it has the fields of its kind and no others.
    fn named(self) -> Result<BudgetScope, Problems> {
        use BudgetScopeKind::{Compute, Job, Tag, Team, Workspace};
        let mut problems = Vec::new();
        let mut take = |field, given: Option<String>, needed: bool| {
            if given.is_some() != needed {
                let problem = if needed {
                    "missing for this kind"
                } else {
                    "not a field of this kind"
                };
                problems.push((field, problem.to_owned()));
            }
            given.unwrap_or_default()
        };
        let id = take(
            "scope.id",
            self.id,
            matches!(self.kind, Team | Compute | Job),
        );
        let key = take("scope.key", self.key, self.kind == Tag);
        let value = take("scope.value", self.value, self.kind == Tag);
        if !problems.is_empty() {
            return Err(problems);
        }
        Ok(match self.kind {
            Workspace => BudgetScope::Workspace {},
            Team => BudgetScope::Team { id },
            Compute => BudgetScope::Compute { id },
            Job => BudgetScope::Job { id },
            Tag => BudgetScope::Tag { key, value },
        })
    }
}

/// The unit of a budget's amounts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum BudgetUnit {
    /// Running hours times the cores of the size.
    CoreHours,
    /// The smallest unit of the operator's currency, at today's rates.
    Cost,
}

impl BudgetUnit {
    const fn word(self) -> &'static str {
        match self {
            Self::CoreHours => "core_hours",
            Self::Cost => "cost",
        }
    }
}

/// What a budget does when it is used up.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OnExceeded {
    /// It alerts and stops nothing.
    #[default]
    Alert,
    /// It also stops the running console and agent queries of its scope, for as long as it is over its amount. Queries
    /// of notebooks and other clients are not stopped.
    CancelQueries,
}

impl OnExceeded {
    const fn word(self) -> &'static str {
        match self {
            Self::Alert => "alert",
            Self::CancelQueries => "cancel_queries",
        }
    }
}

/// Whether what the budget counts is still there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScopeState {
    /// It is there.
    Active,
    /// The team or compute is deleted. The hours it has used still count.
    Deleted,
    /// The organization no longer declares the tag's key, so no new time counts.
    NotDeclared,
}

/// A budget to create.
#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BudgetCreate {
    /// Its name, 1 to 128 characters, once in the workspace.
    pub name: String,
    /// What it counts. Cannot be changed later.
    pub scope: BudgetScopeCreate,
    /// The unit of its amount. Cannot be changed later. `cost` needs a rate on every size.
    pub unit: BudgetUnit,
    /// The amount for a calendar month in UTC.
    #[schema(minimum = 1, maximum = 5_000_000_000_i64)]
    pub amount: i64,
    /// The percentages of the amount that alert, each once; 50, 80 and 100 when absent.
    #[serde(default, deserialize_with = "given")]
    #[schema(min_items = 1, max_items = 5, nullable = false)]
    pub thresholds: Option<Vec<u16>>,
    /// Whether it alerts when the month is on its way past the amount; `true` when absent.
    #[serde(default = "yes")]
    pub forecast: bool,
    /// Whether it alerts on a day that used more than twice what its weekday usually does; `true` when absent.
    #[serde(default = "yes")]
    pub anomaly: bool,
    /// What it does when it is used up. A budget of a tag or a team can only alert.
    #[serde(default)]
    pub on_exceeded: OnExceeded,
    /// Whether it stops job runs too. Must be `false`: job runs cannot be stopped by a budget yet.
    #[serde(default)]
    pub include_jobs: bool,
    /// Where its alerts go. Must be empty: there are no notification destinations yet.
    #[serde(default)]
    pub destination_ids: Vec<String>,
}

/// A change of a budget: the fields to set. An absent field stays as it is.
#[derive(Debug, Clone, Default, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BudgetPatch {
    /// Its name.
    #[serde(default, deserialize_with = "given")]
    #[schema(nullable = false)]
    pub name: Option<String>,
    /// The amount for a month.
    #[serde(default, deserialize_with = "given")]
    #[schema(minimum = 1, maximum = 5_000_000_000_i64, nullable = false)]
    pub amount: Option<i64>,
    /// All percentages that alert.
    #[serde(default, deserialize_with = "given")]
    #[schema(min_items = 1, max_items = 5, nullable = false)]
    pub thresholds: Option<Vec<u16>>,
    /// Whether it alerts on its forecast.
    #[serde(default, deserialize_with = "given")]
    #[schema(nullable = false)]
    pub forecast: Option<bool>,
    /// Whether it alerts on an unusual day.
    #[serde(default, deserialize_with = "given")]
    #[schema(nullable = false)]
    pub anomaly: Option<bool>,
    /// What it does when it is used up. A budget of a tag or a team can only alert.
    #[serde(default, deserialize_with = "given")]
    #[schema(nullable = false)]
    pub on_exceeded: Option<OnExceeded>,
    /// Whether it stops job runs too. Must be `false`: job runs cannot be stopped by a budget yet.
    #[serde(default, deserialize_with = "given")]
    #[schema(nullable = false)]
    pub include_jobs: Option<bool>,
    /// Where its alerts go. Must be empty: there are no notification destinations yet.
    #[serde(default, deserialize_with = "given")]
    #[schema(nullable = false)]
    pub destination_ids: Option<Vec<String>>,
}

/// A budget.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct BudgetBody {
    /// Its id (`bud_...`).
    pub id: String,
    /// Its name.
    pub name: String,
    /// What it counts.
    pub scope: BudgetScope,
    /// The name of the team or compute; null for another scope and when it is deleted.
    pub scope_name: Option<String>,
    /// Whether what it counts is still there.
    pub scope_state: ScopeState,
    /// The unit of its amount.
    pub unit: BudgetUnit,
    /// The amount for a calendar month in UTC. Not a hard limit: see `on_exceeded`.
    pub amount: i64,
    /// The percentages that alert, in order.
    pub thresholds: Vec<u16>,
    /// Whether it alerts on its forecast.
    pub forecast: bool,
    /// Whether it alerts on an unusual day.
    pub anomaly: bool,
    /// What it does when it is used up.
    pub on_exceeded: OnExceeded,
    /// Whether it stops job runs too.
    pub include_jobs: bool,
    /// Where its alerts go.
    pub destination_ids: Vec<String>,
    /// When it was created.
    #[serde(serialize_with = "rfc3339")]
    #[schema(value_type = String, format = DateTime)]
    pub created_at: Timestamp,
    /// Raised by every change; the `ETag`.
    pub version: i64,
}

/// A page of budgets.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct BudgetList {
    /// The budgets the caller may read, by name.
    pub items: Vec<BudgetBody>,
    /// The next page's token; null on the last page.
    pub next_page_token: Option<String>,
}

/// Whether a budget can be worked out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum BudgetState {
    /// It can.
    Ok,
    /// It cannot, so it sends no other alert this month. The missing sizes say why.
    Incomplete,
}

/// What an alert is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AlertKind {
    /// The spending reached a threshold.
    Threshold,
    /// The month is on its way past the amount.
    Forecast,
    /// A day was unusual.
    Anomaly,
    /// The budget cannot be worked out.
    Incomplete,
}

/// An alert that a month has used up: it does not come again in that month, also when the spending falls.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct BudgetAlert {
    /// The month, `2026-12`.
    pub month: String,
    /// What it is about.
    pub kind: AlertKind,
    /// The percentage of a threshold.
    pub threshold: Option<u16>,
    /// The day of an anomaly.
    pub day: Option<String>,
    /// Whether it had an event of its own; false for a threshold passed together with a higher one.
    pub sent: bool,
    /// When it came up.
    #[serde(serialize_with = "rfc3339")]
    #[schema(value_type = String, format = DateTime)]
    pub at: Timestamp,
}

fn rfc3339<S: Serializer>(at: &Timestamp, s: S) -> Result<S::Ok, S::Error> {
    s.collect_str(at)
}

// Serde hands a field over by reference.
#[expect(clippy::ref_option, reason = "the signature that serialize_with calls")]
fn rfc3339_or_null<S: Serializer>(at: &Option<Timestamp>, s: S) -> Result<S::Ok, S::Error> {
    match at {
        Some(at) => s.serialize_some(&at.to_string()),
        None => s.serialize_none(),
    }
}

/// Where a budget stands in the present month.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct BudgetStatus {
    /// The budget's id.
    pub budget_id: String,
    /// The month, `2026-12`.
    pub month: String,
    /// Whether it can be worked out.
    pub state: BudgetState,
    /// Used so far, in the budget's unit, rounded down; null when it cannot be worked out.
    pub spent: Option<u64>,
    /// The part of `spent` that no longer changes.
    pub spent_final: Option<u64>,
    /// The spending at the month's end at the pace of the last days; null before day 4 and with too few days.
    pub forecast: Option<u64>,
    /// The day on which the amount is reached at that pace; null when it is not in this month or is reached already.
    pub forecast_date: Option<String>,
    /// The sizes that ran and have no core count.
    pub cores_missing_sizes: Vec<String>,
    /// The sizes that ran and have no rate.
    pub cost_missing_sizes: Vec<String>,
    /// What the amounts of a `cost` budget are in, as three capital letters; null when the operator set no currency.
    #[schema(value_type = Option<String>)]
    pub currency: Option<Currency>,
    /// The alerts of this month and the one before, the newest first.
    pub alerts: Vec<BudgetAlert>,
    /// Since when it stops running queries. `null` while it does not.
    #[serde(serialize_with = "rfc3339_or_null")]
    #[schema(value_type = Option<String>, format = DateTime)]
    pub stopping_since: Option<Timestamp>,
    /// The queries that it stopped, now or when it last did this month.
    pub cancelled: i64,
    /// The cancels that got no answer. They are tried again.
    pub failed: i64,
    /// The queries that it left alone at its last check because they load data.
    pub not_cancellable: i64,
    /// Its last cancel. `null` when there was none.
    #[serde(serialize_with = "rfc3339_or_null")]
    #[schema(value_type = Option<String>, format = DateTime)]
    pub last_cancel_at: Option<Timestamp>,
    /// The running queries of its scope that it cannot stop, since the platform did not submit them. 0 for a budget
    /// that only alerts.
    pub without_statement: i64,
    /// The computes of its scope with running queries that do not say what they have used: those are counted only when
    /// they end. Empty for a budget that only alerts.
    pub no_progress: Vec<String>,
}

/// `GET /api/v1/w/{ws}/budgets`.
pub static LIST: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/budgets",
    READ,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["name", "id"])
.doc(Doc {
    operation_id: "list_budgets",
    summary: "The workspace's budgets by name: all for an admin, else those of the caller's teams.",
    request: None,
    answers: &[Answer::json(
        200,
        "A page of budgets.",
        schema::<BudgetList>,
    )],
});

/// `POST /api/v1/w/{ws}/budgets`.
pub static CREATE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/budgets",
    CHANGE,
    Audit::Action("budget.create"),
)
.phase(2)
.doc(Doc {
    operation_id: "create_budget",
    summary: "Creates a budget for a calendar month. It alerts, and stops queries only if asked to.",
    request: Some(schema::<BudgetCreate>),
    answers: &[Answer::json(201, "The budget.", schema::<BudgetBody>)],
});

/// `GET /api/v1/w/{ws}/budgets/{budget}`.
pub static GET: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/budgets/{budget}",
    READ,
    Audit::ReadNotRecorded,
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "get_budget",
    summary: "One budget.",
    request: None,
    answers: &[Answer::json(200, "The budget.", schema::<BudgetBody>)],
});

/// `PATCH /api/v1/w/{ws}/budgets/{budget}`.
pub static PATCH: RouteEntry = RouteEntry::new(
    Method::Patch,
    "/api/v1/w/{ws}/budgets/{budget}",
    CHANGE,
    Audit::Action("budget.update"),
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "update_budget",
    summary: "Changes a budget; its scope and unit stay. An alert that its month has used up does not come again.",
    request: Some(schema::<BudgetPatch>),
    answers: &[Answer::json(200, "The budget.", schema::<BudgetBody>)],
});

/// `DELETE /api/v1/w/{ws}/budgets/{budget}`.
pub static DELETE: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/w/{ws}/budgets/{budget}",
    CHANGE,
    Audit::Action("budget.delete"),
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "delete_budget",
    summary: "Deletes a budget and the list of its alerts.",
    request: None,
    answers: &[Answer::empty(204, "Deleted.")],
});

/// `GET /api/v1/w/{ws}/budgets/{budget}/status`.
pub static STATUS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/budgets/{budget}/status",
    READ,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "get_budget_status",
    summary: "What a budget's month has used, its forecast and its alerts.",
    request: None,
    answers: &[Answer::json(200, "The status.", schema::<BudgetStatus>)],
});

/// The budgets' entries.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![&LIST, &CREATE, &GET, &PATCH, &DELETE, &STATUS]
}

/// The budgets resource: the store, the clock, the question that says who is an admin, and the operator's sizes.
#[derive(Clone)]
pub struct Budgets {
    store: Store,
    clock: Arc<dyn Clock>,
    admin: Arc<dyn HoldsCheck>,
    sizes: Arc<Sizes>,
    pub(crate) currency: Option<Currency>,
}

impl std::fmt::Debug for Budgets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Budgets").finish_non_exhaustive()
    }
}

type Who = Option<Extension<Caller>>;
type OnePath = Result<Path<(String, String)>, PathRejection>;

/// Mounts [`entries`] on `router`, answered by `budgets`.
///
/// # Errors
/// [`MountError`] when an entry is not in the router's table or is mounted already.
pub fn mount<S>(router: ApiRouter<S>, budgets: &Budgets) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let of = || budgets.clone();
    let (list, create, get, patch, delete, status) = (of(), of(), of(), of(), of(), of());
    router
        .mount(
            &LIST,
            move |who: Who,
                  Path(ws): Path<String>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(query): ApiQuery<ListQuery>| async move {
                list.list(who, &ws, raw.as_deref(), &query).await
            },
        )?
        .mount(
            &CREATE,
            move |who: Who,
                  recorder: Recorder,
                  Path(ws): Path<String>,
                  ApiJson(body): ApiJson<BudgetCreate>| async move {
                create.create(who, &recorder, &ws, body).await
            },
        )?
        .mount(&GET, move |who: Who, path: OnePath| async move {
            get.get(who, path).await
        })?
        .mount(
            &PATCH,
            move |who: Who,
                  recorder: Recorder,
                  path: OnePath,
                  if_match: IfMatch,
                  ApiJson(body): ApiJson<BudgetPatch>| async move {
                patch.patch(who, &recorder, path, if_match, body).await
            },
        )?
        .mount(
            &DELETE,
            move |who: Who, recorder: Recorder, path: OnePath, if_match: IfMatch| async move {
                delete.delete(who, &recorder, path, if_match).await
            },
        )?
        .mount(&STATUS, move |who: Who, path: OnePath| async move {
            status.status(who, path).await
        })
}

/// The list's query.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    page_size: Option<u32>,
    page_token: Option<PageToken>,
}

const fn yes() -> bool {
    true
}

/// A field that may be absent but not `null`.
fn given<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(d).map(Some)
}

fn invalid(problems: Vec<(&str, String)>) -> HttpError {
    let fields = problems
        .into_iter()
        .map(|(field, problem)| FieldProblem {
            field: field.to_owned(),
            problem,
        })
        .collect();
    HttpError(ApiError::invalid_fields("The budget is not valid.", fields))
}

fn malformed(message: impl Into<String>) -> HttpError {
    HttpError(ApiError::new(ErrorCode::InvalidRequest, message))
}

pub(crate) fn workspace_of(text: &str) -> Result<Uuid, HttpError> {
    text.parse::<WorkspaceId>()
        .map(|id| id.as_uuid())
        .map_err(|e| malformed(e.to_string()))
}

/// The fields that a `PATCH` can change.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Settings {
    name: String,
    amount: i64,
    thresholds: Vec<u16>,
    forecast: bool,
    anomaly: bool,
    on_exceeded: OnExceeded,
    include_jobs: bool,
}

impl Settings {
    /// Puts the name and the thresholds in their stored form and checks every field.
    fn checked(mut self, destinations: &[String]) -> Result<Self, Problems> {
        let mut problems = Vec::new();
        self.name = nfc(self.name.trim());
        if !cost_tags::is_value(&self.name) {
            problems.push((
                "name",
                format!(
                    "1 to {MAX_VALUE_CHARS} characters, no control or text direction characters"
                ),
            ));
        }
        if !(1..=MAX_AMOUNT).contains(&self.amount) {
            problems.push(("amount", format!("a whole number from 1 to {MAX_AMOUNT}")));
        }
        let sent = self.thresholds.len();
        self.thresholds.sort_unstable();
        self.thresholds.dedup();
        let in_range = self
            .thresholds
            .iter()
            .all(|percent| (1..=MAX_PERCENT).contains(percent));
        if !(1..=MAX_THRESHOLDS).contains(&sent) || self.thresholds.len() != sent || !in_range {
            problems.push((
                "thresholds",
                format!(
                    "1 to {MAX_THRESHOLDS} whole percentages from 1 to {MAX_PERCENT}, each once"
                ),
            ));
        }
        if !destinations.is_empty() {
            problems.push((
                "destination_ids",
                "must be empty: there are no notification destinations yet".to_owned(),
            ));
        }
        if self.include_jobs {
            problems.push((
                "include_jobs",
                "must be false: job runs cannot be stopped by a budget yet".to_owned(),
            ));
        }
        if problems.is_empty() {
            Ok(self)
        } else {
            Err(problems)
        }
    }

    fn stored_thresholds(&self) -> Vec<i32> {
        self.thresholds.iter().copied().map(i32::from).collect()
    }
}

/// The fields that are wrong and what is wrong with each.
type Problems = Vec<(&'static str, String)>;

/// A budget's row.
#[derive(Debug, Clone)]
struct Budget {
    id: Uuid,
    dimension: String,
    value: String,
    unit: BudgetUnit,
    settings: Settings,
    scope_name: Option<String>,
    created_at: Timestamp,
    version: i64,
}

/// Every read of a budget: its columns and the name of what it counts. `$1` and `$2` are the workspace's, `$3` whether
/// the caller is an admin and `$4` who they are.
macro_rules! read_sql {
    ($rest:literal) => {
        concat!(
            "SELECT b.id, b.name, b.dimension, b.value, b.unit, b.amount, b.thresholds, b.forecast, b.anomaly, \
                    b.on_exceeded, b.include_jobs, b.version, (extract(epoch FROM b.created_at) * 1000000)::bigint AS created_us, \
                    CASE b.dimension \
                        WHEN 'team' THEN (SELECT p.name FROM principals p WHERE p.org_id = b.org_id \
                                          AND p.kind = 'team' AND p.id = b.value::uuid) \
                        WHEN 'compute' THEN (SELECT c.name FROM computes c WHERE c.org_id = b.org_id \
                                             AND c.workspace_id = b.workspace_id AND c.deleted_at IS NULL \
                                             AND c.id = b.value::uuid) \
                    END AS scope_name \
             FROM budgets b WHERE b.org_id = $1 AND b.workspace_id = $2 \
               AND ($3 OR (b.dimension = 'team' AND b.value IN \
                           (SELECT t.team_id::text FROM active_teams_of($4) t))) ",
            $rest
        )
    };
}

fn decode(error: impl std::error::Error + Send + Sync + 'static) -> StoreError {
    StoreError::from(sqlx::Error::Decode(Box::new(error)))
}

impl Budget {
    fn of(row: &sqlx::postgres::PgRow) -> Result<Self, StoreError> {
        let thresholds: Vec<i32> = row.try_get("thresholds")?;
        let unit: String = row.try_get("unit")?;
        Ok(Self {
            id: row.try_get("id")?,
            dimension: row.try_get("dimension")?,
            value: row.try_get("value")?,
            unit: if unit == "cost" {
                BudgetUnit::Cost
            } else {
                BudgetUnit::CoreHours
            },
            settings: Settings {
                name: row.try_get("name")?,
                amount: row.try_get("amount")?,
                thresholds: thresholds
                    .into_iter()
                    .map(|percent| u16::try_from(percent).map_err(decode))
                    .collect::<Result<_, _>>()?,
                forecast: row.try_get("forecast")?,
                anomaly: row.try_get("anomaly")?,
                on_exceeded: match row.try_get::<&str, _>("on_exceeded")? {
                    "cancel_queries" => OnExceeded::CancelQueries,
                    _ => OnExceeded::Alert,
                },
                include_jobs: row.try_get("include_jobs")?,
            },
            scope_name: row.try_get("scope_name")?,
            created_at: Timestamp::from_microsecond(row.try_get("created_us")?).map_err(decode)?,
            version: row.try_get("version")?,
        })
    }

    fn scope(&self) -> Result<BudgetScope, StoreError> {
        BudgetScope::stored(&self.dimension, &self.value)
    }

    fn body(self, declared: &cost_tags::Declared) -> Result<BudgetBody, StoreError> {
        let scope = self.scope()?;
        let scope_state = match &scope {
            BudgetScope::Team { .. } | BudgetScope::Compute { .. } if self.scope_name.is_none() => {
                ScopeState::Deleted
            }
            BudgetScope::Tag { key, .. } if !declared.counts(key) => ScopeState::NotDeclared,
            _ => ScopeState::Active,
        };
        Ok(BudgetBody {
            id: BudgetId::from_uuid(self.id).to_string(),
            name: self.settings.name,
            scope,
            scope_name: self.scope_name,
            scope_state,
            unit: self.unit,
            amount: self.settings.amount,
            thresholds: self.settings.thresholds,
            forecast: self.settings.forecast,
            anomaly: self.settings.anomaly,
            on_exceeded: self.settings.on_exceeded,
            include_jobs: self.settings.include_jobs,
            destination_ids: Vec::new(),
            created_at: self.created_at,
            version: self.version,
        })
    }

    /// The fields as the audit record writes them.
    fn recorded(&self) -> Result<Vec<(&'static str, String)>, StoreError> {
        let scope = serde_json::to_string(&self.scope()?).map_err(decode)?;
        let settings = &self.settings;
        Ok(vec![
            ("name", settings.name.clone()),
            ("scope", scope),
            ("unit", self.unit.word().to_owned()),
            ("amount", settings.amount.to_string()),
            ("thresholds", json!(settings.thresholds).to_string()),
            ("forecast", settings.forecast.to_string()),
            ("anomaly", settings.anomaly.to_string()),
            ("on_exceeded", settings.on_exceeded.word().to_owned()),
            ("include_jobs", settings.include_jobs.to_string()),
        ])
    }
}

/// Who asks, where, and whether as an admin.
#[derive(Debug, Clone, Copy)]
struct Asked {
    caller: Caller,
    workspace: Uuid,
    admin: bool,
}

async fn one(tx: &mut TenantTx, asked: Asked, id: Uuid) -> Result<Budget, HttpError> {
    sqlx::query(read_sql!("AND b.id = $5"))
        .bind(asked.caller.org_id)
        .bind(asked.workspace)
        .bind(asked.admin)
        .bind(asked.caller.principal_id)
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(failed)?
        .map(|row| Budget::of(&row).map_err(failed))
        .transpose()?
        .ok_or_else(|| HttpError(ApiError::not_found()))
}

/// [`one`], locked until the transaction ends: against a change and against the job that evaluates it.
async fn one_for_change(tx: &mut TenantTx, asked: Asked, id: Uuid) -> Result<Budget, HttpError> {
    sqlx::query(
        "SELECT 1 FROM budgets WHERE org_id = $1 AND workspace_id = $2 AND id = $3 FOR UPDATE",
    )
    .bind(asked.caller.org_id)
    .bind(asked.workspace)
    .bind(id)
    .execute(&mut **tx)
    .await
    .map_err(failed)?;
    one(tx, asked, id).await
}

async fn answer(
    tx: &mut TenantTx,
    asked: Asked,
    status: StatusCode,
    budget: Budget,
) -> Result<Response, HttpError> {
    let declared = cost_tags::declared(tx, asked.caller.org_id)
        .await
        .map_err(failed)?;
    let etag = ETag(budget.version.unsigned_abs());
    let body = budget.body(&declared).map_err(failed)?;
    Ok((status, etag, ApiJson(body)).into_response())
}

/// The `409` for a name that another budget has; any other failure is the server's.
fn name_taken(error: sqlx::Error) -> HttpError {
    if error
        .as_database_error()
        .is_some_and(|e| e.constraint() == Some("budgets_org_id_workspace_id_name_key"))
    {
        return HttpError(ApiError::new(
            ErrorCode::Conflict,
            "Another budget of the workspace has this name.",
        ));
    }
    failed(error)
}

/// Writes the record of a change: every field of a create and a delete, and the changed ones of an update.
async fn record(
    tx: &mut TenantTx,
    recorder: &Recorder,
    entry: &'static RouteEntry,
    before: Option<&Budget>,
    after: Option<&Budget>,
) -> Result<(), HttpError> {
    let Some(budget) = after.or(before) else {
        return Ok(());
    };
    let fields = |budget: Option<&Budget>| budget.map(Budget::recorded).transpose();
    let (old, new) = (
        fields(before).map_err(failed)?,
        fields(after).map_err(failed)?,
    );
    let names = budget.recorded().map_err(failed)?;
    let side = |side: &Option<Vec<(&'static str, String)>>, at: usize| {
        side.as_ref()
            .and_then(|fields| fields.get(at))
            .map(|(_, value)| value.clone())
    };
    let pairs: Vec<(&str, Option<String>, Option<String>)> = names
        .iter()
        .enumerate()
        .map(|(at, (field, _))| (*field, side(&old, at), side(&new, at)))
        .filter(|(_, old, new)| old != new)
        .collect();
    let changes: Vec<Change<'_>> = pairs
        .iter()
        .map(|(field, old, new)| Change {
            field,
            before: old.as_deref(),
            after: new.as_deref(),
            secret: false,
        })
        .collect();
    let id = BudgetId::from_uuid(budget.id).to_string();
    let on = on(Some(&id), Some(&budget.settings.name), &changes);
    recorder.record(tx, entry, &on).await
}

/// What a record says it is about: a budget of the workspace, with what changed.
const fn on<'a>(
    id: Option<&'a str>,
    name: Option<&'a str>,
    changes: &'a [Change<'a>],
) -> Changed<'a> {
    Changed {
        table: RecordTable::Workspace,
        object: Object {
            kind: "budget",
            id,
            name,
        },
        changes,
        details: &[],
        compute_id: None,
    }
}

impl Budgets {
    /// Over `store`; `admin` is asked whether the caller holds `manage` on the workspace (not recorded). `sizes` are
    /// the same as the evaluating job's.
    #[must_use]
    pub fn new(
        store: Store,
        clock: Arc<dyn Clock>,
        admin: Arc<dyn HoldsCheck>,
        sizes: Sizes,
    ) -> Self {
        Self {
            store,
            clock,
            admin,
            sizes: Arc::new(sizes),
            currency: None,
        }
    }

    /// With the currency the operator's rates are in, which a budget's status names.
    #[must_use]
    pub fn currency(mut self, currency: Option<Currency>) -> Self {
        self.currency = currency;
        self
    }

    pub(crate) const fn store(&self) -> &Store {
        &self.store
    }

    pub(crate) fn sizes(&self) -> &Sizes {
        &self.sizes
    }

    pub(crate) fn now(&self) -> Timestamp {
        self.clock.now()
    }

    /// Who asks in the workspace that `ws` names.
    async fn asked(&self, who: Who, ws: &str) -> Result<Asked, HttpError> {
        let caller = signed_in(who)?;
        let workspace = workspace_of(ws)?;
        let params = [("ws".to_owned(), ws.to_owned())];
        let admin = self
            .admin
            .holds(&caller, "manage", "workspace", &params)
            .await
            .map_err(HttpError)?;
        Ok(Asked {
            caller,
            workspace,
            admin,
        })
    }

    async fn asked_of_one(&self, who: Who, path: OnePath) -> Result<(Asked, Uuid), HttpError> {
        let Path((ws, budget)) = path.map_err(|r| malformed(r.body_text()))?;
        let asked = self.asked(who, &ws).await?;
        let id = budget
            .parse::<BudgetId>()
            .map_err(|e| malformed(e.to_string()))?;
        Ok((asked, id.as_uuid()))
    }

    async fn begin(&self, asked: Asked) -> Result<TenantTx, HttpError> {
        self.store
            .workspace(asked.caller.org_id, asked.workspace)
            .await
            .map_err(failed)
    }

    async fn list(
        &self,
        who: Who,
        ws: &str,
        raw: Option<&str>,
        query: &ListQuery,
    ) -> Result<Response, HttpError> {
        let asked = self.asked(who, ws).await?;
        let size = PageSize::new(query.page_size).map_err(HttpError)?.get();
        let (filters, now) = (page::filters_of(raw), self.clock.now());
        let (after_name, after_id) = match &query.page_token {
            Some(token) => {
                let key = page::decode(token, &filters, now).map_err(HttpError)?;
                let text = |at: usize| key.get(at).and_then(Value::as_str);
                match (text(0), text(1).and_then(|id| id.parse::<Uuid>().ok())) {
                    (Some(name), Some(id)) => (Some(name.to_owned()), Some(id)),
                    _ => return Err(malformed("The page token is not one this server wrote.")),
                }
            }
            None => (None, None),
        };
        let mut tx = self.begin(asked).await?;
        let rows = sqlx::query(read_sql!(
            "AND ($5::text IS NULL OR (b.name COLLATE \"C\", b.id) > ($5 COLLATE \"C\", $6::uuid)) \
             ORDER BY b.name COLLATE \"C\", b.id LIMIT $7"
        ))
        .bind(asked.caller.org_id)
        .bind(asked.workspace)
        .bind(asked.admin)
        .bind(asked.caller.principal_id)
        .bind(after_name)
        .bind(after_id)
        .bind(i64::from(size) + 1)
        .fetch_all(&mut *tx)
        .await
        .map_err(failed)?;
        let declared = cost_tags::declared(&mut tx, asked.caller.org_id)
            .await
            .map_err(failed)?;
        tx.rollback().await.map_err(failed)?;
        let size = usize::try_from(size).unwrap_or(usize::MAX);
        let budgets: Vec<Budget> = rows
            .iter()
            .take(size)
            .map(Budget::of)
            .collect::<Result<_, _>>()
            .map_err(failed)?;
        let next_page_token = budgets.last().filter(|_| rows.len() > size).map(|last| {
            page::encode(
                vec![json!(last.settings.name), json!(last.id)],
                &filters,
                now,
            )
            .as_str()
            .to_owned()
        });
        let items = budgets
            .into_iter()
            .map(|budget| budget.body(&declared))
            .collect::<Result<_, _>>()
            .map_err(failed)?;
        Ok(ApiJson(BudgetList {
            items,
            next_page_token,
        })
        .into_response())
    }

    /// The scope as `usage_day_sums` names it, checked to be there.
    async fn scope(
        &self,
        tx: &mut TenantTx,
        asked: Asked,
        scope: &BudgetScope,
    ) -> Result<(String, String), HttpError> {
        let refused = |field, problem: &str| invalid(vec![(field, problem.to_owned())]);
        match scope {
            BudgetScope::Workspace {} => Ok(("workspace".to_owned(), String::new())),
            BudgetScope::Team { id } => {
                let id = id
                    .parse::<TeamId>()
                    .map_err(|e| refused("scope.id", &e.to_string()))?
                    .as_uuid();
                let found: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM principals WHERE org_id = $1 AND id = $2 AND kind = 'team')",
                )
                .bind(asked.caller.org_id)
                .bind(id)
                .fetch_one(&mut **tx)
                .await
                .map_err(failed)?;
                if !found {
                    return Err(refused("scope.id", "not a team of the organization"));
                }
                Ok(("team".to_owned(), id.to_string()))
            }
            BudgetScope::Compute { id } => {
                let id = id
                    .parse::<ComputeId>()
                    .map_err(|e| refused("scope.id", &e.to_string()))?
                    .as_uuid();
                let backend: Option<String> = sqlx::query_scalar(
                    "SELECT backend FROM computes WHERE org_id = $1 AND workspace_id = $2 AND id = $3 \
                     AND deleted_at IS NULL",
                )
                .bind(asked.caller.org_id)
                .bind(asked.workspace)
                .bind(id)
                .fetch_optional(&mut **tx)
                .await
                .map_err(failed)?;
                match backend.as_deref() {
                    None => Err(refused("scope.id", "not a compute of the workspace")),
                    Some("registered") => Err(refused(
                        "scope.id",
                        "a registered compute, whose running time is not metered",
                    )),
                    Some(_) => Ok(("compute".to_owned(), id.to_string())),
                }
            }
            BudgetScope::Job { .. } => Err(refused(
                "scope.kind",
                "cannot be `job` yet: a budget on one job is not supported",
            )),
            BudgetScope::Tag { key, value } => {
                let declared = cost_tags::declared(tx, asked.caller.org_id)
                    .await
                    .map_err(failed)?;
                if !declared.counts(key) {
                    return Err(refused(
                        "scope.key",
                        "not a cost tag key that the organization declares",
                    ));
                }
                if !cost_tags::is_value(value) {
                    return Err(refused("scope.value", "not a value of a cost tag"));
                }
                Ok((format!("tag:{key}"), value.clone()))
            }
        }
    }

    async fn create(
        &self,
        who: Who,
        recorder: &Recorder,
        ws: &str,
        body: BudgetCreate,
    ) -> Result<Response, HttpError> {
        let asked = self.asked(who, ws).await?;
        let settings = Settings {
            name: body.name,
            amount: body.amount,
            thresholds: body
                .thresholds
                .unwrap_or_else(|| DEFAULT_THRESHOLDS.to_vec()),
            forecast: body.forecast,
            anomaly: body.anomaly,
            on_exceeded: body.on_exceeded,
            include_jobs: body.include_jobs,
        }
        .checked(&body.destination_ids);
        let (settings, scope) = match (settings, body.scope.named()) {
            (Ok(settings), Ok(scope)) => (settings, scope),
            (settings, scope) => {
                let problems = settings.err().into_iter().chain(scope.err());
                return Err(invalid(problems.flatten().collect()));
            }
        };
        if settings.on_exceeded == OnExceeded::CancelQueries
            && matches!(scope, BudgetScope::Tag { .. } | BudgetScope::Team { .. })
        {
            return Err(stops_nothing());
        }
        if body.unit == BudgetUnit::Cost {
            let without: Vec<&str> = self
                .sizes
                .cores
                .keys()
                .filter(|size| !self.sizes.rates.contains_key(*size))
                .map(String::as_str)
                .collect();
            if !without.is_empty() || self.sizes.rates.is_empty() {
                let problem = if without.is_empty() {
                    "`cost` needs compute sizes with a rate, and this install has none".to_owned()
                } else {
                    format!(
                        "`cost` needs a rate on every compute size; without one: {}",
                        without.join(", ")
                    )
                };
                return Err(invalid(vec![("unit", problem)]));
            }
        }
        let mut attempt = Attempt::begin(self.begin(asked).await?).await?;
        let made = self
            .create_in(
                attempt.tx(),
                recorder,
                asked,
                (&settings, &scope, body.unit),
            )
            .await;
        let on = on(None, Some(&settings.name), &[]);
        attempt.end(recorder, &CREATE, &on, made).await
    }

    /// The create, in its transaction.
    async fn create_in(
        &self,
        tx: &mut TenantTx,
        recorder: &Recorder,
        asked: Asked,
        (settings, scope, unit): (&Settings, &BudgetScope, BudgetUnit),
    ) -> Result<Response, HttpError> {
        let (dimension, value) = self.scope(tx, asked, scope).await?;
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO budgets (org_id, workspace_id, id, name, dimension, value, unit, amount, thresholds, \
             forecast, anomaly, created_by, on_exceeded, include_jobs) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)",
        )
        .bind(asked.caller.org_id)
        .bind(asked.workspace)
        .bind(id)
        .bind(&settings.name)
        .bind(dimension)
        .bind(value)
        .bind(unit.word())
        .bind(settings.amount)
        .bind(settings.stored_thresholds())
        .bind(settings.forecast)
        .bind(settings.anomaly)
        .bind(asked.caller.principal_id)
        .bind(settings.on_exceeded.word())
        .bind(settings.include_jobs)
        .execute(&mut **tx)
        .await
        .map_err(name_taken)?;
        let budget = one(tx, asked, id).await?;
        record(tx, recorder, &CREATE, None, Some(&budget)).await?;
        answer(tx, asked, StatusCode::CREATED, budget).await
    }

    async fn get(&self, who: Who, path: OnePath) -> Result<Response, HttpError> {
        let (asked, id) = self.asked_of_one(who, path).await?;
        let mut tx = self.begin(asked).await?;
        let budget = one(&mut tx, asked, id).await?;
        let response = answer(&mut tx, asked, StatusCode::OK, budget).await?;
        tx.rollback().await.map_err(failed)?;
        Ok(response)
    }

    async fn patch(
        &self,
        who: Who,
        recorder: &Recorder,
        path: OnePath,
        if_match: IfMatch,
        body: BudgetPatch,
    ) -> Result<Response, HttpError> {
        let (asked, id) = self.asked_of_one(who, path).await?;
        let mut attempt = Attempt::begin(self.begin(asked).await?).await?;
        let made = patch_in(attempt.tx(), recorder, (asked, id), &if_match, body).await;
        let id = BudgetId::from_uuid(id).to_string();
        attempt
            .end(recorder, &PATCH, &on(Some(&id), None, &[]), made)
            .await
    }

    async fn delete(
        &self,
        who: Who,
        recorder: &Recorder,
        path: OnePath,
        if_match: IfMatch,
    ) -> Result<Response, HttpError> {
        let (asked, id) = self.asked_of_one(who, path).await?;
        let mut attempt = Attempt::begin(self.begin(asked).await?).await?;
        let made = delete_in(attempt.tx(), recorder, (asked, id), &if_match).await;
        let id = BudgetId::from_uuid(id).to_string();
        attempt
            .end(recorder, &DELETE, &on(Some(&id), None, &[]), made)
            .await
    }

    async fn status(&self, who: Who, path: OnePath) -> Result<Response, HttpError> {
        let (asked, id) = self.asked_of_one(who, path).await?;
        let today = self.clock.now().to_zoned(TimeZone::UTC).date();
        let month = today.first_of_month();
        let key = Key {
            org: asked.caller.org_id,
            workspace: asked.workspace,
            id,
        };
        let mut tx = self.begin(asked).await?;
        let budget = one(&mut tx, asked, id).await?;
        let held = watch::held(&mut tx, key, false)
            .await
            .map_err(failed)?
            .ok_or_else(|| HttpError(ApiError::not_found()))?;
        let look = watch::look(&mut tx, &self.sizes, key, &held, month, today)
            .await
            .map_err(failed)?;
        let alerts = alerts(&mut tx, key, month).await.map_err(failed)?;
        let standing = stop::standing(&mut tx, key, &held, month)
            .await
            .map_err(failed)?;
        tx.rollback().await.map_err(failed)?;
        let spending = look.found.spending;
        let forecast = spending.and_then(|s| s.forecast);
        let missing: Vec<String> = look.missing.into_iter().collect();
        let (cores_missing_sizes, cost_missing_sizes) = match budget.unit {
            BudgetUnit::CoreHours => (missing, Vec::new()),
            BudgetUnit::Cost => (Vec::new(), missing),
        };
        Ok(ApiJson(BudgetStatus {
            budget_id: BudgetId::from_uuid(id).to_string(),
            month: month.strftime("%Y-%m").to_string(),
            state: if spending.is_some() {
                BudgetState::Ok
            } else {
                BudgetState::Incomplete
            },
            spent: spending.map(|s| s.spent / HOUR),
            spent_final: spending.map(|s| s.spent_final / HOUR),
            forecast: forecast.map(|f| f.spent / HOUR),
            forecast_date: forecast.and_then(|f| f.reached_on).map(|d| d.to_string()),
            cores_missing_sizes,
            cost_missing_sizes,
            currency: self.currency,
            alerts,
            stopping_since: standing.since,
            cancelled: standing.cancelled,
            failed: standing.failed,
            not_cancellable: standing.not_cancellable,
            last_cancel_at: standing.last_cancel_at,
            without_statement: standing.without_statement,
            no_progress: standing.no_progress,
        })
        .into_response())
    }
}

/// The change of a budget, in its transaction. One that changes nothing leaves no record.
async fn patch_in(
    tx: &mut TenantTx,
    recorder: &Recorder,
    (asked, id): (Asked, Uuid),
    if_match: &IfMatch,
    body: BudgetPatch,
) -> Result<Response, HttpError> {
    let before = one_for_change(tx, asked, id).await?;
    if_match.check(before.version.unsigned_abs())?;
    let old = before.settings.clone();
    let settings = Settings {
        name: body.name.unwrap_or(old.name),
        amount: body.amount.unwrap_or(old.amount),
        thresholds: body.thresholds.unwrap_or(old.thresholds),
        forecast: body.forecast.unwrap_or(old.forecast),
        anomaly: body.anomaly.unwrap_or(old.anomaly),
        on_exceeded: body.on_exceeded.unwrap_or(old.on_exceeded),
        include_jobs: body.include_jobs.unwrap_or(old.include_jobs),
    }
    .checked(body.destination_ids.as_deref().unwrap_or_default())
    .map_err(invalid)?;
    if settings.on_exceeded == OnExceeded::CancelQueries
        && (before.dimension == "team" || before.dimension.starts_with("tag:"))
    {
        return Err(stops_nothing());
    }
    if settings == before.settings {
        return answer(tx, asked, StatusCode::OK, before).await;
    }
    // What was decided was decided with the old values. The next evaluation decides anew.
    if (settings.amount, settings.on_exceeded, settings.include_jobs)
        != (
            before.settings.amount,
            before.settings.on_exceeded,
            before.settings.include_jobs,
        )
    {
        end_stop(tx, asked, id, Ended::Changed).await?;
    }
    sqlx::query(
        "UPDATE budgets SET name = $4, amount = $5, thresholds = $6, forecast = $7, anomaly = $8, \
         on_exceeded = $9, include_jobs = $10, \
         updated_at = now(), version = version + 1 WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
    )
    .bind(asked.caller.org_id)
    .bind(asked.workspace)
    .bind(id)
    .bind(&settings.name)
    .bind(settings.amount)
    .bind(settings.stored_thresholds())
    .bind(settings.forecast)
    .bind(settings.anomaly)
    .bind(settings.on_exceeded.word())
    .bind(settings.include_jobs)
    .execute(&mut **tx)
    .await
    .map_err(name_taken)?;
    let after = one(tx, asked, id).await?;
    record(tx, recorder, &PATCH, Some(&before), Some(&after)).await?;
    answer(tx, asked, StatusCode::OK, after).await
}

/// Ends the stop of a budget that a person changes or deletes. The budget is locked.
async fn end_stop(tx: &mut TenantTx, asked: Asked, id: Uuid, why: Ended) -> Result<(), HttpError> {
    let key = Key {
        org: asked.caller.org_id,
        workspace: asked.workspace,
        id,
    };
    let mut held = watch::held(tx, key, false)
        .await
        .map_err(failed)?
        .ok_or_else(|| HttpError(ApiError::not_found()))?;
    let actor = serde_json::json!({ "principal": asked.caller.principal_id.to_string() });
    stop::end(tx, key, &mut held, &actor, why)
        .await
        .map_err(failed)?;
    Ok(())
}

/// The refusal of `cancel_queries` for a budget of a tag or a team: a tag is known only when a query's hours are
/// summed, and no compute belongs to a team yet.
fn stops_nothing() -> HttpError {
    invalid(vec![(
        "on_exceeded",
        "must be alert: a budget of a tag or a team cannot stop queries".to_owned(),
    )])
}

/// The delete, in its transaction.
async fn delete_in(
    tx: &mut TenantTx,
    recorder: &Recorder,
    (asked, id): (Asked, Uuid),
    if_match: &IfMatch,
) -> Result<Response, HttpError> {
    let before = one_for_change(tx, asked, id).await?;
    if_match.check(before.version.unsigned_abs())?;
    end_stop(tx, asked, id, Ended::Deleted).await?;
    sqlx::query("DELETE FROM budgets WHERE org_id = $1 AND workspace_id = $2 AND id = $3")
        .bind(asked.caller.org_id)
        .bind(asked.workspace)
        .bind(id)
        .execute(&mut **tx)
        .await
        .map_err(failed)?;
    record(tx, recorder, &DELETE, Some(&before), None).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// The alerts that `month` and the one before it have used up, the newest first.
async fn alerts(tx: &mut TenantTx, key: Key, month: Date) -> Result<Vec<BudgetAlert>, StoreError> {
    let since = month.checked_sub(Span::new().months(1)).map_err(decode)?;
    let rows: Vec<(String, String, String, bool, i64)> = sqlx::query_as(
        "SELECT to_char(month, 'YYYY-MM'), kind, level, event_id IS NOT NULL, \
                (extract(epoch FROM created_at) * 1000000)::bigint \
         FROM budget_alerts WHERE org_id = $1 AND workspace_id = $2 AND budget_id = $3 AND month >= $4::text::date \
         ORDER BY created_at DESC, month DESC, kind, length(level) DESC, level DESC",
    )
    .bind(key.org)
    .bind(key.workspace)
    .bind(key.id)
    .bind(since.to_string())
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter()
        .map(|(month, kind, level, sent, at_us)| {
            let kind = match kind.as_str() {
                "threshold" => AlertKind::Threshold,
                "forecast" => AlertKind::Forecast,
                "anomaly" => AlertKind::Anomaly,
                _ => AlertKind::Incomplete,
            };
            Ok(BudgetAlert {
                month,
                kind,
                threshold: (kind == AlertKind::Threshold)
                    .then(|| level.parse().map_err(decode))
                    .transpose()?,
                day: (kind == AlertKind::Anomaly).then_some(level),
                sent,
                at: Timestamp::from_microsecond(at_us).map_err(decode)?,
            })
        })
        .collect()
}
