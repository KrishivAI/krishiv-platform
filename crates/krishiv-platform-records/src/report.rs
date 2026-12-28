// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The delivery of a registered compute's own records: what a batch says ([`Report::parse`]) and the transaction that
//! writes it ([`deliver`]).
//!
//! The body is lines of `krishiv.event.v1`, and the headers say which bytes of which event ring they are
//! ([`Span`]). A batch at or below the position held for its ring is answered as taken and writes nothing; one that
//! overlaps is applied whole, as the records' own `seq` removes the repeats; one that starts past the position is
//! applied, and the jump is kept as a gap. The position moves in the records' transaction.
//!
//! **Order of the locks:** the compute's row, the token's row, then the compute's `compute_report_state` row. The
//! delete of a compute and the revoke of a token take them in the same order, so a batch is either finished before
//! them or finds its token gone. The state row's lock is what keeps two batches of one compute from passing a limit together.

use std::str::FromStr;

use jiff::Timestamp;
use krishiv_platform_collector::event::{Body, ParseError, Parsed, QueryEvent, parse_line};
use krishiv_platform_store::outbox;
use krishiv_platform_store::{CrossOrgTx, Store};
use krishiv_platform_types::{ComputeId, PlatformId};
use uuid::Uuid;

use crate::claim::{BY_COMPUTE, Claim, MAX_CLAIMED_LIVE, REGISTERED};
use crate::ingest::{IngestCounts, Window, other_compute};
use crate::write::{IngestError, Member, Written, apply_alone, hold};

/// The most rows, live and history together, one compute's reports may add in a UTC day.
pub const MAX_ROWS_A_DAY: i64 = 200_000;

/// The most event rings kept for one compute; a new one past it removes the one not used for the longest time.
pub const MAX_RINGS: i64 = 16;

/// The most rings a compute may start in an hour, so a sender that makes them up cannot push out an honest one.
pub const MAX_NEW_RINGS_AN_HOUR: i32 = 4;

/// The most characters of a ring's id.
pub const MAX_RING: usize = 64;

/// A place in an event ring: a segment, and a byte in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct At {
    /// The segment.
    pub segment: i64,
    /// The byte in the segment.
    pub offset: i64,
}

impl FromStr for At {
    type Err = BadSpan;

    fn from_str(text: &str) -> Result<Self, BadSpan> {
        // Digits only: `parse` alone would take a sign.
        let number = |t: &str| {
            t.bytes()
                .all(|b| b.is_ascii_digit())
                .then(|| t.parse::<i64>().ok())
                .flatten()
                .ok_or(BadSpan::Position)
        };
        let (segment, offset) = text.split_once(':').ok_or(BadSpan::Position)?;
        Ok(Self {
            segment: number(segment)?,
            offset: number(offset)?,
        })
    }
}

/// Which bytes of which ring a batch is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    ring: String,
    from: At,
    to: At,
}

/// Why the position headers cannot be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum BadSpan {
    /// The ring's id is empty, too long, or not of letters, digits, `-` and `_`.
    #[error("Krishiv-Ring is not 1 to 64 letters, digits, `-` or `_`")]
    Ring,
    /// A position is not `segment:offset`.
    #[error("Krishiv-From and Krishiv-To are not `segment:offset`")]
    Position,
    /// The end is before the start.
    #[error("Krishiv-To is before Krishiv-From")]
    Backwards,
}

impl Span {
    /// The span the three headers name.
    ///
    /// # Errors
    /// [`BadSpan`] when one of them cannot be read.
    pub fn new(ring: &str, from: &str, to: &str) -> Result<Self, BadSpan> {
        let known = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
        if ring.is_empty() || ring.len() > MAX_RING || !ring.bytes().all(known) {
            return Err(BadSpan::Ring);
        }
        let (from, to) = (At::from_str(from)?, At::from_str(to)?);
        if to < from {
            return Err(BadSpan::Backwards);
        }
        Ok(Self {
            ring: ring.to_owned(),
            from,
            to,
        })
    }
}

/// The compute a report token speaks for, from the token's row and never from the body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reporter {
    /// The compute's organization.
    pub org_id: Uuid,
    /// The compute's workspace.
    pub workspace_id: Uuid,
    /// The compute.
    pub compute_id: Uuid,
    /// The token.
    pub token_id: Uuid,
}

/// A batch whose lines were read.
#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    events: Vec<QueryEvent>,
    counts: IngestCounts,
    /// Audit lines: the engine's own audit is not the platform's, so they are only counted.
    audit: u64,
}

impl Report {
    /// Reads the lines of `body`. A line that is no event of version 1 is counted and passed.
    ///
    /// # Errors
    /// [`ReportError::OtherCompute`] when any event names a compute that is not `compute_id`: nothing of the batch is
    /// written.
    pub fn parse(body: &str, compute_id: Uuid) -> Result<Self, ReportError> {
        let mut report = Self {
            events: Vec::new(),
            counts: IngestCounts::default(),
            audit: 0,
        };
        let stored = compute_id.to_string();
        for line in body.lines().filter(|l| !l.trim().is_empty()) {
            match parse_line(line) {
                Ok(Parsed::V1(mut event)) => {
                    store_form(&mut event, compute_id, &stored);
                    if let Some(named) = other_compute(&event, &[stored.as_str()]) {
                        return Err(ReportError::OtherCompute(named.to_owned()));
                    }
                    report.events.push(*event);
                }
                Ok(Parsed::Partial { .. }) => report.counts.partial += 1,
                Err(ParseError::NotAnEvent(schema)) if schema.starts_with("krishiv.audit.") => {
                    report.audit += 1;
                }
                Err(_) => report.counts.invalid += 1,
            }
        }
        Ok(report)
    }
}

/// Writes the compute's own id in the form the tables hold. An engine is set up with the id its owner sees, `cmp_...`.
fn store_form(event: &mut QueryEvent, compute_id: Uuid, stored: &str) {
    let own = |named: &str| {
        named
            .parse::<ComputeId>()
            .is_ok_and(|id| id.as_uuid() == compute_id)
    };
    if own(&event.query.compute_id) {
        stored.clone_into(&mut event.query.compute_id);
    }
    if let Body::Progress { usage } | Body::Finished { usage, .. } | Body::Cancelled { usage, .. } =
        &mut event.body
        && own(&usage.compute_id)
    {
        stored.clone_into(&mut usage.compute_id);
    }
}

/// Why a delivery was not taken; nothing of it is written.
#[derive(Debug, thiserror::Error)]
pub enum ReportError {
    /// The token is revoked or expired, or its compute is gone, since the token was looked up (`401`).
    #[error("the report token is not live")]
    DeadToken,
    /// An event names another compute (`403`).
    #[error("a record names the compute {0}")]
    OtherCompute(String),
    /// The compute started [`MAX_NEW_RINGS_AN_HOUR`] rings in this hour (`429`).
    #[error("too many new event rings in an hour")]
    NewRings {
        /// Seconds until the next hour's count.
        retry_after: u32,
    },
    /// The batch would pass [`MAX_ROWS_A_DAY`] (`429`).
    #[error("too many new rows in a day")]
    RowsToday {
        /// Seconds until the next UTC day.
        retry_after: u32,
    },
    /// The records' transaction.
    #[error(transparent)]
    Ingest(#[from] IngestError),
}

impl From<sqlx::Error> for ReportError {
    fn from(e: sqlx::Error) -> Self {
        Self::Ingest(e.into())
    }
}

/// The compute's counters, under their row's lock.
struct State {
    rows_today: i64,
    rings_new: i32,
    to_next_hour: i32,
    to_next_day: i32,
}

/// Writes one batch in one transaction. A batch the ring's position already covers writes nothing and is answered
/// with an empty [`Written`].
///
/// # Errors
/// [`ReportError`]; nothing is written then.
pub async fn deliver(
    store: &Store,
    reporter: &Reporter,
    span: &Span,
    report: Report,
    window: Window,
) -> Result<Written, ReportError> {
    let mut tx = store
        .cross_organization()
        .await
        .map_err(IngestError::from)?;
    match write(&mut tx, reporter, span, report, window).await {
        Ok(written) => {
            tx.commit().await.map_err(IngestError::from)?;
            Ok(written)
        }
        Err(refused) => {
            tx.rollback().await.map_err(IngestError::from)?;
            Err(refused)
        }
    }
}

async fn write(
    tx: &mut CrossOrgTx,
    reporter: &Reporter,
    span: &Span,
    report: Report,
    window: Window,
) -> Result<Written, ReportError> {
    let member = Member {
        org_id: reporter.org_id,
        workspace_id: reporter.workspace_id,
        compute_id: reporter.compute_id.to_string(),
        member_id: REGISTERED.to_owned(),
    };
    hold(tx, &member).await?;
    let compute_name = live_token(tx, reporter).await?;
    let state = lock_state(tx, reporter).await?;
    let mut written = Written {
        counts: report.counts,
        not_taken: report.audit,
        ..Written::default()
    };
    if !move_position(tx, reporter, span, &state).await? {
        return Ok(Written::default());
    }
    let open: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM query_live \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND reported_by = $4 AND state <> 'ended'",
    )
    .bind(member.org_id)
    .bind(member.workspace_id)
    .bind(&member.compute_id)
    .bind(BY_COMPUTE)
    .fetch_one(&mut **tx)
    .await?;
    let claim = Claim {
        compute_name,
        live_left: MAX_CLAIMED_LIVE - open,
        window,
    };
    let now_ms = Timestamp::now().as_millisecond();
    for event in report.events {
        if let Some(event) = claim.admit(&member.compute_id, event, &mut written) {
            apply_alone(tx, &member, Some(&claim), &event, now_ms, &mut written).await?;
        }
    }
    let rows = i64::try_from(written.rows).unwrap_or(i64::MAX);
    if state.rows_today.saturating_add(rows) > MAX_ROWS_A_DAY {
        return Err(ReportError::RowsToday {
            retry_after: seconds(state.to_next_day),
        });
    }
    sqlx::query(
        "UPDATE compute_report_state \
         SET rows_today = rows_today + $4, not_taken = not_taken + $5, last_report_at = clock_timestamp() \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
    )
    .bind(reporter.org_id)
    .bind(reporter.workspace_id)
    .bind(reporter.compute_id)
    .bind(rows)
    .bind(i64::try_from(left_out(&written)).unwrap_or(i64::MAX))
    .execute(&mut **tx)
    .await?;
    if written.events > 0 {
        outbox::wake_relay(tx).await.map_err(IngestError::from)?;
    }
    Ok(written)
}

/// The records of a batch that will never be stored, which the compute's page shows. A repeat (`stale`) is not one.
fn left_out(written: &Written) -> u64 {
    let counts = &written.counts;
    [
        written.not_taken,
        written.rejected,
        written.unknown_state,
        written.late,
        counts.invalid,
        counts.partial,
        counts.too_old,
        counts.clock_ahead,
    ]
    .iter()
    .sum()
}

/// At least a second, so a sender never comes back at once.
fn seconds(left: i32) -> u32 {
    u32::try_from(left).unwrap_or(0).max(1)
}

/// Locks the token's row and answers the compute's name. The use is marked at most once a minute.
async fn live_token(tx: &mut CrossOrgTx, reporter: &Reporter) -> Result<String, ReportError> {
    // The compute first: its delete holds the compute and then removes these rows, so the other order could deadlock.
    let name: Option<String> = sqlx::query_scalar(
        "SELECT name FROM computes \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND deleted_at IS NULL AND backend = 'registered' \
         FOR KEY SHARE",
    )
    .bind(reporter.org_id)
    .bind(reporter.workspace_id)
    .bind(reporter.compute_id)
    .fetch_optional(&mut **tx)
    .await?;
    let name = name.ok_or(ReportError::DeadToken)?;
    let live: Option<bool> = sqlx::query_scalar(
        "SELECT last_used_at IS NULL OR last_used_at < clock_timestamp() - interval '1 minute' \
         FROM compute_report_tokens \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND compute_id = $4 AND revoked_at IS NULL \
           AND (expires_at IS NULL OR expires_at > clock_timestamp()) \
         FOR NO KEY UPDATE",
    )
    .bind(reporter.org_id)
    .bind(reporter.workspace_id)
    .bind(reporter.token_id)
    .bind(reporter.compute_id)
    .fetch_optional(&mut **tx)
    .await?;
    let mark = live.ok_or(ReportError::DeadToken)?;
    if mark {
        sqlx::query(
            "UPDATE compute_report_tokens SET last_used_at = clock_timestamp() \
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        )
        .bind(reporter.org_id)
        .bind(reporter.workspace_id)
        .bind(reporter.token_id)
        .execute(&mut **tx)
        .await?;
    }
    Ok(name)
}

/// Makes or locks the compute's counters, with the day's and the hour's started again when they are over.
async fn lock_state(tx: &mut CrossOrgTx, reporter: &Reporter) -> Result<State, ReportError> {
    let (rows_today, rings_new, to_next_hour, to_next_day) = sqlx::query_as(
        "INSERT INTO compute_report_state AS s (org_id, workspace_id, compute_id, day, hour_started_at) \
         VALUES ($1, $2, $3, (clock_timestamp() AT TIME ZONE 'UTC')::date, clock_timestamp()) \
         ON CONFLICT (org_id, workspace_id, compute_id) DO UPDATE SET \
             day = greatest(s.day, EXCLUDED.day), \
             rows_today = CASE WHEN s.day >= EXCLUDED.day THEN s.rows_today ELSE 0 END, \
             not_taken = CASE WHEN s.day >= EXCLUDED.day THEN s.not_taken ELSE 0 END, \
             rings_new = CASE WHEN s.hour_started_at > EXCLUDED.hour_started_at - interval '1 hour' \
                              THEN s.rings_new ELSE 0 END, \
             hour_started_at = CASE WHEN s.hour_started_at > EXCLUDED.hour_started_at - interval '1 hour' \
                                    THEN s.hour_started_at ELSE EXCLUDED.hour_started_at END \
         RETURNING rows_today, rings_new, \
             ceil(extract(epoch FROM hour_started_at + interval '1 hour' - clock_timestamp()))::int, \
             ceil(extract(epoch FROM (day + 1)::timestamp AT TIME ZONE 'UTC' - clock_timestamp()))::int",
    )
    .bind(reporter.org_id)
    .bind(reporter.workspace_id)
    .bind(reporter.compute_id)
    .fetch_one(&mut **tx)
    .await?;
    Ok(State {
        rows_today,
        rings_new,
        to_next_hour,
        to_next_day,
    })
}

/// Moves the ring's position to the batch's end; `false` when it already covers the batch. The state row's lock is
/// held, so no other batch of the compute reads or moves it meanwhile.
async fn move_position(
    tx: &mut CrossOrgTx,
    reporter: &Reporter,
    span: &Span,
    state: &State,
) -> Result<bool, ReportError> {
    let held: Option<(i64, i64)> = sqlx::query_as(
        "SELECT segment, byte_offset FROM compute_report_positions \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND ring = $4",
    )
    .bind(reporter.org_id)
    .bind(reporter.workspace_id)
    .bind(reporter.compute_id)
    .bind(&span.ring)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((segment, offset)) = held else {
        start_ring(tx, reporter, span, state).await?;
        return Ok(true);
    };
    let held = At { segment, offset };
    if span.to <= held {
        return Ok(false);
    }
    let (gaps, lost) = jump(held, span.from);
    sqlx::query(
        "UPDATE compute_report_positions \
         SET segment = $5, byte_offset = $6, gaps = gaps + $7, lost_bytes = lost_bytes + $8, \
             last_used_at = clock_timestamp() \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND ring = $4",
    )
    .bind(reporter.org_id)
    .bind(reporter.workspace_id)
    .bind(reporter.compute_id)
    .bind(&span.ring)
    .bind(span.to.segment)
    .bind(span.to.offset)
    .bind(gaps)
    .bind(lost)
    .execute(&mut **tx)
    .await?;
    Ok(true)
}

/// The gaps (none or one) and the lost bytes when a batch starts at `from` and the position is `held`. A jump to a
/// later segment's first byte is the sender's normal step to it, as it cannot say how long the last one was.
fn jump(held: At, from: At) -> (i64, i64) {
    if from <= held || (from.segment == held.segment + 1 && from.offset == 0) {
        (0, 0)
    } else if from.segment == held.segment {
        (1, from.offset - held.offset)
    } else {
        (1, 0)
    }
}

/// Adds a ring, within the hour's limit; the ones not used for the longest time make room for it.
async fn start_ring(
    tx: &mut CrossOrgTx,
    reporter: &Reporter,
    span: &Span,
    state: &State,
) -> Result<(), ReportError> {
    if state.rings_new >= MAX_NEW_RINGS_AN_HOUR {
        return Err(ReportError::NewRings {
            retry_after: seconds(state.to_next_hour),
        });
    }
    sqlx::query(
        "DELETE FROM compute_report_positions \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND ring IN ( \
             SELECT ring FROM compute_report_positions \
             WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 \
             ORDER BY last_used_at DESC, ring OFFSET $4)",
    )
    .bind(reporter.org_id)
    .bind(reporter.workspace_id)
    .bind(reporter.compute_id)
    .bind(MAX_RINGS - 1)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "INSERT INTO compute_report_positions (org_id, workspace_id, compute_id, ring, segment, byte_offset) \
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(reporter.org_id)
    .bind(reporter.workspace_id)
    .bind(reporter.compute_id)
    .bind(&span.ring)
    .bind(span.to.segment)
    .bind(span.to.offset)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "UPDATE compute_report_state SET rings_new = rings_new + 1 \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
    )
    .bind(reporter.org_id)
    .bind(reporter.workspace_id)
    .bind(reporter.compute_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #![expect(clippy::panic, reason = "tests")]

    use super::*;

    fn at(segment: i64, offset: i64) -> At {
        At { segment, offset }
    }

    #[test]
    fn a_span_is_read_from_its_headers() {
        assert_eq!(
            Span::new("r-1_A", "3:10", "4:0"),
            Ok(Span {
                ring: "r-1_A".to_owned(),
                from: at(3, 10),
                to: at(4, 0),
            })
        );
        assert_eq!(Span::new("r", "3:10", "3:9"), Err(BadSpan::Backwards));
        for ring in ["", "a b", "a/b", &"r".repeat(MAX_RING + 1)] {
            assert_eq!(Span::new(ring, "0:0", "0:1"), Err(BadSpan::Ring));
        }
        for position in [
            "",
            "1",
            ":",
            "1:",
            "+1:0",
            "1:-1",
            "1:2:3",
            "1:9223372036854775808",
        ] {
            assert_eq!(
                Span::new("r", position, "9:9"),
                Err(BadSpan::Position),
                "{position}"
            );
        }
    }

    #[test]
    fn a_jump_is_a_gap_and_the_next_segment_is_not() {
        assert_eq!(jump(at(1, 100), at(1, 100)), (0, 0));
        assert_eq!(jump(at(1, 100), at(1, 40)), (0, 0));
        assert_eq!(jump(at(1, 100), at(1, 130)), (1, 30));
        assert_eq!(jump(at(1, 100), at(2, 0)), (0, 0));
        assert_eq!(jump(at(1, 100), at(2, 5)), (1, 0));
        assert_eq!(jump(at(1, 100), at(3, 0)), (1, 0));
    }

    #[test]
    fn lines_that_are_no_events_are_counted() {
        let body =
            "\n{\"schema\":\"krishiv.audit.v1\"}\nnot json\n{\"schema\":\"krishiv.event.v9\"}\n";
        let report = Report::parse(body, Uuid::nil()).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(report.audit, 1);
        assert_eq!(report.counts.invalid, 1);
        assert_eq!(report.counts.partial, 1);
        assert!(report.events.is_empty());
    }
}
