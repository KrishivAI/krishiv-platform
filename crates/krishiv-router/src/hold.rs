// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Holding a connection while its compute starts (router.md sections 5.1 to 5.3). [`Waker::wait`] gives the
//! connection its place under the hold caps, asks the manager once for every name (later connections share the
//! answer), and waits for the table to name a target.
//!
//! - The wake is asked only for the first connection of a name with none held; guard 2 counts that one only,
//!   per compute (its two names share the counts). A wake older than the hold timeout is asked again, so a
//!   start that failed is not held on for ever; when guard 2 refuses that, the connection joins the older hold.
//! - A compute already `starting` ([`Ask::HoldOnly`]) is held with no wake call and no guard 2 (section 2
//!   step 5): the router did not cause that start.
//! - `202` holds. A `409` closes every connection held for the name, those held on a start the router did not
//!   ask for and those of an older wake included; a name's connections closing take no new ones. A `429` or a
//!   failed call closes only the connections waiting on that call's answer: others may be held on a start
//!   already under way. A wake answered other than `202` is not joined by a later connection: it asks again.
//! - A router with no `router_id` wakes nothing ([`HoldEnd::NoWake`]) but still holds a `starting` compute.
//! - The router learns "ready" from the table, never from the engine. A row that gains a `start_refusal`, or
//!   is deleted or removed, closes the held connections. So does a change of the workspace's network allowlist that
//!   no longer holds the client: each change of the table asks the whole question again.
//! - While the stream is lost the hold goes on: nothing new is woken (the lookup closes first), and the next
//!   snapshot may name the target. A running row with no target that accepts new connections is not ready.
//! - Held connections of one name start their connects in order of arrival ([`Turn`]).
//!
//! The hold is bounded by one time for the installation, never per compute (section 5.2).

use std::collections::{BTreeMap, HashMap};
use std::future::{Future, poll_fn};
use std::net::IpAddr;
use std::path::PathBuf;
use std::pin::pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::Poll;
use std::time::Duration;

use tokio::sync::{oneshot, watch};
use tokio::time::Instant;

use crate::conn::OutcomeCounts;
use crate::follow::{Route, Shared};
use crate::table::{Close, Denial, Target};
use crate::wake::{Hold, HoldRefusal, Holds, WakeGuard, WakeRefusal};
use crate::wake_call::{self, Answer, WakeCall};

/// The longest a connection is held (section 5.2, a single-machine compute).
pub const HOLD_TIMEOUT: Duration = Duration::from_secs(100);

/// Why a held connection ends without a target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HoldEnd {
    /// Guard 2 of this copy.
    Guard(WakeRefusal),
    /// A hold cap.
    Cap(HoldRefusal),
    /// The manager's answer is not `202`.
    Answer(Answer),
    /// The table closes the name now.
    Closed(Close),
    /// The workspace's network allowlist refuses the client now.
    Denied(Denial),
    /// Not ready within the hold timeout.
    Timeout,
    /// A stopped compute, in a router with no `router_id`: nothing is woken.
    NoWake,
}

impl HoldEnd {
    /// The counter's label.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Guard(r) => r.label(),
            Self::Cap(r) => r.label(),
            Self::Answer(a) => a.label(),
            Self::Closed(c) => c.label(),
            Self::Denied(d) => d.reason.label(),
            Self::Timeout => "hold_timeout",
            Self::NoWake => "wake_pending",
        }
    }
}

/// Whether a held connection asks for the start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ask {
    /// The compute is stopped: guard 2, then one wake call per name (section 5.1).
    Wake,
    /// The compute is already starting: hold only (section 2 step 5).
    HoldOnly,
}

/// A held connection's turn to connect: the next one of the name goes when this is dropped.
#[derive(Debug)]
pub struct Turn {
    _next: oneshot::Sender<()>,
    _hold: Hold,
}

/// One name with connections held.
#[derive(Debug)]
struct Gate {
    /// The wake call's answer and when it was asked (an answer older than the hold timeout is asked again);
    /// `None` for a gate of connections held on a start the router did not ask for.
    wake: Option<(watch::Receiver<Option<Answer>>, Instant)>,
    /// Set by a wake of the name answered `409`: every connection held in the gate closes, also those of an
    /// older wake or of none. Carried to the gate that replaces this one while it is unset.
    closed: Arc<watch::Sender<Option<Answer>>>,
    last: oneshot::Receiver<()>,
    held: usize,
}

impl Gate {
    fn is_closing(&self) -> bool {
        self.closed.borrow().is_some()
    }

    /// Whether a new [`Ask::Wake`] may wait on this gate's wake: one still in flight or answered `202`. A wake
    /// answered otherwise is not remembered for later connections (router.md 5.1): they ask again.
    fn wake_pending(&self) -> bool {
        self.wake.as_ref().is_some_and(|(answer, _)| {
            answer
                .borrow()
                .is_none_or(|answer| answer == Answer::Starting)
        })
    }
}

/// What a connection waits for after [`Waker::enter`].
struct Entered {
    /// The answer of the wake it asked or joined; `None` for [`Ask::HoldOnly`].
    answer: Option<watch::Receiver<Option<Answer>>>,
    /// The turn of the connection before it.
    before: Option<oneshot::Receiver<()>>,
    /// The gate's refusal.
    closed: watch::Receiver<Option<Answer>>,
}

/// Wakes and holds of one router copy.
#[derive(Debug)]
pub struct Waker {
    socket: PathBuf,
    /// `None`: holds only, nothing is woken.
    router_id: Option<String>,
    /// The longest a connection is held.
    pub hold_timeout: Duration,
    /// The longest one attempt of the wake call takes.
    pub call_timeout: Duration,
    /// The pause before the call's one retry.
    pub retry_pause: Duration,
    guard: Mutex<WakeGuard>,
    holds: Holds,
    gates: Mutex<HashMap<String, Gate>>,
    wakes: Arc<OutcomeCounts>,
}

/// Takes the connection out of its gate when it ends, and the gate away with the last one.
struct Leave<'a> {
    waker: &'a Waker,
    name: &'a str,
}

impl Drop for Leave<'_> {
    fn drop(&mut self) {
        let mut gates = self.waker.lock_gates();
        if let Some(gate) = gates.get_mut(self.name) {
            gate.held = gate.held.saturating_sub(1);
            if gate.held == 0 {
                gates.remove(self.name);
            }
        }
    }
}

impl Waker {
    /// A waker that calls `platformd`'s program-internal `socket` as `router_id`.
    #[must_use]
    pub fn new(socket: PathBuf, router_id: String) -> Self {
        Self::with(socket, Some(router_id))
    }

    /// A waker of a router with no `router_id`: it holds a `starting` compute and wakes nothing.
    #[must_use]
    pub fn hold_only() -> Self {
        Self::with(PathBuf::new(), None)
    }

    fn with(socket: PathBuf, router_id: Option<String>) -> Self {
        Self {
            socket,
            router_id,
            hold_timeout: HOLD_TIMEOUT,
            call_timeout: wake_call::CALL_TIMEOUT,
            retry_pause: wake_call::RETRY_PAUSE,
            guard: Mutex::new(WakeGuard::new()),
            holds: Holds::new(),
            gates: Mutex::new(HashMap::new()),
            wakes: Arc::new(OutcomeCounts::default()),
        }
    }

    /// Whether a stopped compute is woken (the config names a `router_id`).
    #[must_use]
    pub const fn wakes_on_connect(&self) -> bool {
        self.router_id.is_some()
    }

    /// Wake calls answered so far, by [`Answer::answer_label`] (`krishiv.router.wakes`, router.md section 11).
    #[must_use]
    pub fn wakes(&self) -> BTreeMap<&'static str, u64> {
        self.wakes.snapshot()
    }

    fn lock_gates(&self) -> std::sync::MutexGuard<'_, HashMap<String, Gate>> {
        self.gates.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Connections held now.
    #[must_use]
    pub fn held(&self) -> usize {
        self.holds.total()
    }

    /// Holds a connection of `source` for `name`, whose row was `compute_id`'s, until the table names a target.
    /// `ask` says whether the start is asked for ([`Ask::Wake`]) or already under way.
    ///
    /// # Errors
    /// The reason it closes instead.
    pub async fn wait(
        &self,
        shared: &Shared,
        compute_id: &str,
        name: &str,
        source: IpAddr,
        ask: Ask,
    ) -> Result<(Target, Turn), HoldEnd> {
        let deadline = Instant::now() + self.hold_timeout;
        // Before the caps: a router with no `router_id` holds no woken connection, so none takes a place (and a
        // full cap does not hide the reason it closes).
        if ask == Ask::Wake && !self.wakes_on_connect() {
            return Err(HoldEnd::NoWake);
        }
        let hold = self.holds.admit(name, source).map_err(HoldEnd::Cap)?;
        let (next, after) = oneshot::channel();
        let Entered {
            answer,
            before,
            mut closed,
        } = self.enter(compute_id, name, source, ask, after)?;
        let leave = Leave { waker: self, name };
        let refused = async {
            match closed.wait_for(Option::is_some).await.ok().and_then(|a| *a) {
                Some(answer) => Err(HoldEnd::Answer(answer)),
                // The sender is gone only after it was set (a replaced closing gate's sender then lives in the
                // wake task alone), and `wait_for` sees a set value first: this arm is not reached.
                None => std::future::pending().await,
            }
        };
        let wait = async {
            if let Some(mut answer) = answer {
                let starting = answer
                    .wait_for(Option::is_some)
                    .await
                    .ok()
                    .and_then(|a| *a)
                    .unwrap_or(Answer::Failed);
                if starting != Answer::Starting {
                    return Err(HoldEnd::Answer(starting));
                }
            }
            ready(shared, name, source).await?;
            if let Some(before) = before {
                // An error is the earlier connection gone, which is its turn over.
                let _gone = before.await;
            }
            // The table may have moved during the turns (an upgrade swapping `accepts_new`): wait again.
            ready(shared, name, source).await
        };
        let target = tokio::time::timeout_at(deadline, first(wait, refused))
            .await
            .map_err(|_| HoldEnd::Timeout)??;
        drop(leave);
        Ok((
            target,
            Turn {
                _next: next,
                _hold: hold,
            },
        ))
    }

    /// Joins the name's gate, or opens it: with one wake call that guard 2 lets through for [`Ask::Wake`],
    /// with none for [`Ask::HoldOnly`]. A closing gate is joined by nobody: it is replaced.
    fn enter(
        &self,
        compute_id: &str,
        name: &str,
        source: IpAddr,
        ask: Ask,
        after: oneshot::Receiver<()>,
    ) -> Result<Entered, HoldEnd> {
        let mut gates = self.lock_gates();
        let now = Instant::now();
        let join = |gate: &mut Gate, after| {
            gate.held += 1;
            Entered {
                answer: match ask {
                    Ask::HoldOnly => None,
                    Ask::Wake => gate.wake.as_ref().map(|(answer, _)| answer.clone()),
                },
                before: Some(std::mem::replace(&mut gate.last, after)),
                closed: gate.closed.subscribe(),
            }
        };
        if let Some(gate) = gates.get_mut(name).filter(|gate| !gate.is_closing()) {
            let joins = match ask {
                Ask::HoldOnly => true,
                Ask::Wake => {
                    gate.wake_pending()
                        && gate.wake.as_ref().is_some_and(|(_, asked)| {
                            now.saturating_duration_since(*asked) < self.hold_timeout
                        })
                }
            };
            if joins {
                return Ok(join(gate, after));
            }
        }
        if ask == Ask::HoldOnly {
            let (_, entered) = open(&mut gates, name, None, after);
            return Ok(entered);
        }
        let Some(router_id) = self.router_id.clone() else {
            return Err(HoldEnd::NoWake);
        };
        let admitted = {
            let mut guard = self.guard.lock().unwrap_or_else(PoisonError::into_inner);
            guard.prune(now);
            guard.admit(compute_id, source, now)
        };
        if let Err(refusal) = admitted {
            // Connections are still held on an older wake, which may be under way: join it. A hold on no wake
            // (a `starting` row since fallen back to `stopped`) or on a wake already answered other than `202`
            // has nothing to wait for, so it is not joined: the connection closes as the guard's refusal.
            return match gates.get_mut(name) {
                Some(gate) if gate.wake_pending() && !gate.is_closing() => Ok(join(gate, after)),
                _ => Err(HoldEnd::Guard(refusal)),
            };
        }
        let (tell, answer) = watch::channel(None);
        let (closed, entered) = open(&mut gates, name, Some((answer, now)), after);
        drop(gates);
        let (socket, compute_id, name) =
            (self.socket.clone(), compute_id.to_owned(), name.to_owned());
        let (timeout, pause) = (self.call_timeout, self.retry_pause);
        let wakes = Arc::clone(&self.wakes);
        // Its own task: the first connection may end while others wait for the answer.
        tokio::spawn(async move {
            let call = WakeCall {
                compute_id: &compute_id,
                name: &name,
                source,
                router_id: &router_id,
            };
            let got = wake_call::wake(&socket, &call, timeout, pause).await;
            wakes.count(got.answer_label());
            // Section 5.1: only a `409` closes every held connection of the name; a `429` or a failed call
            // closes those waiting on this answer (`tell`).
            if got == Answer::Refused {
                closed.send_replace(Some(got));
            }
            // No receiver left is every held connection gone.
            let _unheard = tell.send(Some(got));
        });
        Ok(entered)
    }
}

/// Opens the name's gate for one more connection. Connections still held in an older gate keep their place
/// before this one, and its refusal while unset (a closing gate's connections end on their own).
fn open(
    gates: &mut HashMap<String, Gate>,
    name: &str,
    wake: Option<(watch::Receiver<Option<Answer>>, Instant)>,
    after: oneshot::Receiver<()>,
) -> (Arc<watch::Sender<Option<Answer>>>, Entered) {
    let old = gates.remove(name);
    let closed = match &old {
        Some(old) if !old.is_closing() => Arc::clone(&old.closed),
        _ => Arc::new(watch::Sender::new(None)),
    };
    let (held, before) = old.map_or((0, None), |old| (old.held, Some(old.last)));
    let entered = Entered {
        answer: wake.as_ref().map(|(answer, _)| answer.clone()),
        before,
        closed: closed.subscribe(),
    };
    gates.insert(
        name.to_owned(),
        Gate {
            wake,
            closed: Arc::clone(&closed),
            last: after,
            held: held + 1,
        },
    );
    (closed, entered)
}

/// The output of whichever of `a` and `b` ends first (`a` when both are ready).
async fn first<T>(a: impl Future<Output = T>, b: impl Future<Output = T>) -> T {
    let (mut a, mut b) = (pin!(a), pin!(b));
    poll_fn(|cx| match a.as_mut().poll(cx) {
        Poll::Ready(out) => Poll::Ready(out),
        Poll::Pending => b.as_mut().poll(cx),
    })
    .await
}

/// Waits until the table names a target for `name` and a client at `source`; a row not ready yet (stopped, starting,
/// running with no target that accepts new connections, or a lost stream) is waited on, anything else closes.
async fn ready(shared: &Shared, name: &str, source: IpAddr) -> Result<Target, HoldEnd> {
    loop {
        let mut changed = std::pin::pin!(shared.changed());
        changed.as_mut().enable();
        match shared.route(name, source) {
            Route::Connect(target) => return Ok(target),
            Route::Wake | Route::Hold | Route::Close(Close::NoTarget | Close::StaleNoWake) => {}
            Route::Close(close) => return Err(HoldEnd::Closed(close)),
            Route::Denied(denial) => return Err(HoldEnd::Denied(denial)),
        }
        changed.await;
    }
}

#[cfg(test)]
mod tests {
    #![expect(clippy::unwrap_used, reason = "test code")]

    use std::sync::atomic::{AtomicU16, Ordering};
    use std::time::Instant as StdInstant;

    use super::*;
    use crate::follow::{Follower, Line};
    use crate::table::{Row, Snapshot, StartRefusal, State, Wake};
    use crate::tests::{manager, manager_with};

    fn row(state: State, version: u64) -> Row {
        Row {
            name: "c.k".to_owned(),
            org_id: "o".to_owned(),
            workspace_id: "w".to_owned(),
            compute_id: "cmp_1".to_owned(),
            state,
            start_refusal: None,
            wake: Wake::OnConnect,
            targets: vec![Target {
                member_id: "m".to_owned(),
                address: "127.0.0.1".to_owned(),
                port: 1,
                weight: 1,
                accepts_new: true,
                proxy_protocol: false,
            }],
            allowlist_ref: None,
            version,
        }
    }

    fn shared() -> Arc<Shared> {
        let mut follower = Follower::start(None, StdInstant::now());
        let rows = vec![row(State::Stopped, 1)];
        follower
            .snapshot(Snapshot { version: 1, rows }, StdInstant::now())
            .unwrap();
        Arc::new(Shared::new(follower))
    }

    fn put(shared: &Shared, row: Row) {
        let version = row.version;
        shared
            .with(|f| f.line(Line::Put { version, row }, StdInstant::now()))
            .unwrap();
    }

    fn waker(socket: PathBuf) -> Waker {
        let mut waker = Waker::new(socket, "router-1".to_owned());
        waker.hold_timeout = Duration::from_secs(5);
        waker.retry_pause = Duration::from_millis(1);
        waker
    }

    fn source(n: u8) -> IpAddr {
        IpAddr::from([198, 51, 100, n])
    }

    /// Starts `n` waits in order; each is registered before the next.
    async fn waits(
        waker: &Arc<Waker>,
        shared: &Arc<Shared>,
        n: u8,
    ) -> Vec<tokio::task::JoinHandle<Result<(Target, Turn), HoldEnd>>> {
        let mut tasks = Vec::new();
        for i in 0..n {
            let (w, s) = (Arc::clone(waker), Arc::clone(shared));
            tasks.push(tokio::spawn(async move {
                w.wait(&s, "cmp_1", "c.k", source(i), Ask::Wake).await
            }));
            while waker.held() < usize::from(i) + 1 {
                tokio::task::yield_now().await;
            }
        }
        tasks
    }

    #[tokio::test]
    async fn one_wake_for_all_and_the_turns_go_in_order_of_arrival() {
        let (socket, calls) = manager("order", 202);
        let (waker, shared) = (Arc::new(waker(socket)), shared());
        let mut tasks = waits(&waker, &shared, 3).await;
        while calls.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
        put(&shared, row(State::Starting, 2));
        put(&shared, row(State::Running, 3));
        let third = tasks.pop().unwrap();
        let second = tasks.pop().unwrap();
        let (target, turn) = tasks.pop().unwrap().await.unwrap().unwrap();
        assert_eq!(target.member_id, "m");
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!second.is_finished() && !third.is_finished());
        drop(turn);
        let (_, turn) = second.await.unwrap().unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!third.is_finished());
        drop(turn);
        drop(third.await.unwrap().unwrap());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(waker.wakes(), [("starting", 1)].into());
        assert_eq!(waker.held(), 0);
        assert!(waker.lock_gates().is_empty());
    }

    #[tokio::test]
    async fn an_answer_other_than_202_closes_the_connections_that_wait_on_it() {
        for (status, answer) in [(409, Answer::Refused), (429, Answer::Limited)] {
            let (socket, _) = manager(&status.to_string(), status);
            let (waker, shared) = (Arc::new(waker(socket)), shared());
            for task in waits(&waker, &shared, 2).await {
                assert_eq!(task.await.unwrap().unwrap_err(), HoldEnd::Answer(answer));
            }
            // Two held connections, one call: the counter counts calls, not connections.
            assert_eq!(waker.wakes(), [(answer.answer_label(), 1)].into());
            assert_eq!(waker.held(), 0);
        }
    }

    #[tokio::test]
    async fn a_refusal_in_the_table_closes_and_no_target_and_a_lost_stream_go_on_holding() {
        let (socket, _) = manager("refusal", 202);
        let (waker, shared) = (Arc::new(waker(socket)), shared());
        let mut tasks = waits(&waker, &shared, 1).await;
        let task = tasks.pop().unwrap();
        let mut none = row(State::Running, 2);
        none.targets.clear();
        put(&shared, none);
        shared.with(|f| f.lost(StdInstant::now()));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!task.is_finished());
        let mut refused = row(State::Stopped, 3);
        refused.start_refusal = Some(StartRefusal::Quota);
        let snapshot = Snapshot {
            version: 3,
            rows: vec![refused],
        };
        shared
            .with(|f| f.snapshot(snapshot, StdInstant::now()))
            .unwrap();
        assert_eq!(
            task.await.unwrap().unwrap_err(),
            HoldEnd::Closed(Close::Refused(StartRefusal::Quota))
        );
    }

    #[tokio::test]
    async fn the_timeout_the_guard_and_an_old_wake() {
        let (socket, calls) = manager("timeout", 202);
        let mut waker = waker(socket);
        waker.hold_timeout = Duration::from_millis(30);
        let shared = shared();
        for _ in 0..3 {
            let end = waker
                .wait(&shared, "cmp_1", "c.k", source(1), Ask::Wake)
                .await;
            assert_eq!(end.unwrap_err(), HoldEnd::Timeout);
        }
        let end = waker
            .wait(&shared, "cmp_1", "c.k", source(1), Ask::Wake)
            .await;
        assert_eq!(end.unwrap_err(), HoldEnd::Guard(WakeRefusal::PerSource));
        // The compute's other name shares guard 2's counts (section 5.3 counts per compute).
        let end = waker
            .wait(&shared, "cmp_1", "f.k", source(1), Ask::Wake)
            .await;
        assert_eq!(end.unwrap_err(), HoldEnd::Guard(WakeRefusal::PerSource));
        assert_eq!(waker.held(), 0);
        // A gate kept open past the hold timeout by another connection: the wake is asked again.
        let (_tx, after) = oneshot::channel();
        let (_tx2, after2) = oneshot::channel();
        let (_tx3, after3) = oneshot::channel();
        waker
            .enter("cmp_1", "c.k", source(2), Ask::Wake, after)
            .unwrap();
        tokio::time::sleep(Duration::from_millis(40)).await;
        waker
            .enter("cmp_1", "c.k", source(3), Ask::Wake, after2)
            .unwrap();
        assert_eq!(waker.lock_gates()["c.k"].held, 2);
        // Source 1 is past guard 2: it joins the held start rather than closing, and makes no call.
        tokio::time::sleep(Duration::from_millis(40)).await;
        waker
            .enter("cmp_1", "c.k", source(1), Ask::Wake, after3)
            .unwrap();
        assert_eq!(waker.lock_gates()["c.k"].held, 3);
        // The calls run in tasks of their own: wait for them, bounded, then check no more come.
        let until = Instant::now() + Duration::from_secs(10);
        while calls.load(Ordering::SeqCst) < 5 && Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(calls.load(Ordering::SeqCst), 5);
    }

    #[tokio::test]
    async fn a_starting_compute_is_held_with_no_wake_call() {
        for wake in [Wake::ApiOnly, Wake::OnConnect] {
            let (socket, calls) = manager(&format!("hold-{wake:?}"), 202);
            let waker = Arc::new(waker(socket));
            let shared = shared();
            let mut starting = row(State::Starting, 2);
            starting.wake = wake;
            put(&shared, starting);
            assert_eq!(shared.route("c.k", source(1)), Route::Hold);
            let mut tasks = Vec::new();
            for i in 0..2 {
                let (w, s) = (Arc::clone(&waker), Arc::clone(&shared));
                tasks.push(tokio::spawn(async move {
                    w.wait(&s, "cmp_1", "c.k", source(i), Ask::HoldOnly).await
                }));
                while waker.held() < usize::from(i) + 1 {
                    tokio::task::yield_now().await;
                }
            }
            let mut running = row(State::Running, 3);
            running.wake = wake;
            put(&shared, running);
            for task in tasks {
                let (target, turn) = task.await.unwrap().unwrap();
                assert_eq!(target.member_id, "m");
                drop(turn);
            }
            assert_eq!(calls.load(Ordering::SeqCst), 0, "{wake:?}");
            assert!(waker.wakes().is_empty());
            assert_eq!(waker.guard.lock().unwrap().len(), (0, 0));
            assert!(waker.lock_gates().is_empty());
        }
    }

    #[tokio::test]
    async fn a_later_refused_wake_closes_a_connection_held_with_no_wake() {
        // Section 5.1: a `409` closes all held connections for the name.
        let (socket, calls) = manager("hold-then-409", 409);
        let (waker, shared) = (Arc::new(waker(socket)), shared());
        let (w, s) = (Arc::clone(&waker), Arc::clone(&shared));
        let holding =
            tokio::spawn(async move { w.wait(&s, "cmp_1", "c.k", source(1), Ask::HoldOnly).await });
        while waker.held() == 0 {
            tokio::task::yield_now().await;
        }
        let end = waker
            .wait(&shared, "cmp_1", "c.k", source(2), Ask::Wake)
            .await;
        assert_eq!(end.unwrap_err(), HoldEnd::Answer(Answer::Refused));
        assert_eq!(
            holding.await.unwrap().unwrap_err(),
            HoldEnd::Answer(Answer::Refused)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(waker.held(), 0);
        assert!(waker.lock_gates().is_empty());
    }

    #[tokio::test]
    async fn a_failed_or_limited_wake_closes_only_its_own_connections() {
        // Section 5.1: a `429` closes, a `5xx` retries once then closes: the connections of that call only. A
        // connection held on a start under way stays held and passes when the row turns running.
        for (status, got) in [(500, Answer::Failed), (429, Answer::Limited)] {
            let (socket, calls) = manager(&format!("hold-then-{status}"), status);
            let (waker, shared) = (Arc::new(waker(socket)), shared());
            let (w, s) = (Arc::clone(&waker), Arc::clone(&shared));
            let holding =
                tokio::spawn(
                    async move { w.wait(&s, "cmp_1", "c.k", source(1), Ask::HoldOnly).await },
                );
            while waker.held() == 0 {
                tokio::task::yield_now().await;
            }
            let end = waker
                .wait(&shared, "cmp_1", "c.k", source(2), Ask::Wake)
                .await;
            assert_eq!(end.unwrap_err(), HoldEnd::Answer(got), "{status}");
            // `500`: the call and its one retry; `429`: one call.
            let want = if status == 500 { 2 } else { 1 };
            assert_eq!(calls.load(Ordering::SeqCst), want, "{status}");
            assert_eq!(waker.held(), 1, "{status}");
            assert!(!holding.is_finished(), "{status}");
            put(&shared, row(State::Running, 2));
            let (target, turn) = holding.await.unwrap().unwrap();
            assert_eq!(target.member_id, "m");
            drop(turn);
            assert!(waker.lock_gates().is_empty());
        }
    }

    #[tokio::test]
    async fn a_wake_answered_other_than_202_is_not_joined_by_a_later_wake() {
        // Section 5.1: a failed wake is not remembered. With a connection still held on the name, a later wake
        // asks again (and is held on a `202`), or ends as guard 2's refusal; it never takes the old answer.
        let status = Arc::new(AtomicU16::new(500));
        let (socket, calls) = manager_with("failed-not-joined", Arc::clone(&status));
        let (waker, shared) = (Arc::new(waker(socket)), shared());
        let (w, s) = (Arc::clone(&waker), Arc::clone(&shared));
        let holding =
            tokio::spawn(async move { w.wait(&s, "cmp_1", "c.k", source(1), Ask::HoldOnly).await });
        while waker.held() == 0 {
            tokio::task::yield_now().await;
        }
        let end = waker
            .wait(&shared, "cmp_1", "c.k", source(2), Ask::Wake)
            .await;
        assert_eq!(end.unwrap_err(), HoldEnd::Answer(Answer::Failed));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        // Guard 2 used up for source 3: its wake ends as the guard's refusal, not as the old `5xx`.
        {
            let mut guard = waker.guard.lock().unwrap();
            for _ in 0..3 {
                guard.admit("cmp_1", source(3), Instant::now()).unwrap();
            }
        }
        let (_tx, after) = oneshot::channel();
        let refused = waker.enter("cmp_1", "c.k", source(3), Ask::Wake, after);
        assert_eq!(
            refused.err().unwrap(),
            HoldEnd::Guard(WakeRefusal::PerSource)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        // The manager is back: a new wake makes a new call and is held with the first connection.
        status.store(202, Ordering::SeqCst);
        let (w, s) = (Arc::clone(&waker), Arc::clone(&shared));
        let woken =
            tokio::spawn(async move { w.wait(&s, "cmp_1", "c.k", source(4), Ask::Wake).await });
        while waker.held() < 2 || calls.load(Ordering::SeqCst) < 3 {
            tokio::task::yield_now().await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!woken.is_finished());
        assert!(!holding.is_finished());
        put(&shared, row(State::Running, 2));
        for task in [holding, woken] {
            let (target, turn) = task.await.unwrap().unwrap();
            assert_eq!(target.member_id, "m");
            drop(turn);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert!(waker.lock_gates().is_empty());
    }

    #[tokio::test]
    async fn a_closing_gate_is_replaced_not_joined() {
        let (socket, _) = manager("closing", 202);
        let waker = waker(socket);
        let (_tx, after) = oneshot::channel();
        let first = waker
            .enter("cmp_1", "c.k", source(1), Ask::HoldOnly, after)
            .unwrap();
        let old = Arc::clone(&waker.lock_gates()["c.k"].closed);
        old.send_replace(Some(Answer::Refused));
        let (_tx2, after2) = oneshot::channel();
        let second = waker
            .enter("cmp_1", "c.k", source(2), Ask::HoldOnly, after2)
            .unwrap();
        assert_eq!(*first.closed.borrow(), Some(Answer::Refused));
        assert_eq!(*second.closed.borrow(), None);
        let gates = waker.lock_gates();
        assert_eq!(gates["c.k"].held, 2);
        assert!(!Arc::ptr_eq(&gates["c.k"].closed, &old));
    }

    #[tokio::test]
    async fn guard_2_refused_does_not_join_a_hold_with_no_wake() {
        let (socket, calls) = manager("guard-no-wake", 202);
        let waker = waker(socket);
        {
            let mut guard = waker.guard.lock().unwrap();
            for _ in 0..3 {
                guard.admit("cmp_1", source(1), Instant::now()).unwrap();
            }
        }
        let (_tx, after) = oneshot::channel();
        waker
            .enter("cmp_1", "c.k", source(2), Ask::HoldOnly, after)
            .unwrap();
        let (_tx2, after2) = oneshot::channel();
        let end = waker.enter("cmp_1", "c.k", source(1), Ask::Wake, after2);
        assert_eq!(end.err().unwrap(), HoldEnd::Guard(WakeRefusal::PerSource));
        assert_eq!(waker.lock_gates()["c.k"].held, 1);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_waker_with_no_router_id_holds_but_wakes_nothing() {
        let waker = Arc::new(Waker::hold_only());
        let shared = shared();
        let end = waker
            .wait(&shared, "cmp_1", "c.k", source(1), Ask::Wake)
            .await;
        assert_eq!(end.unwrap_err(), HoldEnd::NoWake);
        assert_eq!(HoldEnd::NoWake.label(), "wake_pending");
        assert_eq!(waker.guard.lock().unwrap().len(), (0, 0));
        let (w, s) = (Arc::clone(&waker), Arc::clone(&shared));
        let task =
            tokio::spawn(async move { w.wait(&s, "cmp_1", "c.k", source(1), Ask::HoldOnly).await });
        while waker.held() == 0 {
            tokio::task::yield_now().await;
        }
        put(&shared, row(State::Running, 2));
        let (target, turn) = task.await.unwrap().unwrap();
        assert_eq!(target.member_id, "m");
        drop(turn);
        assert!(waker.wakes().is_empty());
    }

    #[tokio::test]
    async fn a_hold_cap_closes_at_once() {
        let (socket, _) = manager("cap", 202);
        let waker = waker(socket);
        let shared = shared();
        let places: Vec<_> = (0..16)
            .map(|_| waker.holds.admit("other", source(9)).unwrap())
            .collect();
        let end = waker
            .wait(&shared, "cmp_1", "c.k", source(9), Ask::Wake)
            .await;
        assert_eq!(end.unwrap_err(), HoldEnd::Cap(HoldRefusal::PerSource));
        // With no `router_id` a wake closes as `wake_pending` before any cap.
        let hold_only = Waker::hold_only();
        let others: Vec<_> = (0..16)
            .map(|_| hold_only.holds.admit("other", source(9)).unwrap())
            .collect();
        let end = hold_only
            .wait(&shared, "cmp_1", "c.k", source(9), Ask::Wake)
            .await;
        assert_eq!(end.unwrap_err(), HoldEnd::NoWake);
        assert_eq!(hold_only.held(), 16);
        drop((places, others));
    }

    #[test]
    fn labels() {
        assert_eq!(HoldEnd::Timeout.label(), "hold_timeout");
        assert_eq!(HoldEnd::Answer(Answer::Refused).label(), "wake_refused");
        assert_eq!(
            HoldEnd::Guard(WakeRefusal::PerCompute).label(),
            "wake_limit_compute"
        );
        assert_eq!(HoldEnd::Cap(HoldRefusal::PerName).label(), "hold_cap_name");
        assert_eq!(HoldEnd::Closed(Close::Deleted).label(), "deleted");
        let answers = [
            Answer::Starting,
            Answer::Refused,
            Answer::Limited,
            Answer::Failed,
        ]
        .map(Answer::answer_label);
        assert_eq!(answers, ["starting", "refused", "limited", "failed"]);
    }
}
