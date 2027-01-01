// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The address table (router.md section 3): one row per DNS name, kept in memory, changed only by a snapshot
//! or by the next change in version order (section 4). The table decides nothing about load: a running row's
//! target is the first one that accepts new connections (section 3.2).
//!
//! The field names are the wire names of `GET /internal/v1/router-table` and of the snapshot file, so the row
//! is (de)serialised as it is.
//!
//! **One version per line.** Every `put` or `remove` carries the table's version after it, and the next line's
//! is exactly one more ([`Table::apply`]). A transaction that changes `k` rows (one compute's two names, an
//! allowlist `PUT` over a workspace's rows) takes `k` versions from the counter (`v = v + k`) and sends `k`
//! lines, `v - k + 1` to `v`, in one go; two lines never share a version. The shared fixture
//! `src/fixtures/stream.ndjson` shows it; `platformd`'s relay is tested against the same file.
//!
//! **Values a newer `platformd` adds** (routers and `platformd` are upgraded apart, section 8) are read
//! closed and per row: an unknown `state`, `wake` or `start_refusal` closes that row's connections (never a
//! wake), an unknown allowlist `mode` refuses every connection, and an allowlist entry this build cannot read lets
//! nobody in ([`crate::network`]); the other rows are taken as usual. Such a value is
//! written back to the snapshot file as `unknown`, so a router upgraded to a build that knows it and
//! restarted while `platformd` is away keeps that row closed until the stream's next snapshot.

use std::collections::HashMap;
use std::net::IpAddr;

use serde::{Deserialize, Serialize};

use crate::network::Cidrs;

/// The router column of computes section 3.1 (router.md section 3.1, `state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// A member serves the name.
    Running,
    /// `queued`, a start in progress or a due crash restart.
    Starting,
    /// No member, and none on the way.
    Stopped,
    /// The compute is deleted; its members drain.
    Deleted,
    /// A state this build does not know: the row is closed.
    #[serde(other)]
    Unknown,
}

/// Why a compute may not start (router.md section 3.1, `start_refusal`): set means close at once, never wake.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartRefusal {
    /// The compute is deleted.
    Deleted,
    /// The plan does not allow it.
    Plan,
    /// The spending cap is reached.
    SpendingCap,
    /// A quota is reached.
    Quota,
    /// The compute stopped after repeated crashes.
    CrashLoop,
    /// The cloud has no certificate for the name.
    CertificateUnavailable,
    /// A person stopped it.
    StoppedByUser,
    /// A refusal this build does not know: closed like the others.
    #[serde(other)]
    Unknown,
}

impl StartRefusal {
    /// The counter's label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Deleted => "deleted",
            Self::Plan => "plan",
            Self::SpendingCap => "spending_cap",
            Self::Quota => "quota",
            Self::CrashLoop => "crash_loop",
            Self::CertificateUnavailable => "certificate_unavailable",
            Self::StoppedByUser => "stopped_by_user",
            Self::Unknown => "unknown_refusal",
        }
    }
}

/// When a stopped compute starts (router.md section 3.1, `wake`; section 5.3 guard 4).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Wake {
    /// A connection starts it (the default).
    #[default]
    OnConnect,
    /// Only the API starts it.
    ApiOnly,
    /// A wake rule this build does not know: the row is closed.
    #[serde(other)]
    Unknown,
}

/// One member that can take the name's connections.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    /// The member's id.
    pub member_id: String,
    /// The in-cell address (a host name or an IP literal).
    pub address: String,
    /// The port.
    pub port: u16,
    /// Reserved for the cases of section 3.2 from phase 4; not read in phase 1.
    #[serde(default)]
    pub weight: u32,
    /// Whether new connections may go to this member.
    pub accepts_new: bool,
    /// Whether the member reads a PROXY v2 header first (its engine reports RN1).
    #[serde(default)]
    pub proxy_protocol: bool,
}

/// The workspace allowlist a row is checked against (router.md section 6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AllowlistRef {
    /// The allowlist's id.
    pub id: String,
    /// Its version.
    pub version: u64,
    /// The workspace's mode: `off`, `allowlist` or `private_link_only`.
    pub mode: AllowlistMode,
    /// The list's entries, asked only in mode `allowlist`. Absent is an empty list, which lets nobody in.
    #[serde(default)]
    pub cidrs: Cidrs,
}

impl AllowlistRef {
    /// Whether a public connection from `source` is let in; `Err` is why not. Past the stale bound a list may have
    /// changed unseen, so a workspace that asked for a wall lets nobody in (section 4.4).
    ///
    /// # Errors
    /// The reason of the refusal.
    pub fn check(&self, freshness: Freshness, source: IpAddr) -> Result<(), DenyReason> {
        if !self.mode.walled() {
            return Ok(());
        }
        if freshness == Freshness::StalePastBound {
            return Err(DenyReason::Stale);
        }
        match self.mode {
            AllowlistMode::Off => Ok(()),
            AllowlistMode::Allowlist if self.cidrs.contain(source) => Ok(()),
            AllowlistMode::Allowlist => Err(DenyReason::NotListed),
            AllowlistMode::PrivateLinkOnly => Err(DenyReason::PrivateLinkOnly),
            AllowlistMode::Unknown => Err(DenyReason::UnknownMode),
        }
    }
}

/// A connection a workspace's network allowlist refuses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Denial {
    /// The workspace of the name's row, read with the decision.
    pub workspace_id: String,
    /// Why.
    pub reason: DenyReason,
}

/// Why a workspace's network allowlist refuses a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DenyReason {
    /// No entry of the list holds the client's address.
    NotListed,
    /// Only the private link is let in.
    PrivateLinkOnly,
    /// The workspace's mode is one this build does not know.
    UnknownMode,
    /// The table is stale past the bound.
    Stale,
}

impl DenyReason {
    /// The `reason` `platformd` records.
    #[must_use]
    pub const fn reason(self) -> &'static str {
        match self {
            Self::NotListed => "not_listed",
            Self::PrivateLinkOnly => "private_link_only",
            Self::UnknownMode => "unknown_mode",
            Self::Stale => "stale",
        }
    }

    /// The counter's label: a wall that refuses, or one that could not be checked.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::NotListed | Self::PrivateLinkOnly | Self::UnknownMode => "refused_allowlist",
            Self::Stale => "stale_walled",
        }
    }
}

/// The workspace's network mode (router.md section 6).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AllowlistMode {
    /// No wall.
    #[default]
    Off,
    /// Only listed source addresses.
    Allowlist,
    /// Only the private link.
    PrivateLinkOnly,
    /// A mode this build does not know: walled.
    #[serde(other)]
    Unknown,
}

impl AllowlistMode {
    /// Whether the workspace asked for a wall (section 4.4: a stale router fails closed for these).
    #[must_use]
    pub const fn walled(self) -> bool {
        !matches!(self, Self::Off)
    }
}

/// One row of the table (router.md section 3.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Row {
    /// The DNS name, lower case.
    pub name: String,
    /// The organization.
    pub org_id: String,
    /// The workspace.
    pub workspace_id: String,
    /// The compute.
    pub compute_id: String,
    /// The router state.
    pub state: State,
    /// Set: close at once, never wake.
    #[serde(default)]
    pub start_refusal: Option<StartRefusal>,
    /// When a stopped compute starts.
    #[serde(default)]
    pub wake: Wake,
    /// The members, in the manager's order.
    #[serde(default)]
    pub targets: Vec<Target>,
    /// The workspace allowlist, when the workspace has one.
    #[serde(default)]
    pub allowlist_ref: Option<AllowlistRef>,
    /// The table's version when this row last changed.
    pub version: u64,
}

/// What the router does with a connection for a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision<'a> {
    /// Copy the connection to this member.
    Connect(&'a Target),
    /// Start the compute and hold the connection (section 5; [`crate::hold::Waker`]).
    Wake,
    /// The compute is already starting: hold the connection with no wake call (section 2 step 5).
    Hold,
    /// Close the connection; the counter takes the reason.
    Close(Close),
    /// The workspace's network allowlist refuses the client's address: close, and tell `platformd`.
    Denied {
        /// The workspace of the name's row.
        workspace_id: &'a str,
        /// Why.
        reason: DenyReason,
    },
}

/// Why a connection is closed after the lookup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Close {
    /// The router has no table: no snapshot file and no stream yet (section 4.3).
    NoTable,
    /// No row for the name.
    UnknownName,
    /// The row's `start_refusal` is set.
    Refused(StartRefusal),
    /// The compute is deleted.
    Deleted,
    /// Running, but no member accepts new connections.
    NoTarget,
    /// Stopped or starting with `wake = api_only`.
    ApiOnly,
    /// Stopped or starting while the table is stale: a refusal set since could not be seen (section 4.4).
    StaleNoWake,
    /// The row carries a `state` or `wake` this build does not know.
    UnknownValue,
}

impl Close {
    /// The counter's label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::NoTable => "no_table",
            Self::UnknownName => "unknown_name",
            Self::Refused(r) => r.label(),
            Self::Deleted => "deleted",
            Self::NoTarget => "no_target",
            Self::ApiOnly => "api_only",
            Self::StaleNoWake => "stale_no_wake",
            Self::UnknownValue => "unknown_value",
        }
    }
}

/// How fresh the table is, as the follower reports it (section 4.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Freshness {
    /// The stream is live.
    Fresh,
    /// The stream is lost; the table is still within the bound.
    Stale,
    /// Stale past the bound (15 minutes), or started from a snapshot file older than that.
    StalePastBound,
}

impl Row {
    /// The target of a new connection (section 3.2): the first with `accepts_new`.
    #[must_use]
    pub fn target(&self) -> Option<&Target> {
        self.targets.iter().find(|t| t.accepts_new)
    }

    /// What to do with a new connection from `source` for this row. The allowlist comes first, so a refused client
    /// learns nothing of the compute's state and never starts it.
    #[must_use]
    pub fn decide(&self, freshness: Freshness, source: IpAddr) -> Decision<'_> {
        // Every connection is public until the private-link listener exists (section 6.3), so the path is not
        // passed yet.
        if let Some(Err(reason)) = self
            .allowlist_ref
            .as_ref()
            .map(|a| a.check(freshness, source))
        {
            return Decision::Denied {
                workspace_id: &self.workspace_id,
                reason,
            };
        }
        if let Some(refusal) = self.start_refusal {
            return Decision::Close(Close::Refused(refusal));
        }
        match (self.state, self.wake) {
            (State::Unknown, _) | (_, Wake::Unknown) => Decision::Close(Close::UnknownValue),
            (State::Deleted, _) => Decision::Close(Close::Deleted),
            (State::Running, _) => self
                .target()
                .map_or(Decision::Close(Close::NoTarget), Decision::Connect),
            // A refusal set since could not be seen while stale (section 4.4): nothing is held or woken.
            (State::Starting | State::Stopped, _) if freshness != Freshness::Fresh => {
                Decision::Close(Close::StaleNoWake)
            }
            // Starting, by the API or by another copy: held, then as running; never a wake (section 2 step 5),
            // whatever `wake` says (the cloud's `api_only` computes are started through the API, then connected).
            (State::Starting, _) => Decision::Hold,
            (State::Stopped, Wake::ApiOnly) => Decision::Close(Close::ApiOnly),
            (State::Stopped, Wake::OnConnect) => Decision::Wake,
        }
    }
}

/// One change of the stream (section 4.1), with its version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Change {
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
}

impl Change {
    /// The table's version after this change.
    #[must_use]
    pub const fn version(&self) -> u64 {
        match self {
            Self::Put { version, .. } | Self::Remove { version, .. } => *version,
        }
    }
}

/// Why a snapshot or a change is not taken: the follower asks for a fresh snapshot.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TableError {
    /// A change's version is not the next one (section 4.4: a gap means a fresh snapshot).
    #[error("router table version gap: have {have}, got {got}")]
    Gap {
        /// The table's version.
        have: u64,
        /// The change's version.
        got: u64,
    },
    /// A snapshot names one name twice.
    #[error("router table snapshot names {0:?} twice")]
    Duplicate(String),
    /// A name is not lower case, or a row's version is past the table's.
    #[error("router table row {0:?} is not valid")]
    BadRow(String),
}

/// The table: rows by lower-case name, and the version of the last change taken.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Table {
    version: u64,
    rows: HashMap<String, Row>,
}

/// The wire form of a whole table: the stream's first message and the snapshot file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    /// The table's version.
    pub version: u64,
    /// Every row.
    pub rows: Vec<Row>,
}

fn check_row(row: &Row, version: u64) -> Result<(), TableError> {
    let lower = !row.name.is_empty() && !row.name.bytes().any(|b| b.is_ascii_uppercase());
    if lower && row.version <= version {
        Ok(())
    } else {
        Err(TableError::BadRow(row.name.clone()))
    }
}

impl Table {
    /// The table of a snapshot.
    ///
    /// # Errors
    /// A name twice, a name not lower case, or a row newer than the snapshot.
    pub fn from_snapshot(snapshot: Snapshot) -> Result<Self, TableError> {
        let mut rows = HashMap::with_capacity(snapshot.rows.len());
        for row in snapshot.rows {
            check_row(&row, snapshot.version)?;
            if let Some(old) = rows.insert(row.name.clone(), row) {
                return Err(TableError::Duplicate(old.name));
            }
        }
        Ok(Self {
            version: snapshot.version,
            rows,
        })
    }

    /// The snapshot of this table, rows by name.
    #[must_use]
    pub fn snapshot(&self) -> Snapshot {
        let mut rows: Vec<Row> = self.rows.values().cloned().collect();
        rows.sort_by(|a, b| a.name.cmp(&b.name));
        Snapshot {
            version: self.version,
            rows,
        }
    }

    /// The version of the last change taken.
    #[must_use]
    pub const fn version(&self) -> u64 {
        self.version
    }

    /// How many names the table holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// Whether the table holds no name.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// The row of a name; the hello reader gives names in lower case already.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Row> {
        self.rows.get(name)
    }

    /// What to do with a new connection from `source` for a name.
    #[must_use]
    pub fn decide(&self, name: &str, freshness: Freshness, source: IpAddr) -> Decision<'_> {
        self.get(name)
            .map_or(Decision::Close(Close::UnknownName), |row| {
                row.decide(freshness, source)
            })
    }

    /// Takes the next change. The table is unchanged on an error.
    ///
    /// # Errors
    /// [`TableError::Gap`] when the change is not the next version; [`TableError::BadRow`] for a bad row,
    /// including a put whose row's version is not the change's.
    pub fn apply(&mut self, change: Change) -> Result<(), TableError> {
        let got = change.version();
        if Some(got) != self.version.checked_add(1) {
            return Err(TableError::Gap {
                have: self.version,
                got,
            });
        }
        match change {
            Change::Put { row, .. } => {
                // A put changes its row at this version: its row says so. (A snapshot's rows may be older.)
                check_row(&row, got)?;
                if row.version != got {
                    return Err(TableError::BadRow(row.name));
                }
                self.rows.insert(row.name.clone(), row);
            }
            Change::Remove { name, .. } => {
                self.rows.remove(&name);
            }
        }
        self.version = got;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    //! Tests of the address table: target choice, every decision, snapshots, version order and the wire form.

    #![expect(
        clippy::unwrap_used,
        clippy::panic,
        reason = "tests: a failed unwrap is the test failing"
    )]
    use super::*;

    /// A client's address, in the list of [`walled`].
    const SOURCE: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(198, 51, 100, 20));
    /// Another client's, in no list.
    const ELSEWHERE: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(203, 0, 113, 7));

    fn target(member: &str, accepts_new: bool) -> Target {
        Target {
            member_id: member.into(),
            address: format!("{member}.cell"),
            port: 15002,
            weight: 0,
            accepts_new,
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
            targets: vec![target("m1", true)],
            allowlist_ref: None,
            version,
        }
    }

    fn walled(mut r: Row, mode: AllowlistMode) -> Row {
        r.allowlist_ref = Some(AllowlistRef {
            id: "a".into(),
            version: 1,
            mode,
            cidrs: ["198.51.100.0/24"].into_iter().collect(),
        });
        r
    }

    fn table(rows: Vec<Row>, version: u64) -> Table {
        Table::from_snapshot(Snapshot { version, rows }).unwrap()
    }

    #[test]
    fn target_is_first_accepting() {
        let mut r = row("a", State::Running, 1);
        r.targets = vec![
            target("old", false),
            target("new", true),
            target("third", true),
        ];
        assert_eq!(r.target().unwrap().member_id, "new");
        assert_eq!(
            r.decide(Freshness::Fresh, SOURCE),
            Decision::Connect(&r.targets[1])
        );
        r.targets[1].accepts_new = false;
        r.targets[2].accepts_new = false;
        assert_eq!(r.target(), None);
        assert_eq!(
            r.decide(Freshness::Fresh, SOURCE),
            Decision::Close(Close::NoTarget)
        );
    }

    #[test]
    fn running_connects_even_when_stale() {
        let r = row("a", State::Running, 1);
        for f in [
            Freshness::Fresh,
            Freshness::Stale,
            Freshness::StalePastBound,
        ] {
            assert_eq!(r.decide(f, SOURCE), Decision::Connect(&r.targets[0]));
        }
    }

    #[test]
    fn refusal_closes_before_state() {
        for refusal in [
            StartRefusal::Deleted,
            StartRefusal::Plan,
            StartRefusal::SpendingCap,
            StartRefusal::Quota,
            StartRefusal::CrashLoop,
            StartRefusal::CertificateUnavailable,
            StartRefusal::StoppedByUser,
        ] {
            let mut r = row("a", State::Running, 1);
            r.start_refusal = Some(refusal);
            assert_eq!(
                r.decide(Freshness::Fresh, SOURCE),
                Decision::Close(Close::Refused(refusal))
            );
            assert_eq!(Close::Refused(refusal).label(), refusal.label());
        }
    }

    #[test]
    fn deleted_closes() {
        assert_eq!(
            row("a", State::Deleted, 1).decide(Freshness::Fresh, SOURCE),
            Decision::Close(Close::Deleted)
        );
    }

    #[test]
    fn stopped_wakes_and_starting_holds_only_fresh() {
        for state in [State::Stopped, State::Starting] {
            let mut r = row("a", state, 1);
            let fresh = if state == State::Starting {
                Decision::Hold
            } else {
                Decision::Wake
            };
            assert_eq!(r.decide(Freshness::Fresh, SOURCE), fresh);
            assert_eq!(
                r.decide(Freshness::Stale, SOURCE),
                Decision::Close(Close::StaleNoWake)
            );
            assert_eq!(
                r.decide(Freshness::StalePastBound, SOURCE),
                Decision::Close(Close::StaleNoWake)
            );
            r.wake = Wake::ApiOnly;
            let api_only = if state == State::Starting {
                Decision::Hold
            } else {
                Decision::Close(Close::ApiOnly)
            };
            assert_eq!(r.decide(Freshness::Fresh, SOURCE), api_only);
            assert_eq!(
                r.decide(Freshness::Stale, SOURCE),
                Decision::Close(Close::StaleNoWake)
            );
        }
    }

    fn denied(reason: DenyReason) -> Decision<'static> {
        Decision::Denied {
            workspace_id: "w",
            reason,
        }
    }

    #[test]
    fn the_allowlist_lets_in_its_own_addresses_only() {
        let r = walled(row("a", State::Running, 1), AllowlistMode::Allowlist);
        for f in [Freshness::Fresh, Freshness::Stale] {
            assert_eq!(r.decide(f, SOURCE), Decision::Connect(&r.targets[0]));
            assert_eq!(r.decide(f, ELSEWHERE), denied(DenyReason::NotListed));
        }
        let mapped = "::ffff:198.51.100.20".parse().unwrap();
        assert_eq!(
            r.decide(Freshness::Fresh, mapped),
            Decision::Connect(&r.targets[0])
        );
        let off = walled(row("a", State::Running, 1), AllowlistMode::Off);
        for f in [Freshness::Fresh, Freshness::StalePastBound] {
            assert_eq!(off.decide(f, ELSEWHERE), Decision::Connect(&off.targets[0]));
        }
    }

    #[test]
    fn the_other_modes_let_nobody_in_and_neither_does_a_stale_table() {
        for (mode, reason) in [
            (AllowlistMode::PrivateLinkOnly, DenyReason::PrivateLinkOnly),
            (AllowlistMode::Unknown, DenyReason::UnknownMode),
        ] {
            let r = walled(row("a", State::Running, 1), mode);
            assert_eq!(r.decide(Freshness::Fresh, SOURCE), denied(reason));
        }
        for mode in [
            AllowlistMode::Allowlist,
            AllowlistMode::PrivateLinkOnly,
            AllowlistMode::Unknown,
        ] {
            let r = walled(row("a", State::Running, 1), mode);
            assert_eq!(
                r.decide(Freshness::StalePastBound, SOURCE),
                denied(DenyReason::Stale)
            );
        }
    }

    #[test]
    fn a_list_without_entries_lets_nobody_in() {
        for text in [
            r#"{"id":"x","version":1,"mode":"allowlist"}"#,
            r#"{"id":"x","version":1,"mode":"allowlist","cidrs":[]}"#,
            r#"{"id":"x","version":1,"mode":"allowlist","cidrs":["198.51.100.20/24"]}"#,
        ] {
            let list: AllowlistRef = serde_json::from_str(text).unwrap();
            assert_eq!(
                list.check(Freshness::Fresh, SOURCE),
                Err(DenyReason::NotListed),
                "{text}"
            );
        }
        // As `platformd` sends it.
        let text = r#"{"id":"x","version":1,"mode":"allowlist","cidrs":["198.51.100.0/24"]}"#;
        let list: AllowlistRef = serde_json::from_str(text).unwrap();
        assert_eq!(list.check(Freshness::Fresh, SOURCE), Ok(()));
        assert_eq!(serde_json::to_string(&list).unwrap(), text);
    }

    /// A refused client is told nothing of the compute, and never starts it.
    #[test]
    fn the_allowlist_comes_before_the_computes_state() {
        for state in [
            State::Running,
            State::Starting,
            State::Stopped,
            State::Deleted,
        ] {
            let mut r = walled(row("a", state, 1), AllowlistMode::Allowlist);
            for refusal in [None, Some(StartRefusal::Unknown)] {
                r.start_refusal = refusal;
                assert_eq!(
                    r.decide(Freshness::Fresh, ELSEWHERE),
                    denied(DenyReason::NotListed),
                    "{state:?}"
                );
            }
        }
    }

    #[test]
    fn unknown_values_close_their_row_only() {
        let text = r#"{"version":3,"rows":[
            {"name":"a","org_id":"o","workspace_id":"w","compute_id":"c","state":"hibernating","version":1},
            {"name":"b","org_id":"o","workspace_id":"w","compute_id":"c","state":"stopped","wake":"on_schedule","version":1},
            {"name":"c","org_id":"o","workspace_id":"w","compute_id":"c","state":"stopped","start_refusal":"legal_hold","version":1},
            {"name":"d","org_id":"o","workspace_id":"w","compute_id":"c","state":"running","targets":[{"member_id":"m","address":"m","port":1,"accepts_new":true}],
             "allowlist_ref":{"id":"x","version":1,"mode":"geo_fence"},"version":1},
            {"name":"e","org_id":"o","workspace_id":"w","compute_id":"c","state":"running","targets":[{"member_id":"m","address":"m","port":1,"accepts_new":true}],"version":2,"added_later":true}
        ]}"#;
        let t = Table::from_snapshot(serde_json::from_str(text).unwrap()).unwrap();
        let f = Freshness::Fresh;
        assert_eq!(
            t.decide("a", f, SOURCE),
            Decision::Close(Close::UnknownValue)
        );
        assert_eq!(
            t.decide("b", f, SOURCE),
            Decision::Close(Close::UnknownValue)
        );
        assert_eq!(
            t.decide("c", f, SOURCE),
            Decision::Close(Close::Refused(StartRefusal::Unknown))
        );
        assert_eq!(t.decide("d", f, SOURCE), denied(DenyReason::UnknownMode));
        assert!(matches!(t.decide("e", f, SOURCE), Decision::Connect(_)));
        assert_eq!(StartRefusal::Unknown.label(), "unknown_refusal");
    }

    #[test]
    fn the_shared_fixture_is_one_version_per_line() {
        let text = include_str!("fixtures/stream.ndjson");
        let mut lines = text.lines().filter(|l| !l.trim().is_empty());
        let mut t =
            Table::from_snapshot(serde_json::from_str(lines.next().unwrap()).unwrap()).unwrap();
        let mut changes = 0;
        for line in lines {
            let value: serde_json::Value = serde_json::from_str(line).unwrap();
            if value["op"] == "heartbeat" {
                assert_eq!(value["version"].as_u64(), Some(t.version()));
                continue;
            }
            t.apply(serde_json::from_value(value).unwrap()).unwrap();
            changes += 1;
        }
        assert_eq!(changes, 4);
        assert_eq!(t.version(), 14);
        // One compute's two names changed in one transaction: versions 11 and 12.
        assert_eq!(
            t.get("sc.ws1.local.krishiv.test").unwrap().state,
            State::Stopped
        );
        assert_eq!(
            t.get("fs.ws1.local.krishiv.test").unwrap().state,
            State::Stopped
        );
        // A second line at the same version is a gap.
        let again = Change::Remove {
            version: 14,
            name: "sc.ws1.local.krishiv.test".into(),
        };
        assert_eq!(t.apply(again), Err(TableError::Gap { have: 14, got: 14 }));
    }

    #[test]
    fn unknown_name_closes() {
        let t = table(vec![row("a", State::Running, 1)], 1);
        assert_eq!(
            t.decide("b", Freshness::Fresh, SOURCE),
            Decision::Close(Close::UnknownName)
        );
        assert!(matches!(
            t.decide("a", Freshness::Fresh, SOURCE),
            Decision::Connect(_)
        ));
    }

    #[test]
    fn snapshot_checks_rows() {
        let dup = Table::from_snapshot(Snapshot {
            version: 2,
            rows: vec![row("a", State::Running, 1), row("a", State::Stopped, 2)],
        });
        assert_eq!(dup, Err(TableError::Duplicate("a".into())));
        let upper = Table::from_snapshot(Snapshot {
            version: 2,
            rows: vec![row("A", State::Running, 1)],
        });
        assert_eq!(upper, Err(TableError::BadRow("A".into())));
        let empty = Table::from_snapshot(Snapshot {
            version: 2,
            rows: vec![row("", State::Running, 1)],
        });
        assert_eq!(empty, Err(TableError::BadRow(String::new())));
        let newer = Table::from_snapshot(Snapshot {
            version: 2,
            rows: vec![row("a", State::Running, 3)],
        });
        assert_eq!(newer, Err(TableError::BadRow("a".into())));
    }

    #[test]
    fn apply_takes_only_the_next_version() {
        let mut t = table(vec![row("a", State::Running, 1)], 5);
        assert_eq!(t.version(), 5);
        assert_eq!(t.len(), 1);
        assert!(!t.is_empty());
        let before = t.clone();
        for got in [5, 7, 4] {
            let err = t.apply(Change::Remove {
                version: got,
                name: "a".into(),
            });
            assert_eq!(err, Err(TableError::Gap { have: 5, got }));
            assert_eq!(t, before);
        }
        t.apply(Change::Put {
            version: 6,
            row: row("b", State::Stopped, 6),
        })
        .unwrap();
        assert_eq!(t.get("b").unwrap().state, State::Stopped);
        t.apply(Change::Remove {
            version: 7,
            name: "a".into(),
        })
        .unwrap();
        assert!(t.get("a").is_none());
        assert_eq!(t.version(), 7);
        let bad = t.apply(Change::Put {
            version: 8,
            row: row("C", State::Running, 8),
        });
        assert_eq!(bad, Err(TableError::BadRow("C".into())));
        assert_eq!(t.version(), 7);
        // A put at 8 whose row says 7 is refused and leaves the table as it was.
        let stale = t.apply(Change::Put {
            version: 8,
            row: row("d", State::Stopped, 7),
        });
        assert_eq!(stale, Err(TableError::BadRow("d".into())));
        assert!(t.get("d").is_none());
        assert_eq!(t.version(), 7);
    }

    #[test]
    fn apply_at_max_version_is_a_gap() {
        let mut t = table(vec![], u64::MAX);
        assert!(t.is_empty());
        let err = t.apply(Change::Remove {
            version: 0,
            name: "a".into(),
        });
        assert_eq!(
            err,
            Err(TableError::Gap {
                have: u64::MAX,
                got: 0
            })
        );
    }

    #[test]
    fn snapshot_round_trips_through_json() {
        let mut r = walled(row("b", State::Starting, 3), AllowlistMode::PrivateLinkOnly);
        r.start_refusal = Some(StartRefusal::SpendingCap);
        r.wake = Wake::ApiOnly;
        r.targets[0].proxy_protocol = true;
        let t = table(vec![r, row("a", State::Running, 2)], 3);
        let snap = t.snapshot();
        assert_eq!(snap.rows[0].name, "a");
        let json = serde_json::to_string(&snap).unwrap();
        assert!(json.contains(r#""start_refusal":"spending_cap""#), "{json}");
        assert!(json.contains(r#""mode":"private_link_only""#), "{json}");
        let back: Snapshot = serde_json::from_str(&json).unwrap();
        assert_eq!(Table::from_snapshot(back).unwrap(), t);
    }

    #[test]
    fn changes_read_from_the_wire_with_defaults() {
        let put: Change = serde_json::from_str(
            r#"{"op":"put","version":9,"row":{"name":"x","org_id":"o","workspace_id":"w","compute_id":"c",
                "state":"stopped","version":9}}"#,
        )
        .unwrap();
        assert_eq!(put.version(), 9);
        let Change::Put { row, .. } = put else {
            panic!("not a put")
        };
        assert_eq!(row.wake, Wake::OnConnect);
        assert!(
            row.targets.is_empty() && row.start_refusal.is_none() && row.allowlist_ref.is_none()
        );
        let rm: Change =
            serde_json::from_str(r#"{"op":"remove","version":10,"name":"x"}"#).unwrap();
        assert_eq!(rm.version(), 10);
        assert!(serde_json::from_str::<Change>(r#"{"op":"put","version":1}"#).is_err());
    }

    #[test]
    fn labels_are_distinct() {
        let closes = [
            Close::NoTable,
            Close::UnknownName,
            Close::Deleted,
            Close::NoTarget,
            Close::ApiOnly,
            Close::StaleNoWake,
            Close::UnknownValue,
        ];
        let mut labels: Vec<_> = closes.iter().map(|c| c.label()).collect();
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(labels.len(), closes.len());
        assert!(!AllowlistMode::Off.walled());
        assert_eq!(AllowlistMode::default(), AllowlistMode::Off);
    }
}
