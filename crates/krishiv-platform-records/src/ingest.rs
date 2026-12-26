// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Records ingest, the part before the database: one collector batch is checked and sorted into what the
//! transaction writes and what it counts.
//!
//! - **Idempotent by position.** The member's `ingest_positions` row holds the highest `(generation, line)`
//!   accepted; a record at or below it, compared generation first, is dropped and counted
//!   (`krishiv_platform_records_ingest_records_total`, `result="duplicate"`), never an error. A record above it is taken even after a gap
//!   (gaps are the collector's to count). The new position is the batch's `through`, or the stored one when that
//!   is higher (a replayed batch moves nothing back).
//! - **Its own member only.** A `krishiv.event.v1` record that names another compute (its query or its usage) is
//!   refused with the whole batch (`403`), duplicates included: nothing of such a batch is written.
//! - **Lines it cannot read** (a major it does not know, or not an engine event) are counted, never written and
//!   never an error; the position passes them.
//! - **The window**: a record whose UTC day is older than the oldest kept day partition, or past today + 7
//!   days, is left out and counted (`krishiv_platform_records_out_of_window_total`; the reason words
//!   `records_too_old` / `records_clock_ahead`).
//!
//! - **How far the file was read, and what was lost** (CO-1) pass through, duplicates or not: an empty or repeated
//!   batch has no new line, and its `read_through` still counts.
//!
//! The database side (the `query_live` and `query_history` writes, the position row, `final_at`) takes the
//! [`Prepared`] value in one transaction.

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use krishiv_platform_api::internal::{CallerKind, Object};
use krishiv_platform_api::{Audit, Listener, Method, RouteEntry};
use krishiv_platform_collector::event::{Body, Parsed, QueryEvent, parse_line};
use krishiv_platform_collector::reader::Position;
use krishiv_platform_collector::run::IngestBatch;

/// `POST /internal/compute/v1/records:ingest`: the collector in a member's pod posts one batch. Only a collector
/// token calls it, and the member is the token's ([`Object::Itself`]), never the body's. Writes records, not an
/// audited action.
pub static INGEST: RouteEntry = RouteEntry::internal(
    Method::Post,
    "/internal/compute/v1/records:ingest",
    Listener::ComputeInternal,
    &[CallerKind::Collector],
    Object::Itself,
    Audit::ReadNotRecorded,
);

/// The module's entries, for the compute-internal table.
#[must_use]
pub fn ingest_entries() -> Vec<&'static RouteEntry> {
    vec![&INGEST]
}

/// How far past today a record's day may be before it counts as a clock ahead.
pub const MAX_DAYS_AHEAD: i32 = 7;

/// The days ingest takes records for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    /// Today, UTC, by `platformd`'s clock.
    pub today: Date,
    /// The oldest day whose partition is kept; `None` while no partition was ever dropped.
    pub oldest_kept: Option<Date>,
}

impl Window {
    /// Whether a record of this time is written; one that is not is counted under its reason.
    pub(crate) fn takes(&self, ms: i64, counts: &mut IngestCounts) -> bool {
        match day_of(ms) {
            None => counts.invalid += 1,
            Some(day) if self.oldest_kept.is_some_and(|oldest| day < oldest) => counts.too_old += 1,
            Some(day) if is_ahead(day, self.today) => counts.clock_ahead += 1,
            Some(_) => return true,
        }
        false
    }
}

/// One record ingest writes.
#[derive(Debug, Clone, PartialEq)]
pub struct Accepted {
    /// Its id in the member's event file.
    pub at: Position,
    /// The event.
    pub event: QueryEvent,
}

/// What a batch left out, by reason.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IngestCounts {
    /// Records at or below the stored position.
    pub duplicates: u64,
    /// Engine events of a major ingest does not know.
    pub partial: u64,
    /// Lines that are not engine events, or `v1` lines that do not parse.
    pub invalid: u64,
    /// Records of a day whose partition was dropped.
    pub too_old: u64,
    /// Records more than [`MAX_DAYS_AHEAD`] days past today.
    pub clock_ahead: u64,
}

/// A batch ready for its transaction.
#[derive(Debug, Clone, PartialEq)]
pub struct Prepared {
    /// The records to write, in file order.
    pub records: Vec<Accepted>,
    /// The member's position after the batch.
    pub position: Position,
    /// The member's last batch: the transaction sets `ingest_positions.final_at`.
    pub final_batch: bool,
    /// Everything the member wrote before this time (microseconds, the collector's clock) was read.
    pub read_through: Option<i64>,
    /// Segments were lost; the first one after them.
    pub lost_before: Option<u64>,
    /// What was left out.
    pub counts: IngestCounts,
}

/// Why a batch is refused whole.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    /// A record names another compute (`403`).
    #[error("record {at:?} names compute {named}, not the caller's")]
    OtherMember {
        /// The record.
        at: Position,
        /// The compute it names.
        named: String,
    },
    /// The records do not rise strictly, or one lies past `through` (`400`).
    #[error("record {at:?} is out of order in its batch")]
    OutOfOrder {
        /// The first record out of order.
        at: Position,
    },
}

/// Checks `batch` from the member whose compute has the names `compute_names` (any of them is the caller's), against
/// the stored position (`None` before the member's first batch) and the window.
///
/// # Errors
/// [`Refusal`] when nothing of the batch may be written.
pub fn prepare(
    batch: IngestBatch,
    stored: Option<Position>,
    compute_names: &[&str],
    window: Window,
) -> Result<Prepared, Refusal> {
    let mut counts = IngestCounts::default();
    let mut records = Vec::new();
    let mut previous: Option<Position> = None;
    for line in batch.records {
        let at = Position {
            generation: line.generation,
            line: line.line,
        };
        if previous.is_some_and(|p| at <= p) || at > batch.through {
            return Err(Refusal::OutOfOrder { at });
        }
        previous = Some(at);
        let duplicate = stored.is_some_and(|s| at <= s);
        let event = match parse_line(&line.text) {
            Ok(Parsed::V1(event)) => *event,
            Ok(Parsed::Partial { .. }) => {
                count_unread(&mut counts, duplicate, |c| &mut c.partial);
                continue;
            }
            Err(_) => {
                count_unread(&mut counts, duplicate, |c| &mut c.invalid);
                continue;
            }
        };
        if let Some(named) = other_compute(&event, compute_names) {
            return Err(Refusal::OtherMember {
                at,
                named: named.to_owned(),
            });
        }
        if duplicate {
            counts.duplicates += 1;
            continue;
        }
        if window.takes(event.emitted_at_ms, &mut counts) {
            records.push(Accepted { at, event });
        }
    }
    let position = match stored {
        Some(s) if s > batch.through => s,
        _ => batch.through,
    };
    Ok(Prepared {
        records,
        position,
        final_batch: batch.final_batch,
        read_through: batch.read_through,
        lost_before: batch.lost.map(|l| l.generation),
        counts,
    })
}

/// A line ingest cannot read counts as a duplicate when it is one, else under its own reason.
fn count_unread(
    counts: &mut IngestCounts,
    duplicate: bool,
    reason: fn(&mut IngestCounts) -> &mut u64,
) {
    if duplicate {
        counts.duplicates += 1;
    } else {
        *reason(counts) += 1;
    }
}

/// The compute an event names when it is none of `compute_names`: its query's, or its usage record's.
pub(crate) fn other_compute<'e>(event: &'e QueryEvent, compute_names: &[&str]) -> Option<&'e str> {
    if !compute_names.contains(&event.query.compute_id.as_str()) {
        return Some(&event.query.compute_id);
    }
    let usage = match &event.body {
        Body::Progress { usage } | Body::Finished { usage, .. } | Body::Cancelled { usage, .. } => {
            usage
        }
        Body::Submitted { .. } | Body::Queued | Body::Started { .. } => return None,
    };
    let named = usage.compute_id.as_str();
    (!compute_names.contains(&named)).then_some(named)
}

/// The UTC day of an event time; `None` when the time is out of range.
fn day_of(emitted_at_ms: i64) -> Option<Date> {
    Timestamp::from_millisecond(emitted_at_ms)
        .ok()
        .map(|t| t.to_zoned(TimeZone::UTC).date())
}

/// Whether `day` is more than [`MAX_DAYS_AHEAD`] days past `today` (a day past the calendar's end is too).
fn is_ahead(day: Date, today: Date) -> bool {
    today
        .checked_add(jiff::Span::new().days(MAX_DAYS_AHEAD))
        .map_or(true, |last| day > last)
}
