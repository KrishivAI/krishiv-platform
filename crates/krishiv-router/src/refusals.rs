// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the router tells `platformd` of the connections a network allowlist refused (router.md section 6.2):
//! `POST /internal/v1/router-refusals` on the program-internal Unix socket.
//!
//! Every refusal is reported, and a scan costs a bounded number of records. Per minute, a refusal is a **single**
//! (one record of its own) until the client's address has [`PER_SOURCE`] of them for the name, or the name
//! [`PER_NAME`]; past the first it adds one to the **count** of (workspace, name, address), past the second to the
//! one of (workspace, name) alone. So a copy holds at most [`PER_NAME`] address entries and one wider entry per
//! name and minute, however many addresses scan.
//!
//! - A single is sent at once and never again: one that got no `2xx` is added to its key's count, and it has used
//!   its place under the caps.
//! - A minute's counts are sent when it is over and every single of it is settled, oldest minute first, until a `2xx`.
//!   `platformd` takes a count once per (copy, its start, minute, key), so what is sent again is the same.
//! - The counts of the last [`KEPT_MINUTES`] ended minutes are kept while `platformd` is away; older ones are
//!   dropped and added to [`Refusals::unsent`] (`krishiv.router.denials_unsent`, section 11). So are counts that
//!   `platformd` says it cannot read.
//! - A copy that dies loses what it holds here; its outcome counts still had every refusal.
//!
//! Minutes are counted from the router's start with the monotonic clock: a change of the wall clock neither
//! opens a minute already sent nor keeps one open.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use hyper::StatusCode;
use serde::Serialize;
use tokio::sync::Notify;

use crate::table::Denial;
use crate::wake_call;

/// The route.
pub const PATH: &str = "/internal/v1/router-refusals";
/// Singles of one (workspace, name, client address) in a minute.
pub const PER_SOURCE: u32 = 10;
/// Singles of one (workspace, name) in a minute.
pub const PER_NAME: u32 = 100;
/// Ended minutes whose counts are kept.
pub const KEPT_MINUTES: usize = 15;
/// Singles or counts in one call.
pub const BATCH: usize = 1000;
/// The longest one call takes, connect included.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// The pause after a call that was not taken.
pub const RETRY_PAUSE: Duration = Duration::from_secs(5);
/// The `router_id` of a router whose config names none.
pub const NO_ROUTER_ID: &str = "router";

const MINUTE: u64 = 60;

/// One refusal, sent on its own.
#[derive(Debug, Clone, Serialize)]
struct Single {
    workspace_id: String,
    source_addr: IpAddr,
    name: String,
    reason: &'static str,
    at_ms: u64,
    /// The minute it counts in.
    #[serde(skip)]
    minute: u64,
}

/// The refusals of one key and minute that were not sent on their own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Count {
    workspace_id: String,
    minute_start: u64,
    source_addr: Option<IpAddr>,
    name: String,
    count: u64,
}

#[derive(Serialize)]
struct Body<'a> {
    router_id: &'a str,
    incarnation: u64,
    singles: &'a [Single],
    counts: &'a [Count],
}

#[derive(Debug, Default)]
struct PerSource {
    singles: u32,
    count: u64,
}

/// One (workspace, name) in a minute.
#[derive(Debug, Default)]
struct PerName {
    singles: u32,
    sources: HashMap<IpAddr, PerSource>,
    /// Refused past [`PER_NAME`], from any address.
    wider: u64,
}

/// A minute whose counts may still grow.
#[derive(Debug)]
struct Open {
    start: u64,
    names: HashMap<(String, String), PerName>,
}

impl Open {
    fn counts(self) -> Vec<Count> {
        let mut counts = Vec::new();
        for ((workspace_id, name), per) in self.names {
            let sources = per.sources.into_iter().map(|(ip, s)| (Some(ip), s.count));
            for (source_addr, count) in sources.chain([(None, per.wider)]) {
                if count > 0 {
                    counts.push(Count {
                        workspace_id: workspace_id.clone(),
                        minute_start: self.start,
                        source_addr,
                        name: name.clone(),
                        count,
                    });
                }
            }
        }
        counts
    }

    fn total(&self) -> u64 {
        let of = |p: &PerName| p.wider + p.sources.values().map(|s| s.count).sum::<u64>();
        self.names.values().map(of).sum()
    }
}

/// What is held between two calls.
#[derive(Debug, Default)]
struct Held {
    /// Singles not sent yet.
    singles: Vec<Single>,
    /// Minutes that may still get a count, oldest first: the current one, and any with singles not settled.
    open: VecDeque<Open>,
    /// The oldest minute that may still be opened: those before it are closed.
    from: u64,
    /// Ended minutes with what is left to send of them, oldest first.
    ended: VecDeque<(u64, Vec<Count>)>,
    /// Refusals in counts that were dropped.
    unsent: u64,
}

/// What to send next.
enum Next {
    Singles(Vec<Single>),
    Counts(u64, Vec<Count>),
    Nothing,
}

impl Held {
    fn record(&mut self, mut single: Single, minute: u64) {
        // A connection that read the clock just before the minute ended counts in the one that is open now: a
        // closed minute's counts do not change any more.
        let minute = minute.max(self.from);
        if self.open.back().is_none_or(|o| o.start < minute) {
            self.open.push_back(Open {
                start: minute,
                names: HashMap::new(),
            });
        }
        let Some(open) = self.open.back_mut() else {
            return;
        };
        single.minute = open.start;
        let key = (single.workspace_id.clone(), single.name.clone());
        let per = open.names.entry(key).or_default();
        if per.singles >= PER_NAME {
            per.wider += 1;
            return;
        }
        let source = per.sources.entry(single.source_addr).or_default();
        if source.singles >= PER_SOURCE {
            source.count += 1;
            return;
        }
        source.singles += 1;
        per.singles += 1;
        self.singles.push(single);
    }

    /// Drops the counts of minutes past [`KEPT_MINUTES`].
    fn trim(&mut self, minute: u64) {
        let oldest = minute.saturating_sub(KEPT_MINUTES as u64 * MINUTE);
        while let Some((_, counts)) = self.ended.pop_front_if(|(start, _)| *start < oldest) {
            self.unsent += counts.iter().map(|c| c.count).sum::<u64>();
        }
        while let Some(open) = self.open.pop_front_if(|o| o.start < oldest) {
            self.unsent += open.total();
        }
    }

    /// What to send next in `minute`. Nothing may be on its way: a minute is closed when none of its singles waits.
    fn next(&mut self, minute: u64) -> Next {
        self.trim(minute);
        if !self.singles.is_empty() {
            let n = self.singles.len().min(BATCH);
            return Next::Singles(self.singles.drain(..n).collect());
        }
        self.from = self.from.max(minute);
        while let Some(open) = self.open.pop_front_if(|o| o.start < minute) {
            let start = open.start;
            let counts = open.counts();
            if !counts.is_empty() {
                self.ended.push_back((start, counts));
            }
        }
        while let Some((start, counts)) = self.ended.front_mut() {
            if !counts.is_empty() {
                let rest = counts.len().saturating_sub(BATCH);
                return Next::Counts(*start, counts.split_off(rest));
            }
            self.ended.pop_front();
        }
        Next::Nothing
    }

    /// Singles that got no `2xx`: each adds one to its address's count.
    fn singles_lost(&mut self, singles: Vec<Single>) {
        for single in singles {
            let of = self.open.iter_mut().find(|o| o.start == single.minute);
            let key = (single.workspace_id, single.name);
            match of.and_then(|o| o.names.get_mut(&key)) {
                Some(per) => per.sources.entry(single.source_addr).or_default().count += 1,
                // Its minute was dropped meanwhile.
                None => self.unsent += 1,
            }
        }
    }

    /// Counts that got no answer: kept as they are, for the next call.
    fn counts_back(&mut self, start: u64, mut back: Vec<Count>) {
        match self.ended.iter_mut().find(|(s, _)| *s == start) {
            Some((_, counts)) => counts.append(&mut back),
            None => self.unsent += back.iter().map(|c| c.count).sum::<u64>(),
        }
    }
}

/// How a call ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Told {
    /// `2xx`.
    Taken,
    /// `platformd` cannot read it; the same again would give the same answer.
    Unreadable,
    /// Anything else, `404` of a `platformd` without the route included.
    No,
}

const fn told(status: Option<StatusCode>) -> Told {
    match status {
        Some(s) if s.is_success() => Told::Taken,
        Some(
            StatusCode::BAD_REQUEST
            | StatusCode::PAYLOAD_TOO_LARGE
            | StatusCode::UNPROCESSABLE_ENTITY,
        ) => Told::Unreadable,
        _ => Told::No,
    }
}

/// What one [`Refusals::turn`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Turn {
    /// A call ended for good: there may be more to send.
    Done,
    /// Nothing waits to be sent.
    Idle,
    /// `platformd` did not take it.
    Away,
}

/// The refusals of one router copy. [`Refusals::run`] sends them.
#[derive(Debug)]
pub struct Refusals {
    socket: PathBuf,
    router_id: String,
    /// The copy's start, in milliseconds since the epoch.
    incarnation: u64,
    started: Instant,
    held: Mutex<Held>,
    new: Notify,
}

fn wall_ms() -> u64 {
    SystemTime::UNIX_EPOCH
        .elapsed()
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

impl Refusals {
    /// The refusals of a copy that starts now and calls `platformd`'s program-internal `socket` as `router_id`
    /// ([`NO_ROUTER_ID`] when its config names none; the start tells copies apart).
    #[must_use]
    pub fn new(socket: PathBuf, router_id: Option<String>) -> Self {
        Self {
            socket,
            router_id: router_id.unwrap_or_else(|| NO_ROUTER_ID.to_owned()),
            incarnation: wall_ms(),
            started: Instant::now(),
            held: Mutex::new(Held::default()),
            new: Notify::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The seconds since the epoch, by the clock of the start.
    fn now(&self) -> Duration {
        Duration::from_millis(self.incarnation) + self.started.elapsed()
    }

    fn minute(&self) -> u64 {
        let now = self.now().as_secs();
        now - now % MINUTE
    }

    /// Takes one refused connection of `source` to `name`.
    pub fn record(&self, denial: &Denial, source: IpAddr, name: &str) {
        self.record_in(self.minute(), denial, source, name);
        self.new.notify_one();
    }

    fn record_in(&self, minute: u64, denial: &Denial, source: IpAddr, name: &str) {
        let single = Single {
            workspace_id: denial.workspace_id.clone(),
            source_addr: source.to_canonical(),
            name: name.to_owned(),
            reason: denial.reason.reason(),
            at_ms: wall_ms(),
            minute,
        };
        self.lock().record(single, minute);
    }

    /// Refusals whose counts were dropped and never reached `platformd` (`krishiv.router.denials_unsent`).
    #[must_use]
    pub fn unsent(&self) -> u64 {
        self.lock().unsent
    }

    /// Sends the refusals for ever. One task per copy: a minute is closed only when nothing of it is on its way.
    pub async fn run(self: Arc<Self>) {
        loop {
            let pause = match self.turn(self.minute()).await {
                Turn::Done => continue,
                // To the next minute, when this one's counts are due.
                Turn::Idle => {
                    let into = Duration::from_secs(self.now().as_secs() % MINUTE);
                    Duration::from_secs(MINUTE).saturating_sub(into)
                }
                Turn::Away => {
                    tokio::time::sleep(RETRY_PAUSE).await;
                    continue;
                }
            };
            let _new = tokio::time::timeout(pause, self.new.notified()).await;
        }
    }

    /// At most one call, in `minute`.
    async fn turn(&self, minute: u64) -> Turn {
        let next = self.lock().next(minute);
        match next {
            Next::Nothing => Turn::Idle,
            Next::Singles(singles) => match self.tell(&singles, &[]).await {
                Told::Taken => Turn::Done,
                lost => {
                    self.lock().singles_lost(singles);
                    if lost == Told::No {
                        Turn::Away
                    } else {
                        Turn::Done
                    }
                }
            },
            Next::Counts(start, counts) => match self.tell(&[], &counts).await {
                Told::Taken => Turn::Done,
                Told::Unreadable => {
                    self.lock().unsent += counts.iter().map(|c| c.count).sum::<u64>();
                    Turn::Done
                }
                Told::No => {
                    self.lock().counts_back(start, counts);
                    Turn::Away
                }
            },
        }
    }

    async fn tell(&self, singles: &[Single], counts: &[Count]) -> Told {
        let Ok(body) = serde_json::to_vec(&Body {
            router_id: &self.router_id,
            incarnation: self.incarnation,
            singles,
            counts,
        }) else {
            return Told::Unreadable;
        };
        told(wake_call::post(&self.socket, PATH, body, CALL_TIMEOUT).await)
    }
}

#[cfg(test)]
mod tests {
    //! Tests of the caps, the minute's end, an outage and its end, against a fake `platformd` on a Unix socket that
    //! keeps every body. Each test drives [`Refusals::turn`] with minutes of its own; one runs the task.

    #![expect(
        clippy::unwrap_used,
        reason = "tests: a failed unwrap is the test failing"
    )]
    use std::sync::atomic::{AtomicU16, Ordering};

    use serde_json::Value;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::UnixListener;

    use super::*;
    use crate::table::DenyReason;

    /// The first minute of a test.
    const M: u64 = 1_800_000_000;

    /// `platformd`: answers with a status a test can change, and keeps what it took (`2xx`) and how often it was called.
    struct Platformd {
        socket: PathBuf,
        status: Arc<AtomicU16>,
        bodies: Arc<Mutex<Vec<(u16, Value)>>>,
    }

    impl Platformd {
        fn start(tag: &str) -> Self {
            let socket = crate::tests::test_dir(tag).join("p.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            let status = Arc::new(AtomicU16::new(200));
            let bodies = Arc::new(Mutex::new(Vec::new()));
            let (code, kept) = (Arc::clone(&status), Arc::clone(&bodies));
            tokio::spawn(async move {
                loop {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let body = read(&mut stream).await;
                    let code = code.load(Ordering::SeqCst);
                    kept.lock().unwrap().push((code, body));
                    let text = format!("HTTP/1.1 {code} X\r\ncontent-length: 0\r\n\r\n");
                    stream.write_all(text.as_bytes()).await.unwrap();
                }
            });
            Self {
                socket,
                status,
                bodies,
            }
        }

        fn refusals(&self) -> Refusals {
            Refusals::new(self.socket.clone(), Some("router-1".into()))
        }

        fn answer(&self, status: u16) {
            self.status.store(status, Ordering::SeqCst);
        }

        fn calls(&self) -> usize {
            self.bodies.lock().unwrap().len()
        }

        /// Every entry of `field` in the calls answered `2xx`, in order.
        fn taken(&self, field: &str) -> Vec<Value> {
            let bodies = self.bodies.lock().unwrap();
            let of = bodies.iter().filter(|(status, _)| *status < 300);
            of.flat_map(|(_, b)| b.get(field).unwrap().as_array().unwrap().clone())
                .collect()
        }
    }

    /// The JSON body of one request to the route.
    async fn read(stream: &mut tokio::net::UnixStream) -> Value {
        let mut got = Vec::new();
        loop {
            let mut buf = [0u8; 16 * 1024];
            let n = stream.read(&mut buf).await.unwrap();
            assert!(n > 0, "the request ended early");
            got.extend_from_slice(&buf[..n]);
            let Some(end) = got.windows(4).position(|w| w == b"\r\n\r\n") else {
                continue;
            };
            let head = String::from_utf8(got[..end].to_vec())
                .unwrap()
                .to_ascii_lowercase();
            assert!(head.starts_with("post /internal/v1/router-refusals http/1.1"));
            let length = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length: "))
                .unwrap();
            if got.len() >= end + 4 + length.parse::<usize>().unwrap() {
                return serde_json::from_slice(&got[end + 4..]).unwrap();
            }
        }
    }

    fn denial() -> Denial {
        Denial {
            workspace_id: "01900000-0000-7000-8000-000000000001".into(),
            reason: DenyReason::NotListed,
        }
    }

    fn address(n: u32) -> IpAddr {
        IpAddr::from((0xCB00_7100 + n).to_be_bytes())
    }

    fn refuse(refusals: &Refusals, minute: u64, from: u32, times: u32) {
        for _ in 0..times {
            refusals.record_in(minute, &denial(), address(from), "a.k");
        }
    }

    /// Turns in `minute` until nothing waits, or `platformd` does not answer.
    async fn send(refusals: &Refusals, minute: u64) -> Turn {
        loop {
            match refusals.turn(minute).await {
                Turn::Done => {}
                end => return end,
            }
        }
    }

    fn sum(counts: &[Value]) -> u64 {
        counts
            .iter()
            .map(|c| c.get("count").unwrap().as_u64().unwrap())
            .sum()
    }

    #[tokio::test]
    async fn a_refusal_is_sent_at_once_as_platformd_reads_it() {
        let platformd = Platformd::start("ref-wire");
        let refusals = platformd.refusals();
        let mapped = "::ffff:203.0.113.7".parse().unwrap();
        refusals.record_in(M, &denial(), mapped, "a.k");
        assert_eq!(send(&refusals, M).await, Turn::Idle);
        let (_, mut body) = platformd.bodies.lock().unwrap().pop().unwrap();
        let at = body.pointer_mut("/singles/0/at_ms").unwrap().take();
        assert!(at.as_u64().unwrap() > 0);
        assert_eq!(
            body,
            serde_json::json!({
                "router_id": "router-1",
                "incarnation": refusals.incarnation,
                "singles": [{
                    "workspace_id": "01900000-0000-7000-8000-000000000001",
                    "source_addr": "203.0.113.7",
                    "name": "a.k",
                    "reason": "not_listed",
                    "at_ms": null,
                }],
                "counts": [],
            })
        );
        // Nothing is left for the minute's end.
        assert_eq!(send(&refusals, M + MINUTE).await, Turn::Idle);
        assert_eq!(platformd.calls(), 0);
    }

    #[tokio::test]
    async fn past_ten_from_one_address_the_rest_is_one_count_at_the_minutes_end() {
        let platformd = Platformd::start("ref-source");
        let refusals = platformd.refusals();
        refuse(&refusals, M, 7, 25);
        send(&refusals, M).await;
        assert_eq!(platformd.taken("singles").len(), 10);
        assert!(platformd.taken("counts").is_empty());
        send(&refusals, M + MINUTE).await;
        assert_eq!(
            platformd.taken("counts"),
            [serde_json::json!({
                "workspace_id": "01900000-0000-7000-8000-000000000001",
                "minute_start": M,
                "source_addr": "203.0.113.7",
                "name": "a.k",
                "count": 15,
            })]
        );
        // The next minute starts the caps anew.
        refuse(&refusals, M + MINUTE, 7, 1);
        send(&refusals, M + MINUTE).await;
        assert_eq!(platformd.taken("singles").len(), 11);
    }

    #[tokio::test]
    async fn a_scan_holds_a_hundred_addresses_and_one_wider_count() {
        let platformd = Platformd::start("ref-scan");
        let refusals = platformd.refusals();
        for from in 0..200 {
            refuse(&refusals, M, from, 2);
        }
        let entries = refusals.lock().open[0]
            .names
            .values()
            .map(|n| n.sources.len())
            .sum::<usize>();
        assert_eq!(entries, 50);
        send(&refusals, M).await;
        send(&refusals, M + MINUTE).await;
        assert_eq!(platformd.taken("singles").len(), 100);
        let counts = platformd.taken("counts");
        assert_eq!(counts.len(), 1);
        assert_eq!(counts[0].get("source_addr"), Some(&Value::Null));
        assert_eq!(sum(&counts), 300);
    }

    #[tokio::test]
    async fn another_name_or_workspace_has_caps_of_its_own() {
        let platformd = Platformd::start("ref-keys");
        let refusals = platformd.refusals();
        refuse(&refusals, M, 7, 12);
        refusals.record_in(M, &denial(), address(7), "b.k");
        let other = Denial {
            workspace_id: "01900000-0000-7000-8000-000000000002".into(),
            reason: DenyReason::Stale,
        };
        refusals.record_in(M, &other, address(7), "a.k");
        send(&refusals, M).await;
        assert_eq!(platformd.taken("singles").len(), 12);
    }

    #[tokio::test]
    async fn a_single_that_is_not_taken_is_counted_and_not_sent_again() {
        let platformd = Platformd::start("ref-lost");
        let refusals = platformd.refusals();
        platformd.answer(503);
        refuse(&refusals, M, 7, 4);
        assert_eq!(send(&refusals, M).await, Turn::Away);
        platformd.answer(200);
        // The four used their places: six more go singly.
        refuse(&refusals, M, 7, 8);
        send(&refusals, M).await;
        assert_eq!(platformd.taken("singles").len(), 6);
        send(&refusals, M + MINUTE).await;
        assert_eq!(sum(&platformd.taken("counts")), 6);
        assert_eq!(refusals.unsent(), 0);
    }

    /// A minute with a single still waiting is not closed: what the single adds must be in the minute's one count.
    #[tokio::test]
    async fn a_minute_closes_after_its_last_single() {
        let platformd = Platformd::start("ref-close");
        let refusals = platformd.refusals();
        refuse(&refusals, M, 7, 12);
        platformd.answer(500);
        assert_eq!(refusals.turn(M + MINUTE).await, Turn::Away);
        platformd.answer(200);
        send(&refusals, M + MINUTE).await;
        let counts = platformd.taken("counts");
        assert_eq!((counts.len(), sum(&counts)), (1, 12));
        // A connection that read the clock before the minute ended counts in the open one.
        refuse(&refusals, M, 7, 11);
        send(&refusals, M + 2 * MINUTE).await;
        let counts = platformd.taken("counts");
        assert_eq!(counts.len(), 2);
        assert_eq!(
            counts[1].get("minute_start").unwrap().as_u64(),
            Some(M + MINUTE)
        );
    }

    /// Router.md section 13: twenty minutes without `platformd` during a scan from more than 100 addresses.
    #[tokio::test]
    async fn an_outage_keeps_fifteen_minutes_and_sends_them_oldest_first() {
        let platformd = Platformd::start("ref-outage");
        let refusals = platformd.refusals();
        platformd.answer(503);
        for m in 0..20 {
            let minute = M + m * MINUTE;
            for from in 0..150 {
                refuse(&refusals, minute, from, 1);
            }
            assert_eq!(send(&refusals, minute).await, Turn::Away);
            let held = refusals.lock();
            assert!(held.open.len() + held.ended.len() <= KEPT_MINUTES + 1);
            assert!(held.ended.iter().all(|(_, c)| c.len() <= 101));
            drop(held);
        }
        platformd.answer(200);
        let back = M + 20 * MINUTE;
        assert_eq!(send(&refusals, back).await, Turn::Idle);
        let counts = platformd.taken("counts");
        let mut minutes: Vec<u64> = counts
            .iter()
            .map(|c| c.get("minute_start").unwrap().as_u64().unwrap())
            .collect();
        assert!(minutes.is_sorted());
        minutes.dedup();
        let kept: Vec<u64> = (5..20).map(|m| M + m * MINUTE).collect();
        assert_eq!(minutes, kept);
        assert_eq!(sum(&counts), 15 * 150);
        assert_eq!(refusals.unsent(), 5 * 150);
        assert!(platformd.taken("singles").is_empty());
    }

    #[tokio::test]
    async fn counts_without_an_answer_go_again_unchanged_and_unreadable_ones_do_not() {
        let platformd = Platformd::start("ref-again");
        let refusals = platformd.refusals();
        refuse(&refusals, M, 7, 13);
        send(&refusals, M).await;
        // A `platformd` without the route answers 404: an older one, during an upgrade.
        platformd.answer(404);
        assert_eq!(send(&refusals, M + MINUTE).await, Turn::Away);
        platformd.answer(200);
        send(&refusals, M + MINUTE).await;
        let bodies = platformd.bodies.lock().unwrap().clone();
        assert_eq!(bodies[1].1, bodies[2].1);
        assert_eq!(sum(&platformd.taken("counts")), 3);

        refuse(&refusals, M + MINUTE, 7, 14);
        send(&refusals, M + MINUTE).await;
        platformd.answer(400);
        assert_eq!(send(&refusals, M + 2 * MINUTE).await, Turn::Idle);
        assert_eq!(refusals.unsent(), 4);
    }

    #[tokio::test]
    async fn the_task_sends_a_refusal_when_it_comes() {
        let platformd = Platformd::start("ref-run");
        let refusals = Arc::new(platformd.refusals());
        let task = tokio::spawn(Arc::clone(&refusals).run());
        for n in 1..=2 {
            refusals.record(&denial(), address(n), "a.k");
            let sent = async {
                while platformd.taken("singles").len() < n as usize {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            tokio::time::timeout(Duration::from_secs(20), sent)
                .await
                .unwrap();
        }
        assert!(!task.is_finished());
        task.abort();
    }
}
