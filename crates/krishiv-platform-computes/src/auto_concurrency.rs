// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Auto's rule for `concurrency` (T8 RT2-a2), without the store: a compute's last five minutes of queries as
//! signals, per window and per one-minute slice, and the move that follows.
//!
//! **Which queries count.** Ended queries ([`Ended`]) of the window, and the queued and running ones ([`Live`]) of the
//! compute's current members; each query once (a live row of a query that has also ended is left out). An ended
//! query has **usage** when the engine ended it and it is no result-cache replay (`wall_ns = 0`): the platform's own
//! end runs its time from the submit, so its row is left out of every usage aggregate. An out-of-memory abort counts
//! whether or not its row has usage columns.
//!
//! **A slice agrees** with a raise when its running share is at least 0.8 of `c` slots, and either the p95 of the
//! queue wait of the queries that ended in it is at least 1 s or some query waited at least 1 s of it. A running share
//! is each query's run interval (`[started, ended]`, or `[started, now]` while running) clipped to the slice; a wait
//! interval is `[submitted, started]` (`submitted = started - queued_ns` for an ended query), or `[submitted, now]`
//! while queued. So long queries that fill every slot with others queued behind them agree before any of them ends.
//!
//! **Moves** (`c` the `concurrency` in effect, at least five queries in the window): down by `max(1, c/4)`, not below
//! the floor, when an out-of-memory abort is in two slices or spill is in every slice; else up by `max(1, c/2)`, capped
//! at the ceiling, when every slice agrees and the window has no spill and no abort (with either, the raise is held).
//! Nothing else: a quiet compute keeps its limit.

use std::collections::HashSet;

use jiff::{SignedDuration, Timestamp};
use serde_json::json;

use crate::auto::{Bounds, Reason};

/// How far back the signals reach.
pub const WINDOW: SignedDuration = SignedDuration::from_mins(5);
/// One slice of the window.
pub const SLICE: SignedDuration = SignedDuration::from_secs(60);
/// Slices in the window.
pub const SLICES: usize = 5;
/// The fewest queries a window needs to move anything.
pub const MIN_QUERIES: usize = 5;
/// The error class of an out-of-memory abort.
pub const OOM_CLASS: &str = "KRISHIV_QUERY_ABORTED_OUT_OF_MEMORY";
/// A wait that counts as a queue: 1 s.
const WAITED_NS: i64 = 1_000_000_000;
const SLICE_NS: i128 = 60_000_000_000;

/// One ended query of the compute (`query_history`), as the rule reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ended {
    /// The session.
    pub session_id: String,
    /// The query.
    pub query_id: String,
    /// When it ended.
    pub ended_at: Timestamp,
    /// When it started to run; `None` for a query that never left the queue.
    pub started_at: Option<Timestamp>,
    /// Its wait for a slot.
    pub queued_ns: Option<i64>,
    /// Bytes it spilled.
    pub spill_bytes: Option<i64>,
    /// Its peak memory.
    pub peak_memory_bytes: Option<i64>,
    /// It ended as an out-of-memory abort.
    pub oom: bool,
    /// The engine ended it and it is no replay.
    pub usage: bool,
}

/// One queued or running query of a current member of the compute (`query_live`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Live {
    /// The session.
    pub session_id: String,
    /// The query.
    pub query_id: String,
    /// When it was submitted.
    pub submitted_at: Timestamp,
    /// When it started to run; `None` while queued.
    pub started_at: Option<Timestamp>,
}

/// One slice's signals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Slice {
    /// Run time in the slice, summed over the queries, in nanoseconds.
    pub run_ns: i128,
    /// The p95 of the queue wait of the queries with usage that ended in it.
    pub queued_p95_ns: Option<i64>,
    /// The longest part of the slice that one query waited.
    pub longest_wait_ns: i64,
    /// Bytes spilled by the queries that ended in it.
    pub spill_bytes: i64,
    /// Out-of-memory aborts that ended in it.
    pub oom: u32,
}

impl Slice {
    /// Whether the slice agrees with a raise of `c` slots.
    #[must_use]
    pub fn agrees(&self, c: u32) -> bool {
        // share >= 0.8: run / (60 s x c) >= 4/5.
        let full = 5 * self.run_ns >= 4 * SLICE_NS * i128::from(c);
        let queued =
            self.queued_p95_ns.is_some_and(|p| p >= WAITED_NS) || self.longest_wait_ns >= WAITED_NS;
        full && queued
    }
}

/// A window's signals.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Window {
    /// Oldest first.
    pub slices: [Slice; SLICES],
    /// Ended queries with usage plus queued and running ones, each once.
    pub queries: usize,
    /// The p50 of the queue wait of the window's ended queries with usage.
    pub queued_p50_ns: Option<i64>,
    /// Their p95.
    pub queued_p95_ns: Option<i64>,
    /// The p95 of their peak memory: recorded, not a rule input.
    pub peak_memory_p95_bytes: Option<i64>,
}

impl Window {
    /// The window's signals as of `now`, from its ended and live queries; rows outside `[now - WINDOW, now]` are left
    /// out.
    #[must_use]
    pub fn of(ended: &[Ended], live: &[Live], now: Timestamp) -> Self {
        let start = now - WINDOW;
        let mut w = Self::default();
        let slice_of = |t: Timestamp| -> Option<usize> {
            if t < start || t > now {
                return None;
            }
            let i =
                usize::try_from(t.duration_since(start).as_nanos() / SLICE_NS).unwrap_or(SLICES);
            Some(i.min(SLICES - 1))
        };
        let bounds = |i: usize| {
            let lo = start + SLICE * i32::try_from(i).unwrap_or(0);
            (lo, lo + SLICE)
        };
        let add_run = |w: &mut Self, from: Timestamp, to: Timestamp| {
            for (i, s) in w.slices.iter_mut().enumerate() {
                s.run_ns += overlap(from, to, bounds(i));
            }
        };
        let add_wait = |w: &mut Self, from: Timestamp, to: Timestamp| {
            for (i, s) in w.slices.iter_mut().enumerate() {
                let ns = i64::try_from(overlap(from, to, bounds(i))).unwrap_or(i64::MAX);
                s.longest_wait_ns = s.longest_wait_ns.max(ns);
            }
        };
        let mut seen = HashSet::new();
        let mut slice_waits: [Vec<i64>; SLICES] = Default::default();
        let mut waits = Vec::new();
        let mut peaks = Vec::new();
        for q in ended {
            let Some(i) = slice_of(q.ended_at) else {
                continue;
            };
            seen.insert((q.session_id.as_str(), q.query_id.as_str()));
            if q.oom {
                w.slices[i].oom += 1;
            }
            if !q.usage {
                continue;
            }
            w.queries += 1;
            w.slices[i].spill_bytes = w.slices[i]
                .spill_bytes
                .saturating_add(q.spill_bytes.unwrap_or(0).max(0));
            if let Some(p) = q.peak_memory_bytes {
                peaks.push(p);
            }
            if let Some(ns) = q.queued_ns {
                slice_waits[i].push(ns);
                waits.push(ns);
            }
            if let Some(started) = q.started_at {
                add_run(&mut w, started, q.ended_at);
                if let Some(ns) = q.queued_ns {
                    add_wait(&mut w, started - SignedDuration::from_nanos(ns), started);
                }
            }
        }
        for q in live {
            if q.submitted_at > now || !seen.insert((q.session_id.as_str(), q.query_id.as_str())) {
                continue;
            }
            w.queries += 1;
            match q.started_at {
                Some(started) => {
                    add_run(&mut w, started, now);
                    add_wait(&mut w, q.submitted_at, started);
                }
                None => add_wait(&mut w, q.submitted_at, now),
            }
        }
        for (s, mut v) in w.slices.iter_mut().zip(slice_waits) {
            s.queued_p95_ns = percentile(&mut v, 95);
        }
        w.queued_p50_ns = percentile(&mut waits, 50);
        w.queued_p95_ns = percentile(&mut waits, 95);
        w.peak_memory_p95_bytes = percentile(&mut peaks, 95);
        w
    }

    /// Bytes spilled in the window.
    #[must_use]
    pub fn spill_bytes(&self) -> i64 {
        self.slices
            .iter()
            .map(|s| s.spill_bytes)
            .fold(0, i64::saturating_add)
    }

    /// Out-of-memory aborts in the window.
    #[must_use]
    pub fn oom(&self) -> u32 {
        self.slices.iter().map(|s| s.oom).sum()
    }

    /// The decision's aggregates for `c` slots: counts, waits, shares and bytes, no query, statement or principal.
    #[must_use]
    pub fn signals(&self, c: u32) -> serde_json::Value {
        let share_pct: Vec<i64> = self
            .slices
            .iter()
            .map(|s| {
                i64::try_from(s.run_ns * 100 / (SLICE_NS * i128::from(c.max(1))))
                    .unwrap_or(i64::MAX)
            })
            .collect();
        json!({
            "queries": self.queries,
            "queue_wait_p50_ms": self.queued_p50_ns.map(|ns| ns / 1_000_000),
            "queue_wait_p95_ms": self.queued_p95_ns.map(|ns| ns / 1_000_000),
            "running_share_pct": share_pct,
            "spill_bytes": self.spill_bytes(),
            "oom_aborts": self.oom(),
            "peak_memory_p95_bytes": self.peak_memory_p95_bytes,
        })
    }
}

/// What the rule makes of a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Move {
    /// Change `concurrency` to the value.
    To(u32, Reason),
    /// A raise the window agreed with, held by spill or an abort: counted, not written.
    Held(Reason),
    /// Nothing.
    Stay,
}

/// The floor: `concurrency_min`, else 1.
#[must_use]
pub fn floor(bounds: &Bounds) -> u32 {
    bounds.concurrency_min.unwrap_or(1)
}

/// The ceiling: `concurrency_max`, else twice the compute's own limit but not below the floor; `None` with neither.
#[must_use]
pub fn ceiling(bounds: &Bounds, own: Option<u32>) -> Option<u32> {
    bounds
        .concurrency_max
        .or_else(|| own.map(|o| o.saturating_mul(2).max(floor(bounds))))
}

/// The move for `c` slots in effect, the compute's own limit `own` and its bounds.
#[must_use]
pub fn wanted(c: u32, bounds: &Bounds, own: Option<u32>, w: &Window) -> Move {
    if w.queries < MIN_QUERIES {
        return Move::Stay;
    }
    let oom_slices = w.slices.iter().filter(|s| s.oom > 0).count();
    let spill_everywhere = w.slices.iter().all(|s| s.spill_bytes > 0);
    if oom_slices >= 2 || spill_everywhere {
        let reason = if oom_slices >= 2 {
            Reason::Oom
        } else {
            Reason::Spill
        };
        let to = c.saturating_sub((c / 4).max(1)).max(floor(bounds));
        return if to < c {
            Move::To(to, reason)
        } else {
            Move::Stay
        };
    }
    if !w.slices.iter().all(|s| s.agrees(c)) {
        return Move::Stay;
    }
    if w.oom() > 0 {
        return Move::Held(Reason::Oom);
    }
    if w.spill_bytes() > 0 {
        return Move::Held(Reason::Spill);
    }
    let Some(most) = ceiling(bounds, own) else {
        return Move::Stay;
    };
    let to = c.saturating_add((c / 2).max(1)).min(most);
    if to > c {
        Move::To(to, Reason::QueueWait)
    } else {
        Move::Stay
    }
}

/// Nanoseconds of `[from, to]` inside `[lo, hi)`.
fn overlap(from: Timestamp, to: Timestamp, (lo, hi): (Timestamp, Timestamp)) -> i128 {
    let a = from.max(lo);
    let b = to.min(hi);
    if b > a {
        b.duration_since(a).as_nanos()
    } else {
        0
    }
}

/// The nearest-rank percentile `p` of `v`; `None` when empty.
fn percentile(v: &mut [i64], p: usize) -> Option<i64> {
    if v.is_empty() {
        return None;
    }
    v.sort_unstable();
    let rank = (v.len() * p).div_ceil(100).max(1);
    v.get(rank - 1).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: &str = "2026-12-19T12:00:00Z";

    fn now() -> Timestamp {
        NOW.parse().unwrap_or(Timestamp::UNIX_EPOCH)
    }

    fn ago(secs: i64) -> Timestamp {
        now() - SignedDuration::from_secs(secs)
    }

    fn ended(n: usize, ended_secs_ago: i64, ran_secs: i64, queued_s: i64) -> Ended {
        let end = ago(ended_secs_ago);
        Ended {
            session_id: "s".into(),
            query_id: format!("e{n}"),
            ended_at: end,
            started_at: Some(end - SignedDuration::from_secs(ran_secs)),
            queued_ns: Some(queued_s * 1_000_000_000),
            spill_bytes: None,
            peak_memory_bytes: Some(100),
            oom: false,
            usage: true,
        }
    }

    fn running(n: usize, started_secs_ago: i64, submitted_secs_ago: i64) -> Live {
        Live {
            session_id: "s".into(),
            query_id: format!("r{n}"),
            submitted_at: ago(submitted_secs_ago),
            started_at: Some(ago(started_secs_ago)),
        }
    }

    fn queued(n: usize, submitted_secs_ago: i64) -> Live {
        Live {
            session_id: "s".into(),
            query_id: format!("q{n}"),
            submitted_at: ago(submitted_secs_ago),
            started_at: None,
        }
    }

    fn bounds() -> Bounds {
        Bounds::default()
    }

    /// Four 20-minute queries fill four slots, two wait behind them: every slice agrees, before any ends.
    fn full_with_a_queue() -> Vec<Live> {
        let mut live: Vec<Live> = (0..4).map(|n| running(n, 1200, 1200)).collect();
        live.push(queued(4, 400));
        live.push(queued(5, 30));
        live
    }

    #[test]
    fn long_queries_that_fill_every_slot_with_others_queued_raise_before_any_ends() {
        let w = Window::of(&[], &full_with_a_queue(), now());
        assert_eq!(w.queries, 6);
        assert!(w.slices.iter().all(|s| s.agrees(4)), "{w:?}");
        assert_eq!(
            wanted(4, &bounds(), Some(4), &w),
            Move::To(6, Reason::QueueWait)
        );
    }

    #[test]
    fn short_queries_ending_beside_them_raise_too() {
        let mut live: Vec<Live> = (0..3).map(|n| running(n, 1200, 1200)).collect();
        live.push(running(3, 10, 10));
        // A short query every 50 s fills the fourth slot and waited 2 s each.
        let ended: Vec<Ended> = (0..6)
            .map(|n| ended(n, 10 + 50 * n as i64, 50, 2))
            .collect();
        let w = Window::of(&ended, &live, now());
        assert!(
            w.slices.iter().all(|s| s.queued_p95_ns >= Some(WAITED_NS)),
            "{w:?}"
        );
        assert_eq!(
            wanted(4, &bounds(), Some(4), &w),
            Move::To(6, Reason::QueueWait)
        );
    }

    #[test]
    fn a_queue_wait_longer_than_the_run_still_raises() {
        // Each slot: back-to-back 6 s runs, each having waited 30 s.
        let ended: Vec<Ended> = (0..200)
            .map(|n| ended(n, 6 * (n as i64 % 50), 6, 30))
            .collect();
        let w = Window::of(&ended, &[], now());
        assert_eq!(
            wanted(4, &bounds(), Some(4), &w),
            Move::To(6, Reason::QueueWait)
        );
    }

    #[test]
    fn fewer_than_five_queries_and_replays_give_nothing() {
        let mut live: Vec<Live> = (0..2).map(|n| running(n, 1200, 1200)).collect();
        live.push(queued(2, 400));
        let mut replays: Vec<Ended> = (0..5).map(|n| ended(n, 30, 0, 0)).collect();
        for r in &mut replays {
            r.usage = false;
        }
        let w = Window::of(&replays, &live, now());
        assert_eq!(w.queries, 3);
        assert_eq!(wanted(2, &bounds(), Some(2), &w), Move::Stay);
    }

    #[test]
    fn a_slice_with_no_wait_blocks_a_raise() {
        let mut live: Vec<Live> = (0..4).map(|n| running(n, 1200, 1200)).collect();
        // The one queued query arrived 100 s ago: the first three slices saw no wait.
        live.push(queued(4, 100));
        live.push(running(5, 1200, 1200));
        let w = Window::of(&[], &live, now());
        assert!(!w.slices[0].agrees(4) && w.slices[4].agrees(4), "{w:?}");
        assert_eq!(wanted(4, &bounds(), Some(4), &w), Move::Stay);
    }

    #[test]
    fn a_quiet_compute_and_a_full_one_with_no_queue_keep_their_limit() {
        let live: Vec<Live> = (0..6).map(|n| running(n, 1200, 1200)).collect();
        let w = Window::of(&[], &live, now());
        assert_eq!(wanted(4, &bounds(), Some(4), &w), Move::Stay);
        let w = Window::of(&[], &full_with_a_queue(), now());
        assert_eq!(wanted(8, &bounds(), Some(8), &w), Move::Stay, "share 0.5");
    }

    #[test]
    fn spill_or_an_abort_holds_a_raise() {
        let mut ended = vec![ended(0, 30, 5, 0)];
        ended[0].spill_bytes = Some(10);
        let w = Window::of(&ended, &full_with_a_queue(), now());
        assert_eq!(wanted(4, &bounds(), Some(4), &w), Move::Held(Reason::Spill));
        // An abort without usage columns, the platform's end too.
        ended[0] = Ended {
            started_at: None,
            queued_ns: None,
            spill_bytes: None,
            peak_memory_bytes: None,
            oom: true,
            usage: false,
            ..ended[0].clone()
        };
        let w = Window::of(&ended, &full_with_a_queue(), now());
        assert_eq!(w.oom(), 1);
        assert_eq!(wanted(4, &bounds(), Some(4), &w), Move::Held(Reason::Oom));
    }

    #[test]
    fn aborts_in_two_slices_or_spill_in_every_slice_lower() {
        let mut ended: Vec<Ended> = (0..5).map(|n| ended(n, 30 + 60 * n as i64, 5, 0)).collect();
        ended[0].oom = true;
        ended[3].oom = true;
        let w = Window::of(&ended, &[], now());
        assert_eq!(wanted(8, &bounds(), Some(8), &w), Move::To(6, Reason::Oom));
        assert_eq!(wanted(3, &bounds(), Some(3), &w), Move::To(2, Reason::Oom));
        // Not below the floor; at the floor nothing is written.
        let floor4 = Bounds {
            concurrency_min: Some(4),
            ..Bounds::default()
        };
        assert_eq!(wanted(5, &floor4, Some(5), &w), Move::To(4, Reason::Oom));
        assert_eq!(wanted(4, &floor4, Some(4), &w), Move::Stay);
        for e in &mut ended {
            e.oom = false;
            e.spill_bytes = Some(1);
        }
        let w = Window::of(&ended, &[], now());
        assert_eq!(
            wanted(8, &bounds(), Some(8), &w),
            Move::To(6, Reason::Spill)
        );
        // Spill in four slices of five is no move down (and holds no raise the slices do not agree with).
        ended[2].spill_bytes = None;
        let w = Window::of(&ended, &[], now());
        assert_eq!(wanted(8, &bounds(), Some(8), &w), Move::Stay);
    }

    #[test]
    fn the_ceiling_is_the_bound_or_twice_the_own_limit_never_below_the_floor() {
        assert_eq!(ceiling(&bounds(), Some(4)), Some(8));
        assert_eq!(ceiling(&bounds(), None), None);
        let b = Bounds {
            concurrency_max: Some(5),
            ..Bounds::default()
        };
        assert_eq!(ceiling(&b, Some(4)), Some(5));
        let floor4 = Bounds {
            concurrency_min: Some(4),
            ..Bounds::default()
        };
        assert_eq!(ceiling(&floor4, Some(1)), Some(4));
        let w = Window::of(&[], &full_with_a_queue(), now());
        // c 6 of own 4 stops at 8; at 8 nothing; capped by the bound at 5.
        let mut live = full_with_a_queue();
        live.extend((10..12).map(|n| running(n, 1200, 1200)));
        let w6 = Window::of(&[], &live, now());
        assert_eq!(
            wanted(6, &bounds(), Some(4), &w6),
            Move::To(8, Reason::QueueWait)
        );
        assert_eq!(wanted(4, &b, Some(4), &w), Move::To(5, Reason::QueueWait));
        // Own limit 1 with a floor of 4: c is 4 and the ceiling is the floor, so nothing.
        assert_eq!(wanted(4, &floor4, Some(1), &w), Move::Stay);
        live.extend((12..14).map(|n| running(n, 1200, 1200)));
        let w8 = Window::of(&[], &live, now());
        assert_eq!(wanted(8, &bounds(), Some(4), &w8), Move::Stay);
    }

    #[test]
    fn each_query_counts_once_and_rows_outside_the_window_not_at_all() {
        let mut live = full_with_a_queue();
        // A live row whose query has also ended, a row submitted after `now`.
        live.push(Live {
            query_id: "e0".into(),
            ..running(9, 100, 100)
        });
        live.push(queued(10, -5));
        let ended = vec![ended(0, 20, 80, 0), ended(1, 400, 10, 0)];
        let w = Window::of(&ended, &live, now());
        assert_eq!(w.queries, 7);
        let s = w.signals(4);
        assert_eq!(s["queries"], 7);
        assert_eq!(s["running_share_pct"][0], 100);
        assert_eq!(s["oom_aborts"], 0);
        assert_eq!(s["queue_wait_p95_ms"], 0);
        assert_eq!(s["peak_memory_p95_bytes"], 100);
    }

    #[test]
    fn percentiles_by_nearest_rank() {
        assert_eq!(percentile(&mut [], 95), None);
        assert_eq!(percentile(&mut [7], 95), Some(7));
        let mut v: Vec<i64> = (1..=20).collect();
        assert_eq!(percentile(&mut v, 95), Some(19));
        assert_eq!(percentile(&mut v, 50), Some(10));
    }
}
