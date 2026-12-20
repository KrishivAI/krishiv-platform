// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Records' part of the workspace's health (OP-1 piece 4): `queries`, the last 24 hours of ended queries from
//! [`crate::figures`].
//!
//! - `attention` with the reason `diagnosis_behind` when any failed or cancelled end of the window is
//!   undiagnosed, whatever the share is (D8): the share would be a guess.
//! - Else `attention` with the reason `failures` when at least [`MIN_ENDED`] queries ended and
//!   [`NOT_OWN_PERCENT`] % or more of them failed or were cancelled for a cause that is not the query's own.
//! - Else `ok`. The counts and `top_failures` cover the whole workspace: numbers and error classes, no names and no
//!   text, so a member may see them.

use jiff::SignedDuration;
use krishiv_platform_api::health::{
    FailureCount, HealthPart, HealthState, PartFuture, PartReason, PartReport,
};
use krishiv_platform_store::TenantTx;
use uuid::Uuid;

use crate::figures::{self, QueryFigures};

/// The part's name.
pub const PART: &str = "queries";

/// The window the part covers.
pub const WINDOW: SignedDuration = SignedDuration::from_hours(24);

/// The window as the answer writes it (ISO 8601).
pub const WINDOW_TEXT: &str = "PT24H";

/// The share is judged from this many ends in the window on.
pub const MIN_ENDED: i64 = 20;

/// The share of ends failed for a cause not the query's own from which the part is `attention`.
pub const NOT_OWN_PERCENT: i64 = 5;

/// Records' health part.
#[derive(Debug, Clone, Copy, Default)]
pub struct QueriesHealth;

impl HealthPart for QueriesHealth {
    fn name(&self) -> &'static str {
        PART
    }

    fn read<'a>(&'a self, tx: &'a mut TenantTx, org_id: Uuid) -> PartFuture<'a> {
        Box::pin(async move {
            let figures = figures::query_figures(tx, org_id, WINDOW).await?;
            Ok(report(&figures))
        })
    }
}

/// The part's state and reason for `figures`.
#[must_use]
pub fn judge(figures: &QueryFigures) -> (HealthState, Option<PartReason>) {
    if figures.undiagnosed > 0 {
        return (HealthState::Attention, Some(PartReason::DiagnosisBehind));
    }
    let ended = figures.ended();
    if ended >= MIN_ENDED
        && figures.not_own.saturating_mul(100) >= ended.saturating_mul(NOT_OWN_PERCENT)
    {
        return (HealthState::Attention, Some(PartReason::Failures));
    }
    (HealthState::Ok, None)
}

/// The part's report for `figures`.
#[must_use]
pub fn report(figures: &QueryFigures) -> PartReport {
    let (state, reason) = judge(figures);
    let mut r = PartReport::new(PART, state);
    r.reason = reason;
    r.window = Some(WINDOW_TEXT.to_owned());
    for (name, count) in [
        ("finished", figures.finished),
        ("failed", figures.failed),
        ("cancelled", figures.cancelled),
        ("not_own", figures.not_own),
        ("undiagnosed", figures.undiagnosed),
    ] {
        r.counts.insert(name.to_owned(), count);
    }
    r.queue_wait_p95_ms = figures.queue_wait_p95_ms;
    r.top_failures = figures
        .top_failures
        .iter()
        .map(|(error_class, count)| FailureCount {
            error_class: error_class.clone(),
            count: *count,
        })
        .collect();
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ends(finished: i64, failed: i64, not_own: i64) -> QueryFigures {
        QueryFigures {
            finished,
            failed,
            not_own,
            ..QueryFigures::default()
        }
    }

    #[test]
    fn sql_mistakes_leave_the_workspace_healthy() {
        // 900 ended, 400 failed for their own cause: ok (D5).
        assert_eq!(judge(&ends(500, 400, 0)), (HealthState::Ok, None));
    }

    #[test]
    fn five_percent_not_own_is_attention_from_twenty_ends() {
        assert_eq!(
            judge(&ends(19, 1, 1)),
            (HealthState::Attention, Some(PartReason::Failures))
        );
        // 19 ended: too few to judge a share.
        assert_eq!(judge(&ends(10, 9, 9)), (HealthState::Ok, None));
        // 1 of 21 is under 5 %.
        assert_eq!(judge(&ends(20, 1, 1)), (HealthState::Ok, None));
    }

    #[test]
    fn diagnosis_behind_wins_whatever_the_share() {
        let f = QueryFigures {
            finished: 1,
            failed: 1,
            undiagnosed: 1,
            ..QueryFigures::default()
        };
        assert_eq!(
            judge(&f),
            (HealthState::Attention, Some(PartReason::DiagnosisBehind))
        );
    }

    #[test]
    fn the_report_holds_numbers_and_classes() -> Result<(), serde_json::Error> {
        let f = QueryFigures {
            finished: 900,
            failed: 41,
            cancelled: 3,
            not_own: 2,
            undiagnosed: 0,
            queue_wait_p95_ms: Some(120),
            top_failures: vec![("DIVIDE_BY_ZERO".to_owned(), 30)],
        };
        let v = serde_json::to_value(report(&f))?;
        assert_eq!(
            v,
            serde_json::json!({
                "part": "queries", "state": "ok", "window": "PT24H",
                "counts": {"finished": 900, "failed": 41, "cancelled": 3, "not_own": 2, "undiagnosed": 0},
                "queue_wait_p95_ms": 120,
                "top_failures": [{"error_class": "DIVIDE_BY_ZERO", "count": 30}]
            })
        );
        Ok(())
    }
}
