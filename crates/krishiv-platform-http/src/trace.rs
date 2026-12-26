// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Traces at the public root: every request starts its own trace, whose
//! trace id is the support id; a caller's ids are checked before anything stores them and are kept beside ours,
//! never continued; an outbound call continues our trace; and the mark that keeps an error's trace, within a
//! budget per organization.
//!
//! The `trace_id` and `span_id` fields of the `request` span are our own ids (the support id and a 16-hex span
//! id), not `tracing`'s span ids: an exporter layer added later must be given these two explicitly, or the ids it
//! exports differ from the ones logged.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use axum::extract::Request;
use axum::http::{HeaderMap, HeaderName, HeaderValue};
use axum::middleware::Next;
use axum::response::Response;
use krishiv_platform_types::{ErrorCode, SupportId};
use uuid::Uuid;

use crate::Caller;
use crate::respond::REQUEST_ID;

/// The W3C trace context header, read at the root as the caller's ids and sent on every outbound call.
pub const TRACEPARENT: HeaderName = HeaderName::from_static("traceparent");

/// The span attribute that tells the region collector's tail sampler to keep a trace.
pub const KEPT_ATTRIBUTE: &str = "krishiv.kept";

/// The value of [`KEPT_ATTRIBUTE`] on a request whose answer carries an error body.
pub const KEPT_ERROR_BODY: &str = "error_body";

/// How many traces an organization's error answers mark kept per window (100 a minute).
pub const KEPT_PER_MINUTE: u32 = 100;

/// The longest `X-Request-Id` kept (TA4.2: "if it is well formed").
pub const MAX_CLIENT_REQUEST_ID: usize = 128;

/// A span id: 8 bytes, never all zero (W3C).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct SpanId([u8; 8]);

impl SpanId {
    /// A fresh random span id.
    #[must_use]
    pub fn new() -> Self {
        // Bytes 0..8 of a v4 uuid hold its version nibble (byte 6 is 0x4_), so they are never all zero.
        let bytes = Uuid::new_v4().into_bytes();
        let mut id = [0; 8];
        id.copy_from_slice(&bytes[..8]);
        Self(id)
    }

    /// The 8 bytes, as a trace exporter takes them.
    #[must_use]
    pub fn to_bytes(self) -> [u8; 8] {
        self.0
    }
}

impl Default for SpanId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for SpanId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for SpanId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

tokio::task_local! {
    static CURRENT: TraceContext;
}

/// The trace of the request this code answers; `None` outside one. A spawned task is outside: it takes the value
/// before it leaves the request, or is spawned with [`carry`].
#[must_use]
pub fn current() -> Option<TraceContext> {
    CURRENT.try_with(|c| *c).ok()
}

/// Answers a request with `context` as its [`current`] trace.
pub async fn within<F: Future>(context: TraceContext, answer: F) -> F::Output {
    CURRENT.scope(context, answer).await
}

/// `work` with the [`current`] trace of the code that calls this, for work that a request spawns: a spawned task
/// does not inherit the trace. Outside a request the work has none.
pub fn carry<F: Future>(work: F) -> impl Future<Output = F::Output> {
    let context = current();
    async move {
        match context {
            Some(context) => within(context, work).await,
            None => work.await,
        }
    }
}

/// Our trace context of one request: its trace id (the support id) and the request span's id. In the request's
/// extensions; a handler that calls another of our programs sends [`TraceContext::traceparent`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TraceContext {
    /// The trace id: the request's support id.
    pub trace_id: SupportId,
    /// The request span's id, the parent of an outbound call's span.
    pub span_id: SpanId,
}

impl TraceContext {
    /// A new trace whose id is `support_id`, with a fresh root span.
    #[must_use]
    pub fn root(support_id: SupportId) -> Self {
        Self {
            trace_id: support_id,
            span_id: SpanId::new(),
        }
    }

    /// The `traceparent` of an outbound call (today the calls to an engine): version `00`, our trace
    /// id, the request span as the parent, flags `01`.
    /// Every trace is recorded; the region collector decides what is kept, so the flag is always
    /// set. Only a call between our own programs continues a trace.
    #[must_use]
    pub fn traceparent(&self) -> HeaderValue {
        // Only lower-case hexadecimal digits and `-`: always a valid header value.
        HeaderValue::from_str(&self.traceparent_text()).unwrap_or(HeaderValue::from_static(""))
    }

    /// [`TraceContext::traceparent`] as text, for a call that is not HTTP (gRPC metadata).
    #[must_use]
    pub fn traceparent_text(&self) -> String {
        format!("00-{}-{}-01", self.trace_id, self.span_id)
    }

    /// Sets [`TRACEPARENT`] on an outbound call's headers.
    pub fn inject(&self, headers: &mut HeaderMap) {
        headers.insert(TRACEPARENT, self.traceparent());
    }
}

/// A caller's `traceparent` in its fixed form: the trace id (32) and the parent span id (16), lower-case
/// hexadecimal. Recorded as `client_trace_id` and `client_span_id`, never continued.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientTrace {
    /// The caller's trace id.
    pub trace_id: String,
    /// The caller's span id.
    pub span_id: String,
}

fn is_lower_hex(text: &str) -> bool {
    text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Parses a `traceparent` to its fixed form or drops it (W3C trace context, level 1 section 3.2):
/// two hexadecimal digits of version other than `ff`, 32 of trace id and 16 of span id, neither all zero, and two
/// of flags, all lower case, separated by `-`. Version `00` has exactly these four parts; a later version may
/// carry more after another `-`, which are ignored.
#[must_use]
pub fn parse_traceparent(value: &str) -> Option<ClientTrace> {
    const FIXED: usize = 2 + 1 + 32 + 1 + 16 + 1 + 2;
    let fixed = value.get(..FIXED)?;
    let rest = &value[FIXED..];
    let mut parts = fixed.split('-');
    let (version, trace_id, span_id, flags) =
        (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    let well_formed = version.len() == 2
        && trace_id.len() == 32
        && span_id.len() == 16
        && flags.len() == 2
        && [version, trace_id, span_id, flags]
            .iter()
            .all(|part| is_lower_hex(part));
    let tail_ok = if version == "00" {
        rest.is_empty()
    } else {
        rest.is_empty() || rest.starts_with('-')
    };
    let zero = |id: &str| id.bytes().all(|b| b == b'0');
    (well_formed && tail_ok && version != "ff" && !zero(trace_id) && !zero(span_id)).then(|| {
        ClientTrace {
            trace_id: trace_id.to_owned(),
            span_id: span_id.to_owned(),
        }
    })
}

/// Keeps a caller's `X-Request-Id` when it is at most [`MAX_CLIENT_REQUEST_ID`] characters of
/// `[A-Za-z0-9._:-]` and not empty, else drops it.
#[must_use]
pub fn parse_client_request_id(value: &str) -> Option<String> {
    let well_formed = !value.is_empty()
        && value.len() <= MAX_CLIENT_REQUEST_ID
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b));
    well_formed.then(|| value.to_owned())
}

/// The caller's ids of a request's headers, each checked; one that is not well formed is dropped.
#[must_use]
pub(crate) fn client_ids(headers: &HeaderMap) -> crate::ClientIds {
    // A header sent more than once is not well formed (W3C trace context: several `traceparent` are invalid).
    let text = |name: &HeaderName| {
        let mut values = headers.get_all(name).iter();
        match (values.next(), values.next()) {
            (Some(v), None) => v.to_str().ok(),
            _ => None,
        }
    };
    let trace = text(&TRACEPARENT).and_then(parse_traceparent);
    crate::ClientIds {
        client_request_id: text(&REQUEST_ID).and_then(parse_client_request_id),
        client_trace_id: trace.as_ref().map(|t| t.trace_id.clone()),
        client_span_id: trace.map(|t| t.span_id),
    }
}

/// Where the layer inside authentication writes the organization of the request's [`Caller`], for the frame's
/// kept mark: a request without one had no principal.
#[derive(Debug, Clone, Default)]
pub(crate) struct CallerSlot(Arc<OnceLock<Uuid>>);

impl CallerSlot {
    pub(crate) fn org(&self) -> Option<Uuid> {
        self.0.get().copied()
    }
}

/// Notes the organization of an authenticated request, for the frame.
pub async fn note_caller(request: Request, next: Next) -> Response {
    if let (Some(slot), Some(caller)) = (
        request.extensions().get::<CallerSlot>(),
        request.extensions().get::<Caller>(),
    ) {
        // A request has one caller, set once.
        let _: Result<(), Uuid> = slot.0.set(caller.org_id);
    }
    next.run(request).await
}

/// The kept budget of each organization: [`KEPT_PER_MINUTE`] marks per minute, counted in fixed windows.
#[derive(Debug)]
pub struct KeptBudget {
    per_window: u32,
    window: Duration,
    windows: Mutex<Windows>,
}

/// The open windows by organization, and the size at which [`KeptBudget::take`] next drops the closed ones.
#[derive(Debug)]
struct Windows {
    by_org: HashMap<Uuid, (Instant, u32)>,
    sweep_at: usize,
}

/// The map size of the first sweep of closed windows.
const SWEEP_FROM: usize = 4096;

impl Default for KeptBudget {
    fn default() -> Self {
        Self::new(KEPT_PER_MINUTE, Duration::from_secs(60))
    }
}

impl KeptBudget {
    /// A budget of `per_window` marks per organization in each `window`.
    #[must_use]
    pub fn new(per_window: u32, window: Duration) -> Self {
        Self {
            per_window,
            window,
            windows: Mutex::new(Windows {
                by_org: HashMap::new(),
                sweep_at: SWEEP_FROM,
            }),
        }
    }

    /// Takes one mark of `org`'s budget at `now`; `false` when this window's are spent.
    pub fn take(&self, org: Uuid, now: Instant) -> bool {
        let mut windows = self.windows.lock().unwrap_or_else(PoisonError::into_inner);
        // A map of every organization seen grows; the closed windows are dropped once it is large, and the next
        // sweep waits until the map has doubled, so many open windows do not cost a sweep on every call.
        if windows.by_org.len() >= windows.sweep_at {
            let window = self.window;
            windows
                .by_org
                .retain(|_, (start, _)| now.saturating_duration_since(*start) < window);
            windows.sweep_at = SWEEP_FROM.max(windows.by_org.len().saturating_mul(2));
        }
        let entry = windows.by_org.entry(org).or_insert((now, 0));
        if now.saturating_duration_since(entry.0) >= self.window {
            *entry = (now, 0);
        }
        if entry.1 < self.per_window {
            entry.1 += 1;
            true
        } else {
            false
        }
    }
}

/// Whether an answer marks its trace kept: an error body on an authenticated request, within its
/// organization's budget. Never for an answer given before a principal exists (no caller, `unauthenticated`,
/// `rate_limited`), so a caller cannot raise the sampling rate by sending failing requests.
pub(crate) fn kept(
    code: Option<ErrorCode>,
    org: Option<Uuid>,
    budget: &KeptBudget,
    now: Instant,
) -> bool {
    match (code, org) {
        (Some(ErrorCode::Unauthenticated | ErrorCode::RateLimited) | None, _) | (_, None) => false,
        (Some(_), Some(org)) => budget.take(org, now),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRACE: &str = "4bf92f3577b34da6a3ce929d0e0e4736";
    const SPAN: &str = "b7ad6b7169203331";

    #[test]
    fn a_well_formed_traceparent_keeps_its_ids() {
        let parsed = parse_traceparent(&format!("00-{TRACE}-{SPAN}-01"));
        assert_eq!(
            parsed,
            Some(ClientTrace {
                trace_id: TRACE.to_owned(),
                span_id: SPAN.to_owned()
            })
        );
        // A later version may carry more parts after a `-`.
        assert!(parse_traceparent(&format!("01-{TRACE}-{SPAN}-00-more")).is_some());
        assert!(parse_traceparent(&format!("01-{TRACE}-{SPAN}-00")).is_some());
    }

    #[test]
    fn a_traceparent_out_of_its_fixed_form_is_dropped() {
        for bad in [
            String::new(),
            format!("ff-{TRACE}-{SPAN}-01"),
            format!("00-{}-{SPAN}-01", "0".repeat(32)),
            format!("00-{TRACE}-{}-01", "0".repeat(16)),
            format!("00-{}-{SPAN}-01", TRACE.to_uppercase()),
            format!("00-{TRACE}-{SPAN}-01-more"),
            format!("01-{TRACE}-{SPAN}-01more"),
            format!("00-{TRACE}-{SPAN}-1"),
            format!("00-{TRACE}0-{SPAN}-01"),
            format!("0-{TRACE}-{SPAN}-01x"),
            format!("00-{TRACE}-{SPAN}-0g"),
            format!("00_{TRACE}_{SPAN}_01"),
            format!("00-{}-{SPAN}-01", &TRACE[..31]),
            "00-é4bf92f3577b34da6a3ce929d0e0e473-b7ad6b7169203331-01".to_owned(),
        ] {
            assert_eq!(parse_traceparent(&bad), None, "{bad:?}");
        }
    }

    #[tokio::test]
    async fn the_current_trace_is_the_request_s_and_stays_in_it()
    -> Result<(), krishiv_platform_types::SupportIdError> {
        assert_eq!(current(), None, "no request");
        let context = TraceContext::root(SupportId::from_bytes([7; 16])?);
        let (inside, spawned) = within(context, async {
            (current(), tokio::spawn(async { current() }).await)
        })
        .await;
        assert_eq!(inside, Some(context));
        assert!(matches!(spawned, Ok(None)), "a task of its own is outside");
        let carried = within(context, async {
            tokio::spawn(carry(async { current() })).await
        })
        .await;
        assert!(
            matches!(carried, Ok(Some(c)) if c == context),
            "unless it carries the trace"
        );
        let carried = tokio::spawn(carry(async { current() })).await;
        assert!(matches!(carried, Ok(None)), "none to carry");
        assert_eq!(current(), None);
        Ok(())
    }

    #[test]
    fn a_request_id_is_kept_only_when_well_formed() {
        assert_eq!(
            parse_client_request_id("req-1.a:B_c"),
            Some("req-1.a:B_c".to_owned()),
            "every character of [A-Za-z0-9._:-] is kept"
        );
        assert_eq!(
            parse_client_request_id("req/1"),
            None,
            "`/` is not in the set"
        );
        let longest = "a".repeat(MAX_CLIENT_REQUEST_ID);
        assert_eq!(parse_client_request_id(&longest), Some(longest.clone()));
        assert_eq!(parse_client_request_id(&format!("{longest}a")), None);
        assert_eq!(parse_client_request_id(""), None);
        assert_eq!(parse_client_request_id("a b"), None);
        assert_eq!(parse_client_request_id("a\u{e9}"), None);
    }

    #[test]
    fn the_outbound_traceparent_continues_our_trace() -> Result<(), Box<dyn std::error::Error>> {
        let support: SupportId = TRACE.parse()?;
        let context = TraceContext::root(support);
        let sent = context.traceparent();
        let parsed = parse_traceparent(sent.to_str()?).ok_or("not well formed")?;
        assert_eq!(parsed.trace_id, TRACE);
        assert_eq!(parsed.span_id, context.span_id.to_string());
        assert!(sent.to_str()?.ends_with("-01"));
        let mut headers = HeaderMap::new();
        context.inject(&mut headers);
        assert_eq!(headers.get(TRACEPARENT), Some(&sent));
        Ok(())
    }

    #[test]
    fn span_ids_are_fresh_and_never_zero() {
        let a = SpanId::new();
        assert_ne!(a, SpanId::default());
        assert_ne!(a.to_bytes(), [0; 8]);
        assert_eq!(format!("{a:?}").len(), 16);
    }

    #[test]
    fn the_kept_mark_needs_a_caller_an_error_and_budget() {
        let budget = KeptBudget::new(2, Duration::from_secs(60));
        let now = Instant::now();
        let org = Uuid::new_v4();
        let other = Uuid::new_v4();
        let denied = Some(ErrorCode::PermissionDenied);
        assert!(!kept(None, Some(org), &budget, now), "no error body");
        assert!(!kept(denied, None, &budget, now), "no principal");
        assert!(!kept(
            Some(ErrorCode::Unauthenticated),
            Some(org),
            &budget,
            now
        ));
        assert!(!kept(Some(ErrorCode::RateLimited), Some(org), &budget, now));
        assert!(kept(denied, Some(org), &budget, now));
        assert!(kept(Some(ErrorCode::NotFound), Some(org), &budget, now));
        assert!(!kept(denied, Some(org), &budget, now), "budget spent");
        assert!(kept(denied, Some(other), &budget, now), "per organization");
        let later = now + Duration::from_secs(60);
        assert!(kept(denied, Some(org), &budget, later), "a new window");
    }

    #[test]
    fn the_budget_drops_closed_windows_when_large() {
        let budget = KeptBudget::new(1, Duration::from_secs(60));
        let now = Instant::now();
        for _ in 0..SWEEP_FROM {
            assert!(budget.take(Uuid::new_v4(), now));
        }
        let later = now + Duration::from_secs(61);
        assert!(budget.take(Uuid::new_v4(), later));
        let windows = budget
            .windows
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        assert_eq!(windows.by_org.len(), 1);
        assert_eq!(windows.sweep_at, SWEEP_FROM);
    }

    #[test]
    fn a_header_sent_twice_is_dropped() {
        let one =
            HeaderValue::from_static("00-4bf92f3577b34da6a3ce929d0e0e4736-b7ad6b7169203331-01");
        let mut headers = HeaderMap::new();
        headers.append(TRACEPARENT, one.clone());
        headers.append(REQUEST_ID, HeaderValue::from_static("run-1"));
        let ids = client_ids(&headers);
        assert!(ids.client_trace_id.is_some() && ids.client_request_id.is_some());
        // Each header is judged alone: a repeated `traceparent` beside one `X-Request-Id` keeps the request id.
        let mut only_trace_twice = headers.clone();
        only_trace_twice.append(TRACEPARENT, one.clone());
        let ids = client_ids(&only_trace_twice);
        assert_eq!((ids.client_trace_id, ids.client_span_id), (None, None));
        assert_eq!(ids.client_request_id.as_deref(), Some("run-1"));
        headers.append(TRACEPARENT, one);
        headers.append(REQUEST_ID, HeaderValue::from_static("run-2"));
        let ids = client_ids(&headers);
        assert_eq!(
            (
                ids.client_trace_id,
                ids.client_span_id,
                ids.client_request_id
            ),
            (None, None, None)
        );
    }

    #[test]
    fn open_windows_put_the_next_sweep_off_until_the_map_doubles() {
        let budget = KeptBudget::new(1, Duration::from_secs(60));
        let now = Instant::now();
        for _ in 0..=SWEEP_FROM {
            assert!(budget.take(Uuid::new_v4(), now));
        }
        let windows = budget
            .windows
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        assert_eq!(windows.by_org.len(), SWEEP_FROM + 1);
        assert_eq!(
            windows.sweep_at,
            2 * SWEEP_FROM,
            "nothing closed, so the next sweep waits"
        );
    }
}
