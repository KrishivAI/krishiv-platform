// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The product events (FA-1 E1): `api.request` for a public API call that has a caller, `flag.changed` for a flag
//! write that succeeded, and the console's own events ([`PRODUCT_EVENTS`]). Nothing is built for an organization whose
//! [`AnalyticsSwitch`] is off. An event carries the route's template, never the request's path, and a principal
//! and a session only as HMAC-SHA256 under the install's key.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Instant;

use axum::extract::rejection::RawPathParamsRejection;
use axum::extract::{RawPathParams, Request, State};
use axum::middleware::Next;
use axum::response::Response;
use hmac::{Hmac, KeyInit as _, Mac as _};
use krishiv_platform_http::openapi::{Answer, Doc, schema};
use krishiv_platform_http::route::{
    Audit, Credential, DEFAULT_SQL_STATEMENTS, Method, READ_POINTS, RouteEntry,
};
use krishiv_platform_http::{Caller, CallerClient, CallerService, CallerSession, HttpError};
use krishiv_platform_types::events::{
    ActorKind, EventDef, ProductEvent, SCHEMA_VERSION, Source, check_with, is_console_route,
};
use krishiv_platform_types::{ApiError, ErrorCode, WorkspaceId};
use serde::Deserialize;
use sha2::Sha256;
use uuid::Uuid;

use crate::analytics_switch::AnalyticsSwitch;
use crate::product_events::EventQueue;

/// The audit actions that are a change of a flag, and the `change` of the event of each.
const FLAG_CHANGES: [(&str, &str); 4] = [
    ("flag.update", "updated"),
    ("flag.delete", "removed"),
    ("flag_rule.set", "rule_set"),
    ("flag_rule.delete", "rule_removed"),
];

/// The most events of one batch.
pub const EVENT_BATCH_MAX: usize = 100;

/// One event of the console.
#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BeaconEvent {
    /// A declared event the browser may send.
    pub event: String,
    /// The console's route template, such as `/w/{ws}/dashboards/{dashboard}`: never the address.
    pub route: String,
    /// The event's declared properties.
    #[serde(default)]
    pub props: BTreeMap<String, String>,
}

/// The console's events.
#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BeaconBatch {
    /// At most 100.
    pub events: Vec<BeaconEvent>,
}

/// `POST /api/v1/me/product-events`.
pub static PRODUCT_EVENTS: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/me/product-events",
    Credential::Needs {
        verb: "use",
        resource_kind: "principal",
    },
    Audit::ReadNotRecorded,
)
// The console sends these by itself, so they cost what a read does and not what a change does.
.cost(READ_POINTS, DEFAULT_SQL_STATEMENTS)
.phase(2)
.doc(Doc {
    operation_id: "send_product_events",
    summary: "Takes the console's product analytics events, and drops them while the organization has it off.",
    request: Some(schema::<BeaconBatch>),
    answers: &[Answer::empty(202, "Taken.")],
});

fn refused(message: &str) -> HttpError {
    HttpError(ApiError::new(ErrorCode::InvalidRequest, message))
}

/// The handler of [`PRODUCT_EVENTS`]. `events` is `None` on an install with nowhere to keep events. A batch with
/// one event that neither the platform nor `plugins` allow is refused whole, whether analytics is on or off.
pub(crate) async fn take(
    events: Option<Arc<Events>>,
    plugins: Arc<[&'static EventDef]>,
    sender: Option<Sender>,
    batch: BeaconBatch,
) -> Result<axum::http::StatusCode, HttpError> {
    if batch.events.len() > EVENT_BATCH_MAX {
        return Err(refused("A batch holds at most 100 events."));
    }
    let mut taken = Vec::with_capacity(batch.events.len());
    for sent in batch.events {
        let declared =
            check_with(&plugins, &sent.event, &sent.props).map_err(|e| refused(&e.to_string()))?;
        if !declared.beacon {
            return Err(refused("the event is not one a browser sends"));
        }
        if !is_console_route(&sent.route) {
            return Err(refused("the route is not a console route template"));
        }
        taken.push((declared.name, sent.route, sent.props));
    }
    if let (Some(events), Some(sender)) = (events, sender)
        && events.on(&sender).await
    {
        for (name, route, props) in taken {
            let mut event = events.event(name, &sender);
            event.source = Source::Console;
            event.route = Some(route);
            event.props = props;
            events.record(event);
        }
    }
    Ok(axum::http::StatusCode::ACCEPTED)
}

/// What the emitters share.
#[derive(Debug)]
pub struct Events {
    switch: AnalyticsSwitch,
    queue: Arc<EventQueue>,
    key: ActorKey,
}

/// The install's key; `Debug` leaves it out.
struct ActorKey([u8; 32]);

impl std::fmt::Debug for ActorKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ActorKey")
    }
}

/// Who sent a request.
#[derive(Debug, Clone)]
pub(crate) struct Sender {
    caller: Caller,
    client: CallerClient,
    session: Option<Uuid>,
    service: bool,
}

impl Sender {
    /// The sender of `request`; `None` for a request without a caller.
    pub(crate) fn of(extensions: &axum::http::Extensions) -> Option<Self> {
        Some(Self {
            caller: *extensions.get::<Caller>()?,
            client: extensions
                .get::<CallerClient>()
                .copied()
                .unwrap_or(CallerClient::Api),
            session: extensions.get::<CallerSession>().map(|s| s.0),
            service: extensions.get::<CallerService>().is_some(),
        })
    }

    /// The organization of the sender.
    pub(crate) fn org_id(&self) -> Uuid {
        self.caller.org_id
    }
}

impl Events {
    /// Emitters that ask `switch`, hash with `key` and queue into `queue`.
    pub fn new(switch: AnalyticsSwitch, queue: Arc<EventQueue>, key: [u8; 32]) -> Self {
        Self {
            switch,
            queue,
            key: ActorKey(key),
        }
    }

    /// Whether `sender`'s organization has product analytics on.
    pub(crate) async fn on(&self, sender: &Sender) -> bool {
        self.switch.on(sender.org_id()).await
    }

    fn hashed(&self, id: Uuid) -> String {
        // HMAC takes a key of any length, so the error arm is never taken; it yields no digest, not the id.
        let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(&self.key.0) else {
            return String::new();
        };
        mac.update(id.as_bytes());
        mac.finalize()
            .into_bytes()
            .iter()
            .fold(String::with_capacity(64), |mut out, byte| {
                let _ = write!(out, "{byte:02x}");
                out
            })
    }

    /// The event `name` of `sender`, without what only one emitter knows. The caller has asked [`Self::on`].
    pub(crate) fn event(&self, name: &'static str, sender: &Sender) -> ProductEvent {
        let now = jiff::Timestamp::now();
        let source = match sender.client {
            CallerClient::Console => Source::Console,
            CallerClient::Cli => Source::Cli,
            CallerClient::Api => Source::Api,
        };
        let actor_kind = if sender.service {
            ActorKind::Service
        } else if sender.client == CallerClient::Console {
            ActorKind::Person
        } else {
            ActorKind::Token
        };
        ProductEvent {
            event_id: Uuid::now_v7(),
            occurred_at: now,
            received_at: now,
            event: name,
            source,
            org_id: sender.org_id().to_string(),
            workspace_id: None,
            actor: self.hashed(sender.caller.principal_id),
            actor_kind,
            session: sender.session.map(|s| self.hashed(s)),
            route: None,
            status: None,
            duration_ms: None,
            client_version: None,
            props: BTreeMap::new(),
            schema_version: SCHEMA_VERSION,
        }
    }

    /// Queues `event`.
    pub(crate) fn record(&self, event: ProductEvent) {
        self.queue.record(event);
    }
}

/// The path's workspace, when the path has one that reads as a workspace id.
fn workspace(params: Result<RawPathParams, RawPathParamsRejection>) -> Option<String> {
    let params = params.ok()?;
    let (_, value) = params.iter().find(|(name, _)| *name == "ws")?;
    value.parse::<WorkspaceId>().ok().map(|id| id.to_string())
}

/// The layer around one public entry: its `api.request`, and `flag.changed` when the entry writes a flag.
pub(crate) async fn observe(
    State((entry, events)): State<(&'static RouteEntry, Arc<Events>)>,
    params: Result<RawPathParams, RawPathParamsRejection>,
    request: Request,
    next: Next,
) -> Response {
    let Some(sender) = Sender::of(request.extensions()) else {
        return next.run(request).await;
    };
    if !events.on(&sender).await {
        return next.run(request).await;
    }
    let started = Instant::now();
    let response = next.run(request).await;
    let status = response.status();
    let mut call = events.event("api.request", &sender);
    call.route = Some(entry.path.to_owned());
    call.status = Some(status.as_u16());
    call.duration_ms = Some(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
    // A `404` may be another organization's id or none at all: it is not named.
    if status != axum::http::StatusCode::NOT_FOUND {
        call.workspace_id = workspace(params);
    }
    let change = match entry.audit {
        Audit::Action(action) if status.is_success() => FLAG_CHANGES
            .iter()
            .find(|(a, _)| *a == action)
            .map(|(_, change)| *change),
        _ => None,
    };
    if let Some(change) = change {
        let mut changed = events.event("flag.changed", &sender);
        changed.route = Some(entry.path.to_owned());
        changed.props.insert("change".to_owned(), change.to_owned());
        events.record(changed);
    }
    events.record(call);
    response
}
