// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a registered compute may put in the query records.
//!
//! The platform does not run a registered compute's engine, so what the engine reports about its queries is that
//! compute's claim, not something the platform saw. [`Claim::admit`] turns each event into one that can only speak for
//! the compute itself before [`crate::write`] applies it: the principal becomes the compute, a delegation is dropped,
//! the statement text is cut, and the event's days must lie inside the window ingest keeps. The rows carry
//! `reported_by = 'compute'`, and their tags stand in `claimed_tags`, so no bill, budget or audit answer reads them as
//! the platform's own.

use krishiv_platform_collector::event::{Body, QueryEvent};

use crate::ingest::Window;
use crate::write::{Written, run_start_ms, scrub_str};

/// The `member_id` of a claim's rows: a registered compute has no members.
pub const REGISTERED: &str = "registered";

/// `reported_by` of a claim's rows.
pub const BY_COMPUTE: &str = "compute";

/// The most bytes of a statement's text kept from a claim.
pub const MAX_CLAIMED_TEXT: usize = 16 * 1024;

/// The most bytes of a session or query id in a claim. Both are index keys, and an index row that is too large is an
/// error that would fail the whole delivery on every retry.
pub const MAX_CLAIMED_ID: usize = 256;

/// The most rows of one compute's claims that may be live at once.
pub const MAX_CLAIMED_LIVE: i64 = 2_000;

/// The registered compute a delivery comes from, and what its events may still do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claim {
    /// The compute's name, shown as the queries' principal.
    pub compute_name: String,
    /// How many more live rows the delivery may open ([`MAX_CLAIMED_LIVE`] less those open at its start).
    pub live_left: i64,
    /// The days it may write.
    pub window: Window,
}

impl Claim {
    /// The event as the compute may report it, or `None` when it is only counted: a day outside the window (its own or
    /// its run's start), or an id too long to be a key.
    pub(crate) fn admit(
        &self,
        compute_id: &str,
        mut event: QueryEvent,
        written: &mut Written,
    ) -> Option<QueryEvent> {
        let query = &mut event.query;
        if query.session_id.len() > MAX_CLAIMED_ID || query.query_id.len() > MAX_CLAIMED_ID {
            written.rejected += 1;
            return None;
        }
        if !self.window.takes(event.emitted_at_ms, &mut written.counts) {
            return None;
        }
        if let Some(start) = run_start_ms(&event.body)
            && !self.window.takes(start, &mut written.counts)
        {
            return None;
        }
        compute_id.clone_into(&mut query.principal);
        query.delegated_by = None;
        if let Body::Submitted {
            text: Some(text), ..
        } = &mut event.body
        {
            *text = claimed_text(text);
        }
        Some(event)
    }
}

/// The text without the characters the database refuses, cut at [`MAX_CLAIMED_TEXT`] bytes on a character boundary.
fn claimed_text(text: &str) -> String {
    let text = scrub_str(text);
    text[..text.floor_char_boundary(MAX_CLAIMED_TEXT)].to_owned()
}

#[cfg(test)]
mod tests {
    #![expect(clippy::expect_used, clippy::panic, reason = "tests")]

    use krishiv_platform_collector::event::{Parsed, parse_line};
    use serde_json::{Value, json};

    use super::*;

    /// 2026-12-24T00:00:00Z.
    const NOW: i64 = 1_798_070_400_000;
    const DAY: i64 = 24 * 60 * 60 * 1000;

    fn claim() -> Claim {
        Claim {
            compute_name: "edge".to_owned(),
            live_left: 10,
            window: Window {
                today: jiff::civil::date(2026, 12, 24),
                oldest_kept: Some(jiff::civil::date(2026, 12, 1)),
            },
        }
    }

    fn submitted(ms: i64, session: &str, text: &str) -> QueryEvent {
        let line: Value = json!({
            "schema": "krishiv.event.v1", "minor": 0, "seq": 1, "emitted_at_ms": ms,
            "query": {
                "query_id": "q1", "session_id": session, "principal": "ceo@example.com",
                "delegated_by": "agent-1", "compute_id": "c1", "trace_id": null,
                "tags": {"team": "finance"}, "stage_id": null, "task_id": null, "attempt": null, "worker_id": null,
            },
            "kind": "submitted", "statement_class": "select", "text": text,
        });
        match parse_line(&line.to_string()) {
            Ok(Parsed::V1(event)) => *event,
            other => panic!("not an event: {other:?}"),
        }
    }

    #[test]
    fn a_claim_speaks_only_for_its_compute() {
        let mut written = Written::default();
        let event = claim()
            .admit("c1", submitted(NOW, "s1", "SELECT 1"), &mut written)
            .expect("inside the window");
        assert_eq!(event.query.principal, "c1");
        assert_eq!(event.query.delegated_by, None);
        // The tags stay in the event; the writer puts them in `claimed_tags`.
        assert_eq!(event.query.tags["team"], "finance");
        assert_eq!(written, Written::default());
    }

    #[test]
    fn a_text_is_cut_on_a_character_after_the_nulls_are_out() {
        assert_eq!(claimed_text("SELECT 1"), "SELECT 1");
        // Three bytes each: 16,384 is not a multiple of 3.
        let cut = claimed_text(&"\u{20ac}".repeat(10_000));
        assert_eq!(cut.len(), 16_383);
        assert!(cut.chars().all(|c| c == '\u{20ac}'));
        // A null is replaced or removed before the cut, so the kept text never grows past the limit afterwards.
        let nulls = claimed_text(&"\0".repeat(MAX_CLAIMED_TEXT));
        assert!(nulls.len() <= MAX_CLAIMED_TEXT && !nulls.contains('\0'));
    }

    #[test]
    fn days_outside_the_window_and_long_ids_are_counted() {
        let claim = claim();
        let mut written = Written::default();
        for (ms, session) in [
            (NOW - 40 * DAY, "s1".to_owned()),
            (NOW + 30 * DAY, "s1".to_owned()),
            (NOW, "s".repeat(MAX_CLAIMED_ID + 1)),
        ] {
            let event = submitted(ms, &session, "SELECT 1");
            assert_eq!(claim.admit("c1", event, &mut written), None);
        }
        assert_eq!(written.counts.too_old, 1);
        assert_eq!(written.counts.clock_ahead, 1);
        assert_eq!(written.rejected, 1);
    }
}
