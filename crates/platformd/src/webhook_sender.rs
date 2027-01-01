// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The webhook sender (`api.md` section 8a): one [`Sender::pass`] sends every `active` endpoint the events it is
//! due, in the outbox's order, one `POST` each.
//!
//! **One event at a time per endpoint.** A failed one stops its endpoint until the retry is due; the others go
//! on, at most [`CONCURRENT`] at a time. Delivery is at least once: a crash between the answer and the record
//! sends the event again. When the retries run out the endpoint is `failing`.
//!
//! **What the owner may see (D 4 b), failing closed.** An event is sent only while the endpoint's owner is an
//! admin of the workspace (its own or the organization's): no per-object decision exists for an event yet, so a
//! member's endpoint is passed over. An owner who was deactivated or left pauses the endpoint (`owner_gone`).
//!
//! **One sender per install.** [`Sender::run`] passes while it holds a lock of a database session; the other copies
//! of the process ask for the lock again every [`TICK`].
//! A pass asks for its lock every 2 seconds and waits at most 2 seconds for the answer; once it knows that the lock
//! is lost, it begins no `POST` any more. Until then, up to 4 seconds, another copy can send the same event, with the
//! same id. Each attempt is then recorded under a number of its own, and one that succeeded ends the event, also when
//! the other failed. A connection that is being made when the loss is noticed is closed without its `POST`; only a
//! `POST` that was already being written still goes out.

use std::collections::VecDeque;
use std::fmt;
use std::future::Future;
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use krishiv_platform_access::decide::{RoleCheck, Standing};
use krishiv_platform_http::caller::Caller;
use krishiv_platform_outbound::{Client, Request, webhook};
use krishiv_platform_store::SessionLock;
use krishiv_platform_store::listen::Wakes;
use krishiv_platform_store::outbox::{Event, STAMPED};
use krishiv_platform_store::webhooks::{self, Attempt, Endpoint, Halt};
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_types::{
    AccessRequestId, OrgId, PlatformId as _, Secret, TableId, WorkspaceId,
};
use tokio::task::JoinSet;

use crate::log_text::log_error;
use crate::serve::log;

/// The most endpoints sent to at a time.
pub const CONCURRENT: usize = 8;

/// The most events read for one endpoint in a pass.
pub const BATCH: u32 = 100;

/// How long one endpoint's events are sent in a pass; the rest go in the next one, so a slow receiver does not hold
/// the others back for a whole batch.
pub const TURN: Duration = Duration::from_secs(10);

/// The longest wait between two passes, and between two asks for the lock. The first retry is due after 10 seconds.
pub const TICK: Duration = Duration::from_secs(5);

/// How often the lock is asked for during a pass, and how long an answer may take.
const LOCK_CHECK: Duration = Duration::from_secs(2);

/// How long a stop waits for the deliveries on their way: an exchange's deadline and the write of its record.
const STOP_LIMIT: Duration = Duration::from_secs(15);

/// The lock the install's one sender holds.
const LOCK: &str = "webhook-sender";

/// The signing secrets of an endpoint could not be opened, with why. It never carries a secret.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the endpoint's signing secret cannot be opened: {0}")]
pub struct SecretsUnavailable(pub String);

/// What [`SigningSecrets::open`] answers.
pub type OpenFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Vec<Secret>, SecretsUnavailable>> + Send + 'a>>;

/// Opens an endpoint's signing secrets: the current one first, then the previous while a rotation lasts.
pub trait SigningSecrets: Send + Sync + fmt::Debug {
    /// The secrets to sign with now.
    fn open<'a>(&'a self, endpoint: &'a Endpoint) -> OpenFuture<'a>;
}

/// What [`Sender::send`] did.
enum Sent {
    /// Nothing: the pass ended before the `POST`. It is no attempt.
    Nothing,
    /// One attempt: the receiver's status, or `None` when it gave none.
    Attempt(Option<u16>),
}

/// What one pass did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Events answered with `2xx`.
    pub delivered: u32,
    /// Attempts that failed.
    pub failed: u32,
    /// Endpoints this pass stopped, with why.
    pub halted: Vec<(uuid::Uuid, Halt)>,
    /// Some endpoint has more to send now.
    pub more: bool,
}

/// The sender.
#[derive(Debug, Clone)]
pub struct Sender {
    store: Store,
    client: Client,
    secrets: Arc<dyn SigningSecrets>,
    /// Set by a stop: no delivery begins any more.
    stopping: Arc<AtomicBool>,
    /// Set when the lock is lost during a pass: that pass begins no delivery any more.
    lost: Arc<AtomicBool>,
}

impl Sender {
    /// A sender over `store`, sending with `client` (its rules are the install's egress policy) and signing with
    /// what `secrets` opens.
    #[must_use]
    pub fn new(store: Store, client: Client, secrets: Arc<dyn SigningSecrets>) -> Self {
        Self {
            store,
            client,
            secrets,
            stopping: Arc::default(),
            lost: Arc::default(),
        }
    }

    /// Sends what is due until `stop`, while this is the install's one sender: after each stamp of the outbox and
    /// every [`TICK`]. A stop lets the deliveries on their way end and be recorded.
    pub async fn run(self, stop: impl Future<Output = ()> + Send) {
        let mut stop = pin!(stop);
        let wakes = tokio::select! {
            () = &mut stop => return,
            wakes = Wakes::start(&self.store, STAMPED, TICK) => wakes,
        };
        let mut lock = None;
        loop {
            let more = {
                let mut turn = pin!(self.turn(&mut lock));
                tokio::select! {
                    more = &mut turn => more,
                    () = &mut stop => {
                        self.stopping.store(true, Ordering::Release);
                        if tokio::time::timeout(STOP_LIMIT, turn).await.is_err() {
                            log("webhook_sender", "stopped before its deliveries ended");
                        }
                        break;
                    }
                }
            };
            if more {
                continue;
            }
            // A copy that waits for the lock is not woken: each ask opens a connection.
            let stamped = async {
                if lock.is_some() {
                    wakes.notified().await;
                } else {
                    std::future::pending::<()>().await;
                }
            };
            tokio::select! {
                () = &mut stop => break,
                () = stamped => {}
                () = tokio::time::sleep(TICK) => {}
            }
        }
        if let Some(lock) = lock {
            lock.release().await;
        }
    }

    /// One pass, if the lock is held or free; whether there is more to send now.
    async fn turn(&self, lock: &mut Option<SessionLock>) -> bool {
        let held = match lock.take() {
            Some(mut held) => still_held(&mut held).await.map(|()| Some(held)),
            None => self.store.session_lock(LOCK, uuid::Uuid::nil()).await,
        };
        let held = match held {
            Ok(Some(held)) => lock.insert(held),
            Ok(None) => return false,
            Err(e) => {
                log_error("webhook_sender_lock", None, &e);
                return false;
            }
        };
        let (done, lost) = self.pass_while(held).await;
        if lost {
            *lock = None;
        }
        match done {
            Ok(report) => report.more && !lost,
            Err(e) => {
                log_error("webhook_sender_pass", None, &e);
                false
            }
        }
    }

    /// One pass that asks for the lock every [`LOCK_CHECK`], and whether the lock was lost during it. Another copy
    /// may send from then on, so the pass begins no delivery any more; those on their way end and are recorded.
    async fn pass_while(&self, held: &mut SessionLock) -> (Result<Report, StoreError>, bool) {
        let this = Self {
            lost: Arc::default(),
            ..self.clone()
        };
        let mut pass = pin!(this.pass());
        let lost = async {
            loop {
                tokio::time::sleep(LOCK_CHECK).await;
                if let Err(e) = still_held(held).await {
                    return e;
                }
            }
        };
        tokio::select! {
            done = &mut pass => (done, false),
            e = lost => {
                this.lost.store(true, Ordering::Release);
                log_error("webhook_sender_lock", None, &e);
                (pass.await, true)
            }
        }
    }

    /// Whether no delivery may begin any more.
    fn ended(&self) -> bool {
        self.stopping.load(Ordering::Acquire) || self.lost.load(Ordering::Acquire)
    }

    /// Sends each `active` endpoint what it is due now. A failure of one endpoint is logged and does not stop the
    /// others.
    ///
    /// # Errors
    /// The endpoints cannot be read.
    pub async fn pass(&self) -> Result<Report, StoreError> {
        let mut tx = self.store.cross_organization().await?;
        let endpoints = webhooks::active_endpoints(&mut tx).await?;
        tx.commit().await?;
        let mut waiting: VecDeque<Endpoint> = endpoints.into();
        let mut running = JoinSet::new();
        let mut report = Report::default();
        loop {
            while !self.ended()
                && running.len() < CONCURRENT
                && let Some(endpoint) = waiting.pop_front()
            {
                let sender = self.clone();
                running.spawn(async move {
                    let mut report = Report::default();
                    let done = sender.endpoint(&endpoint, &mut report).await;
                    (report, done)
                });
            }
            let Some(joined) = running.join_next().await else {
                return Ok(report);
            };
            match joined {
                Ok((one, done)) => {
                    report.delivered += one.delivered;
                    report.failed += one.failed;
                    report.halted.extend(one.halted);
                    report.more |= one.more;
                    if let Err(e) = done {
                        log_error("webhook_endpoint_failed", None, &e);
                    }
                }
                Err(e) => log_error("webhook_endpoint_failed", None, &e),
            }
        }
    }

    async fn endpoint(&self, endpoint: &Endpoint, report: &mut Report) -> Result<(), StoreError> {
        let began = Instant::now();
        let standing = self.standing(endpoint).await?;
        if standing == Standing::Gone {
            return self.halt(endpoint, Halt::OwnerGone, report).await;
        }
        let mut tx = self.store.cross_organization().await?;
        let pending = webhooks::pending(&mut tx, endpoint, BATCH).await?;
        tx.commit().await?;
        if standing == Standing::Admin {
            for event in &pending.events {
                if self.ended() || began.elapsed() >= TURN {
                    report.more = true;
                    return Ok(());
                }
                if !self.event(endpoint, event, report).await? {
                    return Ok(());
                }
            }
        }
        self.advance(endpoint, pending.through).await?;
        report.more = pending.events.len() >= BATCH as usize;
        Ok(())
    }

    async fn standing(&self, endpoint: &Endpoint) -> Result<Standing, StoreError> {
        let owner = Caller {
            org_id: endpoint.org_id,
            principal_id: endpoint.owner_id,
        };
        RoleCheck::new(self.store.clone())
            .standing(&owner, endpoint.workspace_id)
            .await
    }

    /// Sends `event` if it is due; `false` when the endpoint's turn ends here.
    ///
    /// The endpoint and its owner are read again for each event: a pause, a change of the endpoint or an owner who
    /// lost the workspace stops the rest of the batch.
    async fn event(
        &self,
        read: &Endpoint,
        event: &Event,
        report: &mut Report,
    ) -> Result<bool, StoreError> {
        let mut tx = self.store.cross_organization().await?;
        let current = webhooks::current(&mut tx, read).await?;
        let progress = webhooks::progress(&mut tx, read, event.id).await?;
        tx.commit().await?;
        let Some(current) = current else {
            return Ok(false);
        };
        let endpoint = &current.endpoint;
        // A change takes effect in the next pass, from a fresh read.
        if endpoint.version != read.version {
            return Ok(false);
        }
        match self.standing(endpoint).await? {
            Standing::Admin => {}
            Standing::Gone => {
                self.halt(endpoint, Halt::OwnerGone, report).await?;
                return Ok(false);
            }
            _ => return Ok(false),
        }
        let failing_for = current.failing_for.unwrap_or_default();
        if let Some(p) = progress {
            // The wait was decided when the last attempt failed.
            let at_last = failing_for.saturating_sub(p.since_last);
            match webhook::retry_after(p.attempts, at_last) {
                None => {
                    self.halt(endpoint, Halt::Failing, report).await?;
                    return Ok(false);
                }
                Some(wait) if p.since_last < wait => return Ok(false),
                Some(_) => {}
            }
        }
        let started = Instant::now();
        let Sent::Attempt(status) = self.send(endpoint, event).await else {
            return Ok(false);
        };
        let attempt = Attempt {
            event_id: event.id,
            status,
            duration_ms: i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX),
        };
        let mut tx = self.store.cross_organization().await?;
        let recorded = webhooks::record(&mut tx, endpoint, &attempt).await?;
        tx.commit().await?;
        if status.is_some_and(|s| (200..300).contains(&s)) {
            report.delivered += 1;
            return self.advance(endpoint, event.position).await;
        }
        report.failed += 1;
        if recorded.delivered {
            // Another sender delivered it meanwhile, so nothing is left to try again.
            return self.advance(endpoint, event.position).await;
        }
        if webhook::retry_after(recorded.number, failing_for).is_none() {
            self.halt(endpoint, Halt::Failing, report).await?;
        }
        Ok(false)
    }

    /// One `POST`, unless the pass has ended by then. No status: secret, address, connection or deadline.
    async fn send(&self, endpoint: &Endpoint, event: &Event) -> Sent {
        let request = self.request(endpoint, event).await;
        // The reads before it and the opening of the secrets take their time. Secrets that could not be opened are no
        // attempt of a pass that has ended.
        if self.ended() {
            return Sent::Nothing;
        }
        let Some(request) = request else {
            return Sent::Attempt(None);
        };
        // Asked again once the connection is open: making it can take up to the exchange's deadline.
        let mut wrote = false;
        let sent = self
            .client
            .send_for_status_if(&request, || {
                wrote = !self.ended();
                wrote
            })
            .await;
        // Nor is a connection that failed an attempt of a pass that has ended.
        if !wrote && self.ended() {
            return Sent::Nothing;
        }
        // The error is not logged: it can hold the address, and a URL's path can hold a token.
        Sent::Attempt(sent.ok().flatten().map(|s| s.as_u16()))
    }

    /// The signed request of `event`; `None` when it cannot be signed.
    async fn request(&self, endpoint: &Endpoint, event: &Event) -> Option<Request> {
        let secrets = match self.secrets.open(endpoint).await {
            Ok(secrets) => secrets,
            Err(e) => {
                log_error("webhook_secret_unavailable", None, &e);
                return None;
            }
        };
        let keys: Vec<&[u8]> = secrets.iter().map(|s| s.expose().as_bytes()).collect();
        let body = body(event);
        let sent_at = jiff::Timestamp::now().as_second();
        let headers = webhook::headers(&keys, &event.id.to_string(), sent_at, body.as_bytes())
            .inspect_err(|e| log_error("webhook_not_signed", None, e))
            .ok()?;
        Some(Request {
            method: http::Method::POST,
            url: endpoint.url.clone(),
            headers,
            body: body.into(),
        })
    }

    /// `false` when the endpoint did not move: it is no longer `active`, it was changed, or another sender moved it.
    /// An event sent just before a change is then sent again.
    async fn advance(&self, endpoint: &Endpoint, position: i64) -> Result<bool, StoreError> {
        let mut tx = self.store.cross_organization().await?;
        let moved = webhooks::advance(&mut tx, endpoint, position).await?;
        tx.commit().await?;
        Ok(moved)
    }

    async fn halt(
        &self,
        endpoint: &Endpoint,
        why: Halt,
        report: &mut Report,
    ) -> Result<(), StoreError> {
        let mut tx = self.store.cross_organization().await?;
        let halted = webhooks::halt(&mut tx, endpoint, why).await?;
        tx.commit().await?;
        if halted {
            report.halted.push((endpoint.id, why));
        }
        Ok(())
    }
}

/// Asks whether the lock is still held; no answer within [`LOCK_CHECK`] counts as lost.
async fn still_held(lock: &mut SessionLock) -> Result<(), StoreError> {
    tokio::time::timeout(LOCK_CHECK, lock.check())
        .await
        .unwrap_or_else(|_| {
            Err(StoreError::Refused(
                "the session of the lock did not answer".to_owned(),
            ))
        })
}

/// The event of TA4.10 as the body: the same bytes at each attempt.
fn body(event: &Event) -> String {
    let json = |text: &str| {
        serde_json::from_str::<serde_json::Value>(text).unwrap_or(serde_json::Value::Null)
    };
    let subject = match event.subject_type.as_str() {
        "table" => TableId::from_uuid(event.subject_id).to_string(),
        "workspace" => WorkspaceId::from_uuid(event.subject_id).to_string(),
        "access_request" => AccessRequestId::from_uuid(event.subject_id).to_string(),
        _ => event.subject_id.to_string(),
    };
    serde_json::json!({
        "id": event.id.to_string(),
        "type": event.kind,
        "time": event.time.to_string(),
        "org_id": OrgId::from_uuid(event.org_id).to_string(),
        "workspace_id": event.workspace_id.map(|w| WorkspaceId::from_uuid(w).to_string()),
        "subject": {"type": event.subject_type, "id": subject},
        "seq": event.seq,
        "actor": json(&event.actor),
        "data": json(&event.data),
        "schema": event.schema,
    })
    .to_string()
}
