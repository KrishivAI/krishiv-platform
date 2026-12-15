// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The workspace's usage (BI-T14's open part): `GET /api/v1/w/{ws}/usage?group_by=&from=&to=`, the Usage page's totals
//! and its "by person, compute, job" tables.
//!
//! **Phase 1** reads `query_history` only ([`krishiv_platform_store::records::usage`]): per group `queries`,
//! `wall_ns`, `cpu_ns` and `bytes_scanned`, with `basis: "queries"` and `compute_hours: null`, which say that
//! there are no compute-hours, no idle and no money yet. Phase 3 (O9b) adds `compute_hours` from `usage_hours`
//! and `basis: "hours"` on the same route, fields only added. The open edition never has money (section 13).
//!
//! **Who sees what:** an admin of the workspace (`manage` on it, asked of the [`HoldsCheck`]: a question, never a
//! recorded decision) sees every query; any other member only the queries they ran or acted in, so their groups are
//! their own. The answer's `scope` says which (`workspace` or `own`).
//!
//! **Parameters:** `group_by` is a comma list of `person`, `agent`, `job`, `compute`, `day` (none: totals only);
//! `from` and `to` are RFC 3339 times on the query's end, `[from, to)`, by default the 30 days before now; the
//! range is at most [`MAX_RANGE_DAYS`] days. An admin's read of a whole year scans every daily partition of
//! `query_history` in it: fine for phase 1; its point cost is set when PL3 assigns the costs.

use std::sync::Arc;

use axum::Extension;
use axum::extract::Path;
use jiff::{RoundMode, SignedDuration, Timestamp, TimestampRound, Unit};
use krishiv_platform_store::Store;
use krishiv_platform_store::clock::Clock;
use krishiv_platform_store::records::usage::{self, Grouping, UsageFigures, UsageGroup};
use krishiv_platform_types::{
    ApiError, ErrorCode, FieldProblem, PersonId, PlatformId, ServicePrincipalId, WorkspaceId,
};
use serde::{Deserialize, Serialize, Serializer};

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
    summary: "The workspace's usage in a range: totals and groups by person, agent, job, compute or day \
              (phase 1: from the query history, no compute-hours).",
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
        description: "A comma list of `person`, `agent`, `job`, `compute` and `day`: the groups the answer holds \
                      besides the totals; absent, totals only.",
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

/// The query parameters.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UsageQuery {
    /// Comma list of `person`, `agent`, `job`, `compute`, `day`.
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
    /// The queries' own time (phase 1): no compute-hours, no idle.
    Queries,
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
    /// Compute-hours: null in phase 1 (no `usage_hours` yet).
    #[schema(value_type = Option<f64>)]
    pub compute_hours: Option<f64>,
}

impl From<UsageFigures> for Figures {
    fn from(f: UsageFigures) -> Self {
        Self {
            queries: f.queries,
            wall_ns: f.wall_ns,
            cpu_ns: f.cpu_ns,
            bytes_scanned: f.bytes_scanned,
            compute_hours: None,
        }
    }
}

/// One group: a key is null when the answer is not grouped by it or the queries have none (a query of no job).
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
pub struct Group {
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
    /// The compute's id.
    pub compute: Option<String>,
    /// The compute's name.
    pub compute_name: Option<String>,
    /// The UTC day of the queries' end, `YYYY-MM-DD`.
    pub day: Option<String>,
    /// Its figures.
    #[serde(flatten)]
    pub figures: Figures,
}

impl From<UsageGroup> for Group {
    fn from(g: UsageGroup) -> Self {
        Self {
            person: g.person,
            person_name: g.person_name,
            person_kind: g.person_kind,
            agent: g.agent,
            agent_name: g.agent_name,
            job: g.job,
            compute: g.compute,
            compute_name: g.compute_name,
            day: g.day,
            figures: g.figures.into(),
        }
    }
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
    /// The group keys, in the page's order (`day`, `person`, `agent`, `job`, `compute`).
    pub group_by: Vec<String>,
    /// What the figures count (`queries` in phase 1).
    pub basis: UsageBasis,
    /// Whose queries are counted.
    pub scope: UsageScope,
    /// Compute-hours of the range: null in phase 1.
    #[schema(value_type = Option<f64>)]
    pub compute_hours: Option<f64>,
    /// The sums over every query of the range the caller may see, cut groups included.
    pub totals: Figures,
    /// The groups, by day, person, agent, job then compute; empty with no `group_by`.
    pub groups: Vec<Group>,
    /// Whether groups past [`GROUP_LIMIT`] were left out (the totals still count them).
    pub truncated: bool,
}

fn rfc3339<S: Serializer>(at: &Timestamp, s: S) -> Result<S::Ok, S::Error> {
    s.collect_str(at)
}

fn bad(field: &str, problem: impl Into<String>) -> ApiError {
    ApiError::invalid_fields(
        "The request has a bad field.",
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
            other => {
                return Err(bad(
                    "group_by",
                    format!("`{other}` is not one of person, agent, job, compute, day"),
                ));
            }
        }
    }
    let names = [
        (g.day, "day"),
        (g.person, "person"),
        (g.agent, "agent"),
        (g.job, "job"),
        (g.compute, "compute"),
    ]
    .into_iter()
    .filter(|(on, _)| *on)
    .map(|(_, name)| name.to_owned())
    .collect();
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
        }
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
        let (from, to) = range_of(query, self.clock.now())?;
        let admin = self.is_admin(caller, ws_text).await?;
        // A principal's public id is `usr_...` for a person and `sp_...` for a service principal (an agent's
        // principal too); the caller's uuid is one of them.
        let own = [
            PersonId::from_uuid(caller.principal_id).to_string(),
            ServicePrincipalId::from_uuid(caller.principal_id).to_string(),
        ];
        let mut tx = self
            .store
            .workspace(caller.org_id, ws.as_uuid())
            .await
            .map_err(store_error)?;
        let read = usage::usage(&mut tx, from, to, grouping, (!admin).then_some(&own[..]))
            .await
            .map_err(store_error)?;
        tx.rollback().await.map_err(store_error)?;
        Ok(UsageBody {
            workspace_id: ws.to_string(),
            from,
            to,
            group_by,
            basis: UsageBasis::Queries,
            scope: if admin {
                UsageScope::Workspace
            } else {
                UsageScope::Own
            },
            compute_hours: None,
            totals: read.totals.into(),
            groups: read.groups.into_iter().map(Group::from).collect(),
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
        .ok_or_else(|| ApiError::new(ErrorCode::Unauthenticated, "Sign in first."))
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
    fn group_by_takes_the_five_keys_in_the_answers_order() -> Result<(), ApiError> {
        let (g, names) = grouping_of(Some("compute, person,day,"))?;
        assert!(g.person && g.compute && g.day && !g.job && !g.agent);
        assert_eq!(names, ["day", "person", "compute"]);
        let (g, names) = grouping_of(None)?;
        assert!(!g.any());
        assert!(names.is_empty());
        let e = grouping_of(Some("team")).err();
        assert_eq!(e.map(|e| e.code()), Some(ErrorCode::InvalidRequest));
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
    fn phase_one_figures_say_no_compute_hours() -> Result<(), serde_json::Error> {
        let v = serde_json::to_value(Group::from(UsageGroup {
            person: Some("usr_a".to_owned()),
            figures: UsageFigures {
                queries: 2,
                wall_ns: 3,
                cpu_ns: 4,
                bytes_scanned: 5,
            },
            ..UsageGroup::default()
        }))?;
        assert_eq!(v["person"], "usr_a");
        assert!(v["job"].is_null());
        assert_eq!(v["queries"], 2);
        assert!(v["compute_hours"].is_null());
        Ok(())
    }
}
