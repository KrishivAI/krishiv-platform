// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a server says of one replication slot and of the log it keeps for it. One statement, so the numbers belong to
//! one moment; it reads views that every role may read, and no table of the customer's.

use std::time::Duration;

use tokio_postgres::Client;

use crate::pg_check::broken;
use crate::reason::Reason;
use crate::slot::{begin, first, flag, in_transaction, is_plain, value};

/// The log as the server's setting counts it.
const MIB: u64 = 1 << 20;

/// The state of a slot, and the room it has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotFacts {
    /// A reader is connected to it.
    pub active: bool,
    /// The server's word for the log that the slot needs (`pg_replication_slots.wal_status`).
    pub wal_status: Option<String>,
    /// The server says that the slot cannot be used any more. Only from version 17; `lost` says it before.
    pub invalidated: bool,
    /// The bytes that can still be written before the slot is lost; none without a bound.
    pub safe_wal_size: Option<i64>,
    /// `max_slot_wal_keep_size` in bytes; none when the server sets no bound.
    pub bound: Option<u64>,
    /// The bytes of log kept for the slot.
    pub retained: u64,
    /// The server's write position, as a byte count.
    pub written: u64,
    /// The position that the slot's reader has confirmed.
    pub confirmed_lsn: Option<String>,
}

/// The slot `name`, which is one that the platform writes. The casts give integers: `pg_wal_lsn_diff` is a numeric.
fn statement(name: &str) -> String {
    format!(
        "SELECT s.active, s.wal_status, to_jsonb(s) ->> 'invalidation_reason' IS NOT NULL, s.safe_wal_size, \
         (SELECT setting::bigint FROM pg_settings WHERE name = 'max_slot_wal_keep_size'), \
         greatest(pg_wal_lsn_diff(w.at, coalesce(s.restart_lsn, w.at)), 0)::bigint, \
         pg_wal_lsn_diff(w.at, '0/0')::bigint, s.confirmed_flush_lsn::text \
         FROM (SELECT pg_current_wal_lsn() AS at) w, pg_replication_slots s WHERE s.slot_name = '{name}'"
    )
}

/// Reads the slot `name`; `None` when the server has none. The caller has spawned the [`crate::Driver`] and bounds
/// the whole call.
///
/// # Errors
/// The [`Reason`] of the statement that failed, as on a server that is a replica. A name that the platform does not
/// write is refused as SQLSTATE `42602` (`invalid_name`), before anything is sent.
pub async fn read_slot(
    client: &Client,
    name: &str,
    statement_timeout: Duration,
) -> Result<Option<SlotFacts>, Reason> {
    if !is_plain(name) {
        return Err(Reason::ServerError("42602".to_owned()));
    }
    let sql = statement(name);
    let row = in_transaction(client, &begin(statement_timeout), first(client, &sql)).await?;
    row.as_deref().map(facts).transpose()
}

fn facts(row: &[Option<String>]) -> Result<SlotFacts, Reason> {
    let text = |column: usize| row.get(column).cloned().ok_or_else(broken);
    let megabytes: i64 = number(value(row, 4)?)?;
    Ok(SlotFacts {
        active: flag(row, 0)?,
        wal_status: text(1)?,
        invalidated: flag(row, 2)?,
        safe_wal_size: text(3)?.as_deref().map(number).transpose()?,
        // -1 is no bound. 0 is one: nothing is kept past a checkpoint.
        bound: u64::try_from(megabytes)
            .ok()
            .map(|size| size.saturating_mul(MIB)),
        retained: number(value(row, 5)?)?,
        written: number(value(row, 6)?)?,
        confirmed_lsn: text(7)?,
    })
}

fn number<T: std::str::FromStr>(text: &str) -> Result<T, Reason> {
    text.parse().map_err(|_| broken())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(columns: [Option<&str>; 8]) -> Vec<Option<String>> {
        columns.into_iter().map(|c| c.map(str::to_owned)).collect()
    }

    #[test]
    fn a_server_without_a_bound_says_minus_one() -> Result<(), Reason> {
        let mut columns = [
            Some("f"),
            Some("reserved"),
            Some("f"),
            None,
            Some("-1"),
            Some("10"),
            Some("20"),
            Some("0/A"),
        ];
        let read = facts(&row(columns))?;
        assert_eq!((read.bound, read.safe_wal_size), (None, None));
        assert_eq!((read.retained, read.written), (10, 20));
        columns[4] = Some("0");
        assert_eq!(facts(&row(columns))?.bound, Some(0));
        columns[4] = Some("2");
        columns[3] = Some("-5");
        let read = facts(&row(columns))?;
        assert_eq!((read.bound, read.safe_wal_size), (Some(2 << 20), Some(-5)));
        Ok(())
    }

    #[test]
    fn an_answer_of_another_form_is_refused() {
        assert!(facts(&[]).is_err());
        let columns = [
            Some("maybe"),
            None,
            None,
            None,
            Some("1"),
            Some("1"),
            Some("1"),
            None,
        ];
        assert!(facts(&row(columns)).is_err());
    }
}
