// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Every answer's frame: the support id made for each request, `X-Request-Id` on every answer, and one error
//! shape. A handler returns [`HttpError`]; the outermost middleware ([`frame`]) writes its body with the
//! request's support id, and turns any other error answer (the router's `404` and `405`, a body over the limit)
//! into the same shape, so no error leaves `platformd` in another one.
//!
//! **Protocol roots** (`krishiv_platform_api::ApiRouter::protocol`, the Iceberg REST catalog's `/iceberg`) are the one
//! exception to the shape: a protocol's clients read its own specification's error body. Their requests get the same support
//! id, `X-Request-Id`, deadline and authentication layer; their router's answers keep their body, and an error the frame
//! writes for one ([`ProtocolErrors`]) takes the protocol's body. A protocol root takes a bearer credential only: the frame
//! drops the request's `Cookie` header.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{FromRequestParts, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode, SupportId};
use tracing::Instrument;

use crate::trace::{
    self, CallerSlot, KEPT_ATTRIBUTE, KEPT_ERROR_BODY, KeptBudget, TraceContext, client_ids, kept,
};

/// `X-Request-Id`: the support id, on every answer.
pub const REQUEST_ID: HeaderName = HeaderName::from_static("x-request-id");

/// The header a cookie session's state-changing request carries beside a matching `Origin`. A
/// cross-site form cannot set it.
pub const CSRF_HEADER: HeaderName = HeaderName::from_static("x-krishiv-csrf");

/// No request is open longer than this, except an event stream.
pub const REQUEST_DEADLINE: Duration = Duration::from_secs(30);

/// When the request must be answered: [`frame`] ends it then, whatever its handler still does. A handler that does slow
/// work after its change is committed takes this and stops that work in time ([`AnswerBy::left`]), so an answer that
/// is given only once is not lost. A request without the frame has [`REQUEST_DEADLINE`] from now.
#[derive(Debug, Clone, Copy)]
pub struct AnswerBy(Instant);

impl AnswerBy {
    /// The time that is left when `room` is kept for the answer itself; zero when there is none.
    #[must_use]
    pub fn left(self, room: Duration) -> Duration {
        self.0
            .saturating_duration_since(Instant::now())
            .saturating_sub(room)
    }
}

impl<S: Send + Sync> FromRequestParts<S> for AnswerBy {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Ok(parts
            .extensions
            .get::<Self>()
            .copied()
            .unwrap_or_else(|| Self(Instant::now() + REQUEST_DEADLINE)))
    }
}

/// A body is at most this many bytes unless the route says otherwise.
pub const BODY_LIMIT: usize = 1 << 20;

/// An error as a handler returns it. Its body is written by [`frame`], which knows the support id.
#[derive(Debug, Clone, PartialEq)]
pub struct HttpError(pub ApiError);

impl From<ApiError> for HttpError {
    fn from(error: ApiError) -> Self {
        Self(error)
    }
}

impl IntoResponse for HttpError {
    fn into_response(self) -> Response {
        let status =
            StatusCode::from_u16(self.0.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let mut response = status.into_response();
        if let Some(seconds) = self.0.retry_after() {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(seconds));
        }
        response.extensions_mut().insert(Pending(self.0));
        response
    }
}

/// An error whose body [`frame`] has not written yet.
#[derive(Debug, Clone)]
struct Pending(ApiError);

/// The error `response` carries, for a layer inside [`frame`]; `None` for any other answer.
#[must_use]
pub fn answered_error(response: &Response) -> Option<&ApiError> {
    response.extensions().get::<Pending>().map(|p| &p.0)
}

/// What a caller sent as its own request id or trace context at a public root: kept, never
/// adopted, and only when well formed. In the request's extensions beside its [`SupportId`] and [`TraceContext`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClientIds {
    /// The caller's `X-Request-Id`: at most 128 characters of `[A-Za-z0-9._:-]`, else none.
    pub client_request_id: Option<String>,
    /// The trace id of the caller's `traceparent` (32 lower-case hexadecimal digits), when it parses.
    pub client_trace_id: Option<String>,
    /// The span id of the caller's `traceparent` (16 lower-case hexadecimal digits), when it parses.
    pub client_span_id: Option<String>,
}

/// One server-side failure, as the frame logs it: the request's support id (which the answer carries, so a
/// person's report finds this line), the code answered, and the cause the answer never shows.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct ErrorLine {
    /// The request's support id.
    pub support_id: String,
    /// The HTTP status answered.
    pub status: u16,
    /// The code answered.
    pub code: &'static str,
    /// What went wrong inside ([`ApiError::with_cause`]); empty when the answer had no cause beyond its status.
    pub cause: Cause,
    /// The request's method, set by the frame (a line another layer writes leaves it out); `other` for a method
    /// the route table does not know, since a client may send a token of any length.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    /// The route template that matched (`/v1/workspaces/{id}`, an action as `/v1/jobs/{id}:cancel`), never the
    /// path with its ids. When no route matched (a `404` from the fallback, and a refusal of the frame (origin,
    /// deadline) or of the authentication layer set with `authenticate`, which answer before routing) it is the
    /// request's path as [`unmatched_route`] writes it: every segment after `/api/v1/<scope>` a `*`, since a path
    /// may carry a setup code, an invitation code or a device user code. A `404` may carry a template: an inner
    /// `/-/` form a client sends itself is refused after the route is recorded. `None` only on a line of a layer
    /// outside the frame ([`finish`]), which knows no path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
    /// The caller's own `X-Request-Id`, when it passed [`crate::trace`]'s check (at most
    /// [`crate::trace::MAX_CLIENT_REQUEST_ID`] characters of a plain alphabet; else it is not kept); the support id is
    /// the line's `support_id`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

/// What the frame knows of a request when it logs the answer.
#[derive(Debug, Clone)]
struct RequestInfo {
    method: axum::http::Method,
    route: RouteSlot,
    /// The request's path, logged as [`unmatched_route`] writes it when no route matched (written only then).
    path: Option<axum::http::Uri>,
    /// The segments [`unmatched_route`] keeps.
    known: KnownSegments,
    request_id: Option<String>,
}

/// The longest route an unmatched request logs, in bytes; a longer one is cut and ends in `...`.
pub const MAX_UNMATCHED_ROUTE: usize = 128;

/// The first path segments an unmatched request's route keeps: the router's own, so a client's text is never
/// logged. `roots` are the first segments of the route paths and the protocol roots (`api`, `iceberg`); `scopes`
/// the segments after `/api/v1` (`w`, `org`, `me`, `auth`). Built by `krishiv_platform_api::ApiRouter::finish`
/// into [`FrameConfig::known_segments`]; empty by default, so every segment but `/api/v1` is then `*`.
#[derive(Debug, Clone, Default)]
pub struct KnownSegments(Arc<KnownInner>);

#[derive(Debug, Default)]
struct KnownInner {
    roots: BTreeSet<String>,
    scopes: BTreeSet<String>,
}

impl KnownSegments {
    /// The segments of route paths (`/api/v1/w/{ws}/home`) and protocol roots (`/iceberg`); a segment with a
    /// parameter (`{ws}`) or a `:` is not a known one.
    pub fn from_paths<'a>(paths: impl IntoIterator<Item = &'a str>) -> Self {
        let literal = |s: &&str| !s.is_empty() && !s.contains(['{', '}', ':']);
        let mut inner = KnownInner::default();
        for path in paths {
            let mut segments = path.split('/').skip(1);
            let Some(first) = segments.next().filter(literal) else {
                continue;
            };
            inner.roots.insert(first.to_owned());
            if first == "api"
                && segments.next() == Some("v1")
                && let Some(scope) = segments.next().filter(literal)
            {
                inner.scopes.insert(scope.to_owned());
            }
        }
        Self(Arc::new(inner))
    }
}

/// The route logged for a request no route matched: its path (no query) with every segment after
/// `/api/v1/<scope>` written `*`, and outside `/api/v1/` every segment after the first. A path's later segments
/// may carry a setup code, an invitation code or a device user code, which a log line never holds. The scope (and
/// outside `/api/v1/` the first segment) is kept only when it is one of the router's own ([`KnownSegments`]),
/// else it too is `*`, so a code a client puts there is not logged either. An empty segment stays empty. At most
/// [`MAX_UNMATCHED_ROUTE`] bytes; the work stops at that bound whatever the path's length.
#[must_use]
pub fn unmatched_route(path: &str, known: &KnownSegments) -> String {
    let api = path == "/api/v1" || path.starts_with("/api/v1/");
    let mut route = String::with_capacity(path.len().min(MAX_UNMATCHED_ROUTE + 2));
    for (i, segment) in path.split('/').skip(1).enumerate() {
        route.push('/');
        let keep = match (api, i) {
            // `api` and `v1`: `api` holds only when the path starts `/api/v1`.
            (true, 0 | 1) => true,
            (true, 2) => known.0.scopes.contains(segment),
            (false, 0) => known.0.roots.contains(segment),
            _ => false,
        };
        if keep {
            route.push_str(segment);
        } else if !segment.is_empty() {
            route.push('*');
        }
        if route.len() > MAX_UNMATCHED_ROUTE {
            break;
        }
    }
    if route.is_empty() {
        route.push('/');
    }
    if route.len() > MAX_UNMATCHED_ROUTE {
        route.truncate(MAX_UNMATCHED_ROUTE - 3);
        route.push_str("...");
    }
    route
}

impl RequestInfo {
    fn line(
        &self,
        support_id: SupportId,
        status: u16,
        code: &'static str,
        cause: Cause,
    ) -> ErrorLine {
        ErrorLine {
            support_id: support_id.to_string(),
            status,
            code,
            cause,
            method: Some(method_label(&self.method).to_owned()),
            route: self.route.0.get().cloned().or_else(|| {
                self.path
                    .as_ref()
                    .map(|uri| unmatched_route(uri.path(), &self.known))
            }),
            request_id: self.request_id.clone(),
        }
    }
}

/// The cause of an answer that is no error, such as a redirect that refuses (the OIDC callback's `303` to the
/// sign-in page): a handler puts it in the response's extensions and the frame logs it as an [`ErrorLine`] with
/// the answer's status and this `code`. It is never sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnswerCause {
    /// The word logged as the line's `code` (the refusal's reason).
    pub code: &'static str,
    /// What went wrong inside.
    pub cause: Cause,
}

/// Where the frame writes an [`ErrorLine`]: by default an event the program's log writer
/// (`krishiv_platform_telemetry::JsonLines`) makes a line of, at `error` for a `5xx` answer ("a request failed
/// inside the server") and at `info` below it ("a request was refused"), so a caller cannot write `error` lines.
/// A writer outside the frame whose lines are failures at any status uses [`ErrorLog::failure`] or
/// [`ErrorLog::lost_record`].
#[derive(Clone)]
pub struct ErrorLog(Arc<dyn Fn(&ErrorLine) + Send + Sync>);

impl ErrorLog {
    /// A log that calls `write` with each line.
    pub fn new(write: impl Fn(&ErrorLine) + Send + Sync + 'static) -> Self {
        Self(Arc::new(write))
    }

    /// Writes one line: how a route that logs outside the frame (a protocol router's own `5xx`, a lost audit
    /// write) puts its line in the same log.
    pub fn write(&self, line: &ErrorLine) {
        (self.0)(line);
    }
}

impl Default for ErrorLog {
    /// The frame's rule for its own answers: `error` and "a request failed inside the server" for a `5xx`, `info`
    /// and "a request was refused" below it.
    fn default() -> Self {
        Self::new(|line| {
            let kind = if line.status >= 500 {
                LineKind::Failed
            } else {
                LineKind::Refused
            };
            emit(line, kind);
        })
    }
}

impl ErrorLog {
    /// A log that writes every line at `error` as "a request failed inside the server", whatever its status: for a
    /// writer outside the frame whose line is a server failure even below `500` (an Iceberg commit whose object
    /// store did not answer is a `409`).
    #[must_use]
    pub fn failure() -> Self {
        Self::new(|line| emit(line, LineKind::Failed))
    }

    /// A log that writes every line at `error` as "an audit record was lost", whatever its status (the line
    /// carries the audit write's error, which may be `invalid_request`).
    #[must_use]
    pub fn lost_record() -> Self {
        Self::new(|line| emit(line, LineKind::LostRecord))
    }
}

/// What an [`ErrorLine`] is logged as: each kind is one call with a fixed message (`cargo xtask log-calls`).
#[derive(Clone, Copy)]
enum LineKind {
    /// An answer below `500`: `info`.
    Refused,
    /// A server failure: `error`.
    Failed,
    /// An audit record that was not written: `error`.
    LostRecord,
}

/// One event of the program's log for `line`. An absent value is an absent member, not an empty text.
fn emit(line: &ErrorLine, kind: LineKind) {
    let cause = (!line.cause.as_str().is_empty()).then(|| tracing::field::display(&line.cause));
    match kind {
        LineKind::Refused => tracing::info!(
            trace_id = %line.support_id,
            status = line.status,
            code = line.code,
            cause,
            method = line.method.as_deref(),
            route = line.route.as_deref(),
            client_request_id = line.request_id.as_deref(),
            "a request was refused"
        ),
        LineKind::Failed => tracing::error!(
            trace_id = %line.support_id,
            status = line.status,
            code = line.code,
            cause,
            method = line.method.as_deref(),
            route = line.route.as_deref(),
            client_request_id = line.request_id.as_deref(),
            "a request failed inside the server"
        ),
        LineKind::LostRecord => tracing::error!(
            trace_id = %line.support_id,
            status = line.status,
            code = line.code,
            cause,
            method = line.method.as_deref(),
            route = line.route.as_deref(),
            client_request_id = line.request_id.as_deref(),
            "an audit record was lost"
        ),
    }
}

impl fmt::Debug for ErrorLog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ErrorLog")
    }
}

/// The frame's settings.
#[derive(Debug, Clone)]
pub struct FrameConfig {
    /// The origins a cookie session's state-changing request may come from (the console's).
    pub allowed_origins: Vec<HeaderValue>,
    /// How long a request may run, its body included: [`REQUEST_DEADLINE`]. Shorter only in tests; longer in a
    /// program that takes large uploads.
    pub deadline: Duration,
    /// Where a cause of an answer is logged.
    pub error_log: ErrorLog,
    /// The segments an unmatched request's logged route keeps; `krishiv_platform_api::ApiRouter::finish` sets
    /// them from its routes.
    pub known_segments: KnownSegments,
    /// Where each answer is counted. A program passes its own [`Metrics`], the registry its ops listener serves
    /// (`krishiv_platform_api::serve`'s `/metrics`); the default is a fresh registry that nothing renders.
    pub metrics: Arc<Metrics>,
    /// The kept budget of each organization's error answers.
    pub kept_budget: Arc<KeptBudget>,
}

impl Default for FrameConfig {
    fn default() -> Self {
        Self {
            allowed_origins: Vec::new(),
            deadline: REQUEST_DEADLINE,
            error_log: ErrorLog::default(),
            known_segments: KnownSegments::default(),
            metrics: Arc::default(),
            kept_budget: Arc::default(),
        }
    }
}

/// A fresh support id: 16 random bytes, the request's W3C trace id.
#[must_use]
pub fn new_support_id() -> SupportId {
    // A v4 uuid has its version bits set, so it is never all zero and the first turn returns.
    loop {
        if let Ok(id) = SupportId::from_bytes(uuid::Uuid::new_v4().into_bytes()) {
            return id;
        }
    }
}

/// The outermost middleware: support id, client ids, the request span, the `Origin` check, the deadline, the
/// error shape and the kept mark.
///
/// Every request starts its own trace, whose id is the support id; the caller's checked ids are attributes of
/// the request span.
pub async fn frame(State(config): State<FrameConfig>, request: Request, next: Next) -> Response {
    framed(&config, &[], request, next).await
}

/// How a protocol root writes an error the frame made for one of its requests (the deadline, the router's `404` or
/// `405`, a failure of the authentication layer): in its own specification's body, with the request's support id,
/// not in the API's envelope (`krishiv_platform_api::ApiRouter::protocol`).
pub type ProtocolErrors = fn(&ApiError, SupportId) -> Response;

/// A path prefix with rules of its own inside the frame: a protocol root, or one route with its own error body or
/// request deadline.
#[derive(Debug, Clone, Copy)]
pub struct ProtocolRoot {
    /// The path prefix the protocol owns (`/iceberg`), or the template of one route (`/api/v1/w/{ws}/home`), which
    /// holds the paths of that route and none below them.
    pub root: &'static str,
    /// How the frame writes its own errors for a request under the root. `None`: the API's envelope, and the request
    /// is treated as any other of the API (its cookie stays).
    pub errors: Option<ProtocolErrors>,
    /// The protocol's request deadline, in place of [`FrameConfig::deadline`] when set.
    pub deadline: Option<Duration>,
}

impl ProtocolRoot {
    /// The root itself or a path below it (`/iceberg`, `/iceberg/v1/config`; not `/icebergs`).
    fn holds(&self, path: &str) -> bool {
        if self.root.contains('{') {
            let mut asked = path.split('/');
            return self.root.split('/').all(|part| {
                asked
                    .next()
                    .is_some_and(|value| segment_matches(part, value))
            }) && asked.next().is_none();
        }
        path.strip_prefix(self.root)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    }
}

/// Whether the path segment `value` is one of the template segment `part`: `{name}`, `{name}:verb` or a literal.
fn segment_matches(part: &str, value: &str) -> bool {
    match part.split_once('}') {
        Some((name, suffix)) if name.starts_with('{') => value
            .strip_suffix(suffix)
            .is_some_and(|name| !name.is_empty()),
        _ => part == value,
    }
}

/// The frame of a listener with protocol roots: [`FrameConfig`] and the roots.
#[derive(Debug, Clone)]
pub struct Framed {
    /// The listener's frame settings.
    pub config: FrameConfig,
    /// The protocol roots mounted on the listener.
    pub protocols: Arc<[ProtocolRoot]>,
}

/// [`frame`] for a listener with protocol roots (`krishiv_platform_api::ApiRouter::protocol`).
pub async fn frame_protocols(
    State(framed_by): State<Framed>,
    request: Request,
    next: Next,
) -> Response {
    framed(&framed_by.config, &framed_by.protocols, request, next).await
}

/// The mark a protocol router leaves on an answer it wrote itself: [`finish`] keeps its body.
#[derive(Debug, Clone, Copy)]
struct ProtocolAnswer;

/// Marks a protocol router's own answer: a success, or an error with a body (a `Content-Type`). A bare error
/// answer (the router's `405`, which has no body) is left to the frame, which writes it in the protocol's body.
/// The mark counts only for a request under a protocol root; on any other route [`finish`] removes it and writes
/// the answer as it writes every answer.
pub async fn mark_protocol(mut response: Response) -> Response {
    let status = response.status();
    let bare = (status.is_client_error() || status.is_server_error())
        && !response.headers().contains_key(header::CONTENT_TYPE);
    if !bare {
        response.extensions_mut().insert(ProtocolAnswer);
    }
    response
}

async fn framed(
    config: &FrameConfig,
    protocols: &[ProtocolRoot],
    mut request: Request,
    next: Next,
) -> Response {
    let arrived = Instant::now();
    let support_id = new_support_id();
    let root = protocols.iter().find(|p| p.holds(request.uri().path()));
    let protocol = root.and_then(|p| p.errors);
    let deadline = root.and_then(|p| p.deadline).unwrap_or(config.deadline);
    if protocol.is_some() {
        // A protocol root takes a bearer credential only: its clients are programs, and a browser's cookie is an
        // ambient credential a cross-site request would carry. Dropped before the origin check and the
        // authentication layer, so a cookie alone is a request without a credential (`401` in the protocol's body).
        request.headers_mut().remove(header::COOKIE);
    }
    let caller = CallerSlot::default();
    request.extensions_mut().insert(caller.clone());
    let context = TraceContext::root(support_id);
    let headers = request.headers();
    let client = client_ids(headers);
    // At `ERROR`, so the log's verbosity never disables it: below its level the span would be gone, and with it
    // the client ids of the frame's error line and the kept mark. A global
    // `LevelFilter::OFF` still does; harmless while nothing else reads spans, but the trace exporter must
    // put the log's level on the `JsonLines` layer alone (a per-layer filter), or `OFF` for the log ends traces too.
    let span = tracing::error_span!(
        "request",
        trace_id = %context.trace_id,
        span_id = %context.span_id,
        client_trace_id = client.client_trace_id.as_deref(),
        client_span_id = client.client_span_id.as_deref(),
        client_request_id = client.client_request_id.as_deref(),
        krishiv.kept = tracing::field::Empty,
    );
    let refused = origin_refusal(config, request.method(), headers);
    let route = RouteSlot::default();
    let path = Some(request.uri().clone());
    let method = request.method().clone();
    let request_id = client.client_request_id.clone();
    request
        .extensions_mut()
        .insert(AnswerBy(arrived + deadline));
    request.extensions_mut().insert(support_id);
    request.extensions_mut().insert(context);
    request.extensions_mut().insert(client);
    request.extensions_mut().insert(route.clone());
    let response = match refused {
        Some(error) => HttpError(error).into_response(),
        None => {
            match tokio::time::timeout(
                deadline,
                trace::within(context, next.run(request)).instrument(span.clone()),
            )
            .await
            {
                Ok(response) => response,
                Err(_) => HttpError(
                    ApiError::new(
                        ErrorCode::Unavailable,
                        "The request took longer than the server allows.",
                    )
                    .with_cause(
                        Cause::new("the request deadline of ")
                            .duration(deadline)
                            .words(" passed"),
                    ),
                )
                .into_response(),
            }
        }
    };
    let info = RequestInfo {
        method,
        route,
        path,
        known: config.known_segments.clone(),
        request_id,
    };
    let (response, code) =
        span.in_scope(|| finish_in(response, support_id, &info, &config.error_log, protocol));
    if kept(code, caller.org(), &config.kept_budget, Instant::now()) {
        span.record(KEPT_ATTRIBUTE, KEPT_ERROR_BODY);
    }
    let template = info.route.0.get().map_or(UNMATCHED, String::as_str);
    config.metrics.http_request(
        template,
        method_label(&info.method),
        code.map_or(NO_ERROR, ErrorCode::as_str),
        arrived.elapsed(),
    );
    response
}

/// The `code` label of an answer that is no error.
const NO_ERROR: &str = "ok";

/// The `route` label of a request that reached no route.
const UNMATCHED: &str = "unmatched";

/// The method as logged and as the `method` label: one the route table knows, else `other`, so a caller can neither
/// make series nor enlarge every line with a long extension method.
fn method_label(method: &axum::http::Method) -> &'static str {
    match method.as_str() {
        "DELETE" => "DELETE",
        "GET" => "GET",
        "HEAD" => "HEAD",
        "OPTIONS" => "OPTIONS",
        "PATCH" => "PATCH",
        "POST" => "POST",
        "PUT" => "PUT",
        _ => "other",
    }
}

/// Where the router tells the frame which route template matched: the frame sits outside the router, so it cannot
/// read the `MatchedPath` itself. In the request's extensions; filled by the router's layer through [`RouteSlot::set`].
#[derive(Debug, Clone, Default)]
pub struct RouteSlot(Arc<std::sync::OnceLock<String>>);

impl RouteSlot {
    /// Records the route template of the request (the first call wins).
    pub fn set(&self, template: &str) {
        let _ = self.0.set(template.to_owned());
    }
}

/// Writes a pending error's body, gives any other error answer the one shape, logs a cause, and sets
/// `X-Request-Id` and `Cache-Control: no-store`.
///
/// Every answer is `no-store` (`api.md` section 1 item 5): the `ETag` is for `If-Match` only, because many
/// resources carry derived fields that change while `version` does not, so a `GET` ignores `If-None-Match` and
/// never answers `304`.
///
/// The frame calls it once on every answer it writes. Outside this crate it is for a layer outside the frame
/// (`krishiv-platform-api`'s `forwarded` rule) that answers a request the frame never sees; never call it on an
/// answer the frame has already finished. `method` is the request's; such a layer has no route template and no
/// caller request id to log.
pub fn finish(
    response: Response,
    support_id: SupportId,
    method: &axum::http::Method,
    log: &ErrorLog,
) -> Response {
    let info = RequestInfo {
        method: method.clone(),
        route: RouteSlot::default(),
        path: None,
        known: KnownSegments::default(),
        request_id: None,
    };
    finish_in(response, support_id, &info, log, None).0
}

/// [`finish`] for a request under a protocol root when `protocol` is set: the protocol router's own answer keeps
/// its body, and an error the frame writes takes the protocol's body. `X-Request-Id` is the frame's support id on
/// both: a protocol router reads it from the request's extensions for its body and log lines. Returns the answer
/// and, when it is an error, its code (a protocol router's own error answer by its status).
fn finish_in(
    mut response: Response,
    support_id: SupportId,
    info: &RequestInfo,
    log: &ErrorLog,
    protocol: Option<ProtocolErrors>,
) -> (Response, Option<ErrorCode>) {
    // The mark is taken off every answer, and honoured only under a protocol root: an ordinary route's answer
    // that carries it (any crate can call `mark_protocol`) is still written in the API's envelope and logged.
    let marked = response
        .extensions_mut()
        .remove::<ProtocolAnswer>()
        .is_some();
    if marked && protocol.is_some() {
        set_request_id(&mut response, support_id);
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        let status = response.status();
        let code = (status.is_client_error() || status.is_server_error())
            .then(|| for_status(status).code());
        return (response, code);
    }
    let pending = response.extensions_mut().remove::<Pending>();
    let answer_cause = response.extensions_mut().remove::<AnswerCause>();
    let status = response.status();
    let error = match pending {
        Some(Pending(error)) => Some(error),
        None if status.is_client_error() || status.is_server_error() => Some(for_status(status)),
        None => None,
    };
    if let Some(error) = error.as_ref() {
        (log.0)(&info.line(
            support_id,
            error.status(),
            error.code().as_str(),
            error.cause().cloned().unwrap_or_else(|| Cause::new("")),
        ));
    } else if let Some(answer) = answer_cause {
        (log.0)(&info.line(support_id, status.as_u16(), answer.code, answer.cause));
    }
    let code = error.as_ref().map(ApiError::code);
    if let Some(error) = error {
        let (mut parts, _) = response.into_parts();
        let mut rendered = match protocol {
            Some(errors) => errors(&error, support_id),
            None => axum::Json(error.clone().into_envelope(support_id)).into_response(),
        };
        let content_type = rendered
            .headers()
            .get(header::CONTENT_TYPE)
            .cloned()
            .unwrap_or_else(|| HeaderValue::from_static("application/json"));
        parts.headers.remove(header::CONTENT_LENGTH);
        parts.headers.insert(header::CONTENT_TYPE, content_type);
        parts.status = StatusCode::from_u16(error.status()).unwrap_or(status);
        *rendered.headers_mut() = parts.headers;
        *rendered.status_mut() = parts.status;
        response = rendered;
    }
    set_request_id(&mut response, support_id);
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    (response, code)
}

fn set_request_id(response: &mut Response, support_id: SupportId) {
    if let Ok(value) = HeaderValue::from_str(&support_id.to_string()) {
        response.headers_mut().insert(REQUEST_ID, value);
    }
}

/// The error for an answer the framework made (no handler error behind it).
fn for_status(status: StatusCode) -> ApiError {
    match status {
        StatusCode::NOT_FOUND => ApiError::not_found(),
        StatusCode::METHOD_NOT_ALLOWED => ApiError::method_not_allowed(),
        StatusCode::PAYLOAD_TOO_LARGE => ApiError::payload_too_large(),
        StatusCode::UNAUTHORIZED => {
            ApiError::new(ErrorCode::Unauthenticated, "Sign in to continue.")
        }
        StatusCode::FORBIDDEN => ApiError::new(
            ErrorCode::PermissionDenied,
            "You do not have access to do this. Ask your admin.",
        ),
        StatusCode::TOO_MANY_REQUESTS => ApiError::new(
            ErrorCode::RateLimited,
            "Too many requests. Wait a moment, then try again.",
        ),
        s if s.is_client_error() => {
            ApiError::new(ErrorCode::InvalidRequest, "The request is not valid.")
        }
        _ => ApiError::new(
            ErrorCode::Internal,
            "This did not finish. Try again. If it keeps happening, send the support id to your admin.",
        ),
    }
}

/// A cookie session's state-changing request without a matching `Origin` and [`CSRF_HEADER`] is refused.
/// A request with `Authorization` carries no ambient credential and is not checked.
fn origin_refusal(
    config: &FrameConfig,
    method: &axum::http::Method,
    headers: &HeaderMap,
) -> Option<ApiError> {
    let safe = matches!(
        *method,
        axum::http::Method::GET | axum::http::Method::HEAD | axum::http::Method::OPTIONS
    );
    if safe || !headers.contains_key(header::COOKIE) || headers.contains_key(header::AUTHORIZATION)
    {
        return None;
    }
    let origin_ok = headers
        .get(header::ORIGIN)
        .is_some_and(|origin| config.allowed_origins.iter().any(|o| o == origin));
    if origin_ok && headers.contains_key(CSRF_HEADER) {
        None
    } else {
        Some(ApiError::new(
            ErrorCode::PermissionDenied,
            "Open Krishiv in your browser and make this change there.",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_root_holds_what_is_below_it_and_a_template_its_own_paths() {
        let holds = |root, path: &str| {
            let (errors, deadline) = (None, None);
            ProtocolRoot {
                root,
                errors,
                deadline,
            }
            .holds(path)
        };
        for path in ["/iceberg", "/iceberg/v1/config"] {
            assert!(holds("/iceberg", path), "{path}");
        }
        assert!(!holds("/iceberg", "/icebergs"));
        let tables = "/w/{ws}/catalogs/{cat}/schemas/{schema}/tables";
        assert!(holds(tables, "/w/a/catalogs/b/schemas/c%2Fd/tables"));
        for path in [
            "/w/a/catalogs/b/schemas/c/tables/t",
            "/w/a/catalogs/b/schemas/c",
            "/w/a/catalogs/b/schemas//tables",
            "/w/a/catalogs/b/schemas/c/views",
        ] {
            assert!(!holds(tables, path), "{path}");
        }
        assert!(holds("/w/{ws}/c/{cat}:refresh", "/w/a/c/b:refresh"));
        for path in ["/w/a/c/b", "/w/a/c/:refresh", "/w/a/c/b:undrop"] {
            assert!(!holds("/w/{ws}/c/{cat}:refresh", path), "{path}");
        }
    }

    fn headers(pairs: &[(HeaderName, &'static str)]) -> HeaderMap {
        pairs
            .iter()
            .map(|(k, v)| (k.clone(), HeaderValue::from_static(v)))
            .collect()
    }

    #[test]
    fn an_error_with_a_wait_answers_retry_after() {
        let error = ApiError::new(ErrorCode::RateLimited, "Try again later.");
        let plain = HttpError(error.clone()).into_response();
        assert_eq!(plain.headers().get(header::RETRY_AFTER), None);
        let waits = HttpError(error.with_retry_after(10)).into_response();
        assert_eq!(
            waits.headers().get(header::RETRY_AFTER),
            Some(&HeaderValue::from_static("10"))
        );
    }

    #[test]
    fn an_answer_cause_is_logged_with_the_status_and_never_sent() {
        let lines: Arc<std::sync::Mutex<Vec<ErrorLine>>> = Arc::default();
        let kept = Arc::clone(&lines);
        let log = ErrorLog::new(move |line| {
            if let Ok(mut lines) = kept.lock() {
                lines.push(line.clone());
            }
        });
        let mut redirect = Response::builder()
            .status(StatusCode::SEE_OTHER)
            .header(header::LOCATION, "/login?error=start_again")
            .body(axum::body::Body::empty())
            .unwrap_or_default();
        redirect.extensions_mut().insert(AnswerCause {
            code: "token_refused",
            cause: "the provider's answer is refused: signature".into(),
        });
        let support_id = new_support_id();
        let info = RequestInfo {
            method: axum::http::Method::GET,
            route: RouteSlot::default(),
            path: Some(axum::http::Uri::from_static("/auth/callback?code=x")),
            known: KnownSegments::default(),
            request_id: None,
        };
        info.route.set("/auth/callback");
        let (sent, code) = finish_in(redirect, support_id, &info, &log, None);
        assert_eq!(code, None);
        assert_eq!(sent.status(), StatusCode::SEE_OTHER);
        assert!(sent.extensions().get::<AnswerCause>().is_none());
        let plain = Response::builder()
            .status(StatusCode::SEE_OTHER)
            .body(axum::body::Body::empty())
            .unwrap_or_default();
        let _ = finish_in(plain, new_support_id(), &info, &log, None);
        let lines = lines.lock().map(|l| l.clone()).unwrap_or_default();
        assert_eq!(
            lines,
            vec![ErrorLine {
                support_id: support_id.to_string(),
                status: 303,
                code: "token_refused",
                cause: "the provider's answer is refused: signature".into(),
                method: Some("GET".to_owned()),
                route: Some("/auth/callback".to_owned()),
                request_id: None,
            }]
        );
    }

    fn known() -> KnownSegments {
        KnownSegments::from_paths([
            "/api/v1/w/{ws}/home",
            "/api/v1/auth/setup/{code}",
            "/api/v1/me/device-requests/{user_code}/-/approve",
            "/api/v1/operations",
            "/api/v1/{x}/y",
            "/iceberg",
            "/{root}/x",
        ])
    }

    #[test]
    fn an_unmatched_route_keeps_only_known_segments() {
        let known = known();
        for (path, route) in [
            ("/api/v1/no/such/route", "/api/v1/*/*/*"),
            ("/api/v1/auth/setup/K7Q2-XR9P", "/api/v1/auth/*/*"),
            (
                "/api/v1/auth/invitations/abcdefgh:accept",
                "/api/v1/auth/*/*",
            ),
            (
                "/api/v1/me/device-requests/WDJB-MJHT:approve",
                "/api/v1/me/*/*",
            ),
            ("/api/v1/w/ws1/home", "/api/v1/w/*/*"),
            ("/api/v1/operations", "/api/v1/operations"),
            ("/api/v1/me/", "/api/v1/me/"),
            ("/api/v1/", "/api/v1/"),
            ("/api/v1", "/api/v1"),
            ("/api/v2/w/x", "/api/*/*/*"),
            ("/api", "/api"),
            ("/iceberg/v1/config", "/iceberg/*/*"),
            // A code where the scope or the first segment stands is not logged, whatever its letters.
            ("/api/v1/K7Q2XR9P", "/api/v1/*"),
            ("/api/v1/wdjbmjht", "/api/v1/*"),
            ("/api/v1/wdjb-mjht", "/api/v1/*"),
            ("/api/v1/me:revoke", "/api/v1/*"),
            ("/api/v1/{x}", "/api/v1/*"),
            ("/wdjbmjht", "/*"),
            ("/setup/K7Q2-XR9P", "/*/*"),
            ("/{root}", "/*"),
            ("/", "/"),
            ("", "/"),
            ("//x", "//*"),
            ("/%2e%2e/secret", "/*/*"),
        ] {
            assert_eq!(unmatched_route(path, &known), route, "{path}");
        }
        // With no known segments only `/api/v1` is kept.
        let none = KnownSegments::default();
        assert_eq!(unmatched_route("/api/v1/w/x", &none), "/api/v1/*/*");
        assert_eq!(unmatched_route("/iceberg", &none), "/*");
        let long = format!("/api/v1/w{}", "/x".repeat(10_000));
        let cut = unmatched_route(&long, &known);
        assert_eq!(cut.len(), MAX_UNMATCHED_ROUTE);
        assert!(cut.starts_with("/api/v1/w/*/*"), "{cut}");
        assert!(cut.ends_with("..."), "{cut}");
        let exact = format!("/api/v1/w{}", "/x".repeat((MAX_UNMATCHED_ROUTE - 9) / 2));
        assert!(unmatched_route(&exact, &known).len() <= MAX_UNMATCHED_ROUTE);
        assert!(!unmatched_route(&exact, &known).ends_with("..."));
        let slashes = "/".repeat(65_536);
        assert_eq!(unmatched_route(&slashes, &known).len(), MAX_UNMATCHED_ROUTE);
    }

    #[test]
    fn a_line_with_no_route_logs_the_unmatched_one() {
        let info = RequestInfo {
            method: axum::http::Method::GET,
            route: RouteSlot::default(),
            path: Some(axum::http::Uri::from_static(
                "/api/v1/auth/setup/K7Q2-XR9P?x=1",
            )),
            known: known(),
            request_id: None,
        };
        let line = info.line(new_support_id(), 404, "not_found", Cause::default());
        assert_eq!(line.route.as_deref(), Some("/api/v1/auth/*/*"));
        info.route.set("/api/v1/auth/setup/{code}");
        let line = info.line(new_support_id(), 404, "not_found", Cause::default());
        assert_eq!(line.route.as_deref(), Some("/api/v1/auth/setup/{code}"));
    }

    #[test]
    fn support_ids_are_fresh() {
        assert_ne!(new_support_id(), new_support_id());
    }

    #[test]
    fn origin_rule() {
        let config = FrameConfig {
            allowed_origins: vec![HeaderValue::from_static("https://console.krishiv.test")],
            ..FrameConfig::default()
        };
        let post = axum::http::Method::POST;
        let cookie = (header::COOKIE, "__Host-krishiv_session=x");
        let good = (header::ORIGIN, "https://console.krishiv.test");
        let csrf = (CSRF_HEADER, "1");
        assert!(
            origin_refusal(
                &config,
                &post,
                &headers(&[cookie.clone(), good.clone(), csrf.clone()])
            )
            .is_none()
        );
        assert!(origin_refusal(&config, &post, &headers(&[cookie.clone(), good])).is_some());
        assert!(
            origin_refusal(
                &config,
                &post,
                &headers(&[cookie.clone(), (header::ORIGIN, "https://evil.test"), csrf])
            )
            .is_some()
        );
        assert!(
            origin_refusal(
                &config,
                &axum::http::Method::GET,
                &headers(std::slice::from_ref(&cookie))
            )
            .is_none()
        );
        assert!(
            origin_refusal(
                &config,
                &post,
                &headers(&[cookie, (header::AUTHORIZATION, "Bearer k")])
            )
            .is_none()
        );
        assert!(origin_refusal(&config, &post, &HeaderMap::new()).is_none());
    }

    #[test]
    fn framework_statuses_map_to_codes() {
        assert_eq!(for_status(StatusCode::NOT_FOUND), ApiError::not_found());
        assert_eq!(for_status(StatusCode::METHOD_NOT_ALLOWED).status(), 405);
        assert_eq!(for_status(StatusCode::PAYLOAD_TOO_LARGE).status(), 413);
        assert_eq!(
            for_status(StatusCode::UNSUPPORTED_MEDIA_TYPE).code(),
            ErrorCode::InvalidRequest
        );
        assert_eq!(
            for_status(StatusCode::BAD_GATEWAY).code(),
            ErrorCode::Internal
        );
        assert_eq!(
            for_status(StatusCode::UNAUTHORIZED).code(),
            ErrorCode::Unauthenticated
        );
        assert_eq!(
            for_status(StatusCode::FORBIDDEN).code(),
            ErrorCode::PermissionDenied
        );
        assert_eq!(
            for_status(StatusCode::TOO_MANY_REQUESTS).code(),
            ErrorCode::RateLimited
        );
    }

    mod log_tests {
        use std::io::{self, Write};
        use std::sync::{Arc, Mutex, PoisonError};

        use krishiv_platform_telemetry::JsonLines;
        use tracing_subscriber::layer::SubscriberExt;

        use super::*;

        #[derive(Clone, Default)]
        struct Buffer(Arc<Mutex<Vec<u8>>>);

        impl Write for Buffer {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.0
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .extend_from_slice(bytes);
                Ok(bytes.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        #[test]
        fn the_default_error_log_writes_one_line_of_the_log_format() {
            let out = Buffer::default();
            let subscriber = tracing_subscriber::registry().with(JsonLines::new(out.clone()));
            tracing::subscriber::with_default(subscriber, || {
                (ErrorLog::default().0)(&ErrorLine {
                    support_id: "0123456789abcdef0123456789abcdef".to_owned(),
                    status: 500,
                    code: "internal",
                    cause: "database: protocol error".into(),
                    method: Some("GET".to_owned()),
                    route: Some("/v1/workspaces/{workspace}".to_owned()),
                    request_id: Some("my request id".to_owned()),
                });
            });
            let text =
                String::from_utf8_lossy(&out.0.lock().unwrap_or_else(PoisonError::into_inner))
                    .into_owned();
            assert_eq!(text.lines().count(), 1, "{text}");
            for part in [
                r#""level":"error""#,
                r#""msg":"a request failed inside the server""#,
                r#""trace_id":"0123456789abcdef0123456789abcdef""#,
                r#""status":500"#,
                r#""code":"internal""#,
                r#""cause":"database: protocol error""#,
                r#""method":"GET""#,
                r#""route":"/v1/workspaces/{workspace}""#,
                // A caller's own text is written as its length only.
                r#""client_request_id":"<text, 13 bytes>""#,
            ] {
                assert!(text.contains(part), "{part} in {text}");
            }
        }

        #[test]
        fn a_refusal_is_logged_at_info_and_an_absent_value_is_left_out() {
            let out = Buffer::default();
            let subscriber = tracing_subscriber::registry().with(JsonLines::new(out.clone()));
            tracing::subscriber::with_default(subscriber, || {
                (ErrorLog::default().0)(&ErrorLine {
                    support_id: "0123456789abcdef0123456789abcdef".to_owned(),
                    status: 404,
                    code: "not_found",
                    cause: Cause::new(""),
                    method: None,
                    route: None,
                    request_id: None,
                });
            });
            let text =
                String::from_utf8_lossy(&out.0.lock().unwrap_or_else(PoisonError::into_inner))
                    .into_owned();
            assert_eq!(text.lines().count(), 1, "{text}");
            for part in [
                r#""level":"info""#,
                r#""msg":"a request was refused""#,
                r#""status":404"#,
                r#""code":"not_found""#,
            ] {
                assert!(text.contains(part), "{part} in {text}");
            }
            for absent in [
                r#""level":"error""#,
                "inside the server",
                r#""cause""#,
                r#""method""#,
                r#""route""#,
                r#""client_request_id""#,
            ] {
                assert!(!text.contains(absent), "{absent} in {text}");
            }
        }

        #[test]
        fn a_lost_record_log_writes_error_below_500_with_its_own_message() {
            let out = Buffer::default();
            let subscriber = tracing_subscriber::registry().with(JsonLines::new(out.clone()));
            tracing::subscriber::with_default(subscriber, || {
                ErrorLog::lost_record().write(&ErrorLine {
                    support_id: "0123456789abcdef0123456789abcdef".to_owned(),
                    status: 409,
                    code: "CommitFailedException",
                    cause: "object store: timed out".into(),
                    method: None,
                    route: None,
                    request_id: None,
                });
            });
            let text =
                String::from_utf8_lossy(&out.0.lock().unwrap_or_else(PoisonError::into_inner))
                    .into_owned();
            assert_eq!(text.lines().count(), 1, "{text}");
            for part in [
                r#""level":"error""#,
                r#""msg":"an audit record was lost""#,
                r#""status":409"#,
                r#""cause":"object store: timed out""#,
            ] {
                assert!(text.contains(part), "{part} in {text}");
            }
            assert!(!text.contains("refused"), "{text}");
        }
    }
}
