// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `Idempotency-Key` on `POST` (table `idempotency_keys`).
//!
//! **Reserve, then commit.** [`idempotency`] (the middleware, on every mounted `POST` that needs a credential)
//! reserves the key in a transaction of its own that commits the request's hash, a fresh `reservation_id` and a
//! 60-second lease, renewed every 20 seconds while the handler runs. The handler's change stores the answer in **its
//! own** transaction with [`commit`], which updates the row only `WHERE reservation_id = <its own> AND state =
//! 'reserved'` and rolls the whole change back when no row changed: a first handler slower than its lease and the
//! request that took the key over cannot both make the change. After the handler, the middleware deletes the
//! reservation if it is still `reserved`, so any answer whose change did not commit frees the key.
//!
//! The same key again: with the same request after it finished, the stored answer ([`StoredAnswer`]: status,
//! body, `Location` and `ETag`) with `Idempotency-Replayed: true` (for a `202` that is the operation, so no second
//! one starts); while the first runs with a live lease, `409 conflict`; with another request,
//! `422 idempotency_mismatch`. A key is kept 24 hours; an older row is taken over as if it were absent
//! (housekeeping deletes it later). One statement inserts the key or locks the row that holds it, so a second
//! request never finds the row gone between two statements.
//!
//! **An answer with a secret that is shown once** is never stored: its change stores [`StoredAnswer::shown_once`], and
//! the same key again is `409` [`ANSWER_SHOWN_ONCE`] with `Idempotency-Replayed: true`. Nothing is done a second time.
//!
//! A `POST` that needs no credential (sign-in), one whose body carries a secret
//! ([`crate::RouteEntry::secret_request`]) and one without the header are not touched. **A request that ends before
//! its answer** (the frame's deadline, or the client gone, both of which drop the handler) frees its key too: a
//! guard spawns the release when the middleware is dropped. A release is always safe: it deletes only a row still
//! `reserved` under its own `reservation_id`, so an answer stored first is kept, and a commit in flight holds the
//! row's lock until it has made the row `done`.

use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::extract::{FromRequestParts, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderName, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use krishiv_platform_store::clock::Clock;
use krishiv_platform_store::{Store, TenantTx};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode};
use uuid::Uuid;

use crate::caller::Caller;
use crate::db::{INTERNAL_MESSAGE, json, sql_error, store_error};
use crate::respond::HttpError;

/// The request header.
pub const IDEMPOTENCY_KEY: HeaderName = HeaderName::from_static("idempotency-key");
/// The header of a replayed answer.
pub const IDEMPOTENCY_REPLAYED: HeaderName = HeaderName::from_static("idempotency-replayed");
/// The longest key, in characters.
pub const MAX_KEY_LEN: usize = 255;
/// How long a reservation holds the key without a renewal.
pub const LEASE: Duration = Duration::from_secs(60);
/// How often the middleware renews a running request's lease.
pub const RENEW_EVERY: Duration = Duration::from_secs(20);

/// The class of the `409` that a retry gets when the first answer held a secret shown once.
pub const ANSWER_SHOWN_ONCE: &str = "KRISHIV_ANSWER_SHOWN_ONCE";

/// A key reserved for one request: what [`commit`] needs to store the answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reservation {
    org_id: Uuid,
    principal_id: Uuid,
    key: String,
    reservation_id: Uuid,
}

impl Reservation {
    /// The reservation's own id (fresh on every reservation and take-over).
    #[must_use]
    pub fn reservation_id(&self) -> Uuid {
        self.reservation_id
    }
}

/// The outcome of [`Idempotency::reserve`].
#[derive(Debug, Clone, PartialEq)]
pub enum Reserved {
    /// The key is this request's: run the handler.
    Fresh(Reservation),
    /// The same request finished before: answer with what it answered.
    Replay(StoredAnswer),
}

/// What a change answered, as [`commit`] stores it and a replay sends it again: the status, the body (none for a `204`),
/// and the two headers a client follows (`Location` of a `201` or `202`, `ETag` of a resource).
#[derive(Debug, Clone, PartialEq)]
pub struct StoredAnswer {
    /// The status.
    pub status: StatusCode,
    /// The body; `None` for an answer that has none (a `204`), which goes out without a body or `Content-Type`.
    pub body: Option<serde_json::Value>,
    /// `Location`, if the answer has one.
    pub location: Option<String>,
    /// `ETag`, if the answer has one (its text with the quotes, as sent).
    pub etag: Option<String>,
}

impl StoredAnswer {
    /// An answer with `status` and `body` and no header.
    #[must_use]
    pub fn new(status: StatusCode, body: serde_json::Value) -> Self {
        Self {
            status,
            body: Some(body),
            location: None,
            etag: None,
        }
    }

    /// An answer with `status`, no body and no header (a `204`).
    #[must_use]
    pub fn without_body(status: StatusCode) -> Self {
        Self {
            status,
            body: None,
            location: None,
            etag: None,
        }
    }

    /// What a change stores in place of an answer that holds a secret shown once: a retry is refused with
    /// [`ANSWER_SHOWN_ONCE`], and the secret is not kept in clear text.
    #[must_use]
    pub fn shown_once() -> Self {
        Self::without_body(StatusCode::CONFLICT)
    }

    /// The answer to a retry. No change answers `409` without a body, so that is [`StoredAnswer::shown_once`].
    fn replayed(self) -> Response {
        let mut response = if self.status == StatusCode::CONFLICT && self.body.is_none() {
            HttpError(
                ApiError::new(
                    ErrorCode::Conflict,
                    "This was done already. Its answer held a link or code that is shown once.",
                )
                .with_class(ANSWER_SHOWN_ONCE, None)
                .with_hint(
                    "If the answer was lost, send the request with another Idempotency-Key.",
                ),
            )
            .into_response()
        } else {
            self.into_response()
        };
        response
            .headers_mut()
            .insert(IDEMPOTENCY_REPLAYED, HeaderValue::from_static("true"));
        response
    }

    /// Sets `Location`.
    #[must_use]
    pub fn location(mut self, location: impl Into<String>) -> Self {
        self.location = Some(location.into());
        self
    }

    /// Sets `ETag` (its text with the quotes).
    #[must_use]
    pub fn etag(mut self, etag: impl Into<String>) -> Self {
        self.etag = Some(etag.into());
        self
    }
}

impl IntoResponse for StoredAnswer {
    fn into_response(self) -> Response {
        let mut response = match self.body {
            Some(body) => (self.status, axum::Json(body)).into_response(),
            None => self.status.into_response(),
        };
        for (name, value) in [(header::LOCATION, self.location), (header::ETAG, self.etag)] {
            if let Some(value) = value.and_then(|v| HeaderValue::from_str(&v).ok()) {
                response.headers_mut().insert(name, value);
            }
        }
        response
    }
}

/// The reservation, if any, of the request a handler serves. A handler that makes a change passes it to
/// [`commit`].
#[derive(Debug, Clone, Default)]
pub struct IdempotentRequest(pub Option<Reservation>);

impl<S: Send + Sync> FromRequestParts<S> for IdempotentRequest {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Ok(Self(parts.extensions.get::<Reservation>().cloned()))
    }
}

/// The keys' store and the clock their leases are read by. Cheap to clone.
#[derive(Debug, Clone)]
pub struct Idempotency {
    store: Store,
    clock: Arc<dyn Clock>,
}

/// The clock's time in microseconds since the epoch: times cross to the database as a number and are compared
/// there (`to_timestamp($n::bigint::float8 / 1000000)`), so the clock of decisions, not the database's,
/// says whether a lease is live.
fn micros(clock: &dyn Clock) -> i64 {
    clock.now().as_microsecond()
}

/// [`LEASE`] in microseconds.
const LEASE_MICROS: i64 = 60_000_000;

impl Idempotency {
    /// The keys of `store`, with leases read by `clock`.
    #[must_use]
    pub fn new(store: Store, clock: Arc<dyn Clock>) -> Self {
        Self { store, clock }
    }

    /// Reserves `key` of `caller` for `request` (the method, the path with its query and the body), or says why
    /// not. Commits in a transaction of its own.
    ///
    /// # Errors
    /// `409 conflict` while the key's first request runs with a live lease; `422 idempotency_mismatch` when the
    /// key was used with another request; `500 internal` when the store refuses.
    pub async fn reserve(
        &self,
        caller: Caller,
        key: &str,
        request: &[u8],
    ) -> Result<Reserved, ApiError> {
        let mut tx = self
            .store
            .organization(caller.org_id)
            .await
            .map_err(store_error)?;
        let reservation = Reservation {
            org_id: caller.org_id,
            principal_id: caller.principal_id,
            key: key.to_owned(),
            reservation_id: Uuid::new_v4(),
        };
        let now = micros(self.clock.as_ref());
        let lease = now.saturating_add(LEASE_MICROS);
        // One statement inserts the key or locks the row holding it (`DO UPDATE` of nothing, so `RETURNING` gives
        // the row either way): no other request's release can delete it between a refused insert and a read.
        // The row is this request's when it carries this request's fresh `reservation_id`.
        let row = sqlx::query!(
            "INSERT INTO idempotency_keys AS k \
             (org_id, principal_id, key, request_hash, state, reservation_id, lease_until) \
             VALUES ($1, $2, $3, sha256($4), 'reserved', $5, to_timestamp($6::bigint::float8 / 1000000)) \
             ON CONFLICT (org_id, principal_id, key) DO UPDATE SET key = k.key \
             RETURNING k.reservation_id = $5 AS \"fresh!\", k.request_hash = sha256($4) AS \"same!\", k.state, \
             k.status, k.location, k.etag, k.answer::text AS answer, \
             k.lease_until > to_timestamp($7::bigint::float8 / 1000000) AS \"live!\", \
             k.created_at <= now() - interval '24 hours' AS \"expired!\"",
            reservation.org_id,
            reservation.principal_id,
            reservation.key,
            request,
            reservation.reservation_id,
            lease,
            now,
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(sql_error)?;
        let outcome = if row.fresh {
            Ok(Reserved::Fresh(reservation))
        } else {
            if row.expired {
                sqlx::query!(
                    "UPDATE idempotency_keys SET request_hash = sha256($4), state = 'reserved', \
                          reservation_id = $5, lease_until = to_timestamp($6::bigint::float8 / 1000000), status = NULL, \
                     location = NULL, etag = NULL, answer = NULL, created_at = now() \
                     WHERE org_id = $1 AND principal_id = $2 AND key = $3",
                    reservation.org_id,
                    reservation.principal_id,
                    reservation.key,
                    request,
                    reservation.reservation_id,
                    lease,
                )
                .execute(&mut *tx)
                .await
                .map_err(sql_error)?;
                Ok(Reserved::Fresh(reservation))
            } else if !row.same {
                Err(ApiError::new(
                    ErrorCode::IdempotencyMismatch,
                    "This Idempotency-Key was used with another request.",
                ))
            } else if row.state == "done" {
                let status = row
                    .status
                    .and_then(|s| u16::try_from(s).ok())
                    .and_then(|s| StatusCode::from_u16(s).ok())
                    .ok_or_else(|| {
                        ApiError::new(ErrorCode::Internal, INTERNAL_MESSAGE)
                            .with_cause("a stored answer without a status")
                    })?;
                let body = json(row.answer.as_deref())?;
                Ok(Reserved::Replay(StoredAnswer {
                    status,
                    body,
                    location: row.location,
                    etag: row.etag,
                }))
            } else if row.live {
                Err(ApiError::new(
                    ErrorCode::Conflict,
                    "A request with this Idempotency-Key is still running.",
                )
                .with_hint("Retry after it finishes."))
            } else {
                sqlx::query!(
                    "UPDATE idempotency_keys SET reservation_id = $4, \
                     lease_until = to_timestamp($5::bigint::float8 / 1000000) \
                     WHERE org_id = $1 AND principal_id = $2 AND key = $3",
                    reservation.org_id,
                    reservation.principal_id,
                    reservation.key,
                    reservation.reservation_id,
                    lease,
                )
                .execute(&mut *tx)
                .await
                .map_err(sql_error)?;
                Ok(Reserved::Fresh(reservation))
            }
        };
        tx.commit().await.map_err(store_error)?;
        outcome
    }

    /// Moves the lease of a running request on by [`LEASE`]. `false` when the reservation is no longer the key's
    /// (taken over, or its answer stored).
    ///
    /// # Errors
    /// `500 internal` when the store refuses.
    pub async fn renew(&self, reservation: &Reservation) -> Result<bool, ApiError> {
        let lease = micros(self.clock.as_ref()).saturating_add(LEASE_MICROS);
        let mut tx = self
            .store
            .organization(reservation.org_id)
            .await
            .map_err(store_error)?;
        let renewed = sqlx::query!(
            "UPDATE idempotency_keys SET lease_until = to_timestamp($5::bigint::float8 / 1000000) \
             WHERE org_id = $1 AND principal_id = $2 AND key = $3 AND reservation_id = $4 AND state = 'reserved'",
            reservation.org_id,
            reservation.principal_id,
            reservation.key,
            reservation.reservation_id,
            lease,
        )
        .execute(&mut *tx)
        .await
        .map_err(sql_error)?;
        tx.commit().await.map_err(store_error)?;
        Ok(renewed.rows_affected() == 1)
    }

    /// Frees the key if this reservation still holds it unanswered (the change did not commit). A stored answer
    /// and a take-over are left alone.
    ///
    /// # Errors
    /// `500 internal` when the store refuses.
    pub async fn release(&self, reservation: &Reservation) -> Result<(), ApiError> {
        let mut tx = self
            .store
            .organization(reservation.org_id)
            .await
            .map_err(store_error)?;
        sqlx::query!(
            "DELETE FROM idempotency_keys \
             WHERE org_id = $1 AND principal_id = $2 AND key = $3 AND reservation_id = $4 AND state = 'reserved'",
            reservation.org_id,
            reservation.principal_id,
            reservation.key,
            reservation.reservation_id,
        )
        .execute(&mut *tx)
        .await
        .map_err(sql_error)?;
        tx.commit().await.map_err(store_error)
    }
}

/// Commits a change's transaction with its answer ([`store_answer`]), or rolls it back when the answer is refused.
/// A change that leaves a record when it fails calls [`store_answer`] in its [`crate::audited::Attempt`] instead.
///
/// # Errors
/// Those of [`store_answer`]; `500 internal` when the store refuses the commit.
pub async fn commit(
    mut tx: TenantTx,
    reservation: Option<&Reservation>,
    answer: &StoredAnswer,
) -> Result<(), ApiError> {
    if let Err(refused) = store_answer(&mut tx, reservation, answer).await {
        tx.rollback().await.map_err(store_error)?;
        return Err(refused);
    }
    tx.commit().await.map_err(store_error)
}

/// Stores a change's answer (status, body, `Location`, `ETag`) under the request's reservation, in the change's own
/// transaction; nothing when the request had none. **An error means the change must not commit.**
///
/// # Errors
/// `409 conflict` when the key was taken over; `500 internal` when the store refuses, or when the answer's
/// `Location` or `ETag` is not a valid header value (so the bad header surfaces at the first answer, not at a replay
/// that would drop it).
pub async fn store_answer(
    tx: &mut TenantTx,
    reservation: Option<&Reservation>,
    answer: &StoredAnswer,
) -> Result<(), ApiError> {
    let bad_header = [("Location", &answer.location), ("ETag", &answer.etag)]
        .into_iter()
        .find(|(_, value)| {
            value
                .as_deref()
                .is_some_and(|v| HeaderValue::from_str(v).is_err())
        });
    if let Some((name, _)) = bad_header {
        return Err(
            ApiError::new(ErrorCode::Internal, INTERNAL_MESSAGE).with_cause(
                Cause::new("an answer's ")
                    .words(name)
                    .words(" is not a valid header value"),
            ),
        );
    }
    if let Some(reservation) = reservation {
        let stored = sqlx::query!(
            "UPDATE idempotency_keys SET state = 'done', status = $5, answer = $6::text::jsonb, location = $7, \
             etag = $8 \
             WHERE org_id = $1 AND principal_id = $2 AND key = $3 AND reservation_id = $4 AND state = 'reserved'",
            reservation.org_id,
            reservation.principal_id,
            reservation.key,
            reservation.reservation_id,
            i16::try_from(answer.status.as_u16()).unwrap_or(500),
            answer.body.as_ref().map(ToString::to_string),
            answer.location.as_deref(),
            answer.etag.as_deref(),
        )
        .execute(&mut **tx)
        .await
        .map_err(sql_error)?;
        if stored.rows_affected() != 1 {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                "This request's Idempotency-Key was taken over by a later request; nothing was changed.",
            ));
        }
    }
    Ok(())
}

/// Puts `body` in place of the body that [`store_answer`] stored under this reservation. For work that cannot be taken
/// back and is not the database's (an email): the change commits first with an answer that says the end is not known,
/// so a retry never repeats the work, and this gives the retry the end once there is one. Nothing when the key is no
/// longer this request's.
///
/// # Errors
/// `500 internal` when the store refuses.
pub async fn replace_answer(
    tx: &mut TenantTx,
    reservation: &Reservation,
    body: &serde_json::Value,
) -> Result<(), ApiError> {
    sqlx::query(
        "UPDATE idempotency_keys SET answer = $5::text::jsonb \
         WHERE org_id = $1 AND principal_id = $2 AND key = $3 AND reservation_id = $4 AND state = 'done'",
    )
    .bind(reservation.org_id)
    .bind(reservation.principal_id)
    .bind(&reservation.key)
    .bind(reservation.reservation_id)
    .bind(body.to_string())
    .execute(&mut **tx)
    .await
    .map(|_| ())
    .map_err(sql_error)
}

/// What [`idempotency`] hashes: the method, the path with its query, and the body.
fn request_bytes(method: &Method, path: &str, body: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(method.as_str().len() + path.len() + body.len() + 2);
    bytes.extend_from_slice(method.as_str().as_bytes());
    bytes.push(b' ');
    bytes.extend_from_slice(path.as_bytes());
    bytes.push(b'\n');
    bytes.extend_from_slice(body);
    bytes
}

fn key_text(value: &HeaderValue) -> Result<&str, ApiError> {
    value
        .to_str()
        .ok()
        .filter(|k| {
            !k.is_empty() && k.len() <= MAX_KEY_LEN && k.bytes().all(|b| b.is_ascii_graphic())
        })
        .ok_or_else(|| {
            ApiError::new(
                ErrorCode::InvalidRequest,
                "Idempotency-Key is 1 to 255 visible ASCII characters (no space or tab).",
            )
        })
}

/// The middleware: reserve, run the handler while renewing the lease, then free an unanswered reservation. It
/// buffers the body up to `limit`, the `POST` entry's own ([`crate::RouteEntry::body_limit`]).
pub async fn idempotency(
    State((keys, limit)): State<(Idempotency, usize)>,
    request: Request,
    next: Next,
) -> Response {
    if request.method() != Method::POST {
        return next.run(request).await;
    }
    let Some(caller) = request.extensions().get::<Caller>().copied() else {
        return next.run(request).await;
    };
    let Some(value) = request.headers().get(&IDEMPOTENCY_KEY).cloned() else {
        return next.run(request).await;
    };
    let key = match key_text(&value) {
        Ok(key) => key.to_owned(),
        Err(error) => return HttpError(error).into_response(),
    };
    let (mut parts, body) = request.into_parts();
    let Ok(body) = to_bytes(body, limit).await else {
        return HttpError(ApiError::payload_too_large()).into_response();
    };
    let path = parts
        .uri
        .path_and_query()
        .map_or_else(|| parts.uri.path(), |p| p.as_str());
    let hashed = request_bytes(&parts.method, path, &body);
    let reservation = match keys.reserve(caller, &key, &hashed).await {
        Ok(Reserved::Fresh(reservation)) => reservation,
        Ok(Reserved::Replay(answer)) => {
            return answer.replayed();
        }
        Err(error) => return HttpError(error).into_response(),
    };
    parts.extensions.insert(reservation.clone());
    // Frees the key if this future is dropped before the handler answered (the deadline, a client gone).
    let mut guard = ReleaseOnDrop(Some((keys.clone(), reservation.clone())));
    let run = next.run(Request::from_parts(parts, Body::from(body)));
    tokio::pin!(run);
    let start = tokio::time::Instant::now() + RENEW_EVERY;
    let mut renewals = tokio::time::interval_at(start, RENEW_EVERY);
    let response = loop {
        tokio::select! {
            response = &mut run => break response,
            _ = renewals.tick() => {
                // A failed renewal leaves the lease to run out; the commit-time check keeps the change single.
                let _ = keys.renew(&reservation).await;
            }
        }
    };
    // A failed release leaves the key to its lease; dropped in the middle, the guard releases again.
    let _ = keys.release(&reservation).await;
    guard.0 = None;
    response
}

/// Releases a reservation from a task of its own when dropped while still holding one: the handler was dropped
/// before it answered, so its change did not commit through [`commit`] (or committed first, which the release
/// leaves alone).
struct ReleaseOnDrop(Option<(Idempotency, Reservation)>);

impl Drop for ReleaseOnDrop {
    fn drop(&mut self) {
        if let Some((keys, reservation)) = self.0.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            // A failed release leaves the key to its lease.
            runtime.spawn(async move {
                let _ = keys.release(&reservation).await;
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hashed_bytes_separate_method_path_and_body() {
        assert_eq!(
            request_bytes(&Method::POST, "/api/v1/org/x?a=1", b"{}"),
            b"POST /api/v1/org/x?a=1\n{}".to_vec()
        );
    }

    #[test]
    fn a_key_is_one_to_255_characters_of_header_text() {
        assert!(key_text(&HeaderValue::from_static("k-1")).is_ok());
        assert!(key_text(&HeaderValue::from_static("")).is_err());
        let long = "a".repeat(MAX_KEY_LEN + 1);
        assert!(
            key_text(&HeaderValue::from_str(&long).unwrap_or(HeaderValue::from_static("")))
                .is_err()
        );
        let longest = "a".repeat(MAX_KEY_LEN);
        assert!(
            key_text(&HeaderValue::from_str(&longest).unwrap_or(HeaderValue::from_static("")))
                .is_ok()
        );
        assert!(
            key_text(&HeaderValue::from_bytes(b"\xff").unwrap_or(HeaderValue::from_static("")))
                .is_err()
        );
        assert!(key_text(&HeaderValue::from_static("a b")).is_err());
        assert!(key_text(&HeaderValue::from_static("a\tb")).is_err());
    }

    #[test]
    fn the_document_states_the_key_rule() {
        // The header's schema pattern is `^[!-~]{1,255}$`: a one-byte key passes exactly when its byte is in
        // `!`..=`~`, so a key the document allows is never refused here (live scan ST202).
        assert_eq!(
            krishiv_platform_http::openapi::IDEMPOTENCY_KEY_PATTERN,
            "^[!-~]{1,255}$"
        );
        for b in 0..=u8::MAX {
            let accepted = HeaderValue::from_bytes(&[b])
                .ok()
                .is_some_and(|v| key_text(&v).is_ok());
            assert_eq!(accepted, (b'!'..=b'~').contains(&b), "key byte {b:#04x}");
        }
    }
}
