// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `GET /api/v1/w/{ws}/failure-causes`: for each week, how many of a workspace's failed queries the diagnosis rules
//! explained, how many they could not, and which error classes the unexplained ones have (the candidates for new
//! rules).
//!
//! **What counts as a failure**: a `failed` end, and a `cancelled` one that diagnosis gave a cause other than
//! `cancelled_by_person` (a time limit, a full quota). A cancelled end without a diagnosis does not count: most
//! are a person's.
//!
//! - **Explained**: the stored cause is a word other than `unknown`.
//! - **Not explained**: the stored cause is `unknown`: no rule covered it.
//! - **Undiagnosed**: no diagnosis is stored for exactly that history row (diagnosis runs minutes after the end).
//!
//! The causes are the stored ones, as in the health figures: a rule added later does not change the counts of failures
//! diagnosed before it. Rules only: no model classifies a failure, so there is no such share.
//!
//! **Weeks** run from Monday 00:00 UTC, by the database's clock. History older than its retention period is gone, so
//! a week wholly before it is left out, never shown as a week without failures, and the week it cuts is marked
//! `partly_kept`.
//!
//! The answer holds counts, fixed words and well-formed error classes only: no query, person or statement text, so
//! it is the same for every member of the workspace.

use std::collections::BTreeMap;

use axum::Extension;
use axum::extract::Path;
use jiff::SignedDuration;
use krishiv_platform_api::health::FailureCount;
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Audit, Caller, Credential, HttpError, Method, MountError,
    RouteEntry, TextParam, store_error, time_text,
};
use krishiv_platform_store::records::retention::POSTGRES_DAYS;
use krishiv_platform_store::records::settings::{self, Class};
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_types::{ApiError, ErrorCode, FieldProblem};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::diagnosis::Cause;
use crate::figures::{ERROR_CLASS_FORM, ERROR_CLASS_MAX};
use crate::queries::{signed_in, workspace_of};

/// The weeks an answer covers when the request names none, the current one included.
pub const DEFAULT_WEEKS: u32 = 4;

/// The most weeks a request may ask for.
pub const MAX_WEEKS: u32 = 12;

/// How many error classes of unexplained failures the answer holds at most.
pub const TOP_UNEXPLAINED: i64 = 10;

/// The longest one statement of the read may run.
pub const STATEMENT_TIMEOUT: SignedDuration = SignedDuration::from_secs(5);

const DAY_US: i64 = 24 * 60 * 60 * 1_000_000;
const WEEK_US: i64 = 7 * DAY_US;
/// The first Monday of the Unix epoch, 1970-01-05.
const FIRST_MONDAY_US: i64 = 4 * DAY_US;

/// How many failures the rules explained, by week.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct RuleCoverage {
    /// When it was read (RFC 3339).
    pub checked_at: String,
    /// How many days of query history are certain to be here still (at most 30); absent when all of it is kept.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kept_days: Option<i32>,
    /// The weeks with kept history, the current one first.
    pub weeks: Vec<CoverageWeek>,
    /// The most frequent error classes of the failures no rule explained, over all these weeks, the most frequent
    /// first.
    pub unexplained_classes: Vec<FailureCount>,
}

/// One week's failures.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct CoverageWeek {
    /// The week's Monday, 00:00 UTC (RFC 3339).
    pub starts_at: String,
    /// The next Monday, 00:00 UTC (RFC 3339).
    pub ends_at: String,
    /// Whether the week is still running.
    pub current: bool,
    /// Whether part of the week is older than the kept history, so its counts are too low.
    pub partly_kept: bool,
    /// Every failure: `explained`, `unexplained` and `undiagnosed` together.
    pub failures: i64,
    /// Failures a rule explained, by the rules of the time each was diagnosed.
    pub explained: i64,
    /// Failures no rule explained when they were diagnosed (their cause is `unknown`).
    pub unexplained: i64,
    /// Failures without a diagnosis yet.
    pub undiagnosed: i64,
    /// The causes of the explained failures, the most frequent first.
    pub causes: Vec<CauseCount>,
}

/// How many failures had a cause.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct CauseCount {
    /// The cause's fixed word (`query_error`, `time_limit`).
    pub cause: String,
    /// The failures with it.
    pub count: i64,
}

/// `GET /api/v1/w/{ws}/failure-causes`.
pub static GET_FAILURE_CAUSES: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/failure-causes",
    Credential::Needs {
        verb: "use",
        resource_kind: "workspace",
    },
    Audit::ReadNotRecorded,
)
.phase(2)
.text_query(&[TextParam {
    name: "weeks",
    description: "How many weeks to answer, the current one included: 1 to 12, 4 when absent.",
    values: &[],
    format: None,
}])
.doc(Doc {
    operation_id: "get_failure_causes",
    summary: "How many of a workspace's failed queries the diagnosis rules explained, by week, with the causes and \
              the most frequent error classes of the failures no rule explained.",
    request: None,
    answers: &[Answer::json(
        200,
        "The weeks with kept history, the current one first.",
        schema::<RuleCoverage>,
    )],
});

/// The module's entries, for the public table.
#[must_use]
pub fn rule_coverage_entries() -> Vec<&'static RouteEntry> {
    vec![&GET_FAILURE_CAUSES]
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CoverageQuery {
    weeks: Option<u32>,
}

/// The number of weeks asked for.
fn weeks_of(query: &CoverageQuery) -> Result<u32, ApiError> {
    let weeks = query.weeks.unwrap_or(DEFAULT_WEEKS);
    if (1..=MAX_WEEKS).contains(&weeks) {
        Ok(weeks)
    } else {
        Err(ApiError::invalid_fields(
            "The request has a bad field.",
            vec![FieldProblem {
                field: "weeks".to_owned(),
                problem: format!("is from 1 to {MAX_WEEKS}"),
            }],
        ))
    }
}

/// The Monday 00:00 UTC at or before `at`, both in microseconds since the epoch.
const fn monday(at: i64) -> i64 {
    at - (at - FIRST_MONDAY_US).rem_euclid(WEEK_US)
}

/// The weeks of an answer: which ones have kept history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Span {
    /// The current week's Monday.
    this_week: i64,
    /// Where the read starts: the first asked week's Monday, or where the kept history begins if that is later.
    since: i64,
}

impl Span {
    fn new(now: i64, weeks: u32, kept_days: Option<i32>) -> Self {
        let this_week = monday(now);
        let asked = this_week - (i64::from(weeks) - 1) * WEEK_US;
        let kept = kept_days.map(|d| now - i64::from(d) * DAY_US);
        Self {
            this_week,
            since: kept.map_or(asked, |k| k.max(asked)),
        }
    }

    /// The Mondays of the weeks with kept history, the current one first.
    fn mondays(self) -> impl Iterator<Item = i64> {
        let first = monday(self.since);
        std::iter::successors(Some(self.this_week), |m| Some(m - WEEK_US))
            .take_while(move |m| *m >= first)
    }
}

/// One week's counts by stored cause (`None`: undiagnosed), as the statement groups them.
type Counts = BTreeMap<Option<String>, i64>;

fn week_of(monday: i64, span: Span, counts: Counts) -> Result<CoverageWeek, ApiError> {
    let mut week = CoverageWeek {
        starts_at: time_text(monday)?,
        ends_at: time_text(monday + WEEK_US)?,
        current: monday == span.this_week,
        partly_kept: monday < span.since,
        failures: 0,
        explained: 0,
        unexplained: 0,
        undiagnosed: 0,
        causes: Vec::new(),
    };
    for (cause, count) in counts {
        week.failures += count;
        match cause {
            None => week.undiagnosed += count,
            Some(c) if c == Cause::Unknown.as_str() => week.unexplained += count,
            Some(cause) => {
                week.explained += count;
                week.causes.push(CauseCount { cause, count });
            }
        }
    }
    // The map is ordered by word and the sort is stable: equal counts stay in the words' order.
    week.causes.sort_by_key(|c| std::cmp::Reverse(c.count));
    Ok(week)
}

/// The failures since `$2` (microseconds), each with its own diagnosis's cause. `$1` is the organization, `$3` the
/// word of a person's cancel; the workspace is the transaction's setting.
macro_rules! failures {
    () => {
        "\
    SELECT h.ended_at, h.error_class, d.cause \
    FROM query_history h \
    LEFT JOIN query_diagnoses d \
      ON d.org_id = h.org_id AND d.workspace_id = h.workspace_id AND d.compute_id = h.compute_id \
     AND d.session_id = h.session_id AND d.query_id = h.query_id AND d.ended_at = h.ended_at \
     AND d.history_order = h.insert_order \
    WHERE h.org_id = $1 \
      AND h.workspace_id = nullif(current_setting('krishiv.workspace_id', true), '')::uuid \
      AND h.ended_at >= to_timestamp(0) + $2 * interval '1 microsecond' \
      AND (h.state = 'failed' OR (h.state = 'cancelled' AND d.cause <> $3))"
    };
}

/// The report over a store.
#[derive(Debug, Clone)]
pub struct RuleCoverageReport {
    store: Store,
}

impl RuleCoverageReport {
    /// Over `store`.
    #[must_use]
    pub const fn new(store: Store) -> Self {
        Self { store }
    }

    /// The last `weeks` weeks of workspace `ws` of `org`.
    ///
    /// # Errors
    /// `404` for a workspace that does not exist, `503` when the database is unreachable or a statement ran past
    /// [`STATEMENT_TIMEOUT`], `500` for any other failure of it.
    pub async fn read(&self, org: Uuid, ws: Uuid, weeks: u32) -> Result<RuleCoverage, ApiError> {
        let mut tx = self.store.workspace(org, ws).await.map_err(store_error)?;
        let now: i64 = sqlx::query_scalar(
            "SELECT (extract(epoch FROM now()) * 1000000)::bigint \
             FROM set_config('statement_timeout', $1, true)",
        )
        .bind(STATEMENT_TIMEOUT.as_millis().to_string())
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| read_error(e.into()))?;
        let period = settings::period(&mut tx, Class::History)
            .await
            .map_err(read_error)?
            .ok_or_else(|| ApiError::not_found().with_cause("the workspace has no row"))?;
        let kept_days = period.days.map(|d| d.min(POSTGRES_DAYS));
        let span = Span::new(now, weeks, kept_days);

        let counts: Vec<(i64, Option<String>, i64)> = sqlx::query_as(concat!(
            "WITH f AS (",
            failures!(),
            ") \
             SELECT (extract(epoch FROM date_trunc('week', ended_at, 'UTC')) * 1000000)::bigint AS week, \
                    cause, count(*) \
             FROM f GROUP BY week, cause"
        ))
        .bind(org)
        .bind(span.since)
        .bind(Cause::CancelledByPerson.as_str())
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| read_error(e.into()))?;
        let classes: Vec<(String, i64)> = sqlx::query_as(concat!(
            "WITH f AS (",
            failures!(),
            ") \
             SELECT error_class, count(*) FROM f \
             WHERE cause = $4 AND length(error_class) <= $5 AND error_class ~ $6 \
             GROUP BY error_class ORDER BY count(*) DESC, error_class LIMIT $7"
        ))
        .bind(org)
        .bind(span.since)
        .bind(Cause::CancelledByPerson.as_str())
        .bind(Cause::Unknown.as_str())
        .bind(ERROR_CLASS_MAX)
        .bind(ERROR_CLASS_FORM)
        .bind(TOP_UNEXPLAINED)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| read_error(e.into()))?;
        tx.rollback().await.map_err(store_error)?;

        let mut by_week: BTreeMap<i64, Counts> = BTreeMap::new();
        for (week, cause, count) in counts {
            by_week.entry(week).or_default().insert(cause, count);
        }
        Ok(RuleCoverage {
            checked_at: time_text(now)?,
            kept_days,
            weeks: span
                .mondays()
                .map(|m| week_of(m, span, by_week.remove(&m).unwrap_or_default()))
                .collect::<Result<_, _>>()?,
            unexplained_classes: classes
                .into_iter()
                .map(|(error_class, count)| FailureCount { error_class, count })
                .collect(),
        })
    }
}

/// `503` for a statement the time limit stopped (`query_canceled`), else as [`store_error`].
fn read_error(error: StoreError) -> ApiError {
    match &error {
        StoreError::Database(sqlx::Error::Database(d)) if d.code().as_deref() == Some("57014") => {
            ApiError::new(
                ErrorCode::Unavailable,
                "Counting the failures took too long.",
            )
            .with_hint("Ask for fewer weeks, or retry later.")
            .with_cause("a statement of the failure causes ran past its time limit")
        }
        _ => store_error(error),
    }
}

/// Mounts [`rule_coverage_entries`] on `router`, answered from `report`. The router needs the access check
/// ([`ApiRouter::access`]).
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount_rule_coverage<S>(
    router: ApiRouter<S>,
    report: &RuleCoverageReport,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let report = report.clone();
    router.mount(
        &GET_FAILURE_CAUSES,
        move |caller: Option<Extension<Caller>>,
              Path(ws): Path<String>,
              ApiQuery(query): ApiQuery<CoverageQuery>| async move {
            let caller = signed_in(caller).map_err(HttpError)?;
            let ws = workspace_of(&ws).map_err(HttpError)?;
            let weeks = weeks_of(&query).map_err(HttpError)?;
            report
                .read(caller.org_id, ws, weeks)
                .await
                .map(ApiJson)
                .map_err(HttpError)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tuesday 2026-12-22 12:00 UTC.
    const NOW: i64 = 1_797_940_800_000_000;
    /// Monday 2026-12-21 00:00 UTC.
    const MONDAY: i64 = 1_797_811_200_000_000;

    #[test]
    fn a_week_starts_on_monday_in_utc() {
        assert_eq!(time_text(NOW).ok().as_deref(), Some("2026-12-22T12:00:00Z"));
        assert_eq!(monday(NOW), MONDAY);
        assert_eq!(monday(MONDAY), MONDAY);
        assert_eq!(monday(MONDAY - 1), MONDAY - WEEK_US);
        assert_eq!(monday(0), FIRST_MONDAY_US - WEEK_US);
    }

    #[test]
    fn weeks_before_the_kept_history_are_left_out_and_the_cut_one_is_marked() {
        let all = Span::new(NOW, 3, None);
        assert_eq!(
            all.mondays().collect::<Vec<_>>(),
            [MONDAY, MONDAY - WEEK_US, MONDAY - 2 * WEEK_US]
        );
        assert_eq!(all.since, MONDAY - 2 * WEEK_US);
        // 30 days before 12-22 is 11-22, a Sunday: its week began on 11-16.
        let month = Span::new(NOW, 12, Some(30));
        assert_eq!(month.mondays().count(), 6);
        assert_eq!(month.mondays().last(), Some(MONDAY - 5 * WEEK_US));
        assert_eq!(month.since, NOW - 30 * DAY_US);
        // One day (a trial): Monday noon is after this week's start.
        let day = Span::new(NOW, 4, Some(1));
        assert_eq!(day.mondays().collect::<Vec<_>>(), [MONDAY]);
        let cut = |m, s| week_of(m, s, Counts::new()).map(|w| w.partly_kept).ok();
        assert_eq!(cut(MONDAY, day), Some(true));
        assert_eq!(cut(MONDAY, month), Some(false));
        assert_eq!(cut(MONDAY - 5 * WEEK_US, month), Some(true));
        assert_eq!(cut(MONDAY - 2 * WEEK_US, all), Some(false));
    }

    #[test]
    fn the_number_of_weeks_has_a_default_and_limits() {
        let ask = |weeks| weeks_of(&CoverageQuery { weeks }).ok();
        assert_eq!(ask(None), Some(DEFAULT_WEEKS));
        assert_eq!(ask(Some(1)), Some(1));
        assert_eq!(ask(Some(MAX_WEEKS)), Some(MAX_WEEKS));
        assert_eq!(ask(Some(0)), None);
        assert_eq!(ask(Some(MAX_WEEKS + 1)), None);
    }

    #[test]
    fn a_failure_other_than_the_time_limit_is_not_called_slow() {
        let error = read_error(StoreError::Database(sqlx::Error::RowNotFound));
        assert_ne!(error.message(), "Counting the failures took too long.");
        assert!(error.cause().is_some());
    }
}
