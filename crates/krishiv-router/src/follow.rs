// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Following the table (router.md section 4): the state the stream drives, kept apart from the socket so that
//! every rule of section 4.4 is a test with a made-up clock.
//!
//! A [`Follower`] holds the table (or none), whether a stream is live, and since when it is not. Every
//! connection of the stream starts with a [`Snapshot`] ([`Follower::snapshot`]); then each line is a change or
//! a heartbeat ([`Line`], [`Follower::line`]). A change whose version is not the next one, a heartbeat whose
//! version is not the table's, or no snapshot, change or heartbeat for [`LINE_TIMEOUT`] (the stream's deadline;
//! blank lines do not count) ends the connection ([`Follower::lost`]): the next connection's snapshot replaces
//! the table. While no stream is live the table is *stale*: running computes are still served and nothing is
//! woken ([`Freshness`]). A workspace with a network allowlist is checked against the list of the table, stale or not,
//! until [`STALE_BOUND`]; past it the list may have changed unseen and nobody is let in (`stale_walled`). A router
//! started from the snapshot file counts the file's age as time already stale.

use std::net::IpAddr;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use tokio::sync::futures::Notified;

use crate::table::{
    Change, Close, Decision, Denial, Freshness, Row, Snapshot, Table, TableError, Target,
};

/// No complete line (change or heartbeat) for this long ends the connection: three heartbeats of 5 s missed.
pub const LINE_TIMEOUT: Duration = Duration::from_secs(15);

/// Stale for this long (or started from a file this old) refuses walled workspaces (section 4.4, RO10).
pub const STALE_BOUND: Duration = Duration::from_secs(15 * 60);

/// One line of the stream after its snapshot (section 4.1): a change, or a heartbeat with the table's version.
///
/// The wire form is the one of [`Change`] with one more `op`: `{"op":"heartbeat","version":N}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Line {
    /// The row for `row.name` is now this one.
    Put {
        /// The table's version after this change.
        version: u64,
        /// The row.
        row: Row,
    },
    /// The name has no row any more.
    Remove {
        /// The table's version after this change.
        version: u64,
        /// The name.
        name: String,
    },
    /// Nothing changed; the table's version on the server.
    Heartbeat {
        /// The table's version.
        version: u64,
    },
}

/// Why a line is not taken: the connection ends and the next one starts from a snapshot.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FollowError {
    /// A change was not the next version, or a row is not valid.
    #[error(transparent)]
    Table(#[from] TableError),
    /// A heartbeat names a version other than the table's: a change was missed.
    #[error("router table heartbeat at {got}, the table is at {have}")]
    Heartbeat {
        /// The table's version.
        have: u64,
        /// The heartbeat's version.
        got: u64,
    },
    /// A line came before the connection's snapshot.
    #[error("router table line before the snapshot")]
    NoSnapshot,
}

/// Where a new connection goes, owned so the lock is not held past the lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    /// Connect to this member.
    Connect(Target),
    /// Start the compute and hold the connection ([`crate::hold::Waker`]); a router with no waker closes.
    Wake,
    /// The compute is starting: hold the connection with no wake call ([`crate::hold::Waker`]).
    Hold,
    /// Close; the counter takes the label.
    Close(Close),
    /// The workspace's network allowlist refuses the client: close, and report it ([`crate::refusals`]).
    Denied(Denial),
}

/// What `/readyz` and the metrics say about the table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Status {
    /// The table's version, if there is a table.
    pub version: Option<u64>,
    /// How fresh it is; `None` with no table.
    pub freshness: Option<Freshness>,
}

impl Status {
    /// Ready means a table to serve from (section 4.3: with no file and no `platformd` it accepts nothing).
    #[must_use]
    pub const fn ready(self) -> bool {
        self.version.is_some()
    }

    /// The `/readyz` detail: `fresh`, `stale`, `stale_past_bound`, or `no_table`.
    #[must_use]
    pub const fn detail(self) -> &'static str {
        match self.freshness {
            None => "no_table",
            Some(Freshness::Fresh) => "fresh",
            Some(Freshness::Stale) => "stale",
            Some(Freshness::StalePastBound) => "stale_past_bound",
        }
    }
}

/// The table and its freshness, driven by the stream's events.
#[derive(Debug, Clone)]
pub struct Follower {
    table: Option<Table>,
    /// A connection is open and its snapshot was taken.
    live: bool,
    /// When the last live stream ended (or the router started without one).
    stale_since: Instant,
    /// Time already stale before `stale_since`: the snapshot file's age at start.
    stale_before: Duration,
    /// The table changed (or the file must be stamped again) since the snapshot file was last written.
    dirty: bool,
}

impl Follower {
    /// A router at start, with the snapshot file's table and age if there was a usable file.
    #[must_use]
    pub fn start(file: Option<(Table, Duration)>, now: Instant) -> Self {
        let (table, stale_before) = match file {
            Some((table, age)) => (Some(table), age),
            None => (None, Duration::ZERO),
        };
        Self {
            table,
            live: false,
            stale_since: now,
            stale_before,
            dirty: false,
        }
    }

    /// The table, if any.
    #[must_use]
    pub const fn table(&self) -> Option<&Table> {
        self.table.as_ref()
    }

    /// Whether a connection is live.
    #[must_use]
    pub const fn live(&self) -> bool {
        self.live
    }

    /// A connection's first message: the whole table. The connection is live from here.
    ///
    /// # Errors
    /// A snapshot the table refuses; the old table is kept and the connection ends.
    pub fn snapshot(&mut self, snapshot: Snapshot, now: Instant) -> Result<(), FollowError> {
        let table = Table::from_snapshot(snapshot);
        match table {
            Ok(table) => {
                self.table = Some(table);
                self.live = true;
                self.stale_before = Duration::ZERO;
                self.dirty = true;
                Ok(())
            }
            Err(e) => {
                self.lost(now);
                Err(e.into())
            }
        }
    }

    /// The next line of a live connection. On an error the connection is lost; the table keeps what it had.
    ///
    /// # Errors
    /// [`FollowError::NoSnapshot`] when not live; a gap, a bad row or a heartbeat at another version.
    pub fn line(&mut self, line: Line, now: Instant) -> Result<(), FollowError> {
        let result = self.try_line(line);
        if result.is_err() {
            self.lost(now);
        }
        result
    }

    /// The next line of a live connection, as [`Follower::line`], but a refused line leaves the connection
    /// live: the caller first hands what the stream accepted to the writer, then calls [`Follower::lost`]. A
    /// refused line changes nothing.
    ///
    /// # Errors
    /// As [`Follower::line`].
    pub fn try_line(&mut self, line: Line) -> Result<(), FollowError> {
        let Some(table) = self.table.as_mut().filter(|_| self.live) else {
            return Err(FollowError::NoSnapshot);
        };
        let change = match line {
            Line::Heartbeat { version } if version == table.version() => return Ok(()),
            Line::Heartbeat { version } => {
                return Err(FollowError::Heartbeat {
                    have: table.version(),
                    got: version,
                });
            }
            Line::Put { version, row } => Change::Put { version, row },
            Line::Remove { version, name } => Change::Remove { version, name },
        };
        table.apply(change)?;
        self.dirty = true;
        Ok(())
    }

    /// The connection ended (closed, failed, or a line refused). The table goes stale from now, unless it
    /// already was.
    pub fn lost(&mut self, now: Instant) {
        if self.live {
            self.live = false;
            self.stale_since = now;
            self.stale_before = Duration::ZERO;
        }
    }

    /// How fresh the table is; `None` with no table.
    #[must_use]
    pub fn freshness(&self, now: Instant) -> Option<Freshness> {
        self.table.as_ref()?;
        if self.live {
            return Some(Freshness::Fresh);
        }
        let stale = now
            .saturating_duration_since(self.stale_since)
            .saturating_add(self.stale_before);
        Some(if stale >= STALE_BOUND {
            Freshness::StalePastBound
        } else {
            Freshness::Stale
        })
    }

    /// Where a new connection from `source` for `name` goes. With no table, nowhere (section 4.3).
    #[must_use]
    pub fn route(&self, name: &str, source: IpAddr, now: Instant) -> Route {
        let (Some(table), Some(freshness)) = (self.table.as_ref(), self.freshness(now)) else {
            return Route::Close(Close::NoTable);
        };
        match table.decide(name, freshness, source) {
            Decision::Connect(target) => Route::Connect(target.clone()),
            Decision::Wake => Route::Wake,
            Decision::Hold => Route::Hold,
            Decision::Close(close) => Route::Close(close),
            Decision::Denied {
                workspace_id,
                reason,
            } => Route::Denied(Denial {
                workspace_id: workspace_id.to_owned(),
                reason,
            }),
        }
    }

    /// Asks for the file to be written at the next chance: after a failed write, or to stamp a quiet table.
    pub const fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// The status for `/readyz` and the metrics.
    #[must_use]
    pub fn status(&self, now: Instant) -> Status {
        Status {
            version: self.table.as_ref().map(Table::version),
            freshness: self.freshness(now),
        }
    }

    /// The snapshot to write to the file, if the table changed since the last one and a stream is live;
    /// marks it written. The file is never written while no stream is live: its stamp would then claim a
    /// freshness the table does not have. A write that fails calls [`Follower::mark_dirty`] to try again.
    pub fn take_dirty(&mut self) -> Option<Snapshot> {
        if !self.dirty || !self.live {
            return None;
        }
        self.dirty = false;
        self.table.as_ref().map(Table::snapshot)
    }
}

/// A [`Follower`] shared by the stream task and the connections. Each call holds the lock for one step.
#[derive(Debug)]
pub struct Shared {
    inner: Mutex<Follower>,
    changed: Notify,
}

impl Shared {
    /// Shares a follower.
    #[must_use]
    pub const fn new(follower: Follower) -> Self {
        Self {
            inner: Mutex::new(follower),
            changed: Notify::const_new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Follower> {
        // A poisoned lock is taken as is: every step leaves the follower whole.
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs `f` on the follower, then wakes [`Shared::changed`] if the table changed or the stream came or went.
    pub fn with<T>(&self, f: impl FnOnce(&mut Follower) -> T) -> T {
        let mut guard = self.lock();
        let live = guard.live;
        let result = f(&mut guard);
        let notify = guard.dirty || guard.live != live;
        drop(guard);
        if notify {
            self.changed.notify_waiters();
        }
        result
    }

    /// Completes at the next change of the table or of the stream's state.
    pub fn changed(&self) -> Notified<'_> {
        self.changed.notified()
    }

    /// The compute of a name's row.
    #[must_use]
    pub fn compute_id(&self, name: &str) -> Option<String> {
        self.lock()
            .table()
            .and_then(|t| t.get(name))
            .map(|row| row.compute_id.clone())
    }

    /// Where a new connection from `source` for `name` goes, now.
    #[must_use]
    pub fn route(&self, name: &str, source: IpAddr) -> Route {
        self.lock().route(name, source, Instant::now())
    }

    /// The status, now.
    #[must_use]
    pub fn status(&self) -> Status {
        self.lock().status(Instant::now())
    }
}

#[cfg(test)]
mod tests {
    //! Tests of the follower: snapshot then lines, every way a connection is lost, freshness and its bound, the
    //! file's age at start, the dirty mark and the wire form of a line.

    #![expect(
        clippy::unwrap_used,
        reason = "tests: a failed unwrap is the test failing"
    )]
    use super::*;
    use crate::table::{AllowlistMode, AllowlistRef, DenyReason, StartRefusal, State, Wake};

    /// A client's address, in the list of the walled row.
    const SOURCE: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(198, 51, 100, 20));
    /// Another client's, in no list.
    const ELSEWHERE: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(203, 0, 113, 7));

    fn denied(reason: DenyReason) -> Route {
        Route::Denied(Denial {
            workspace_id: "w".into(),
            reason,
        })
    }

    fn target(member: &str) -> Target {
        Target {
            member_id: member.into(),
            address: format!("{member}.cell"),
            port: 15002,
            weight: 0,
            accepts_new: true,
            proxy_protocol: false,
        }
    }

    fn row(name: &str, state: State, version: u64) -> Row {
        Row {
            name: name.into(),
            org_id: "o".into(),
            workspace_id: "w".into(),
            compute_id: "c".into(),
            state,
            start_refusal: None,
            wake: Wake::OnConnect,
            targets: vec![target("m1")],
            allowlist_ref: None,
            version,
        }
    }

    fn snap(version: u64, rows: Vec<Row>) -> Snapshot {
        Snapshot { version, rows }
    }

    fn live(now: Instant) -> Follower {
        let mut f = Follower::start(None, now);
        f.snapshot(snap(3, vec![row("a", State::Running, 3)]), now)
            .unwrap();
        f
    }

    const S: Duration = Duration::from_secs(1);

    #[test]
    fn no_table_accepts_nothing() {
        let t0 = Instant::now();
        let f = Follower::start(None, t0);
        assert_eq!(f.route("a", SOURCE, t0), Route::Close(Close::NoTable));
        let status = f.status(t0);
        assert!(!status.ready());
        assert_eq!(status.detail(), "no_table");
        assert_eq!(f.freshness(t0), None);
        assert!(!f.live());
    }

    #[test]
    fn snapshot_makes_it_live_and_fresh() {
        let t0 = Instant::now();
        let mut f = live(t0);
        assert!(f.live());
        assert_eq!(f.freshness(t0), Some(Freshness::Fresh));
        assert_eq!(f.route("a", SOURCE, t0), Route::Connect(target("m1")));
        assert_eq!(f.route("b", SOURCE, t0), Route::Close(Close::UnknownName));
        let status = f.status(t0);
        assert!(status.ready());
        assert_eq!(status.version, Some(3));
        assert_eq!(status.detail(), "fresh");
        assert_eq!(f.take_dirty().unwrap().version, 3);
        assert_eq!(f.take_dirty(), None);
    }

    #[test]
    fn lines_change_the_table_in_order() {
        let t0 = Instant::now();
        let mut f = live(t0);
        f.take_dirty();
        f.line(
            Line::Put {
                version: 4,
                row: row("b", State::Stopped, 4),
            },
            t0 + S,
        )
        .unwrap();
        assert_eq!(f.route("b", SOURCE, t0 + S), Route::Wake);
        f.line(
            Line::Remove {
                version: 5,
                name: "a".into(),
            },
            t0 + S,
        )
        .unwrap();
        assert_eq!(
            f.route("a", SOURCE, t0 + S),
            Route::Close(Close::UnknownName)
        );
        f.line(Line::Heartbeat { version: 5 }, t0 + 2 * S).unwrap();
        assert_eq!(f.table().unwrap().version(), 5);
        let written = f.take_dirty().unwrap();
        assert_eq!(written.version, 5);
        assert_eq!(written.rows.len(), 1);
        // A heartbeat alone changes nothing to write.
        f.line(Line::Heartbeat { version: 5 }, t0 + 3 * S).unwrap();
        assert_eq!(f.take_dirty(), None);
    }

    #[test]
    fn a_gap_loses_the_connection_and_keeps_the_table() {
        let t0 = Instant::now();
        let mut f = live(t0);
        let err = f
            .line(
                Line::Remove {
                    version: 5,
                    name: "a".into(),
                },
                t0 + S,
            )
            .unwrap_err();
        assert_eq!(err, FollowError::Table(TableError::Gap { have: 3, got: 5 }));
        assert!(!f.live());
        assert_eq!(f.freshness(t0 + S), Some(Freshness::Stale));
        assert_eq!(f.route("a", SOURCE, t0 + S), Route::Connect(target("m1")));
        // Lines after the loss are refused until the next snapshot.
        assert_eq!(
            f.line(Line::Heartbeat { version: 3 }, t0 + S),
            Err(FollowError::NoSnapshot)
        );
    }

    #[test]
    fn a_heartbeat_at_another_version_loses_the_connection() {
        let t0 = Instant::now();
        let mut f = live(t0);
        assert_eq!(
            f.line(Line::Heartbeat { version: 4 }, t0 + S),
            Err(FollowError::Heartbeat { have: 3, got: 4 })
        );
        assert!(!f.live());
    }

    #[test]
    fn a_bad_snapshot_keeps_the_old_table() {
        let t0 = Instant::now();
        let mut f = live(t0);
        let bad = snap(9, vec![row("Upper", State::Running, 1)]);
        assert_eq!(
            f.snapshot(bad, t0 + S),
            Err(FollowError::Table(TableError::BadRow("Upper".into())))
        );
        assert!(!f.live());
        assert_eq!(f.table().unwrap().version(), 3);
    }

    #[test]
    fn a_line_with_no_table_is_refused() {
        let t0 = Instant::now();
        let mut f = Follower::start(None, t0);
        assert_eq!(
            f.line(Line::Heartbeat { version: 0 }, t0),
            Err(FollowError::NoSnapshot)
        );
    }

    #[test]
    fn the_file_is_written_only_while_live_and_again_after_a_failure() {
        let t0 = Instant::now();
        let mut f = live(t0);
        assert!(f.take_dirty().is_some());
        // A failed write asks again.
        f.mark_dirty();
        assert_eq!(f.take_dirty().unwrap().version, 3);
        f.mark_dirty();
        f.lost(t0 + S);
        assert_eq!(f.take_dirty(), None);
        // Still owed: the next live stream writes it.
        f.snapshot(snap(4, vec![]), t0 + 2 * S).unwrap();
        assert_eq!(f.take_dirty().unwrap().version, 4);
        // A file-started router has no stream: nothing is written.
        let table = Table::from_snapshot(snap(2, vec![])).unwrap();
        let mut started = Follower::start(Some((table, S)), t0);
        started.mark_dirty();
        assert_eq!(started.take_dirty(), None);
    }

    #[test]
    fn stale_wakes_nothing_and_walls_past_the_bound() {
        let t0 = Instant::now();
        let mut f = Follower::start(None, t0);
        let mut walled = row("w", State::Running, 2);
        walled.allowlist_ref = Some(AllowlistRef {
            id: "al".into(),
            version: 1,
            mode: AllowlistMode::Allowlist,
            cidrs: ["198.51.100.0/24"].into_iter().collect(),
        });
        f.snapshot(
            snap(
                3,
                vec![
                    row("a", State::Running, 3),
                    row("s", State::Stopped, 1),
                    walled,
                ],
            ),
            t0,
        )
        .unwrap();
        assert_eq!(f.route("s", SOURCE, t0), Route::Wake);
        let lost = t0 + S;
        f.lost(lost);
        assert_eq!(f.route("s", SOURCE, lost), Route::Close(Close::StaleNoWake));
        assert_eq!(f.route("w", SOURCE, lost), Route::Connect(target("m1")));
        let before = lost + STALE_BOUND - S;
        assert_eq!(f.status(before).detail(), "stale");
        assert_eq!(f.route("w", SOURCE, before), Route::Connect(target("m1")));
        assert_eq!(
            f.route("w", ELSEWHERE, before),
            denied(DenyReason::NotListed)
        );
        let past = lost + STALE_BOUND;
        assert_eq!(f.status(past).detail(), "stale_past_bound");
        assert_eq!(f.route("w", SOURCE, past), denied(DenyReason::Stale));
        assert_eq!(f.route("a", SOURCE, past), Route::Connect(target("m1")));
        // A second loss does not move the start of the stale time.
        f.lost(past);
        assert_eq!(f.freshness(past), Some(Freshness::StalePastBound));
        // The next snapshot is fresh again.
        f.snapshot(snap(7, vec![row("s", State::Stopped, 1)]), past + S)
            .unwrap();
        assert_eq!(f.route("s", SOURCE, past + S), Route::Wake);
    }

    #[test]
    fn the_files_age_counts_as_stale_time() {
        let t0 = Instant::now();
        let table = Table::from_snapshot(snap(2, vec![row("a", State::Running, 2)])).unwrap();
        let young = Follower::start(Some((table.clone(), 10 * S)), t0);
        assert!(young.status(t0).ready());
        assert_eq!(young.freshness(t0), Some(Freshness::Stale));
        assert_eq!(
            young.freshness(t0 + STALE_BOUND - 10 * S),
            Some(Freshness::StalePastBound)
        );
        let old = Follower::start(Some((table, STALE_BOUND)), t0);
        assert_eq!(old.freshness(t0), Some(Freshness::StalePastBound));
        // The file's table was written already.
        let mut old = old;
        assert_eq!(old.take_dirty(), None);
        // A live stream clears the file's age: a later loss starts from zero.
        old.snapshot(snap(3, vec![]), t0).unwrap();
        old.lost(t0 + S);
        assert_eq!(old.freshness(t0 + 2 * S), Some(Freshness::Stale));
    }

    #[test]
    fn refusals_still_close_when_fresh() {
        let t0 = Instant::now();
        let mut f = Follower::start(None, t0);
        let mut r = row("r", State::Stopped, 1);
        r.start_refusal = Some(StartRefusal::Quota);
        f.snapshot(snap(1, vec![r]), t0).unwrap();
        assert_eq!(
            f.route("r", SOURCE, t0),
            Route::Close(Close::Refused(StartRefusal::Quota))
        );
    }

    #[test]
    fn lines_read_from_the_wire() {
        let hb: Line = serde_json::from_str(r#"{"op":"heartbeat","version":12}"#).unwrap();
        assert_eq!(hb, Line::Heartbeat { version: 12 });
        let rm: Line =
            serde_json::from_str(r#"{"op":"remove","version":13,"name":"x.k"}"#).unwrap();
        assert_eq!(
            rm,
            Line::Remove {
                version: 13,
                name: "x.k".into()
            }
        );
        let put = Line::Put {
            version: 14,
            row: row("p", State::Starting, 14),
        };
        let text = serde_json::to_string(&put).unwrap();
        assert!(text.starts_with("\x7b\"op\":\"put\",\"version\":14,\"row\":\x7b"));
        assert_eq!(serde_json::from_str::<Line>(&text).unwrap(), put);
        // The put and remove forms are the table's change forms.
        let change: Change = serde_json::from_str(&text).unwrap();
        assert_eq!(change.version(), 14);
        assert!(serde_json::from_str::<Line>(r#"{"op":"other","version":1}"#).is_err());
    }

    #[test]
    fn shared_routes_and_reports() {
        let shared = Shared::new(live(Instant::now()));
        assert_eq!(shared.route("a", SOURCE), Route::Connect(target("m1")));
        assert_eq!(shared.status().detail(), "fresh");
        shared.with(|f| f.lost(Instant::now()));
        assert_eq!(shared.status().detail(), "stale");
    }
}
