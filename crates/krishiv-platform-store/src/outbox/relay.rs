// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The relay (API1-2): one holder at a time gives positions to committed rows, the outbox's and the record tables'
//! (AU-T4c), from one sequence a table.
//!
//! The holder takes `relay_lease` as the cross-organization role ([`Relay::pass`]: take over a free or lapsed
//! lease, raising its epoch; renew a held one). **Stamping is a transaction of the position role that locks the
//! lease row `FOR UPDATE` and checks the holder, the epoch and the expiry inside the lock**, so two holders never
//! stamp at once: under read committed a paused holder that wakes after a take-over would otherwise commit
//! positions below the new holder's, the gap TA1.16 exists to close. A holder paused inside its stamping
//! transaction makes the next holder wait; the server ends that transaction after [`STAMP_IDLE_LIMIT`]
//! (`idle_in_transaction_session_timeout`, set on the transaction, because a paused process cannot run a timer).
//!
//! [`stamp`] takes the [`Locked`] guard that only [`lock`] gives, so no caller stamps without the lease lock. The
//! relay renews its lease only once half of it has passed (and between batches of a long pass), so a burst of
//! appends does not rewrite the lease row once per append.
//!
//! The relay wakes on `LISTEN` ([`APPENDED`]) and on its tick; the notifications that arrive while a pass runs are
//! folded into one wake-up (Postgres folds repeats only within one transaction, so a burst of appends sends one
//! each). After a stamp of the outbox commits it notifies [`STAMPED`].
//!
//! The record tables are stamped every [`RECORDS_EVERY`], not at each wake: their readers (the export, the drop
//! cursor) run by the minute. A turn stamps at most [`RECORD_BATCHES`] batches a table, so a backlog of records
//! never keeps the outbox waiting.
//!
//! A record statement names the days it is about ([`Days`]), so it opens and locks those partitions only (a table
//! keeps a partition a day for its whole period, years of them): the last [`RECENT_DAYS`] days at every turn, and the
//! older ones, where a late row or a relay that was down leaves rows, [`OLDER_PARTITIONS`] partitions at a time in a
//! sweep that starts every [`OLDER_EVERY`]. The stamping transaction is planned with the days' values
//! (`plan_cache_mode`): a generic plan would lock every partition.

use std::collections::VecDeque;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use uuid::Uuid;

use super::{APPENDED, STAMPED};
use crate::clock::Clock;
use crate::listen::Wakes;
use crate::{CrossOrgTx, PositionTx, Store, StoreError};

/// The server's limit on an idle stamping transaction.
pub const STAMP_IDLE_LIMIT: SignedDuration = SignedDuration::from_secs(5);

/// How often the relay stamps the record tables (section 2's table: the unstamped backlog stays under 10 seconds).
pub const RECORDS_EVERY: SignedDuration = SignedDuration::from_secs(5);

/// The most batches of one record table in one turn; a table that used them all is due again at the next pass.
pub const RECORD_BATCHES: u64 = 10;

/// The most batches of the outbox in one pass of [`Relay::run`]; what is left goes on at once in the next pass, after
/// the record tables that are due, unless the relay is told to stop.
pub const OUTBOX_BATCHES: u64 = 10;

/// The longest wait of [`Relay::run`] after failed passes (a longer tick stays the wait).
pub const RETRY_MOST: Duration = Duration::from_secs(15);

/// Days before today (UTC) that every turn stamps: a record is ingested up to 8 days after its time (section 8.3's
/// late records), and one more for a clock that differs from the database's.
pub const RECENT_DAYS: i32 = 9;

/// The most day partitions one statement over the older days opens.
pub const OLDER_PARTITIONS: usize = 30;

/// How often a sweep of the days older than [`RECENT_DAYS`] starts.
pub const OLDER_EVERY: SignedDuration = SignedDuration::from_hours(1);

/// The most of the sweep's statements' worth of days one turn visits.
pub const OLDER_A_TURN: usize = 4;

/// The days of a record table that a stamp is about: rows of `from` up to, not including, `to`. The outbox has no
/// day partitions and ignores them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Days {
    /// The first instant.
    pub from: Timestamp,
    /// The instant after the last.
    pub to: Timestamp,
}

impl Days {
    /// Every instant: the outbox's, which has no partitions. Not for a record table: PostgreSQL's timestamps start
    /// in 4713 BC, so its statement would be refused.
    pub const ALL: Days = Days {
        from: Timestamp::MIN,
        to: Timestamp::MAX,
    };

    /// The last [`RECENT_DAYS`] days before `now`'s (UTC), and everything after.
    ///
    /// # Errors
    /// A time too near the start of the calendar.
    pub fn recent(now: Timestamp) -> Result<Self, StoreError> {
        let from = now
            .to_zoned(TimeZone::UTC)
            .date()
            .checked_sub(jiff::Span::new().days(RECENT_DAYS))
            .and_then(|day| day.to_zoned(TimeZone::UTC))
            .map_err(|e| StoreError::Refused(format!("relay: {now}: {e}")))?
            .timestamp();
        Ok(Self {
            from,
            to: Timestamp::MAX,
        })
    }
}

/// A table the relay stamps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Table {
    /// `outbox`.
    Outbox,
    /// `query_history`.
    QueryHistory,
    /// `audit_records`.
    AuditRecords,
    /// `org_audit_records`.
    OrgAuditRecords,
    /// `install_audit_records`.
    InstallAuditRecords,
    /// `lineage_events`.
    LineageEvents,
    /// `agent_activity`.
    AgentActivity,
}

impl Table {
    /// The record tables, in the order a turn stamps them.
    pub const RECORDS: [Table; 6] = [
        Table::QueryHistory,
        Table::AuditRecords,
        Table::OrgAuditRecords,
        Table::InstallAuditRecords,
        Table::LineageEvents,
        Table::AgentActivity,
    ];

    /// The table's name in the database.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Table::Outbox => "outbox",
            Table::QueryHistory => "query_history",
            Table::AuditRecords => "audit_records",
            Table::OrgAuditRecords => "org_audit_records",
            Table::InstallAuditRecords => "install_audit_records",
            Table::LineageEvents => "lineage_events",
            Table::AgentActivity => "agent_activity",
        }
    }
}

/// What one pass of the relay over one table did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pass {
    /// Another holder has a live lease: nothing was stamped.
    Standby,
    /// The lease was this relay's for the whole pass; `rows` rows got positions, the last of them `last`.
    Stamped {
        /// Rows stamped in this pass.
        rows: u64,
        /// The last position given, if any.
        last: Option<i64>,
        /// The pass ended at its batch limit with a full batch: rows are probably left.
        more: bool,
    },
    /// The lease stopped being this relay's during the pass: another holder took it over, or it lapsed before a
    /// stamp could check it (a batch slower than half the lease). The stamp that found it wrote nothing; the
    /// `rows` of the earlier stamps of this pass committed.
    Lost {
        /// Rows stamped (and committed) in this pass before the lease was lost.
        rows: u64,
    },
}

/// One process's relay.
pub struct Relay {
    store: Store,
    clock: Arc<dyn Clock>,
    holder: Uuid,
    lease: SignedDuration,
    batch: i64,
    tick: Duration,
    epoch: Option<i64>,
    /// When this relay's lease ends, as of its last take or renewal.
    expires: Option<Timestamp>,
    /// When the record tables are next due; `None` is now.
    records_due: Option<Timestamp>,
    /// What is left of the sweep over the older days, and whether its pass failed once (it is tried twice a sweep).
    older: VecDeque<(Table, Days, bool)>,
    /// When the next sweep starts; `None` is now.
    older_due: Option<Timestamp>,
}

impl fmt::Debug for Relay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Relay")
            .field("holder", &self.holder)
            .field("lease", &self.lease)
            .field("batch", &self.batch)
            .field("tick", &self.tick)
            .field("epoch", &self.epoch)
            .finish_non_exhaustive()
    }
}

fn micros(duration: SignedDuration, what: &str) -> Result<i64, StoreError> {
    i64::try_from(duration.as_micros())
        .ok()
        .filter(|us| *us > 0)
        .ok_or_else(|| {
            StoreError::Refused(format!("relay: {what} {duration} is not a positive length"))
        })
}

/// The wait before the next pass after `failures` failed ones in a row: the tick, doubled for every failure after the
/// first, up to [`RETRY_MOST`].
fn wait(tick: Duration, failures: u32) -> Duration {
    let doubled = 2u32.saturating_pow(failures.saturating_sub(1));
    tick.saturating_mul(doubled).min(RETRY_MOST.max(tick))
}

/// What one stamping transaction did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    /// Rows that got a position.
    pub rows: u64,
    /// The last position given, if any.
    pub last: Option<i64>,
    /// The batch was full: as many rows without a position were found as it may take (one deleted before its
    /// update counts, so a batch cut short that way is not taken for the end of the backlog).
    pub full: bool,
}

/// A stamping transaction whose lease check passed: the lease row is locked by it. Only [`lock`] makes one, and
/// [`stamp`] needs one.
#[derive(Debug)]
pub struct Locked<'t> {
    tx: &'t mut PositionTx,
}

/// What [`lock`] answers.
#[derive(Debug)]
pub enum Lock<'t> {
    /// The lease is still this holder's: stamp through the guard, then commit the transaction.
    Held(Locked<'t>),
    /// Another holder has the lease, or it lapsed: write nothing, roll back.
    Lost,
}

impl Lock<'_> {
    /// Whether the check passed.
    #[must_use]
    pub fn is_held(&self) -> bool {
        matches!(self, Lock::Held(_))
    }
}

/// Takes the relay's lease for `holder` when it is free or lapsed at `now` (raising the epoch), or renews it when
/// `held` is the epoch `holder` already has; the epoch held after, or `None` when another holder has a live lease.
/// Commit `tx` before stamping.
///
/// # Errors
/// A lease that is not positive, or the database.
pub async fn take(
    tx: &mut CrossOrgTx,
    holder: Uuid,
    held: Option<i64>,
    now: Timestamp,
    lease: SignedDuration,
) -> Result<Option<i64>, StoreError> {
    let lease_us = micros(lease, "lease")?;
    let epoch = sqlx::query_scalar!(
        "UPDATE relay_lease SET holder = $1, \
             epoch = CASE WHEN holder = $1 AND epoch = $4 THEN epoch ELSE epoch + 1 END, \
             expires_at = to_timestamp(($2::bigint + $3::bigint) / 1000000.0) \
         WHERE (holder = $1 AND epoch = $4) OR holder IS NULL \
            OR expires_at <= to_timestamp($2::bigint / 1000000.0) \
         RETURNING epoch",
        holder.to_string(),
        now.as_microsecond(),
        lease_us,
        held,
    )
    .fetch_optional(&mut **tx)
    .await?;
    Ok(epoch)
}

/// Fences a stamping transaction. It sets the idle limit to `idle` (the server ends the transaction if the holder
/// pauses) and has the statements planned with their values, so only the partitions of a [`Days`] are opened. Then it
/// locks the lease row `FOR UPDATE` and checks inside the lock that `holder` still has `epoch` and the lease is live
/// at `now`. On [`Lock::Held`] stamp through the guard, then commit `tx`; on [`Lock::Lost`] roll it back.
///
/// # Errors
/// An idle limit that is not positive, or the database.
pub async fn lock<'t>(
    tx: &'t mut PositionTx,
    holder: Uuid,
    epoch: i64,
    now: Timestamp,
    idle: SignedDuration,
) -> Result<Lock<'t>, StoreError> {
    let idle_ms = (micros(idle, "idle limit")? / 1000).max(1).to_string();
    sqlx::query!(
        "SELECT set_config('idle_in_transaction_session_timeout', $1, true) AS idle, \
                set_config('plan_cache_mode', 'force_custom_plan', true) AS plan",
        idle_ms,
    )
    .fetch_one(&mut **tx)
    .await?;
    let lease = sqlx::query!(
        "SELECT holder, epoch, (extract(epoch FROM expires_at) * 1000000)::bigint AS expires_us \
         FROM relay_lease FOR UPDATE"
    )
    .fetch_one(&mut **tx)
    .await?;
    // Once the lease row is ours, each later lock wait is bounded by the idle limit too: a stamp that waits on a
    // record row another transaction holds (a delete not yet committed) fails with `lock_not_available` instead of
    // keeping the lease and its pass; the next turn retries the pass.
    sqlx::query!(
        "SELECT set_config('lock_timeout', $1, true) AS lock_wait",
        idle_ms,
    )
    .fetch_one(&mut **tx)
    .await?;
    let now_us = now.as_microsecond();
    let held = lease.holder.as_deref() == Some(holder.to_string().as_str())
        && lease.epoch == epoch
        && lease.expires_us.is_some_and(|e| e > now_us);
    Ok(if held {
        Lock::Held(Locked { tx })
    } else {
        Lock::Lost
    })
}

/// The three statements of a stamp, with the table's name in each (sqlx checks every one of them); a record table's
/// first and last name its days by the partition column.
macro_rules! stamp_rows {
    ($tx:expr, $batch:expr, $table:tt $(, $column:tt, $days:expr)?) => {{
        let order = sqlx::query_scalar!(
            "SELECT insert_order FROM "
                + $table
                + " WHERE position IS NULL"
                $(+ " AND " + $column + " >= to_timestamp($2::bigint / 1000000.0) AND " + $column
                + " < to_timestamp($3::bigint / 1000000.0)")?
                + " ORDER BY insert_order LIMIT $1",
            $batch,
            $($days.from.as_microsecond(), $days.to.as_microsecond(),)?
        )
        .fetch_all(&mut **$tx)
        .await?;
        if order.is_empty() {
            (0, None, 0)
        } else {
            let n = i64::try_from(order.len())
                .map_err(|_| StoreError::Refused("relay: batch overflow".into()))?;
            let positions = sqlx::query_scalar!(
                "SELECT p AS \"p!\" FROM (SELECT nextval('"
                    + $table
                    + "_position') AS p \
                 FROM generate_series(1, $1::bigint)) s ORDER BY p",
                n,
            )
            .fetch_all(&mut **$tx)
            .await?;
            let rows = sqlx::query!(
                "UPDATE "
                    + $table
                    + " o SET position = v.p, positioned_at = statement_timestamp() \
                 FROM unnest($1::bigint[], $2::bigint[]) AS v(ord, p) \
                 WHERE o.insert_order = v.ord AND o.position IS NULL"
                $(+ " AND o." + $column + " >= to_timestamp($3::bigint / 1000000.0) AND o." + $column
                + " < to_timestamp($4::bigint / 1000000.0)")?,
                &order,
                &positions,
                $($days.from.as_microsecond(), $days.to.as_microsecond(),)?
            )
            .execute(&mut **$tx)
            .await?
            .rows_affected();
            (rows, positions.last().copied(), n)
        }
    }};
}

/// Gives positions to up to `batch` committed rows of `table`'s `days` without one, in insert order, and stamps their
/// `positioned_at` (the database's time). A stamp of the outbox notifies [`STAMPED`] with the last position when the
/// transaction commits.
///
/// # Errors
/// The database.
pub async fn stamp(
    locked: &mut Locked<'_>,
    table: Table,
    days: Days,
    batch: i64,
) -> Result<Stamp, StoreError> {
    let tx = &mut *locked.tx;
    let batch = batch.max(1);
    let (rows, last, found) = match table {
        Table::Outbox => stamp_rows!(tx, batch, "outbox"),
        Table::QueryHistory => stamp_rows!(tx, batch, "query_history", "ended_at", days),
        Table::AuditRecords => stamp_rows!(tx, batch, "audit_records", "at", days),
        Table::OrgAuditRecords => stamp_rows!(tx, batch, "org_audit_records", "at", days),
        Table::InstallAuditRecords => stamp_rows!(tx, batch, "install_audit_records", "at", days),
        Table::LineageEvents => stamp_rows!(tx, batch, "lineage_events", "day", days),
        Table::AgentActivity => stamp_rows!(tx, batch, "agent_activity", "event_time", days),
    };
    if let (Table::Outbox, Some(last)) = (table, last) {
        sqlx::query!(
            "SELECT pg_notify($1, $2) AS sent",
            STAMPED,
            last.to_string()
        )
        .fetch_one(&mut **tx)
        .await?;
    }
    Ok(Stamp {
        rows,
        last,
        full: found >= batch,
    })
}

impl Relay {
    /// A relay with the defaults: a 15-second lease, 1,000 rows a stamp, a 1-second tick.
    #[must_use]
    pub fn new(store: Store, clock: Arc<dyn Clock>, holder: Uuid) -> Self {
        Self {
            store,
            clock,
            holder,
            lease: SignedDuration::from_secs(15),
            batch: 1000,
            tick: Duration::from_secs(1),
            epoch: None,
            expires: None,
            records_due: None,
            older: VecDeque::new(),
            older_due: None,
        }
    }

    /// With another lease length, rows per stamp (at least 1) and tick.
    #[must_use]
    pub fn with_timing(mut self, lease: SignedDuration, batch: i64, tick: Duration) -> Self {
        self.lease = lease;
        self.batch = batch.max(1);
        self.tick = tick;
        self
    }

    /// The epoch of the lease this relay holds, if it holds one.
    #[must_use]
    pub fn epoch(&self) -> Option<i64> {
        self.epoch
    }

    /// The epoch to stamp with: the held one while less than half the lease has passed, else a take or renewal
    /// (one cross-organization transaction); `None` when another holder has a live lease.
    async fn hold_lease(&mut self) -> Result<Option<i64>, StoreError> {
        let now = self.clock.now();
        let half = self.lease / 2;
        if let (Some(epoch), Some(expires)) = (self.epoch, self.expires)
            && expires.checked_sub(half).is_ok_and(|fresh| now < fresh)
        {
            return Ok(Some(epoch));
        }
        let mut tx = self.store.cross_organization().await?;
        let epoch = take(&mut tx, self.holder, self.epoch, now, self.lease).await?;
        tx.commit().await?;
        self.epoch = epoch;
        self.expires =
            match epoch {
                Some(_) => Some(now.checked_add(self.lease).map_err(|e| {
                    StoreError::Refused(format!("relay: lease end out of range: {e}"))
                })?),
                None => None,
            };
        Ok(epoch)
    }

    /// One pass over the outbox: take or renew the lease when due, then stamp batches until a batch is short,
    /// renewing between batches when half the lease has passed.
    ///
    /// # Errors
    /// A lease that is not positive, or the database.
    pub async fn pass(&mut self) -> Result<Pass, StoreError> {
        self.pass_over(Table::Outbox, Days::ALL, u64::MAX).await
    }

    /// One turn over the record tables if they are due ([`RECORDS_EVERY`] since the last turn, or at once after a
    /// turn that left a full backlog or stopped without the lease): a pass over each one's recent days, of at most
    /// [`RECORD_BATCHES`] batches, then up to [`OLDER_A_TURN`] such passes of the sweep over the older days. Empty
    /// when they are not due. A pass that fails does not stop the others (the older days of a failed one are tried
    /// once more at the end of the sweep, then wait for the next); a pass without the lease is the turn's last.
    pub async fn records_turn(&mut self) -> Vec<(Table, Result<Pass, StoreError>)> {
        let now = self.clock.now();
        if self.records_due.is_some_and(|due| now < due) {
            return Vec::new();
        }
        let mut again = false;
        let mut done = Vec::new();
        let recent = match Days::recent(now) {
            Ok(days) => days,
            Err(e) => {
                self.records_due = now.checked_add(RECORDS_EVERY).ok();
                return vec![(Table::RECORDS[0], Err(e))];
            }
        };
        let mut stopped = false;
        for table in Table::RECORDS {
            let pass = self.pass_over(table, recent, RECORD_BATCHES).await;
            let stop = matches!(pass, Ok(Pass::Standby | Pass::Lost { .. }));
            again |= stop || matches!(pass, Ok(Pass::Stamped { more: true, .. }));
            done.push((table, pass));
            if stop {
                stopped = true;
                break;
            }
        }
        if !stopped && self.older.is_empty() && self.older_due.is_none_or(|due| now >= due) {
            self.older_due = now.checked_add(OLDER_EVERY).ok();
            for table in Table::RECORDS {
                match self.older_days(table, recent.from).await {
                    Ok(days) => self
                        .older
                        .extend(days.into_iter().map(|d| (table, d, false))),
                    Err(e) => {
                        self.older_due = None;
                        done.push((table, Err(e)));
                    }
                }
            }
        }
        for _ in 0..OLDER_A_TURN {
            if stopped {
                break;
            }
            let Some((table, days, failed)) = self.older.pop_front() else {
                break;
            };
            let pass = self.pass_over(table, days, RECORD_BATCHES).await;
            stopped = matches!(pass, Ok(Pass::Standby | Pass::Lost { .. }));
            let more = matches!(pass, Ok(Pass::Stamped { more: true, .. }));
            if stopped || more {
                self.older.push_front((table, days, failed));
                again = true;
            } else if pass.is_err() && !failed {
                self.older.push_back((table, days, true));
            }
            done.push((table, pass));
        }
        self.records_due = if again {
            None
        } else {
            now.checked_add(RECORDS_EVERY).ok()
        };
        done
    }

    /// The days of `table`'s partitions before `before`, the newest first, [`OLDER_PARTITIONS`] partitions each.
    async fn older_days(&self, table: Table, before: Timestamp) -> Result<Vec<Days>, StoreError> {
        let mut tx = self.store.position().await?;
        let starts = sqlx::query_scalar!(
            "SELECT (extract(epoch FROM p.start) * 1000000)::bigint AS \"start!\" \
             FROM (SELECT substring(pg_get_expr(c.relpartbound, c.oid) \
                                    FROM $re$FROM \\('([^']+)'\\)$re$)::timestamptz AS start \
                   FROM pg_inherits i JOIN pg_class c ON c.oid = i.inhrelid \
                   WHERE i.inhparent = to_regclass('public.' || $1::text)) p \
             WHERE p.start < to_timestamp($2::bigint / 1000000.0) ORDER BY 1 DESC",
            table.name(),
            before.as_microsecond(),
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        starts
            .chunks(OLDER_PARTITIONS)
            .filter_map(|c| Some((*c.last()?, *c.first()?)))
            .map(|(oldest, newest)| {
                let at = |us| Timestamp::from_microsecond(us);
                Ok(Days {
                    from: at(oldest)?,
                    to: at(newest)?.checked_add(SignedDuration::from_hours(24))?,
                })
            })
            .collect::<Result<_, jiff::Error>>()
            .map_err(|e| StoreError::Refused(format!("relay: a day of {}: {e}", table.name())))
    }

    async fn pass_over(
        &mut self,
        table: Table,
        days: Days,
        batches: u64,
    ) -> Result<Pass, StoreError> {
        let mut rows = 0;
        let mut last = None;
        let mut first = true;
        let mut left = batches;
        loop {
            let Some(epoch) = self.hold_lease().await? else {
                return Ok(if first {
                    Pass::Standby
                } else {
                    Pass::Lost { rows }
                });
            };
            first = false;
            let mut tx = self.store.position().await?;
            let done = match lock(
                &mut tx,
                self.holder,
                epoch,
                self.clock.now(),
                STAMP_IDLE_LIMIT,
            )
            .await?
            {
                Lock::Held(mut locked) => stamp(&mut locked, table, days, self.batch).await?,
                Lock::Lost => {
                    tx.rollback().await?;
                    self.epoch = None;
                    self.expires = None;
                    return Ok(Pass::Lost { rows });
                }
            };
            tx.commit().await?;
            rows += done.rows;
            last = done.last.or(last);
            left = left.saturating_sub(1);
            if left == 0 || !done.full {
                return Ok(Pass::Stamped {
                    rows,
                    last,
                    more: done.full,
                });
            }
        }
    }

    /// Runs passes until `shutdown` resolves: one at once, then one after each wake-up or each tick, each over the
    /// outbox (at most [`OUTBOX_BATCHES`] batches; a pass that leaves rows is followed by the next at once) and then
    /// over the record tables that are due ([`Relay::records_turn`]). After failed passes over the outbox the wait
    /// grows from the tick to [`RETRY_MOST`], so a database that is down is not reported every tick. The
    /// appends' notifications are folded into one wake-up while a pass runs, so a burst costs a
    /// pass or two, not one per append. `on_pass` sees every pass's table and its result or error (the caller logs; a failed
    /// pass is retried on the next wake). A cut listener is opened again by its task; the tick goes on meanwhile.
    pub async fn run<F>(mut self, shutdown: impl std::future::Future<Output = ()>, mut on_pass: F)
    where
        F: FnMut(Table, Result<Pass, StoreError>),
    {
        tokio::pin!(shutdown);
        let wakes = Wakes::start(&self.store, APPENDED, self.tick).await;
        let mut failures = 0u32;
        loop {
            let pass = self
                .pass_over(Table::Outbox, Days::ALL, OUTBOX_BATCHES)
                .await;
            failures = if pass.is_err() {
                failures.saturating_add(1)
            } else {
                0
            };
            let more = matches!(pass, Ok(Pass::Stamped { more: true, .. }));
            // Without the lease the record tables are not tried: the next pass is theirs too.
            let without = matches!(pass, Ok(Pass::Standby | Pass::Lost { .. }));
            on_pass(Table::Outbox, pass);
            if !without {
                for (table, pass) in self.records_turn().await {
                    on_pass(table, pass);
                }
            }
            let wait = if more {
                Duration::ZERO
            } else {
                wait(self.tick, failures)
            };
            tokio::select! {
                // The stop first: a backlog's zero wait must not win over it.
                biased;
                () = &mut shutdown => return,
                () = tokio::time::sleep(wait) => {}
                () = wakes.notified() => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wait_grows_with_failures_to_its_limit_and_never_under_the_tick() {
        let second = Duration::from_secs(1);
        let waits: Vec<u64> = [0, 1, 2, 3, 4, 5, 40, u32::MAX]
            .map(|failures| wait(second, failures).as_secs())
            .to_vec();
        assert_eq!(waits, [1, 1, 2, 4, 8, 15, 15, 15]);
        let hour = Duration::from_secs(3600);
        assert_eq!(wait(hour, 0), hour);
        assert_eq!(wait(hour, 9), hour);
    }
}
