// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Mounting handlers by route entry. [`ApiRouter::mount`] takes an entry of the table and nothing else, so a
//! handler cannot be mounted without one, and [`ApiRouter::finish`] refuses a table with an entry left
//! unmounted.
//!
//! **Actions.** The router cannot match `/{resource}/{id}:{verb}` (it refuses a literal after a parameter in one
//! segment), so the one helper here, [`split_action`], splits each request's last segment at its last `:` once,
//! before routing, and hands the router `.../{id}/-/{verb}`; every action, on an object, a collection or the
//! organization root, is mounted at that form of its entry's path. So a request with a suffix never reaches the
//! resource's own methods, an unknown action is `404 not_found`, a known one with another method is `405`, and
//! the action's handler sees its path parameters without the suffix. A request that names a `-` segment itself
//! is `404`: the inner form is not a second spelling of an action.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::{DefaultBodyLimit, Request};
use axum::handler::Handler;
use axum::http::uri::PathAndQuery;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodFilter, MethodRouter, Route, on};
use jiff::civil::Date;
use jiff::tz::TimeZone;
use krishiv_platform_types::events::EventDef;
use krishiv_platform_types::{AUDIT_ACTIONS, ApiError, AuditAction};
use serde::Serialize;

use crate::access::{AccessCheck, Gate, gate, stage};
use crate::denials::Denials;
use crate::emit::{self, BeaconBatch, Events, PRODUCT_EVENTS, Sender};
use crate::extract::ApiJson;
use crate::idempotency::{Idempotency, idempotency};
use crate::internal::{Check, InternalAuth, check};
use crate::limits::{Limits, limit};
use crate::openapi::{Answer, Doc, schema};
use crate::respond::{
    BODY_LIMIT, FrameConfig, Framed, HttpError, KnownSegments, ProtocolErrors, ProtocolRoot,
    RouteSlot, frame, frame_protocols, mark_protocol,
};
use crate::route::{
    Audit, Credential, Listener, Method, PathShape, RouteEntry, RouteTable, Stability,
};

/// `Krishiv-Stability`: `preview` on every answer of a preview route (`api.md` section 4 rule 5).
pub const STABILITY: HeaderName = HeaderName::from_static("krishiv-stability");

/// `GET /api/v1/version`: the API's version, the platform's, and the deprecated operations.
pub static VERSION: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/version",
    Credential::Public,
    Audit::ReadNotRecorded,
)
.cost(1, 0)
.doc(Doc {
    operation_id: "get_version",
    summary: "The API's version, the platform's release, and the deprecated operations.",
    request: None,
    answers: &[Answer::json(200, "The versions.", schema::<VersionInfo>)],
});

/// `GET /api/v1/audit/actions`: the registry of audit actions. One document, not a paged list: the console's
/// filter and the docs take it whole.
pub static AUDIT_ACTION_LIST: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/audit/actions",
    Credential::Public,
    Audit::ReadNotRecorded,
)
.phase(1)
.cost(1, 0)
.doc(Doc {
    operation_id: "list_audit_actions",
    summary: "The registered audit actions.",
    request: None,
    answers: &[Answer::json(
        200,
        "The registered actions, in order of the name. A route registers its action when its fields are listed; \
         until then a record may name an action this list does not have.",
        schema::<AuditActions>,
    )],
});

/// The frame's own entries, which every public table includes: [`VERSION`], [`AUDIT_ACTION_LIST`], the operations
/// resource ([`crate::operation_routes::operation_entries`], mounted by [`crate::operation_routes::mount_operations`]),
/// the workspace's home ([`crate::home::home_entries`], mounted by [`crate::home::mount_home`]), its setup page
/// ([`crate::onboarding::onboarding_entries`], mounted by [`crate::onboarding::mount_onboarding`]), the workspace's
/// health ([`crate::health::health_entries`], mounted by [`crate::health::mount_health`]) and the workspace's
/// usage ([`crate::usage::usage_entries`], mounted by [`crate::usage::mount_usage`]; `platformd` serve mounts it
/// with the role check answering its admin question) and the caller's request limits
/// ([`crate::limits::limits_entries`], mounted by [`crate::limits::mount_limits`]).
/// The public document of the whole platform is generated from the table `platformd` assembles; until it
/// assembles one, from these.
#[must_use]
pub fn frame_entries() -> Vec<&'static RouteEntry> {
    let mut entries = vec![&VERSION, &AUDIT_ACTION_LIST];
    entries.extend(crate::operation_routes::operation_entries());
    entries.extend(crate::home::home_entries());
    entries.extend(crate::onboarding::onboarding_entries());
    entries.extend(crate::health::health_entries());
    entries.extend(crate::usage::usage_entries());
    entries.extend(crate::limits::limits_entries());
    entries.push(&PRODUCT_EVENTS);
    entries
}

/// Why a router could not be built.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MountError {
    /// The entry is not one of the table's.
    #[error("{0} {1} is not an entry of the route table")]
    NotInTable(Method, &'static str),
    /// The entry is on another listener.
    #[error("{0} {1} is not on this listener")]
    OtherListener(Method, &'static str),
    /// The entry was mounted already.
    #[error("{0} {1} is mounted twice")]
    Twice(Method, &'static str),
    /// Entries of the table have no handler.
    #[error("entries without a handler: {0:?}")]
    Unmounted(Vec<String>),
    /// An internal listener's router was made without the proof of its callers ([`ApiRouter::internal`]).
    #[error("{0} {1} is internal: its router needs the proof of its callers")]
    NoCallerCheck(Method, &'static str),
    /// A route that needs a grant was mounted on a router without an access check ([`ApiRouter::access`]).
    #[error("{0} {1} needs a grant: its router needs the access check")]
    NoAccessCheck(Method, &'static str),
    /// [`ApiRouter::idempotency`] was called after a `POST` was mounted.
    #[error("the idempotency keys were set after a `POST` was mounted: set them before the mounts")]
    KeysAfterMount,
    /// [`ApiRouter::limits`] was called after an entry was mounted.
    #[error("the request limits were set after an entry was mounted: set them before the mounts")]
    LimitsAfterMount,
    /// A public or ops router was given the proof of internal callers.
    #[error("the {0:?} listener has no internal callers")]
    NotInternal(Listener),
    /// A protocol root is not literal path segments (`/name`, `/a/b`), overlaps another protocol root, or overlaps an
    /// entry of the listener.
    #[error("{0} cannot be a protocol root of this listener")]
    ProtocolRoot(&'static str),
}

/// A protocol's own router for [`ApiRouter::protocol`]: its root, its routes (below the root, which the listener
/// adds), how it writes the frame's errors, and its own request deadline and body limit.
pub struct Protocol {
    root: &'static str,
    router: Router,
    errors: ProtocolErrors,
    deadline: Option<Duration>,
    body_limit: usize,
}

impl Protocol {
    /// `router`'s routes under `root` (one segment, `/name`), its frame errors written by `errors`; the frame's
    /// deadline and the API's body limit until [`Protocol::deadline`] and [`Protocol::body_limit`] set its own.
    #[must_use]
    pub fn new(root: &'static str, router: Router, errors: ProtocolErrors) -> Self {
        Self {
            root,
            router,
            errors,
            deadline: None,
            body_limit: BODY_LIMIT,
        }
    }

    /// The root's own request deadline, in place of the frame's: for a protocol whose operations carry their own
    /// time limits (an Iceberg commit), which must end before the frame cuts the request off.
    #[must_use]
    pub const fn deadline(mut self, deadline: Duration) -> Self {
        self.deadline = Some(deadline);
        self
    }

    /// The root's own request body limit, in bytes, in place of the API's.
    #[must_use]
    pub const fn body_limit(mut self, bytes: usize) -> Self {
        self.body_limit = bytes;
        self
    }
}

impl fmt::Debug for Protocol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Protocol")
            .field("root", &self.root)
            .field("deadline", &self.deadline)
            .field("body_limit", &self.body_limit)
            .finish_non_exhaustive()
    }
}

/// A layer put around the routes inside the frame: the authentication layer of [`ApiRouter::authenticate`].
struct Wrap(Box<dyn FnOnce(Router) -> Router + Send>);

impl fmt::Debug for Wrap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Wrap")
    }
}

/// Builds the router of one listener from a route table.
#[derive(Debug)]
pub struct ApiRouter<S> {
    table: RouteTable,
    listener: Listener,
    /// The routes by the path the router sees (an action's in its `/-/{verb}` form).
    routes: BTreeMap<String, MethodRouter<S>>,
    /// The public template of each action route, by the path the router sees (`/x/-/{verb}` -> `/x:{verb}`).
    public_paths: BTreeMap<String, &'static str>,
    mounted: Vec<&'static RouteEntry>,
    idempotency: Option<Idempotency>,
    authenticate: Option<Wrap>,
    /// The proof of an internal listener's callers; every internal entry is checked with it.
    internal: Option<Arc<dyn InternalAuth>>,
    /// The decision in front of every `Needs` entry (the access module's checker).
    access: Option<Arc<dyn AccessCheck>>,
    /// The audit records of refused calls ([`ApiRouter::denials`]).
    denials: Option<Denials>,
    /// [`ApiRouter::idempotency`] was called after a `POST` was mounted (that `POST` would have no keys).
    keys_after_mount: bool,
    /// The request points of the callers ([`ApiRouter::limits`]).
    limits: Option<Limits>,
    /// [`ApiRouter::limits`] was called after an entry was mounted (that entry would not be limited).
    limits_after_mount: bool,
    /// The protocol routers inside the frame, by root ([`ApiRouter::protocol`]).
    protocols: Vec<Protocol>,
    /// The product events of the public entries ([`ApiRouter::events`]).
    events: Option<Arc<Events>>,
}

impl<S: Clone + Send + Sync + 'static> ApiRouter<S> {
    /// A router for the entries of `table` on `listener`.
    #[must_use]
    pub fn new(table: RouteTable, listener: Listener) -> Self {
        Self {
            table,
            listener,
            routes: BTreeMap::new(),
            public_paths: BTreeMap::new(),
            mounted: Vec::new(),
            idempotency: None,
            authenticate: None,
            internal: None,
            access: None,
            denials: None,
            keys_after_mount: false,
            limits: None,
            limits_after_mount: false,
            protocols: Vec::new(),
            events: None,
        }
    }

    /// The access check every [`crate::Credential::Needs`] entry mounted after this call runs before its handler
    /// ([`crate::access`]). Without it such an entry cannot be mounted ([`MountError::NoAccessCheck`]).
    #[must_use]
    pub fn access(mut self, check: Arc<dyn AccessCheck>) -> Self {
        self.access = Some(check);
        self
    }

    /// Records every refused call of an entry mounted after this one ([`crate::denials`]). Without it a refusal
    /// leaves no audit record (a listener with no store).
    #[must_use]
    pub fn denials(mut self, denials: Denials) -> Self {
        self.denials = Some(denials);
        self
    }

    /// A router for the entries of `table` on an internal listener, whose callers `auth` proves. Every entry
    /// mounted gets the caller check of [`crate::internal`] in front of its handler: the handler runs only for a
    /// caller of one of the entry's kinds naming its own object, and reads it as
    /// `Extension<`[`crate::internal::InternalCaller`]`>`.
    ///
    /// # Errors
    /// [`MountError::NotInternal`] for the public or the ops listener.
    pub fn internal(
        table: RouteTable,
        listener: Listener,
        auth: Arc<dyn InternalAuth>,
    ) -> Result<Self, MountError> {
        if !matches!(
            listener,
            Listener::ProgramInternal | Listener::ComputeInternal
        ) {
            return Err(MountError::NotInternal(listener));
        }
        let mut router = Self::new(table, listener);
        router.internal = Some(auth);
        Ok(router)
    }

    /// The authentication layer (ID0-1, ID1-x): it runs inside the frame, so it sees the request's
    /// [`krishiv_platform_types::SupportId`] and its own answer (a `401`) gets the error shape and
    /// `X-Request-Id`, and ahead of [`split_action`] and the idempotency middleware, which read the
    /// [`crate::Caller`] it inserts. One layer; a second call replaces the first.
    #[must_use]
    pub fn authenticate<L>(mut self, layer: L) -> Self
    where
        L: tower::Layer<Route> + Clone + Send + Sync + 'static,
        L::Service: tower::Service<Request> + Clone + Send + Sync + 'static,
        <L::Service as tower::Service<Request>>::Response: IntoResponse + 'static,
        <L::Service as tower::Service<Request>>::Error: Into<Infallible> + 'static,
        <L::Service as tower::Service<Request>>::Future: Send + 'static,
    {
        self.authenticate = Some(Wrap(Box::new(move |router: Router| router.layer(layer))));
        self
    }

    /// A protocol's own router under its root (the Iceberg REST catalog under `/iceberg`), inside the frame: its
    /// requests get the support id, `X-Request-Id`, the deadline, the body limit and the authentication layer as
    /// the table's do (the deadline and the body limit the protocol's own when it set them), but not the table's
    /// routing, access check or idempotency (they are not entries), and not the API's error shape: the router's
    /// answers keep their body, and the protocol's [`ProtocolErrors`] writes an error the frame makes for one of
    /// its requests ([`crate::respond`]). A cookie is dropped before the authentication layer reads it, so the root
    /// takes a bearer credential only. The router is nested under the root here, so none of its routes can sit
    /// outside it.
    ///
    /// # Errors
    /// [`MountError::ProtocolRoot`] when the root is not one or more literal segments (`/name`, `/a/b`), holds or
    /// lies under another protocol root, or holds or lies under an entry of this listener (an entry's `{...}`
    /// segment matching any segment).
    pub fn protocol(mut self, protocol: Protocol) -> Result<Self, MountError> {
        let root = protocol.root;
        // One or more literal segments: `/iceberg` on the public listener, `/internal/compute/v1/iceberg` on the
        // compute-internal one (J6-E4).
        let segment = root.strip_prefix('/').is_some_and(|names| {
            names
                .split('/')
                .all(|name| !name.is_empty() && !name.contains([':', '{', '}']))
        });
        // A root clashes with another root that holds it or that it holds, and with an entry of the listener whose
        // path it holds or that holds it, segment by segment, an entry's `{...}` segment matching any segment (so
        // `/api/v1/w/main` clashes with `/api/v1/w/{ws}/...`). The frame picks a request's root by its prefix, so
        // two nested roots would give one root's requests the other's deadline and error body.
        let clash = self
            .protocols
            .iter()
            .any(|p| nested(p.root, root, |a, b| a == b))
            || self.table.on(self.listener).any(|e| {
                nested(e.path, root, |entry, segment| {
                    entry == segment || entry.contains('{')
                })
            });
        if !segment || clash {
            return Err(MountError::ProtocolRoot(root));
        }
        self.protocols.push(protocol);
        Ok(self)
    }

    /// Reserves and commits `Idempotency-Key` on every `POST` with a [`crate::Caller`] mounted after this call,
    /// through `keys` ([`crate::idempotency`]), **inside** the entry's access check: a request is decided before
    /// its key is reserved or replayed, so a caller who lost the grant gets the refusal, not the stored answer.
    /// Call it before the mounts, as [`ApiRouter::access`]; after a `POST` was mounted, [`ApiRouter::finish`]
    /// refuses the router ([`MountError::KeysAfterMount`]). Without it the header is ignored (a listener with no
    /// store).
    #[must_use]
    pub fn idempotency(mut self, keys: Idempotency) -> Self {
        if self.mounted.iter().any(|e| e.method == Method::Post) {
            self.keys_after_mount = true;
        }
        self.idempotency = Some(keys);
        self
    }

    /// Takes the request points of every public entry with a [`crate::Caller`] mounted after this call from the
    /// caller's budget ([`crate::limits`]), **outside** the access check and the `Idempotency-Key`. Call it before the
    /// mounts; after one, [`ApiRouter::finish`] refuses the router ([`MountError::LimitsAfterMount`]). Without it no
    /// request is limited.
    #[must_use]
    pub fn limits(mut self, limits: Limits) -> Self {
        self.limits_after_mount |= !self.mounted.is_empty();
        self.limits = Some(limits);
        self
    }

    /// The limits set by [`ApiRouter::limits`].
    pub(crate) const fn request_limits(&self) -> Option<&Limits> {
        self.limits.as_ref()
    }

    /// Records the product events of every public entry mounted after this call ([`crate::emit`]).
    #[must_use]
    pub fn events(mut self, events: Option<Arc<Events>>) -> Self {
        self.events = events;
        self
    }

    /// Mounts [`PRODUCT_EVENTS`]; call [`ApiRouter::events`] first.
    ///
    /// # Errors
    /// What [`ApiRouter::mount`] refuses.
    pub fn mount_product_events(self) -> Result<Self, MountError> {
        self.mount_product_events_with(Vec::new())
    }

    /// [`ApiRouter::mount_product_events`], where the browser may also send the events `plugins`.
    ///
    /// # Errors
    /// As [`ApiRouter::mount_product_events`].
    pub fn mount_product_events_with(
        self,
        plugins: Vec<&'static EventDef>,
    ) -> Result<Self, MountError> {
        let plugins: Arc<[&'static EventDef]> = plugins.into();
        let events = self.events.clone();
        self.mount(
            &PRODUCT_EVENTS,
            move |extensions: axum::http::Extensions, ApiJson(batch): ApiJson<BeaconBatch>| {
                emit::take(
                    events.clone(),
                    Arc::clone(&plugins),
                    Sender::of(&extensions),
                    batch,
                )
            },
        )
    }

    /// Mounts `handler` for `entry`.
    ///
    /// # Errors
    /// [`MountError`] when the entry is not the table's, is on another listener, or is mounted already, and
    /// [`MountError::NoCallerCheck`] for an internal entry on a router made without [`ApiRouter::internal`];
    /// [`MountError::NoAccessCheck`] for a `Needs` entry on a router without [`ApiRouter::access`].
    pub fn mount<H, T>(mut self, entry: &'static RouteEntry, handler: H) -> Result<Self, MountError>
    where
        H: Handler<T, S>,
        T: 'static,
    {
        if !self.table.contains(entry) {
            return Err(MountError::NotInTable(entry.method, entry.path));
        }
        if entry.listener != self.listener {
            return Err(MountError::OtherListener(entry.method, entry.path));
        }
        if self.mounted.iter().any(|m| std::ptr::eq(*m, entry)) {
            return Err(MountError::Twice(entry.method, entry.path));
        }
        self.mounted.push(entry);
        let filter = method_filter(entry.method);
        let path = routed_path(entry);
        if path != entry.path {
            self.public_paths.insert(path.clone(), entry.path);
        }
        // The entry's own layers, on its method alone: its body limit, and the preview mark.
        let mut single = on(filter, handler).layer(DefaultBodyLimit::max(entry.body_limit));
        if entry.stability == Stability::Preview {
            single = single.layer(axum::middleware::map_response(mark_preview));
        }
        // The key's reservation is inside the access check (layered first, so it runs after the decision).
        if entry.method == Method::Post
            && let Some(keys) = &self.idempotency
        {
            single = single.route_layer(axum::middleware::from_fn_with_state(
                (keys.clone(), entry.body_limit),
                idempotency,
            ));
        }
        if matches!(entry.credential, Credential::Needs { .. }) {
            let Some(access) = &self.access else {
                return Err(MountError::NoAccessCheck(entry.method, entry.path));
            };
            // A route layer: only a request for a mounted method is decided, so another method keeps its `405`.
            single = single.route_layer(axum::middleware::from_fn_with_state(
                Gate {
                    entry,
                    check: Arc::clone(access),
                    denials: self.denials.clone(),
                },
                gate,
            ));
        }
        // Outside the access check: a restricted session is refused (or seen as none) before any decision.
        if entry.listener == Listener::Public {
            single = single.route_layer(axum::middleware::from_fn_with_state(
                (entry, self.denials.clone()),
                stage,
            ));
            // Outside every decision: a refused call reads nothing but its budget, and keeps its key.
            if let Some(limits) = &self.limits
                && entry.request_points > 0
            {
                single = single.route_layer(axum::middleware::from_fn_with_state(
                    (entry, limits.clone()),
                    limit,
                ));
            }
        }
        if matches!(
            entry.listener,
            Listener::ProgramInternal | Listener::ComputeInternal
        ) {
            let Some(auth) = &self.internal else {
                return Err(MountError::NoCallerCheck(entry.method, entry.path));
            };
            single = single.route_layer(axum::middleware::from_fn_with_state(
                Check {
                    entry,
                    auth: Arc::clone(auth),
                },
                check,
            ));
        }
        // Outside every check, so a refused call of a signed-in caller is counted; the events route is not.
        if entry.listener == Listener::Public
            && !std::ptr::eq(entry, &PRODUCT_EVENTS)
            && let Some(events) = &self.events
        {
            single = single.route_layer(axum::middleware::from_fn_with_state(
                (entry, Arc::clone(events)),
                emit::observe,
            ));
        }
        // Outermost, so a refusal of the checks above says it too.
        let deprecation = deprecation_headers(entry);
        if !deprecation.is_empty() {
            single = single.route_layer(axum::middleware::map_response(
                move |mut response: Response| {
                    response.headers_mut().extend(deprecation.clone());
                    std::future::ready(response)
                },
            ));
        }
        let methods = match self.routes.remove(&path) {
            Some(methods) => methods.merge(single),
            None => single,
        };
        self.routes.insert(path, methods);
        Ok(self)
    }

    /// Mounts [`VERSION`], which lists the table's deprecated operations.
    ///
    /// # Errors
    /// As [`ApiRouter::mount`].
    pub fn mount_version(self) -> Result<Self, MountError> {
        let info = Arc::new(VersionInfo::of(&self.table));
        self.mount(&VERSION, move || {
            let info = Arc::clone(&info);
            async move { ApiJson(info.as_ref().clone()) }
        })
    }

    /// Mounts [`AUDIT_ACTION_LIST`].
    ///
    /// # Errors
    /// As [`ApiRouter::mount`].
    pub fn mount_audit_actions(self) -> Result<Self, MountError> {
        self.mount_audit_actions_with(&[])
    }

    /// [`ApiRouter::mount_audit_actions`], with the actions `plugins` among the platform's, in order of the name.
    ///
    /// # Errors
    /// As [`ApiRouter::mount`].
    pub fn mount_audit_actions_with(self, plugins: &[AuditAction]) -> Result<Self, MountError> {
        let mut all = [AUDIT_ACTIONS, plugins].concat();
        all.sort_by_key(|entry| entry.action);
        let all: Arc<[AuditAction]> = all.into();
        self.mount(&AUDIT_ACTION_LIST, move || async move {
            ApiJson(AuditActions::of(&all))
        })
    }

    /// The service of the listener: the frame of every answer outermost, then the authentication layer if one
    /// is set, then the protocol routers ([`ApiRouter::protocol`]) or else [`split_action`], then the routes with
    /// `state` (each entry's request points, its access check, then a `POST`'s idempotency middleware), the body
    /// limit and the fallback `404`.
    ///
    /// # Errors
    /// [`MountError::Unmounted`] when an entry of this listener has no handler; [`MountError::KeysAfterMount`];
    /// [`MountError::LimitsAfterMount`].
    pub fn finish(self, state: S, mut config: FrameConfig) -> Result<Router, MountError> {
        let unmounted: Vec<String> = self
            .table
            .on(self.listener)
            .filter(|e| !self.mounted.iter().any(|m| std::ptr::eq(*m, *e)))
            .map(|e| format!("{} {}", e.method, e.path))
            .collect();
        if !unmounted.is_empty() {
            return Err(MountError::Unmounted(unmounted));
        }
        if self.keys_after_mount {
            return Err(MountError::KeysAfterMount);
        }
        if self.limits_after_mount {
            return Err(MountError::LimitsAfterMount);
        }
        // An unmatched request's logged route keeps only this router's own first segments and scopes.
        config.known_segments = KnownSegments::from_paths(
            self.routes
                .keys()
                .map(String::as_str)
                .chain(self.protocols.iter().map(|p| p.root)),
        );
        config.cross_site_forms = self
            .mounted
            .iter()
            .filter(|entry| entry.cross_site_form)
            .map(|entry| entry.path)
            .collect();
        let mut routes = Router::new();
        for (path, methods) in self.routes {
            // The mark is checked both ways: an inner form answers only a request `split_action` rewrote, so a
            // client never reaches one whatever its raw segments, and every other route refuses a rewritten one,
            // so `.../schemas:tables` never reaches `.../schemas/{schema}/tables` with the schema `-`. `layer`
            // also covers the `405` fallback.
            let methods = if path.contains("/-/") {
                methods.layer(axum::middleware::from_fn(require_split))
            } else {
                methods.layer(axum::middleware::from_fn(refuse_split))
            };
            routes = routes.route(&path, methods);
        }
        let routes = routes
            .fallback(not_found)
            .layer(axum::middleware::from_fn_with_state(
                Arc::new(self.public_paths),
                record_route,
            ))
            .layer(DefaultBodyLimit::max(BODY_LIMIT))
            .with_state(state);
        let split = tower::ServiceBuilder::new()
            .map_request(split_action)
            .service(routes);
        let mut inner = Router::new();
        // A route with its own error body or deadline is a root of one path.
        let mut roots: Vec<ProtocolRoot> = self
            .mounted
            .iter()
            .filter(|entry| entry.errors.is_some() || entry.deadline.is_some())
            .map(|entry| ProtocolRoot {
                root: entry.path,
                errors: entry.errors.map(|own| own.write),
                deadline: entry.deadline,
            })
            .collect();
        for protocol in self.protocols {
            // A path under the root that the protocol router does not route falls through to the fallback's
            // `404`, which the frame writes in the protocol's body. A routed request tells the frame its template
            // (`route_layer` runs after the match, so `MatchedPath` holds the root and the protocol's template).
            let router = if protocol.router.has_routes() {
                protocol
                    .router
                    .route_layer(axum::middleware::from_fn(record_protocol_route))
            } else {
                protocol.router
            };
            inner = inner.merge(
                Router::new().nest(
                    protocol.root,
                    router
                        .layer(DefaultBodyLimit::max(protocol.body_limit))
                        .layer(axum::middleware::map_response(mark_protocol)),
                ),
            );
            roots.push(ProtocolRoot {
                root: protocol.root,
                errors: Some(protocol.errors),
                deadline: protocol.deadline,
            });
        }
        // Inside authentication, so it sees the `Caller` that layer inserts (for the frame's kept mark).
        let inner = inner
            .fallback_service(split)
            .layer(axum::middleware::from_fn(
                krishiv_platform_http::trace::note_caller,
            ));
        let inner = match self.authenticate {
            Some(Wrap(wrap)) => wrap(inner),
            None => inner,
        };
        if roots.is_empty() {
            return Ok(inner.layer(axum::middleware::from_fn_with_state(config, frame)));
        }
        let framed = Framed {
            config,
            protocols: roots.into(),
        };
        Ok(inner.layer(axum::middleware::from_fn_with_state(
            framed,
            frame_protocols,
        )))
    }
}

/// A router of another protocol with absolute paths (the MCP endpoint's), in a frame of its own: it is merged beside
/// the API's router, so a path it does not route stays that router's. `roots` are the literal path prefixes whose
/// errors are written by `errors`, each with its request deadline (`None`: the frame's).
pub fn protocol_app(
    router: Router,
    roots: &[(&'static str, Option<Duration>)],
    errors: ProtocolErrors,
    config: FrameConfig,
) -> Router {
    let protocols: Vec<ProtocolRoot> = roots
        .iter()
        .map(|&(root, deadline)| ProtocolRoot {
            root,
            errors: Some(errors),
            deadline,
        })
        .collect();
    router
        .route_layer(axum::middleware::from_fn(record_protocol_route))
        .layer(axum::middleware::map_response(mark_protocol))
        .layer(axum::middleware::from_fn_with_state(
            Framed {
                config,
                protocols: protocols.into(),
            },
            frame_protocols,
        ))
}

/// A layer of the router (inside the frame): tells the request's [`RouteSlot`] which route template matched, in
/// the table's public form (`/x:{verb}`, not the router's `/x/-/{verb}`), so an error line names a route the
/// table and the docs list. Never the path, which carries ids.
async fn record_route(
    axum::extract::State(public): axum::extract::State<Arc<BTreeMap<String, &'static str>>>,
    request: Request,
    next: axum::middleware::Next,
) -> Response {
    if let (Some(slot), Some(matched)) = (
        request.extensions().get::<RouteSlot>(),
        request.extensions().get::<axum::extract::MatchedPath>(),
    ) {
        let routed = matched.as_str();
        slot.set(public.get(routed).copied().unwrap_or(routed));
    }
    next.run(request).await
}

/// [`record_route`] for a protocol router's route (the Iceberg REST catalog's): its template under the root, as
/// axum matched it, so its answers are not counted as `unmatched`. Never the path, which carries names.
async fn record_protocol_route(request: Request, next: axum::middleware::Next) -> Response {
    if let (Some(slot), Some(matched)) = (
        request.extensions().get::<RouteSlot>(),
        request.extensions().get::<axum::extract::MatchedPath>(),
    ) {
        slot.set(matched.as_str());
    }
    next.run(request).await
}

/// Marks a preview route's answer.
async fn mark_preview(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(STABILITY, HeaderValue::from_static("preview"));
    response
}

/// The `Deprecation` (RFC 9745) and `Sunset` (RFC 8594) headers of a deprecated entry; empty for any other.
/// The sunset is the last second of its day, UTC. The route table has already refused a day that is no date.
fn deprecation_headers(entry: &RouteEntry) -> HeaderMap {
    let at = |day: &str, hour, minute, second| {
        day.parse::<Date>()
            .ok()?
            .at(hour, minute, second, 0)
            .to_zoned(TimeZone::UTC)
            .ok()
    };
    let mut headers = HeaderMap::new();
    if let Some(on) = entry.deprecated_on.and_then(|day| at(day, 0, 0, 0))
        && let Ok(value) = HeaderValue::try_from(format!("@{}", on.timestamp().as_second()))
    {
        headers.insert("deprecation", value);
    }
    if let Some(sunset) = entry.sunset_at.and_then(|day| at(day, 23, 59, 59))
        && let Ok(value) =
            HeaderValue::try_from(sunset.strftime("%a, %d %b %Y %H:%M:%S GMT").to_string())
    {
        headers.insert("sunset", value);
    }
    headers
}

/// The path the router sees for an entry: an action's `{prefix}:{verb}` becomes `{prefix}/-/{verb}`.
fn routed_path(entry: &RouteEntry) -> String {
    match entry.shape() {
        PathShape::Plain => entry.path.to_owned(),
        PathShape::ObjectAction { base, verb } => format!("{base}/-/{verb}"),
        PathShape::LiteralAction { verb } => {
            let prefix = &entry.path[..entry.path.len() - verb.len() - 1];
            format!("{prefix}/-/{verb}")
        }
    }
}

/// Whether one of the paths `a` and `b` lies under the other (or they are the same), comparing their segments with
/// `same(segment of a, segment of b)` over the shorter one's length.
fn nested(a: &str, b: &str, same: impl Fn(&str, &str) -> bool) -> bool {
    let (a, b) = (a.trim_start_matches('/'), b.trim_start_matches('/'));
    a.split('/').zip(b.split('/')).all(|(x, y)| same(x, y))
}

/// The one place a request's `:verb` is split off: the last segment at its last `:`, to `.../-/{verb}`, on the
/// raw path before percent-decoding (so an encoded `%3A` is never a separator). It marks the request it
/// rewrote: only a marked request reaches an inner form, and a marked one reaches nothing else. An empty verb
/// or an empty name before the `:`, and any segment that decodes to `.` or `..` (a dot segment, which no
/// client can send as a name), go to [`REFUSED_PATH`], which no route takes.
#[must_use]
pub fn split_action(mut request: Request) -> Request {
    let uri = request.uri();
    let path = uri.path();
    let last_name = path
        .rsplit('/')
        .next()
        .and_then(|last| last.rsplit_once(':'))
        .map(|(name, _)| name);
    if path.split('/').chain(last_name).any(is_dot_segment) {
        *request.uri_mut() = Uri::from_static(REFUSED_PATH);
        return request;
    }
    let last = path.rsplit('/').next().unwrap_or_default();
    let target = match last.rfind(':') {
        None => None,
        Some(colon) if colon == 0 || colon + 1 == last.len() => Some(REFUSED_PATH.to_owned()),
        Some(colon) => {
            let cut = path.len() - last.len() + colon;
            Some(format!("{}/-/{}", &path[..cut], &path[cut + 1..]))
        }
    };
    let Some(mut target) = target else {
        return request;
    };
    if let Some(query) = uri.query() {
        target.push('?');
        target.push_str(query);
    }
    let mut parts = uri.clone().into_parts();
    parts.path_and_query = PathAndQuery::try_from(target)
        .ok()
        .or_else(|| Some(PathAndQuery::from_static(REFUSED_PATH)));
    *request.uri_mut() = Uri::from_parts(parts).unwrap_or_else(|_| Uri::from_static(REFUSED_PATH));
    request.extensions_mut().insert(Split);
    request
}

/// The mark [`split_action`] leaves on a request it rewrote to an inner form.
#[derive(Debug, Clone, Copy)]
struct Split;

/// An inner-form route's guard: a request without the [`Split`] mark (a client naming `.../-/{verb}` itself)
/// is `404 not_found`.
async fn require_split(request: Request, next: axum::middleware::Next) -> Response {
    if request.extensions().get::<Split>().is_some() {
        next.run(request).await
    } else {
        not_found().await
    }
}

/// An ordinary route's guard: a request with the [`Split`] mark (a suffix whose inner form happens to be an
/// ordinary path) is `404 not_found`.
async fn refuse_split(request: Request, next: axum::middleware::Next) -> Response {
    if request.extensions().get::<Split>().is_some() {
        not_found().await
    } else {
        next.run(request).await
    }
}

/// Whether a raw segment is `.` or `..`, written plainly or with `%2E` in any case.
fn is_dot_segment(raw: &str) -> bool {
    let decoded = raw.to_ascii_lowercase().replace("%2e", ".");
    decoded == "." || decoded == ".."
}

/// A path no route takes: a request [`split_action`] refuses goes here and answers `404`.
pub const REFUSED_PATH: &str = "/-";

async fn not_found() -> Response {
    HttpError(ApiError::not_found()).into_response()
}

fn method_filter(method: Method) -> MethodFilter {
    match method {
        Method::Get => MethodFilter::GET,
        Method::Post => MethodFilter::POST,
        Method::Patch => MethodFilter::PATCH,
        Method::Put => MethodFilter::PUT,
        Method::Delete => MethodFilter::DELETE,
    }
}

/// The body of `GET /api/v1/audit/actions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct AuditActions {
    /// The actions, in order of the name.
    pub actions: Vec<AuditActionInfo>,
}

/// An audit action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct AuditActionInfo {
    /// The name a record holds, `<resource>.<verb>`.
    pub action: &'static str,
    /// The resource.
    pub resource: &'static str,
    /// The verb.
    pub verb: &'static str,
    /// The ids of the operations that make it.
    pub operations: &'static [&'static str],
    /// Whether it is an audited read.
    pub audited_read: bool,
    /// The fields its `changes` may hold.
    pub changes: Vec<AuditFieldInfo>,
}

/// A field of an audit action's `changes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct AuditFieldInfo {
    /// The field's name.
    pub name: &'static str,
    /// Whether it is a secret: the record says it changed, never from what to what.
    pub secret: bool,
}

impl AuditActions {
    fn of(registry: &[AuditAction]) -> Self {
        let actions = registry
            .iter()
            .map(|entry| AuditActionInfo {
                action: entry.action,
                resource: entry.resource(),
                verb: entry.verb(),
                operations: entry.operations,
                audited_read: entry.audited_read,
                changes: entry
                    .changes
                    .iter()
                    .map(|field| AuditFieldInfo {
                        name: field.name,
                        secret: field.secret,
                    })
                    .collect(),
            })
            .collect();
        Self { actions }
    }
}

/// The body of `GET /api/v1/version`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct VersionInfo {
    /// The API's major version: `v1`.
    pub api: &'static str,
    /// The platform release.
    pub platform: &'static str,
    /// The deprecated operations, with their sunset dates.
    pub deprecated: Vec<Deprecated>,
}

/// A deprecated operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct Deprecated {
    /// The method.
    pub method: &'static str,
    /// The path.
    pub path: &'static str,
    /// The release that deprecated it.
    pub deprecated_since: &'static str,
    /// When it answers `410`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub sunset_at: Option<&'static str>,
    /// Whether it is a preview operation.
    pub preview: bool,
}

impl VersionInfo {
    fn of(table: &RouteTable) -> Self {
        Self {
            api: "v1",
            platform: env!("CARGO_PKG_VERSION"),
            deprecated: table
                .on(Listener::Public)
                .filter_map(|e| {
                    e.deprecated_since.map(|since| Deprecated {
                        method: e.method.as_str(),
                        path: e.path,
                        deprecated_since: since,
                        sunset_at: e.sunset_at,
                        preview: e.stability == Stability::Preview,
                    })
                })
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::extract::Request;

    use axum::http::{StatusCode, header};
    use axum::response::IntoResponse;
    use axum::routing::{get, post};
    use krishiv_platform_types::{ApiError, SupportId};
    use tower::ServiceExt as _;

    use super::{FrameConfig, REFUSED_PATH, Response, Router, protocol_app, split_action};

    fn plain(error: &ApiError, _support_id: SupportId) -> Response {
        (
            StatusCode::from_u16(error.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            "plain",
        )
            .into_response()
    }

    #[tokio::test]
    async fn a_merged_protocol_keeps_its_answers_and_leaves_other_paths_alone() {
        let refused = || async {
            (
                StatusCode::UNAUTHORIZED,
                [(header::WWW_AUTHENTICATE, "Bearer realm=\"x\"")],
                "no token",
            )
        };
        let app = Router::new()
            .route("/other", get(|| async { "other" }))
            .merge(protocol_app(
                Router::new().route("/w/{workspace}/mcp", post(refused)),
                &[("/w", None)],
                plain,
                FrameConfig::default(),
            ));
        let call = |method: &str, path: &str| {
            let request = Request::builder()
                .method(method)
                .uri(path)
                .body(Body::empty())
                .unwrap_or_default();
            app.clone().oneshot(request)
        };
        let Ok(answer) = call("POST", "/w/default/mcp").await;
        assert_eq!(answer.status(), StatusCode::UNAUTHORIZED);
        assert!(answer.headers().contains_key(header::WWW_AUTHENTICATE));
        let Ok(answer) = call("GET", "/other").await;
        assert_eq!(answer.status(), StatusCode::OK);
        let Ok(answer) = call("GET", "/w/default/files").await;
        assert_eq!(answer.status(), StatusCode::NOT_FOUND);
    }

    fn routed(path: &str) -> String {
        let request = Request::builder()
            .uri(path)
            .body(Body::empty())
            .unwrap_or_default();
        split_action(request).uri().to_string()
    }

    #[test]
    fn the_split_is_on_the_raw_path_and_leaves_a_dash_alone() {
        // : an encoded `:` is never a separator.
        assert_eq!(
            routed("/v/files/logs%2F10%3A00.json"),
            "/v/files/logs%2F10%3A00.json"
        );
        assert_eq!(
            routed("/v/files/logs%2F10%3A00.json:versions?x=1"),
            "/v/files/logs%2F10%3A00.json/-/versions?x=1"
        );
        // A `-` needs no escape: the split leaves it alone (the inner-form guard refuses unmarked requests).
        assert_eq!(routed("/w/jobs/job_1/-/run"), "/w/jobs/job_1/-/run");
        assert_eq!(routed("/schemas/-/tables"), "/schemas/-/tables");
        assert_eq!(routed("/w/jobs/-/run:go"), "/w/jobs/-/run/-/go");
        assert_eq!(routed("/schemas/x:"), REFUSED_PATH);
        assert_eq!(routed("/schemas/:run"), REFUSED_PATH);
    }

    #[test]
    fn a_dot_segment_is_refused_however_written() {
        for dots in [".", "..", "%2E", "%2e", "%2E%2E", ".%2e", "%2E."] {
            assert_eq!(routed(&format!("/schemas/{dots}")), REFUSED_PATH, "{dots}");
            assert_eq!(
                routed(&format!("/schemas/{dots}/tables")),
                REFUSED_PATH,
                "{dots}"
            );
            assert_eq!(
                routed(&format!("/schemas/{dots}:verb")),
                REFUSED_PATH,
                "{dots}"
            );
        }
        // A volume file path is one encoded segment: only its whole value counts.
        assert_eq!(routed("/v/files/a%2F..%2Fb"), "/v/files/a%2F..%2Fb");
        assert_eq!(routed("/schemas/..x"), "/schemas/..x");
        assert_eq!(routed("/schemas/%2E%2E%2E"), "/schemas/%2E%2E%2E");
    }
}
