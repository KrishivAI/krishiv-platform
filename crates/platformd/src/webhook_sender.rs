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
//! **Not composed into `serve` yet.** It needs a [`SigningSecrets`] over the secrets store, which does not exist,
//! and one sender per install at a time (two would each send every event).

use std::collections::VecDeque;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Instant;

use krishiv_platform_access::decide::{RoleCheck, Standing};
use krishiv_platform_http::caller::Caller;
use krishiv_platform_outbound::{Client, Request, webhook};
use krishiv_platform_store::outbox::Event;
use krishiv_platform_store::webhooks::{self, Attempt, Endpoint, Halt};
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_types::{
    AccessRequestId, OrgId, PlatformId as _, Secret, TableId, WorkspaceId,
};
use tokio::task::JoinSet;

use crate::log_text::log_error;

/// The most endpoints sent to at a time.
pub const CONCURRENT: usize = 8;

/// The most events read for one endpoint in a pass.
pub const BATCH: u32 = 100;

/// The signing secrets of an endpoint could not be opened. It never carries a secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the endpoint's signing secret cannot be opened")]
pub struct SecretsUnavailable;

/// What [`SigningSecrets::open`] answers.
pub type OpenFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Vec<Secret>, SecretsUnavailable>> + Send + 'a>>;

/// Opens an endpoint's signing secrets: the current one first, then the previous while a rotation lasts.
pub trait SigningSecrets: Send + Sync + fmt::Debug {
    /// The secrets to sign with now.
    fn open<'a>(&'a self, endpoint: &'a Endpoint) -> OpenFuture<'a>;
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
}

/// The sender.
#[derive(Debug, Clone)]
pub struct Sender {
    store: Store,
    client: Client,
    secrets: Arc<dyn SigningSecrets>,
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
        }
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
            while running.len() < CONCURRENT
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
                    if let Err(e) = done {
                        log_error("webhook_endpoint_failed", None, &e);
                    }
                }
                Err(e) => log_error("webhook_endpoint_failed", None, &e),
            }
        }
    }

    async fn endpoint(&self, endpoint: &Endpoint, report: &mut Report) -> Result<(), StoreError> {
        let standing = self.standing(endpoint).await?;
        if standing == Standing::Gone {
            return self.halt(endpoint, Halt::OwnerGone, report).await;
        }
        let mut tx = self.store.cross_organization().await?;
        let pending = webhooks::pending(&mut tx, endpoint, BATCH).await?;
        tx.commit().await?;
        if standing == Standing::Admin {
            for event in &pending.events {
                if !self.event(endpoint, event, report).await? {
                    return Ok(());
                }
            }
        }
        self.advance(endpoint, pending.through).await?;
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
    /// The endpoint and its owner are read again for each event: a pause, a new address or an owner who lost the
    /// workspace stops the rest of the batch.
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
        // A new address, new types or a new owner take effect in the next pass, from a fresh read.
        if endpoint.url != read.url
            || endpoint.event_types != read.event_types
            || endpoint.owner_id != read.owner_id
        {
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
        let attempts = match progress {
            None => 0,
            Some(p) => {
                // The wait was decided when the last attempt failed.
                let at_last = failing_for.saturating_sub(p.since_last);
                match webhook::retry_after(p.attempts, at_last) {
                    None => {
                        self.halt(endpoint, Halt::Failing, report).await?;
                        return Ok(false);
                    }
                    Some(wait) if p.since_last < wait => return Ok(false),
                    Some(_) => p.attempts,
                }
            }
        };
        let number = attempts.saturating_add(1);
        let started = Instant::now();
        let status = self.send(endpoint, event).await;
        let attempt = Attempt {
            event_id: event.id,
            number,
            status,
            duration_ms: i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX),
        };
        let mut tx = self.store.cross_organization().await?;
        webhooks::record(&mut tx, endpoint, &attempt).await?;
        tx.commit().await?;
        if status.is_some_and(|s| (200..300).contains(&s)) {
            report.delivered += 1;
            return self.advance(endpoint, event.position).await;
        }
        report.failed += 1;
        if webhook::retry_after(number, failing_for).is_none() {
            self.halt(endpoint, Halt::Failing, report).await?;
        }
        Ok(false)
    }

    /// One `POST`: the receiver's status, or `None` when it gave none (secret, address, connection or deadline).
    async fn send(&self, endpoint: &Endpoint, event: &Event) -> Option<u16> {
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
        let request = Request {
            method: http::Method::POST,
            url: endpoint.url.clone(),
            headers,
            body: body.into(),
        };
        // The error is not logged: it can hold the address, and a URL's path can hold a token.
        let status = self.client.send_for_status(&request).await.ok()?;
        Some(status.as_u16())
    }

    /// `false` when the endpoint did not move: it is no longer `active`, or another sender moved it.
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
