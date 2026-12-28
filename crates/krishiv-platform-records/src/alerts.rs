// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Alert rules in Postgres (OP-1 piece 5, `design/platform-op1-operate.md` section 5): the checks of a rule a
//! workspace admin writes, and the rule's create, read, list, change and delete.
//!
//! Every call takes a connection inside the store's workspace transaction (row security sees one workspace). A change
//! or delete names the version it read (`If-Match`); a stale one is refused before anything is written. The rule's
//! state row is written here only on create, when the rule is enabled again and when its `params` change (`armed_at`
//! moves to now, so a rule never fires for the past); everything else in it is the evaluator's, so a pass never moves
//! the rule's `version`. A disable closes the rule's open events. A delete removes the rule's events (`kind <>
//! 'chart'`: `rule_id` names a chart alert for that kind) and the rule, whose state row goes with it.
//!
//! The run kinds wait for jobs and are refused, and `destinations` must be empty until notification channels exist.

use std::collections::{BTreeSet, HashMap};

use krishiv_platform_api::IfMatch;
use krishiv_platform_types::{ComputeId, PlatformId};
use serde::Serialize;
use serde_json::{Map, Value};
use sqlx::PgConnection;
use uuid::Uuid;

/// Most rules in one workspace.
pub const MAX_RULES: i64 = 100;
/// Most characters in a rule's name.
pub const MAX_NAME_CHARS: usize = 200;
/// The reasons a compute stops, as `computes.stop_reason` holds them.
pub const STOP_REASONS: [&str; 7] = [
    "Spec",
    "IdleStop",
    "CrashLoop",
    "CertificateUnavailable",
    "Quota",
    "QueueEviction",
    "Delete",
];
/// The principal kinds of the audit records.
pub const PRINCIPAL_KINDS: [&str; 3] = ["person", "service", "agent"];

/// What a rule watches.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A query running longer than the limit.
    QueryLong,
    /// The share of failed queries in a window over the limit.
    QueryFailures,
    /// The 95th percentile of queue waiting in a window over the limit.
    QueueWait,
    /// A compute stopped for one of the given reasons.
    ComputeStopped,
    /// One principal refused `count` times in a window.
    AccessRefused,
    /// A job's run failed (comes with jobs).
    RunFailed,
    /// A job's run ran longer than the limit (comes with jobs).
    RunLong,
}

impl Kind {
    /// The kind of a stored or requested word.
    #[must_use]
    pub fn parse(word: &str) -> Option<Self> {
        Some(match word {
            "query_long" => Self::QueryLong,
            "query_failures" => Self::QueryFailures,
            "queue_wait" => Self::QueueWait,
            "compute_stopped" => Self::ComputeStopped,
            "access_refused" => Self::AccessRefused,
            "run_failed" => Self::RunFailed,
            "run_long" => Self::RunLong,
            _ => return None,
        })
    }

    /// The word `alert_rules.kind` holds.
    #[must_use]
    pub fn word(self) -> &'static str {
        match self {
            Self::QueryLong => "query_long",
            Self::QueryFailures => "query_failures",
            Self::QueueWait => "queue_wait",
            Self::ComputeStopped => "compute_stopped",
            Self::AccessRefused => "access_refused",
            Self::RunFailed => "run_failed",
            Self::RunLong => "run_long",
        }
    }

    /// Whether `for_seconds` may be above 0: only the two windows with one subject for a rule.
    #[must_use]
    pub fn may_hold(self) -> bool {
        matches!(self, Self::QueryFailures | Self::QueueWait)
    }
}

/// A rule as a workspace admin writes it.
#[derive(Clone, Debug, PartialEq)]
pub struct RuleInput {
    /// The rule's name, 1 to [`MAX_NAME_CHARS`] characters.
    pub name: String,
    /// The kind's word.
    pub kind: String,
    /// The kind's parameters.
    pub params: Map<String, Value>,
    /// How long a window's condition must hold before an event opens.
    pub for_seconds: i64,
    /// Whether the evaluator looks at the rule.
    pub enabled: bool,
    /// Where events are sent; must be empty until channels exist.
    pub destinations: Vec<Value>,
}

/// A stored rule. `state` and `last_fired_at` of the answer are read by the route, not here.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Rule {
    /// `alr_` and 26 characters.
    pub id: String,
    /// The rule's name.
    pub name: String,
    /// The kind.
    pub kind: Kind,
    /// The kind's parameters, checked.
    pub params: Map<String, Value>,
    /// See [`RuleInput::for_seconds`].
    pub for_seconds: i64,
    /// See [`RuleInput::enabled`].
    pub enabled: bool,
    /// See [`RuleInput::destinations`].
    pub destinations: Vec<Value>,
    /// Who created the rule (a prefixed principal id).
    pub created_by: String,
    /// The `ETag`.
    pub version: u64,
}

/// A rule that cannot be written.
#[derive(Debug, thiserror::Error)]
pub enum RuleError {
    /// The name is empty or too long.
    #[error("a rule's name holds 1 to {MAX_NAME_CHARS} characters")]
    Name,
    /// No such kind.
    #[error("unknown alert kind `{0}`")]
    Kind(String),
    /// A run kind before jobs exist.
    #[error("alert kind `{0}` comes with jobs and cannot be used yet")]
    NotYet(&'static str),
    /// A parameter is missing, unknown, of the wrong type or out of its range.
    #[error("parameter `{name}` of `{kind}`: {why}")]
    Param {
        /// The kind's word.
        kind: &'static str,
        /// The parameter.
        name: String,
        /// What is wrong.
        why: String,
    },
    /// `for_seconds` out of 0 to 86400, or above 0 on a kind that must have 0.
    #[error("for_seconds must be 0 for `{0}` and 0 to 86400 for query_failures and queue_wait")]
    ForSeconds(&'static str),
    /// A destination before channels exist.
    #[error("destinations must be empty: notification channels do not exist yet")]
    Destinations,
    /// The workspace already has [`MAX_RULES`] rules.
    #[error("a workspace holds at most {MAX_RULES} alert rules")]
    Full,
    /// The `If-Match` version is not the current one.
    #[error("the rule changed since it was read")]
    Stale,
    /// A stored row does not read.
    #[error("stored alert rule `{0}` does not read")]
    Stored(String),
    /// The database failed.
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

/// One parameter's shape.
enum Param {
    /// A whole number in a range.
    Int(i64, i64),
    /// A compute id.
    Compute,
    /// A non-empty list of distinct [`STOP_REASONS`].
    Reasons,
    /// One of [`PRINCIPAL_KINDS`].
    PrincipalKind,
}

/// A kind's parameters: name, shape, required.
fn schema(kind: Kind) -> &'static [(&'static str, Param, bool)] {
    match kind {
        Kind::QueryLong => &[
            ("seconds", Param::Int(10, 604_800), true),
            ("compute", Param::Compute, false),
        ],
        Kind::QueryFailures => &[
            ("percent", Param::Int(1, 100), true),
            ("minutes", Param::Int(5, 1440), true),
            ("min_count", Param::Int(1, 10_000), true),
        ],
        Kind::QueueWait => &[
            ("seconds", Param::Int(1, 86_400), true),
            ("minutes", Param::Int(5, 1440), true),
            ("compute", Param::Compute, false),
        ],
        Kind::ComputeStopped => &[
            ("reasons", Param::Reasons, true),
            ("compute", Param::Compute, false),
        ],
        Kind::AccessRefused => &[
            ("count", Param::Int(2, 100), true),
            ("minutes", Param::Int(5, 1440), true),
            ("principal_kind", Param::PrincipalKind, false),
        ],
        Kind::RunFailed | Kind::RunLong => &[],
    }
}

fn check_param(kind: Kind, name: &str, shape: &Param, value: &Value) -> Result<(), RuleError> {
    let bad = |why: String| RuleError::Param {
        kind: kind.word(),
        name: name.to_owned(),
        why,
    };
    match shape {
        Param::Int(lo, hi) => match value.as_i64() {
            Some(n) if (*lo..=*hi).contains(&n) => Ok(()),
            _ => Err(bad(format!("a whole number from {lo} to {hi}"))),
        },
        Param::Compute => match value.as_str().and_then(compute_of) {
            Some(_) => Ok(()),
            None => Err(bad("a compute id".to_owned())),
        },
        Param::Reasons => {
            let Some(list) = value.as_array().filter(|l| !l.is_empty()) else {
                return Err(bad(format!(
                    "a non-empty list of {}",
                    STOP_REASONS.join(", ")
                )));
            };
            let mut seen = BTreeSet::new();
            for reason in list {
                match reason.as_str() {
                    Some(r) if STOP_REASONS.contains(&r) && seen.insert(r) => {}
                    _ => {
                        return Err(bad(format!(
                            "distinct values of {}",
                            STOP_REASONS.join(", ")
                        )));
                    }
                }
            }
            Ok(())
        }
        Param::PrincipalKind => match value.as_str() {
            Some(s) if PRINCIPAL_KINDS.contains(&s) => Ok(()),
            _ => Err(bad(format!("one of {}", PRINCIPAL_KINDS.join(", ")))),
        },
    }
}

/// Checks a rule before it is written and answers its kind.
///
/// # Errors
/// [`RuleError::Name`], [`RuleError::Kind`], [`RuleError::NotYet`], [`RuleError::Param`], [`RuleError::ForSeconds`]
/// or [`RuleError::Destinations`].
pub fn check(input: &RuleInput) -> Result<Kind, RuleError> {
    let chars = input.name.chars().count();
    if chars == 0 || chars > MAX_NAME_CHARS || input.name.trim().is_empty() {
        return Err(RuleError::Name);
    }
    let kind = Kind::parse(&input.kind).ok_or_else(|| RuleError::Kind(input.kind.clone()))?;
    if matches!(kind, Kind::RunFailed | Kind::RunLong) {
        return Err(RuleError::NotYet(kind.word()));
    }
    let schema = schema(kind);
    for name in input.params.keys() {
        if !schema.iter().any(|(n, _, _)| n == name) {
            return Err(RuleError::Param {
                kind: kind.word(),
                name: name.clone(),
                why: "not a parameter of this kind".to_owned(),
            });
        }
    }
    for (name, shape, required) in schema {
        match input.params.get(*name) {
            Some(value) => check_param(kind, name, shape, value)?,
            None if *required => {
                return Err(RuleError::Param {
                    kind: kind.word(),
                    name: (*name).to_owned(),
                    why: "required".to_owned(),
                });
            }
            None => {}
        }
    }
    let limit = if kind.may_hold() { 86_400 } else { 0 };
    if !(0..=limit).contains(&input.for_seconds) {
        return Err(RuleError::ForSeconds(kind.word()));
    }
    if !input.destinations.is_empty() {
        return Err(RuleError::Destinations);
    }
    Ok(kind)
}

const ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";

/// A new rule id: `alr_`, then a ULID (48 bits of milliseconds and 80 random bits) in lowercase Crockford base32.
#[must_use]
pub fn new_rule_id() -> String {
    let millis =
        u128::try_from(jiff::Timestamp::now().as_millisecond()).unwrap_or(0) & ((1 << 48) - 1);
    let random = Uuid::new_v4().as_u128() & ((1 << 80) - 1);
    let mut bits = (millis << 80) | random;
    let mut out = [0u8; 26];
    for slot in out.iter_mut().rev() {
        *slot = ALPHABET[usize::try_from(bits & 31).unwrap_or(0)];
        bits >>= 5;
    }
    let mut id = String::with_capacity(30);
    id.push_str("alr_");
    id.extend(out.iter().map(|b| char::from(*b)));
    id
}

type Row = (
    String,
    String,
    String,
    String,
    i64,
    bool,
    String,
    String,
    i64,
);

macro_rules! columns {
    () => {
        "id, name, kind, params::text, for_seconds::int8, enabled, destinations::text, created_by, version"
    };
}

fn version_of(v: i64) -> u64 {
    u64::try_from(v).unwrap_or(0)
}

fn rule_of(row: Row) -> Result<Rule, RuleError> {
    let (id, name, kind, params, for_seconds, enabled, destinations, created_by, version) = row;
    let stored = || RuleError::Stored(id.clone());
    let kind = Kind::parse(&kind).ok_or_else(stored)?;
    let params: Map<String, Value> = serde_json::from_str(&params).map_err(|_| stored())?;
    let destinations: Vec<Value> = serde_json::from_str(&destinations).map_err(|_| stored())?;
    Ok(Rule {
        id,
        name,
        kind,
        params,
        for_seconds,
        enabled,
        destinations,
        created_by,
        version: version_of(version),
    })
}

/// Creates a rule at version 1 with its state row armed now.
///
/// # Errors
/// A [`check`] error, [`RuleError::Full`] or a database error.
pub async fn create(
    conn: &mut PgConnection,
    key: (Uuid, Uuid),
    input: &RuleInput,
    created_by: &str,
) -> Result<Rule, RuleError> {
    create_with_id(conn, key, &new_rule_id(), input, created_by).await
}

/// [`create`] with the id `id` ([`new_rule_id`]), for a caller that names the rule before it exists.
///
/// # Errors
/// As [`create`].
pub async fn create_with_id(
    conn: &mut PgConnection,
    (org_id, workspace_id): (Uuid, Uuid),
    id: &str,
    input: &RuleInput,
    created_by: &str,
) -> Result<Rule, RuleError> {
    let kind = check(input)?;
    // One creator at a time in a workspace, so the count below holds until commit.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('alert_rules:' || $1::text, 0))")
        .bind(workspace_id)
        .execute(&mut *conn)
        .await?;
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM alert_rules WHERE org_id = $1 AND workspace_id = $2",
    )
    .bind(org_id)
    .bind(workspace_id)
    .fetch_one(&mut *conn)
    .await?;
    if count >= MAX_RULES {
        return Err(RuleError::Full);
    }
    let row: Row = sqlx::query_as(concat!("INSERT INTO alert_rules (org_id, workspace_id, id, name, kind, params, for_seconds, enabled, destinations, \
         created_by) VALUES ($1, $2, $3, $4, $5, $6::text::jsonb, $7, $8, $9::text::jsonb, $10) RETURNING ", columns!()))
    .bind(org_id)
    .bind(workspace_id)
    .bind(id)
    .bind(&input.name)
    .bind(kind.word())
    .bind(Value::Object(input.params.clone()).to_string())
    .bind(i32::try_from(input.for_seconds).unwrap_or(0))
    .bind(input.enabled)
    .bind(Value::Array(input.destinations.clone()).to_string())
    .bind(created_by)
    .fetch_one(&mut *conn)
    .await?;
    sqlx::query("INSERT INTO alert_rule_state (org_id, workspace_id, rule_id) VALUES ($1, $2, $3)")
        .bind(org_id)
        .bind(workspace_id)
        .bind(id)
        .execute(&mut *conn)
        .await?;
    rule_of(row)
}

/// Reads a rule; `None` for an unknown one.
///
/// # Errors
/// [`RuleError::Stored`] or a database error.
pub async fn get(
    conn: &mut PgConnection,
    (org_id, workspace_id): (Uuid, Uuid),
    id: &str,
) -> Result<Option<Rule>, RuleError> {
    let row: Option<Row> = sqlx::query_as(concat!(
        "SELECT ",
        columns!(),
        " FROM alert_rules WHERE org_id = $1 AND workspace_id = $2 AND id = $3"
    ))
    .bind(org_id)
    .bind(workspace_id)
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    row.map(rule_of).transpose()
}

/// The workspace's rules by id (at most [`MAX_RULES`], so no cursor).
///
/// # Errors
/// [`RuleError::Stored`] or a database error.
pub async fn list(
    conn: &mut PgConnection,
    (org_id, workspace_id): (Uuid, Uuid),
) -> Result<Vec<Rule>, RuleError> {
    let rows: Vec<Row> = sqlx::query_as(concat!(
        "SELECT ",
        columns!(),
        " FROM alert_rules WHERE org_id = $1 AND workspace_id = $2 ORDER BY id"
    ))
    .bind(org_id)
    .bind(workspace_id)
    .fetch_all(&mut *conn)
    .await?;
    rows.into_iter().map(rule_of).collect()
}

/// Locks a rule's row for a change or delete and checks `If-Match`; `None` for an unknown rule.
async fn lock(
    conn: &mut PgConnection,
    (org_id, workspace_id): (Uuid, Uuid),
    id: &str,
    if_match: &IfMatch,
) -> Result<Option<Rule>, RuleError> {
    let row: Option<Row> = sqlx::query_as(concat!(
        "SELECT ",
        columns!(),
        " FROM alert_rules WHERE org_id = $1 AND workspace_id = $2 AND id = $3 FOR UPDATE"
    ))
    .bind(org_id)
    .bind(workspace_id)
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(rule) = row.map(rule_of).transpose()? else {
        return Ok(None);
    };
    if if_match.check(rule.version).is_err() {
        return Err(RuleError::Stale);
    }
    Ok(Some(rule))
}

/// A change of a rule: each field left `None` is kept. The kind never changes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RuleChange {
    /// A new name.
    pub name: Option<String>,
    /// New parameters, replacing all of them.
    pub params: Option<Map<String, Value>>,
    /// A new [`RuleInput::for_seconds`].
    pub for_seconds: Option<i64>,
    /// Disables or enables the rule.
    pub enabled: Option<bool>,
    /// New destinations.
    pub destinations: Option<Vec<Value>>,
    /// The computes the caller manages, when the caller may not see every compute: a `compute` the rule holds that
    /// is not among them stays when new `params` leave it out, so a caller cannot widen a rule they were shown
    /// without its compute. `None`: the caller sees every compute, and new `params` replace all of them.
    pub managed: Option<Vec<String>>,
}

/// Whether `compute`, as a rule's parameter holds it (`cmp_...` or a UUID), is one of `managed` (UUIDs or ids).
#[must_use]
pub fn sees_compute(managed: &[String], compute: &str) -> bool {
    let uuid = compute_of(compute).map(|id| id.to_string());
    managed
        .iter()
        .any(|m| m == compute || uuid.as_deref() == Some(m.as_str()))
}

/// The id of the compute a rule's `compute` parameter names.
pub(crate) fn compute_of(word: &str) -> Option<uuid::Uuid> {
    word.parse::<ComputeId>()
        .map(|id| id.as_uuid())
        .ok()
        .or_else(|| word.parse().ok())
}

/// New `params`, with the rule's `compute` added back when the caller does not see it and `params` leave it out.
fn kept_compute(
    params: &Map<String, Value>,
    before: &Map<String, Value>,
    managed: Option<&[String]>,
) -> Map<String, Value> {
    let mut params = params.clone();
    if let (Some(managed), Some(compute)) = (managed, before.get("compute"))
        && !params.contains_key("compute")
        && compute.as_str().is_none_or(|c| !sees_compute(managed, c))
    {
        params.insert("compute".to_owned(), compute.clone());
    }
    params
}

/// Applies `change` to a rule under `If-Match`, the rule's row locked; `None` for an unknown rule. A change that
/// changes nothing writes nothing and answers the rule at its version. Arms the rule again when it is enabled again
/// or its `params` change, and closes its open events when it is disabled.
///
/// # Errors
/// [`RuleError::Stale`], a [`check`] error of the changed rule, or a database error.
pub async fn update(
    conn: &mut PgConnection,
    (org_id, workspace_id): (Uuid, Uuid),
    id: &str,
    if_match: &IfMatch,
    change: &RuleChange,
) -> Result<Option<Rule>, RuleError> {
    let Some(before) = lock(conn, (org_id, workspace_id), id, if_match).await? else {
        return Ok(None);
    };
    let input = RuleInput {
        name: change.name.clone().unwrap_or_else(|| before.name.clone()),
        kind: before.kind.word().to_owned(),
        params: match &change.params {
            Some(params) => kept_compute(params, &before.params, change.managed.as_deref()),
            None => before.params.clone(),
        },
        for_seconds: change.for_seconds.unwrap_or(before.for_seconds),
        enabled: change.enabled.unwrap_or(before.enabled),
        destinations: change
            .destinations
            .clone()
            .unwrap_or_else(|| before.destinations.clone()),
    };
    check(&input)?;
    if input.name == before.name
        && input.params == before.params
        && input.for_seconds == before.for_seconds
        && input.enabled == before.enabled
        && input.destinations == before.destinations
    {
        return Ok(Some(before));
    }
    let row: Row = sqlx::query_as(concat!("UPDATE alert_rules SET name = $4, params = $5::text::jsonb, for_seconds = $6, enabled = $7, \
         destinations = $8::text::jsonb, version = version + 1, updated_at = statement_timestamp() \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 RETURNING ", columns!()))
    .bind(org_id)
    .bind(workspace_id)
    .bind(id)
    .bind(&input.name)
    .bind(Value::Object(input.params.clone()).to_string())
    .bind(i32::try_from(input.for_seconds).unwrap_or(0))
    .bind(input.enabled)
    .bind(Value::Array(input.destinations.clone()).to_string())
    .fetch_one(&mut *conn)
    .await?;
    let after = rule_of(row)?;
    if after.enabled && (!before.enabled || before.params != after.params) {
        sqlx::query(
            "UPDATE alert_rule_state SET armed_at = statement_timestamp(), holds_since = NULL \
             WHERE org_id = $1 AND workspace_id = $2 AND rule_id = $3",
        )
        .bind(org_id)
        .bind(workspace_id)
        .bind(id)
        .execute(&mut *conn)
        .await?;
    }
    if before.enabled && !after.enabled {
        sqlx::query(
            "UPDATE alert_events SET resolved_at = greatest(fired_at, statement_timestamp()) \
             WHERE org_id = $1 AND workspace_id = $2 AND kind <> 'chart' AND rule_id = $3 AND resolved_at IS NULL",
        )
        .bind(org_id)
        .bind(workspace_id)
        .bind(id)
        .execute(&mut *conn)
        .await?;
        sqlx::query(
            "UPDATE alert_rule_state SET holds_since = NULL WHERE org_id = $1 AND workspace_id = $2 AND rule_id = $3",
        )
        .bind(org_id)
        .bind(workspace_id)
        .bind(id)
        .execute(&mut *conn)
        .await?;
    }
    Ok(Some(after))
}

/// Deletes a rule under `If-Match` with its events and state. `false` for an unknown rule.
///
/// # Errors
/// [`RuleError::Stale`] or a database error.
pub async fn delete(
    conn: &mut PgConnection,
    (org_id, workspace_id): (Uuid, Uuid),
    id: &str,
    if_match: &IfMatch,
) -> Result<bool, RuleError> {
    if lock(conn, (org_id, workspace_id), id, if_match)
        .await?
        .is_none()
    {
        return Ok(false);
    }
    sqlx::query("DELETE FROM alert_events WHERE org_id = $1 AND workspace_id = $2 AND kind <> 'chart' AND rule_id = $3")
        .bind(org_id)
        .bind(workspace_id)
        .bind(id)
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM alert_rules WHERE org_id = $1 AND workspace_id = $2 AND id = $3")
        .bind(org_id)
        .bind(workspace_id)
        .bind(id)
        .execute(&mut *conn)
        .await?;
    Ok(true)
}

/// What the evaluator wrote of a rule, for its answer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Standing {
    /// The rule has an open event.
    pub firing: bool,
    /// When it last fired, in microseconds since the epoch.
    pub last_fired_at: Option<i64>,
}

/// The standing of each rule of `ids` that has a state row.
///
/// # Errors
/// A database error.
pub async fn standing(
    conn: &mut PgConnection,
    (org_id, workspace_id): (Uuid, Uuid),
    ids: &[String],
) -> Result<HashMap<String, Standing>, RuleError> {
    let rows: Vec<(String, Option<i64>, bool)> = sqlx::query_as(
        "SELECT s.rule_id, (extract(epoch FROM s.last_fired_at) * 1000000)::bigint, EXISTS (SELECT 1 FROM \
         alert_events e WHERE e.org_id = s.org_id AND e.workspace_id = s.workspace_id AND e.kind <> 'chart' AND \
         e.rule_id = s.rule_id AND e.resolved_at IS NULL) FROM alert_rule_state s WHERE s.org_id = $1 AND \
         s.workspace_id = $2 AND s.rule_id = ANY($3)",
    )
    .bind(org_id)
    .bind(workspace_id)
    .bind(ids)
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, last_fired_at, firing)| {
            (
                id,
                Standing {
                    firing,
                    last_fired_at,
                },
            )
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn input(kind: &str, params: Value) -> RuleInput {
        RuleInput {
            name: "Slow queries".to_owned(),
            kind: kind.to_owned(),
            params: params.as_object().cloned().unwrap_or_default(),
            for_seconds: 0,
            enabled: true,
            destinations: Vec::new(),
        }
    }

    #[test]
    fn each_kind_takes_its_parameters() {
        let ok = [
            ("query_long", json!({"seconds": 600})),
            (
                "query_long",
                json!({"seconds": 10, "compute": "00000000-0000-7000-8000-000000000001"}),
            ),
            (
                "query_failures",
                json!({"percent": 5, "minutes": 15, "min_count": 20}),
            ),
            ("queue_wait", json!({"seconds": 30, "minutes": 5})),
            (
                "compute_stopped",
                json!({"reasons": ["CrashLoop", "Quota"]}),
            ),
            (
                "access_refused",
                json!({"count": 2, "minutes": 1440, "principal_kind": "service"}),
            ),
        ];
        for (kind, params) in ok {
            assert_eq!(
                check(&input(kind, params.clone())).map(Kind::word).ok(),
                Some(kind),
                "{kind} {params}"
            );
        }
    }

    #[test]
    fn bad_parameters_are_refused() {
        let bad = [
            ("query_long", json!({})),
            ("query_long", json!({"seconds": 9})),
            ("query_long", json!({"seconds": 604_801})),
            ("query_long", json!({"seconds": 60, "minutes": 5})),
            ("query_long", json!({"seconds": "60"})),
            ("query_long", json!({"seconds": 60, "compute": ""})),
            ("query_long", json!({"seconds": 60, "compute": "cmp_1"})),
            (
                "query_failures",
                json!({"percent": 0, "minutes": 15, "min_count": 1}),
            ),
            ("queue_wait", json!({"seconds": 30, "minutes": 1441})),
            ("compute_stopped", json!({"reasons": []})),
            ("compute_stopped", json!({"reasons": ["Quota", "Quota"]})),
            ("compute_stopped", json!({"reasons": ["Crashed"]})),
            ("access_refused", json!({"count": 1, "minutes": 5})),
            (
                "access_refused",
                json!({"count": 3, "minutes": 5, "principal_kind": "robot"}),
            ),
        ];
        for (kind, params) in bad {
            assert!(
                matches!(
                    check(&input(kind, params.clone())),
                    Err(RuleError::Param { .. })
                ),
                "{kind} {params}"
            );
        }
    }

    #[test]
    fn for_seconds_only_on_windows_with_one_subject() {
        let mut held = input("queue_wait", json!({"seconds": 30, "minutes": 5}));
        held.for_seconds = 86_400;
        assert!(check(&held).is_ok());
        held.for_seconds = 86_401;
        assert!(matches!(
            check(&held),
            Err(RuleError::ForSeconds("queue_wait"))
        ));
        held.for_seconds = -1;
        assert!(matches!(check(&held), Err(RuleError::ForSeconds(_))));
        for (kind, params) in [
            ("query_long", json!({"seconds": 600})),
            ("compute_stopped", json!({"reasons": ["Spec"]})),
            ("access_refused", json!({"count": 2, "minutes": 5})),
        ] {
            let mut rule = input(kind, params);
            rule.for_seconds = 60;
            assert!(matches!(check(&rule), Err(RuleError::ForSeconds(k)) if k == kind));
        }
    }

    #[test]
    fn names_kinds_and_destinations() {
        let mut rule = input("query_long", json!({"seconds": 600}));
        rule.destinations = vec![json!({"channel": "ops"})];
        assert!(matches!(check(&rule), Err(RuleError::Destinations)));
        for name in [String::new(), "  ".to_owned(), "x".repeat(201)] {
            let mut rule = input("query_long", json!({"seconds": 600}));
            rule.name = name;
            assert!(matches!(check(&rule), Err(RuleError::Name)));
        }
        assert!(matches!(
            check(&input("cpu_high", json!({}))),
            Err(RuleError::Kind(_))
        ));
        assert!(matches!(
            check(&input("run_failed", json!({}))),
            Err(RuleError::NotYet("run_failed"))
        ));
        assert!(matches!(
            check(&input("run_long", json!({}))),
            Err(RuleError::NotYet("run_long"))
        ));
    }

    #[test]
    fn rule_ids_fit_the_column_and_sort_by_time() {
        let a = new_rule_id();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let b = new_rule_id();
        for id in [&a, &b] {
            assert_eq!(id.len(), 30);
            assert!(id.starts_with("alr_"));
            assert!(id[4..].bytes().all(|c| ALPHABET.contains(&c)), "{id}");
        }
        assert!(a < b, "{a} {b}");
        for word in [
            "query_long",
            "query_failures",
            "queue_wait",
            "compute_stopped",
            "access_refused",
            "run_failed",
            "run_long",
        ] {
            assert_eq!(Kind::parse(word).map(Kind::word), Some(word));
        }
    }
}
