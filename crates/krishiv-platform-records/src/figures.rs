// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The figures of a workspace's ended queries over a window (OP-1 piece 4), which health reads now and the alert
//! rules (piece 5) next: the ends by state, the failures for a cause that is not the query's own, the failures
//! diagnosis has not reached, the queue wait's 95th percentile and the most frequent error classes.
//!
//! **One grouped read from the history rows**, each joined to the diagnosis of exactly that row (its `ended_at` and
//! `insert_order`); it never counts `query_diagnoses` alone, so a diagnosis of a replaced row counts for nothing.
//!
//! - **Not the query's own**: a stored cause outside [`OWN_CAUSES`]. `unknown` counts as not the query's own: nobody
//!   has shown that it is (D9). A workspace where people type wrong SQL is healthy (D5).
//! - **Undiagnosed**: failed or cancelled rows that ended more than [`UNDIAGNOSED_AFTER`] ago and have no diagnosis,
//!   leaving out those with a due row less than [`OVERDUE_GRACE`] overdue (an end that has only just arrived). Only
//!   rows inside the window count, so old rows the first pass has not reached yet change nothing (D8).
//!
//! It runs in the caller's workspace transaction (row security), reads only numbers, states, causes and error
//! classes, and writes nothing.

use jiff::SignedDuration;
use krishiv_platform_store::{StoreError, TenantTx};
use uuid::Uuid;

use crate::diagnosis::Cause;

/// The causes that are the query's own: its statement, its data, its author's access, or a person cancelled it.
pub const OWN_CAUSES: [Cause; 5] = [
    Cause::QueryError,
    Cause::DataError,
    Cause::Permission,
    Cause::NotFound,
    Cause::CancelledByPerson,
];

/// A failed or cancelled end without a diagnosis counts as undiagnosed once it ended this long ago.
pub const UNDIAGNOSED_AFTER: SignedDuration = SignedDuration::from_mins(5);

/// An end whose due row is less than this overdue does not count as undiagnosed.
pub const OVERDUE_GRACE: SignedDuration = SignedDuration::from_mins(3);

/// How many error classes [`QueryFigures::top_failures`] holds at most.
pub const TOP_FAILURES: i64 = 5;

/// The longest error class [`QueryFigures::top_failures`] shows.
pub const ERROR_CLASS_MAX: i32 = 128;

/// A well-formed error class (`DIVIDE_BY_ZERO`, `INVALID_ARRAY_INDEX.IN_ELEMENT_AT`). The class comes from the
/// engine's event as text; one that is not of this form, or longer than [`ERROR_CLASS_MAX`], is not shown (its end
/// still counts as failed).
pub const ERROR_CLASS_FORM: &str = "^[A-Z][A-Z0-9_]*(\\.[A-Z0-9_]+)*$";

/// The figures of the queries that ended in a window.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueryFigures {
    /// Ends in state `finished`.
    pub finished: i64,
    /// Ends in state `failed`.
    pub failed: i64,
    /// Ends in state `cancelled`.
    pub cancelled: i64,
    /// Failed or cancelled ends whose stored cause is not the query's own.
    pub not_own: i64,
    /// Failed or cancelled ends diagnosis has not reached (see the module's note).
    pub undiagnosed: i64,
    /// The 95th percentile of the queue wait of the ends that have one, in milliseconds.
    pub queue_wait_p95_ms: Option<i64>,
    /// The most frequent well-formed error classes of the failed ends ([`ERROR_CLASS_FORM`]), the most frequent
    /// first, then by class.
    pub top_failures: Vec<(String, i64)>,
}

impl QueryFigures {
    /// Every end in the window.
    #[must_use]
    pub const fn ended(&self) -> i64 {
        self.finished
            .saturating_add(self.failed)
            .saturating_add(self.cancelled)
    }
}

/// The words of [`OWN_CAUSES`] as stored.
pub(crate) fn own_words() -> Vec<&'static str> {
    OWN_CAUSES.iter().map(|c| c.as_str()).collect()
}

/// The history rows of the window that the platform's own collector or statement path wrote (a registered compute's
/// claims are not figures of the platform), each with its own diagnosis's cause and whether a young due row waits for it.
/// `$1` the organization, `$2` the window in seconds; the workspace is the transaction's setting.
macro_rules! window_rows {
    () => {
        "\
    SELECT h.state, h.error_class, h.queued_ns, h.ended_at, d.cause, \
           EXISTS (SELECT 1 FROM query_diagnoses_due q \
                   WHERE q.org_id = h.org_id AND q.workspace_id = h.workspace_id \
                     AND q.compute_id = h.compute_id AND q.session_id = h.session_id \
                     AND q.query_id = h.query_id AND q.ended_at = h.ended_at \
                     AND q.due_at > now() - make_interval(secs => $4)) AS young_due \
    FROM query_history h \
    LEFT JOIN query_diagnoses d \
      ON d.org_id = h.org_id AND d.workspace_id = h.workspace_id AND d.compute_id = h.compute_id \
     AND d.session_id = h.session_id AND d.query_id = h.query_id AND d.ended_at = h.ended_at \
     AND d.history_order = h.insert_order \
    WHERE h.org_id = $1 \
      AND h.workspace_id = nullif(current_setting('krishiv.workspace_id', true), '')::uuid \
      AND h.reported_by = 'platform' \
      AND h.ended_at >= now() - make_interval(secs => $2)"
    };
}

/// The figures of the queries of the transaction's workspace in `org_id` that ended in the last `window`.
///
/// # Errors
/// A database refusal, or a statement past the transaction's `statement_timeout`.
pub async fn query_figures(
    tx: &mut TenantTx,
    org_id: Uuid,
    window: SignedDuration,
) -> Result<QueryFigures, StoreError> {
    let window_s = window.as_secs_f64();
    let counts: (i64, i64, i64, i64, i64, Option<i64>) = sqlx::query_as(concat!(
        "WITH w AS (",
        window_rows!(),
        ") \
         SELECT count(*) FILTER (WHERE state = 'finished'), \
                count(*) FILTER (WHERE state = 'failed'), \
                count(*) FILTER (WHERE state = 'cancelled'), \
                count(*) FILTER (WHERE state IN ('failed', 'cancelled') AND cause IS NOT NULL \
                                   AND NOT (cause = ANY($3))), \
                count(*) FILTER (WHERE state IN ('failed', 'cancelled') AND cause IS NULL \
                                   AND ended_at < now() - make_interval(secs => $5) AND NOT young_due), \
                (percentile_disc(0.95) WITHIN GROUP (ORDER BY queued_ns)) / 1000000 \
         FROM w"
    ))
    .bind(org_id)
    .bind(window_s)
    .bind(own_words())
    .bind(OVERDUE_GRACE.as_secs_f64())
    .bind(UNDIAGNOSED_AFTER.as_secs_f64())
    .fetch_one(&mut **tx)
    .await?;
    let top_failures: Vec<(String, i64)> = sqlx::query_as(
        "SELECT error_class, count(*) FROM query_history \
         WHERE org_id = $1 \
           AND workspace_id = nullif(current_setting('krishiv.workspace_id', true), '')::uuid \
           AND reported_by = 'platform' \
           AND ended_at >= now() - make_interval(secs => $2) \
           AND state = 'failed' AND error_class IS NOT NULL \
           AND length(error_class) <= $4 AND error_class ~ $5 \
         GROUP BY error_class ORDER BY count(*) DESC, error_class LIMIT $3",
    )
    .bind(org_id)
    .bind(window_s)
    .bind(TOP_FAILURES)
    .bind(ERROR_CLASS_MAX)
    .bind(ERROR_CLASS_FORM)
    .fetch_all(&mut **tx)
    .await?;
    let (finished, failed, cancelled, not_own, undiagnosed, queue_wait_p95_ms) = counts;
    Ok(QueryFigures {
        finished,
        failed,
        cancelled,
        not_own,
        undiagnosed,
        queue_wait_p95_ms,
        top_failures,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_causes_are_stored_words() {
        assert_eq!(
            own_words(),
            [
                "query_error",
                "data_error",
                "permission",
                "not_found",
                "cancelled_by_person"
            ]
        );
    }

    #[test]
    fn ended_adds_the_three_states() {
        let f = QueryFigures {
            finished: 3,
            failed: 2,
            cancelled: 1,
            ..QueryFigures::default()
        };
        assert_eq!(f.ended(), 6);
    }
}
