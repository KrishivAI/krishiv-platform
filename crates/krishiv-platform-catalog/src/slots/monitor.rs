// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The slot monitor: every slot that should exist is read once in [`CHECK_EVERY`], and [`record`] keeps what the
//! last readings said.
//!
//! [`Connections::sweep_checks`] asks for the readings through [`SourceTasks`](super::tasks::SourceTasks); `platformd`
//! opens no session to a source. The checks that [`assess`] needs are kept in the slot's own row.

use jiff::Timestamp;
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::ApiError;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use super::assess::{
    Alert, Assessment, CHECK_EVERY, Check, KEPT_FOR, Outcome, Reading, Severity, Slot, WalStatus,
    assess,
};
use super::life::{self, Swept};
use super::store::{self, Checked, SlotRow};
use super::tasks::ReadTask;
use crate::connections::{Connections, db_failed, internal, store_failed};
use crate::context::store::Tenant;

/// The readings that one pass asks for.
const PER_PASS: i64 = 500;
/// The checks without an answer that are kept after the newest one with an answer.
const UNREAD_KEPT: usize = 3;
/// A slot that is not made after this long needs a look.
const CREATING_FOR: std::time::Duration = std::time::Duration::from_hours(24);

/// What a reading of a slot said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadEnd {
    /// The source answered.
    Read {
        /// What it said.
        reading: Reading,
        /// The position that the slot's reader has confirmed.
        confirmed_lsn: Option<String>,
    },
    /// The source answered, and has no such slot.
    Gone,
    /// The source did not answer. The word says why, without any text of the server.
    Unread(String),
}

/// A check as the row keeps it.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Sample {
    at: String,
    #[serde(flatten)]
    kind: Kind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Kind {
    Read {
        active: bool,
        wal_status: Option<String>,
        invalidated: bool,
        safe_wal_size: Option<i64>,
        bound: Option<u64>,
        retained: u64,
        written: u64,
    },
    Gone,
    Unread,
}

const fn word(status: WalStatus) -> &'static str {
    match status {
        WalStatus::Reserved => "reserved",
        WalStatus::Extended => "extended",
        WalStatus::Unreserved => "unreserved",
        WalStatus::Lost => "lost",
    }
}

/// Reads what Postgres says in `wal_status`; `None` for a word of a newer server.
#[must_use]
pub fn wal_status(text: &str) -> Option<WalStatus> {
    Some(match text {
        "reserved" => WalStatus::Reserved,
        "extended" => WalStatus::Extended,
        "unreserved" => WalStatus::Unreserved,
        "lost" => WalStatus::Lost,
        _ => return None,
    })
}

impl From<&Check> for Sample {
    fn from(check: &Check) -> Self {
        let kind = match check.outcome {
            Outcome::Read(r) => Kind::Read {
                active: r.active,
                wal_status: r.wal_status.map(word).map(str::to_owned),
                invalidated: r.invalidated,
                safe_wal_size: r.safe_wal_size,
                bound: r.bound,
                retained: r.retained,
                written: r.written,
            },
            Outcome::Gone => Kind::Gone,
            Outcome::Unread => Kind::Unread,
        };
        Self {
            at: check.at.to_string(),
            kind,
        }
    }
}

impl Sample {
    fn check(self) -> Option<Check> {
        let outcome = match self.kind {
            Kind::Read {
                active,
                wal_status: status,
                invalidated,
                safe_wal_size,
                bound,
                retained,
                written,
            } => Outcome::Read(Reading {
                active,
                wal_status: status.as_deref().and_then(wal_status),
                invalidated,
                safe_wal_size,
                bound,
                retained,
                written,
            }),
            Kind::Gone => Outcome::Gone,
            Kind::Unread => Outcome::Unread,
        };
        Some(Check {
            at: self.at.parse().ok()?,
            outcome,
        })
    }
}

/// The checks that a row keeps, oldest first. What an older or newer program wrote and this one cannot read counts as
/// no check: the next readings replace it.
fn checks_of(samples: &str) -> Vec<Check> {
    let samples: Vec<serde_json::Value> = serde_json::from_str(samples).unwrap_or_default();
    samples
        .into_iter()
        .filter_map(|sample| serde_json::from_value::<Sample>(sample).ok()?.check())
        .collect()
}

/// Drops the checks that [`assess`] does not look at.
fn kept(checks: &[Check]) -> Vec<Check> {
    let end = checks
        .iter()
        .rposition(|check| check.outcome != Outcome::Unread)
        .map_or(0, |newest| newest + 1);
    let (seen, unread) = checks.split_at(end);
    let from = seen.last().map(|newest| {
        let kept = i64::try_from(KEPT_FOR.as_secs()).unwrap_or(i64::MAX);
        newest.at.as_second().saturating_sub(kept)
    });
    seen.iter()
        .filter(|check| from.is_none_or(|from| check.at.as_second() >= from))
        .chain(unread.iter().take(UNREAD_KEPT))
        .copied()
        .collect()
}

fn time(text: Option<&str>) -> Option<Timestamp> {
    text?.parse().ok()
}

/// What the kept checks of `row` mean at `now`. `None` while the slot is not made, or is on its way out.
fn assessed(row: &SlotRow, checks: &[Check], now: Timestamp) -> Option<Assessment> {
    if matches!(row.state.as_str(), "creating" | "dropping" | "orphaned") {
        return None;
    }
    let slot = Slot {
        watched_since: time(Some(&row.created_at))?,
        // Only a slot whose pipeline runs should have a reader.
        wanted_since: time(row.state_since.as_deref()).filter(|_| row.state == "active"),
    };
    Some(assess(&slot, checks, now))
}

/// Something wrong with a slot, as the API shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct CdcSlotAlert {
    /// `lost`: the log that the slot needs is gone. `room_left`: the source is near its limit. `unbounded`: the source
    /// sets no limit and keeps much. `inactive`: nobody reads the slot. `unseen`: the source did not answer.
    /// `not_created`: no update of the pipeline has made the slot for a day.
    pub kind: String,
    /// `warning` or `critical`.
    pub severity: String,
    /// The bytes left for `room_left`, and the bytes kept for `unbounded`.
    pub bytes: Option<i64>,
    /// The seconds until nothing is left, at the present write rate.
    pub seconds: Option<i64>,
    /// Since when, where that is known. For `unseen`, when the slot was last seen.
    pub since: Option<String>,
}

fn signed(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn shown(alert: Alert) -> CdcSlotAlert {
    let severity = match alert.severity() {
        Severity::Warning => "warning",
        Severity::Critical => "critical",
    };
    let (kind, bytes, seconds, since) = match alert {
        Alert::Lost => ("lost", None, None, None),
        Alert::RoomLeft { bytes, time, .. } => {
            let seconds = time.map(|time| signed(time.as_secs()));
            ("room_left", Some(signed(bytes)), seconds, None)
        }
        Alert::Unbounded { retained, .. } => ("unbounded", Some(signed(retained)), None, None),
        Alert::Inactive { since } => ("inactive", None, None, Some(since)),
        Alert::Unseen { last } => ("unseen", None, None, last),
    };
    CdcSlotAlert {
        kind: kind.to_owned(),
        severity: severity.to_owned(),
        bytes,
        seconds,
        since: since.map(|since| since.to_string()),
    }
}

/// What is wrong with the slot of `row` at `now`.
pub(super) fn alerts(row: &SlotRow, now: Timestamp) -> Vec<CdcSlotAlert> {
    if row.state == "creating" {
        let late = time(Some(&row.created_at)).is_some_and(|made| {
            now.duration_since(made)
                .try_into()
                .is_ok_and(|age: std::time::Duration| age >= CREATING_FOR)
        });
        return late
            .then(|| CdcSlotAlert {
                kind: "not_created".to_owned(),
                severity: "warning".to_owned(),
                bytes: None,
                seconds: None,
                since: Some(row.created_at.clone()),
            })
            .into_iter()
            .collect();
    }
    assessed(row, &checks_of(&row.samples), now)
        .map(|found| found.alerts.into_iter().map(shown).collect())
        .unwrap_or_default()
}

fn critical(assessment: Option<&Assessment>) -> Option<Alert> {
    assessment?
        .alerts
        .iter()
        .copied()
        .find(|alert| alert.severity() == Severity::Critical)
}

/// Keeps what a reading at `now` said. A slot that is being dropped, or whose record is gone, is left alone. A slot
/// that the platform made and that is lost stays lost: its stream needs a new copy.
///
/// # Errors
/// The store failed.
pub async fn record(
    tx: &mut TenantTx,
    at: Tenant,
    slot_id: Uuid,
    end: &ReadEnd,
    now: Timestamp,
) -> Result<(), ApiError> {
    if super::life_store::lock(tx, at, slot_id)
        .await
        .map_err(db_failed)?
        .is_none()
    {
        return Ok(());
    }
    let row = store::get(tx, at, slot_id)
        .await
        .map_err(db_failed)?
        .ok_or_else(|| internal("a locked slot is not there".into()))?;
    let mut checks = checks_of(&row.samples);
    let Some(before) = assessed(&row, &checks, now) else {
        return Ok(());
    };
    // A late answer does not go before a newer one.
    if checks.last().is_some_and(|last| last.at >= now) {
        return Ok(());
    }
    let outcome = match end {
        ReadEnd::Read { reading, .. } => Outcome::Read(*reading),
        ReadEnd::Gone => Outcome::Gone,
        ReadEnd::Unread(_) => Outcome::Unread,
    };
    checks.push(Check { at: now, outcome });
    let checks = kept(&checks);
    let after = assessed(&row, &checks, now);
    let samples: Vec<Sample> = checks.iter().map(Sample::from).collect();
    let samples = serde_json::to_string(&samples)
        .map_err(|_| internal("the checks of a slot are not JSON".into()))?;
    let (reading, confirmed_lsn, error) = match end {
        ReadEnd::Read {
            reading,
            confirmed_lsn,
        } => (Some(reading), confirmed_lsn.as_deref(), None),
        ReadEnd::Gone => (None, None, Some("slot_gone")),
        ReadEnd::Unread(why) => (None, None, Some(why.as_str())),
    };
    let lost = after
        .as_ref()
        .is_some_and(|found| found.alerts.contains(&Alert::Lost));
    let state = match (row.state.as_str(), lost) {
        ("lost", false) if row.origin == "watched" && reading.is_some() => "created",
        (_, true) => "lost",
        (same, false) => same,
    };
    let checked = Checked {
        samples: &samples,
        answered: !matches!(end, ReadEnd::Unread(_)),
        active: reading.map(|r| r.active),
        retained: reading.map(|r| signed(r.retained)),
        safe_wal_size: reading.and_then(|r| r.safe_wal_size),
        bound: reading.and_then(|r| r.bound).map(signed),
        wal_rate: after.as_ref().and_then(|a| a.write_rate).map(signed),
        wal_status: reading.and_then(|r| r.wal_status).map(word),
        confirmed_lsn,
        error,
        state,
    };
    let version = store::record_check(tx, at, slot_id, &checked)
        .await
        .map_err(db_failed)?;
    if let (None, Some(alert)) = (critical(Some(&before)), critical(after.as_ref())) {
        let alert = shown(alert);
        let data = json!({
            "slot_id": slot_id, "connection_id": row.connection_id, "pipeline_id": row.pipeline_id,
            "kind": alert.kind, "severity": alert.severity, "bytes": alert.bytes, "seconds": alert.seconds,
        });
        life::emit(tx, at, slot_id, version, "cdc_slot.wal_over", &data).await?;
    }
    Ok(())
}

impl Connections {
    /// Asks for a reading of every slot whose last one is older than [`CHECK_EVERY`]. Does nothing on an install where
    /// nothing reaches a source: the slots then show that they are not seen.
    ///
    /// # Errors
    /// The store failed before any slot was looked at. What fails for one slot is in the answer.
    pub async fn sweep_checks(&self) -> Result<Swept, ApiError> {
        let mut swept = Swept::default();
        if !self.tasks().ready() {
            return Ok(swept);
        }
        let every = i32::try_from(CHECK_EVERY.as_secs()).unwrap_or(i32::MAX);
        let mut tx = self
            .store()
            .cross_organization()
            .await
            .map_err(store_failed)?;
        let due = super::life_store::checks_due(&mut tx, every, PER_PASS)
            .await
            .map_err(db_failed)?;
        tx.rollback().await.map_err(store_failed)?;
        for place in due {
            match self.ask_reading(place.tenant(), place.id, every).await {
                Ok(()) => swept.done += 1,
                Err(error) => swept.failed.push(error),
            }
        }
        Ok(swept)
    }

    async fn ask_reading(&self, at: Tenant, id: Uuid, every: i32) -> Result<(), ApiError> {
        let mut tx = self
            .store()
            .workspace(at.org_id, at.workspace_id)
            .await
            .map_err(store_failed)?;
        let asked = super::life_store::check_asked(&mut tx, at, id, every)
            .await
            .map_err(db_failed)?;
        // Another pass may have asked since.
        let Some((connection_id, slot_name)) = asked else {
            return Ok(());
        };
        let task = ReadTask {
            slot_id: id,
            connection_id,
            slot_name,
        };
        self.tasks()
            .read_slot(&mut tx, at, &task)
            .await
            .map_err(store_failed)?;
        tx.commit().await.map_err(store_failed)
    }
}

#[cfg(test)]
mod tests {
    #![expect(clippy::expect_used, reason = "tests")]

    use super::*;

    fn at(minute: i64) -> Timestamp {
        Timestamp::from_second(1_800_000_000 + minute * 60).expect("a valid time")
    }

    fn read(minute: i64, active: bool) -> Check {
        Check {
            at: at(minute),
            outcome: Outcome::Read(Reading {
                active,
                wal_status: Some(WalStatus::Extended),
                invalidated: false,
                safe_wal_size: Some(-5),
                bound: Some(1 << 30),
                retained: 7,
                written: 9,
            }),
        }
    }

    fn unread(minute: i64) -> Check {
        Check {
            at: at(minute),
            outcome: Outcome::Unread,
        }
    }

    #[test]
    fn a_check_comes_back_from_the_row_as_it_was() {
        let gone = Check {
            at: at(2),
            outcome: Outcome::Gone,
        };
        let checks = vec![read(0, true), unread(1), gone];
        let samples: Vec<Sample> = checks.iter().map(Sample::from).collect();
        let text = serde_json::to_string(&samples).expect("JSON");
        assert_eq!(checks_of(&text), checks);
    }

    #[test]
    fn a_sample_of_another_program_is_no_check() {
        assert_eq!(
            checks_of(r#"[{"at":"x","kind":"gone"},{"kind":"new"}]"#),
            []
        );
        assert_eq!(checks_of("{}"), []);
    }

    #[test]
    fn a_long_outage_keeps_what_was_last_seen_and_three_checks_after_it() {
        let mut checks: Vec<Check> = (0..20).map(|minute| read(minute, true)).collect();
        checks.extend((20..90).map(unread));
        let kept = kept(&checks);
        assert_eq!(kept.first(), Some(&read(9, true)));
        assert_eq!(kept.last(), Some(&unread(22)));
        let slot = Slot {
            watched_since: at(0),
            wanted_since: None,
        };
        assert_eq!(assess(&slot, &kept, at(90)), assess(&slot, &checks, at(90)));
    }

    #[test]
    fn a_slot_that_was_never_seen_keeps_three_checks() {
        let checks: Vec<Check> = (0..9).map(unread).collect();
        assert_eq!(kept(&checks), [unread(0), unread(1), unread(2)]);
    }
}
