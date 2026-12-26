// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! `POST /api/v1/w/{ws}/computes/{compute}/events:report`: a registered compute's engine posts its query events
//! ([`crate::report`]).
//!
//! The route is on the public listener and has its own authentication: a report token in `Authorization`, and nothing
//! else. A session, a cookie or any other token kind is a missing report token. Every refusal of a token is the same
//! `401`: unknown, revoked, expired, of a deleted compute, or of another compute than the path's.
//!
//! The order is cheap first: the address's limit, the token, the compute's limit, the headers, then the body, which is
//! measured while it arrives and read as events only when it is whole.

use std::collections::HashMap;
use std::future::poll_fn;
use std::hash::Hash;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::body::{Body, HttpBody};
use axum::extract::connect_info::ConnectInfo;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, Request};
use axum::http::header::AUTHORIZATION;
use axum::http::{HeaderMap, StatusCode};
use krishiv_platform_api::openapi::{Answer, Doc};
use krishiv_platform_api::{
    ApiRouter, Audit, Credential, HttpError, Method, MountError, RouteEntry, store_error,
};
use krishiv_platform_store::report_token;
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ComputeId, ErrorCode, PlatformId, WorkspaceId};
use uuid::Uuid;

use crate::report::{Report, ReportError, Reporter, Span, deliver};
use crate::serve::{IngestService, api_error};

/// The largest body of a report.
pub const MAX_BYTES: usize = 4 * 1024 * 1024;

/// The most events (lines that are not blank) of a report.
pub const MAX_EVENTS: usize = 500;

/// How long one report may take.
pub const DEADLINE: Duration = Duration::from_secs(30);

/// Reports a second from one compute.
pub const PER_COMPUTE: u32 = 10;

/// Reports a second from one address *(mine)*: ten computes behind one address at their own limit.
pub const PER_ADDRESS: u32 = 100;

/// The most keys one limit keeps.
const MAX_KEYS: usize = 65_536;

/// `POST /api/v1/w/{ws}/computes/{compute}/events:report`. It leaves no audit record: the records are the engine's
/// own, and the token that brought them has one.
pub static REPORT: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/computes/{compute}/events:report",
    Credential::Public,
    Audit::ReadNotRecorded,
)
.phase(2)
.body_limit(MAX_BYTES)
.deadline(DEADLINE)
.bytes_body("application/x-ndjson")
.doc(Doc {
    operation_id: "report_compute_events",
    summary: "Takes the query events a registered compute's engine reports, one JSON event a line, with a report \
              token of that compute (`Authorization: Bearer`) and the headers `Krishiv-Ring`, `Krishiv-From` and \
              `Krishiv-To`: at most 500 events and 4 MiB.",
    request: None,
    answers: &[Answer::empty(204, "The events are stored, or were before.")],
});

/// The module's entries.
#[must_use]
pub fn report_entries() -> Vec<&'static RouteEntry> {
    vec![&REPORT]
}

/// How many requests of one key came in the second that began at its first.
#[derive(Debug)]
struct Limit<K> {
    a_second: u32,
    keys: Mutex<HashMap<K, (Instant, u32)>>,
}

impl<K: Eq + Hash> Limit<K> {
    fn new(a_second: u32) -> Self {
        Self {
            a_second,
            keys: Mutex::new(HashMap::new()),
        }
    }

    /// Counts a request of `key` at `now`; false when its second is full.
    fn take(&self, key: K, now: Instant) -> bool {
        const SECOND: Duration = Duration::from_secs(1);
        let mut keys = self.keys.lock().unwrap_or_else(PoisonError::into_inner);
        if keys.len() >= MAX_KEYS && !keys.contains_key(&key) {
            keys.retain(|_, (began, _)| now.saturating_duration_since(*began) < SECOND);
            if keys.len() >= MAX_KEYS {
                return false;
            }
        }
        let (began, count) = keys.entry(key).or_insert((now, 0));
        if now.saturating_duration_since(*began) >= SECOND {
            (*began, *count) = (now, 0);
        }
        if *count >= self.a_second {
            return false;
        }
        *count += 1;
        true
    }
}

/// The address a limit counts: an IPv4 address, or an IPv6 address's `/64`.
fn counted(address: IpAddr) -> IpAddr {
    match address.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6((u128::from(v6) & !u128::from(u64::MAX)).into()),
        v4 @ IpAddr::V4(_) => v4,
    }
}

/// The two limits, shared by the route's clones.
#[derive(Debug)]
struct Limits {
    address: Limit<Option<IpAddr>>,
    compute: Limit<Uuid>,
}

/// The one answer to every token that is not taken.
fn not_taken() -> ApiError {
    ApiError::new(
        ErrorCode::Unauthenticated,
        "This needs a live report token of the compute in the address.",
    )
    .with_hint("Copy the address from the compute's page, and make a new report token there if this one is not live.")
}

fn too_many() -> ApiError {
    ApiError::new(
        ErrorCode::RateLimited,
        "Too many reports. Wait, then try again.",
    )
    .with_retry_after(1)
}

/// The report token of `headers`: exactly one `Authorization`, of the `Bearer` scheme.
fn token_of(headers: &HeaderMap) -> Option<&str> {
    let mut values = headers.get_all(AUTHORIZATION).iter();
    let (value, None) = (values.next()?, values.next()) else {
        return None;
    };
    let (scheme, text) = value.to_str().ok()?.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| text.trim())
}

/// The bytes the batch covers, from its headers.
fn span_of(headers: &HeaderMap) -> Result<Span, ApiError> {
    let text = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| {
                ApiError::new(
                    ErrorCode::InvalidRequest,
                    format!("The header `{name}` is missing or is not text."),
                )
            })
    };
    Span::new(
        text("Krishiv-Ring")?,
        text("Krishiv-From")?,
        text("Krishiv-To")?,
    )
    .map_err(|e| {
        ApiError::new(
            ErrorCode::InvalidRequest,
            format!("The report's headers: {e}."),
        )
    })
}

/// Counts the lines that are not blank as their bytes arrive.
#[derive(Debug, Default)]
struct Lines {
    count: usize,
    /// Whether the line being read has a byte that is not white space, so it was counted.
    in_event: bool,
}

impl Lines {
    fn read(&mut self, bytes: &[u8]) {
        for byte in bytes {
            if *byte == b'\n' {
                self.in_event = false;
            } else if !self.in_event && !byte.is_ascii_whitespace() {
                self.in_event = true;
                self.count += 1;
            }
        }
    }
}

/// The body, refused at the first byte past [`MAX_BYTES`] or the first event past [`MAX_EVENTS`].
async fn read(mut body: Body) -> Result<Vec<u8>, ApiError> {
    let mut whole = Vec::new();
    let mut lines = Lines::default();
    while let Some(frame) = poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await {
        let frame = frame.map_err(|_| {
            ApiError::new(
                ErrorCode::InvalidRequest,
                "The request body ended before it was whole.",
            )
        })?;
        let Ok(bytes) = frame.into_data() else {
            continue;
        };
        lines.read(&bytes);
        if whole.len() + bytes.len() > MAX_BYTES || lines.count > MAX_EVENTS {
            return Err(ApiError::payload_too_large());
        }
        whole.extend_from_slice(&bytes);
    }
    Ok(whole)
}

/// The API's answer to a delivery that was not taken.
fn refusal(error: ReportError) -> ApiError {
    match error {
        ReportError::DeadToken => not_taken(),
        ReportError::OtherCompute(named) => ApiError::new(
            ErrorCode::PermissionDenied,
            "A record names another compute.",
        )
        // The text is the record's own, so only its length is written.
        .with_cause(
            Cause::new("a reported record names another compute, in ")
                .number(named.len())
                .words(" bytes"),
        ),
        ReportError::NewRings { retry_after } => ApiError::new(
            ErrorCode::RateLimited,
            "The compute started too many event rings in this hour.",
        )
        .with_retry_after(retry_after),
        ReportError::RowsToday { retry_after } => ApiError::new(
            ErrorCode::RateLimited,
            "The compute reported its most queries for this UTC day.",
        )
        .with_retry_after(retry_after),
        ReportError::Ingest(e) => api_error(e),
    }
}

/// The compute whose token `headers` present, when the path names it.
async fn reporter(
    service: &IngestService,
    path: Result<Path<(String, String)>, PathRejection>,
    headers: &HeaderMap,
) -> Result<Reporter, ApiError> {
    let hash = token_of(headers)
        .and_then(report_token::hash_of)
        .ok_or_else(not_taken)?;
    let found = service
        .store()
        .report_token(&hash)
        .await
        .map_err(store_error)?
        .ok_or_else(not_taken)?;
    let Path((ws, compute)) = path.map_err(|_| not_taken())?;
    let named = ws
        .parse::<WorkspaceId>()
        .is_ok_and(|id| id.as_uuid() == found.workspace_id)
        && compute
            .parse::<ComputeId>()
            .is_ok_and(|id| id.as_uuid() == found.compute_id);
    if !named {
        return Err(not_taken());
    }
    Ok(Reporter {
        org_id: found.org_id,
        workspace_id: found.workspace_id,
        compute_id: found.compute_id,
        token_id: found.token_id,
    })
}

/// Takes one report.
async fn take(
    service: &IngestService,
    limits: &Limits,
    path: Result<Path<(String, String)>, PathRejection>,
    request: Request,
) -> Result<(), ApiError> {
    // The listener's rule for forwarded addresses has already put the client's address here.
    let address = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(peer)| counted(peer.ip()));
    if !limits.address.take(address, Instant::now()) {
        return Err(too_many());
    }
    let reporter = reporter(service, path, request.headers()).await?;
    if !limits.compute.take(reporter.compute_id, Instant::now()) {
        return Err(too_many());
    }
    let span = span_of(request.headers())?;
    let body = read(request.into_body()).await?;
    // A line that is not UTF-8 is one unreadable line, not an unreadable batch.
    let report =
        Report::parse(&String::from_utf8_lossy(&body), reporter.compute_id).map_err(refusal)?;
    let window = service.window().await.map_err(store_error)?;
    let written = deliver(service.store(), &reporter, &span, report, window)
        .await
        .map_err(refusal)?;
    service.counters().update(|t| t.add(&written));
    Ok(())
}

/// Mounts [`REPORT`] on the public `router`, answered by `service`.
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount_report<S>(
    router: ApiRouter<S>,
    service: &IngestService,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let service = service.clone();
    let limits = Arc::new(Limits {
        address: Limit::new(PER_ADDRESS),
        compute: Limit::new(PER_COMPUTE),
    });
    router.mount(
        &REPORT,
        move |path: Result<Path<(String, String)>, PathRejection>, request: Request| async move {
            match take(&service, &limits, path, request).await {
                Ok(()) => Ok(StatusCode::NO_CONTENT),
                Err(error) => {
                    service.counters().update(|t| {
                        if error.code() == ErrorCode::Unauthenticated {
                            t.refused_tokens += 1;
                        } else {
                            t.refused += 1;
                        }
                    });
                    Err(HttpError(error))
                }
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn a_limit_takes_its_count_in_a_second_and_again_in_the_next() {
        let limit = Limit::new(2);
        let now = Instant::now();
        assert!(limit.take(1, now));
        assert!(limit.take(1, now));
        assert!(!limit.take(1, now));
        assert!(limit.take(2, now), "another key has its own count");
        assert!(limit.take(1, now + Duration::from_secs(1)));
    }

    #[test]
    fn an_ipv6_address_is_counted_by_its_64() {
        let of = |text: &str| text.parse::<IpAddr>().map(counted).ok();
        assert_eq!(of("2001:db8::1"), of("2001:db8::2"));
        assert_ne!(of("2001:db8::1"), of("2001:db8:0:1::1"));
        assert_ne!(of("192.0.2.1"), of("192.0.2.2"));
        assert_eq!(of("::ffff:192.0.2.1"), of("192.0.2.1"));
    }

    #[test]
    fn only_one_bearer_header_is_a_token() {
        let mut headers = HeaderMap::new();
        assert_eq!(token_of(&headers), None);
        headers.insert(AUTHORIZATION, HeaderValue::from_static("bearer krpt_x"));
        assert_eq!(token_of(&headers), Some("krpt_x"));
        headers.append(AUTHORIZATION, HeaderValue::from_static("Bearer krpt_y"));
        assert_eq!(token_of(&headers), None);
    }

    #[test]
    fn lines_are_counted_across_chunks_and_blank_ones_are_not() {
        let mut lines = Lines::default();
        for chunk in [&b"{\"a\""[..], b":1}\n", b"\n  \r\n", b"{}"] {
            lines.read(chunk);
        }
        assert_eq!(lines.count, 2);
    }

    #[tokio::test]
    async fn a_body_is_refused_past_its_events_or_its_bytes() {
        let status = |e: ApiError| e.status();
        assert!(read(Body::from("{}\n".repeat(MAX_EVENTS))).await.is_ok());
        let events = read(Body::from("{}\n".repeat(MAX_EVENTS + 1))).await;
        assert_eq!(events.map_err(status), Err(413));
        assert!(read(Body::from(vec![b' '; MAX_BYTES])).await.is_ok());
        let bytes = read(Body::from(vec![b' '; MAX_BYTES + 1])).await;
        assert_eq!(bytes.map_err(status), Err(413));
    }
}
