// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A webhook delivery on the wire (`api.md` section 8a): its headers and signature, and when a failed one is
//! tried again.
//!
//! The signature is `v1=` and the hex of HMAC-SHA256, under the endpoint's secret, of the timestamp header, a
//! `.` and the body. During a rotation the header carries one value per secret, separated by a comma, so a
//! receiver verifies with whichever secret it holds.

use std::fmt::Write as _;
use std::time::Duration;

use hmac::{Hmac, KeyInit as _, Mac as _};
use http::header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use sha2::Sha256;

/// The header with the event's id: what a receiver drops a repeat by.
pub const EVENT_ID: HeaderName = HeaderName::from_static("krishiv-event-id");

/// The header with the send time, in seconds since the Unix epoch.
pub const TIMESTAMP: HeaderName = HeaderName::from_static("krishiv-timestamp");

/// The header with the signature.
pub const SIGNATURE: HeaderName = HeaderName::from_static("krishiv-signature");

/// How long a failing receiver is retried, from the first failed attempt since its last `2xx`.
pub const RETRY_WINDOW: Duration = Duration::from_secs(24 * 60 * 60);

/// The waits after the first failures; every later one is the last.
const BACKOFF_SECS: [u64; 7] = [10, 30, 60, 5 * 60, 15 * 60, 30 * 60, 60 * 60];

/// Why a delivery's headers could not be made. It never carries a secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SignError {
    /// No secret, or an empty one: the signature would prove nothing.
    #[error("a webhook delivery needs a non-empty signing secret")]
    NoSecret,
    /// The event's id is not text a header can carry.
    #[error("the event id cannot be sent in a header")]
    EventId,
}

/// The `Krishiv-Signature` value for `body` sent at `timestamp`: one `v1=` value for each of `secrets`, the
/// current one first.
///
/// # Errors
/// [`SignError::NoSecret`] when `secrets` is empty or holds an empty secret.
pub fn signature(secrets: &[&[u8]], timestamp: i64, body: &[u8]) -> Result<String, SignError> {
    if secrets.is_empty() || secrets.iter().any(|secret| secret.is_empty()) {
        return Err(SignError::NoSecret);
    }
    let mut value = String::new();
    for secret in secrets {
        let mut mac = <Hmac<Sha256>>::new_from_slice(secret).map_err(|_| SignError::NoSecret)?;
        mac.update(timestamp.to_string().as_bytes());
        mac.update(b".");
        mac.update(body);
        if !value.is_empty() {
            value.push(',');
        }
        value.push_str("v1=");
        for byte in mac.finalize().into_bytes() {
            // Writing to a `String` cannot fail.
            let _ = write!(value, "{byte:02x}");
        }
    }
    Ok(value)
}

/// The headers of one delivery: the JSON content type, the event's id, the send time and the signature.
///
/// # Errors
/// As [`signature`], and [`SignError::EventId`] for an id a header cannot carry.
pub fn headers(
    secrets: &[&[u8]],
    event_id: &str,
    timestamp: i64,
    body: &[u8],
) -> Result<HeaderMap, SignError> {
    let signature = signature(secrets, timestamp, body)?;
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(
        EVENT_ID,
        HeaderValue::from_str(event_id).map_err(|_| SignError::EventId)?,
    );
    headers.insert(TIMESTAMP, HeaderValue::from(timestamp));
    headers.insert(
        SIGNATURE,
        HeaderValue::from_str(&signature).map_err(|_| SignError::NoSecret)?,
    );
    Ok(headers)
}

/// How long to wait after the `failures`th failure in a row of one event (from 1), when `since_first` has passed
/// since the receiver began to fail. `None` ends the retries: the endpoint is then `failing`.
///
/// The last wait is shortened so that one attempt is made at the end of the window.
#[must_use]
pub fn retry_after(failures: u32, since_first: Duration) -> Option<Duration> {
    let left = RETRY_WINDOW.checked_sub(since_first)?;
    if left.is_zero() {
        return None;
    }
    let step = usize::try_from(failures.saturating_sub(1))
        .unwrap_or(usize::MAX)
        .min(BACKOFF_SECS.len() - 1);
    Some(Duration::from_secs(BACKOFF_SECS[step]).min(left))
}

#[cfg(test)]
mod tests {
    use super::*;

    const BODY: &[u8] = br#"{"id":"e1"}"#;
    // python3: hmac.new(secret, b'1700000000.{"id":"e1"}', hashlib.sha256).hexdigest()
    const CURRENT: &str = "v1=6a85cb117c993612a34c72b4cfb5a16baed25a80d26e298ce0e6671320fd07c8";
    const PREVIOUS: &str = "v1=b1a94e283628635ad00388d8d72b4c2b3698708216a67a541f2abc7e9173be74";

    #[test]
    fn the_signature_matches_the_fixed_vector() {
        let got = signature(&[b"whsec_test"], 1_700_000_000, BODY);
        assert_eq!(got.as_deref(), Ok(CURRENT));
    }

    #[test]
    fn a_rotation_signs_with_both_secrets() {
        let got = signature(&[b"whsec_test", b"whsec_old"], 1_700_000_000, BODY);
        assert_eq!(got, Ok(format!("{CURRENT},{PREVIOUS}")));
    }

    #[test]
    fn no_secret_or_an_empty_one_is_refused() {
        assert_eq!(signature(&[], 1, BODY), Err(SignError::NoSecret));
        assert_eq!(signature(&[b"a", b""], 1, BODY), Err(SignError::NoSecret));
    }

    #[test]
    fn the_headers_are_the_four_of_a_delivery() {
        let headers = headers(&[b"whsec_test"], "e1", 1_700_000_000, BODY).unwrap_or_default();
        let get = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
        assert_eq!(headers.len(), 4);
        assert_eq!(get("content-type"), Some("application/json"));
        assert_eq!(get("krishiv-event-id"), Some("e1"));
        assert_eq!(get("krishiv-timestamp"), Some("1700000000"));
        assert_eq!(get("krishiv-signature"), Some(CURRENT));
    }

    #[test]
    fn an_event_id_with_a_line_break_is_refused() {
        assert_eq!(
            headers(&[b"s"], "a\r\nx: y", 1, BODY),
            Err(SignError::EventId)
        );
    }

    #[test]
    fn retries_back_off_and_end_with_the_window() {
        let secs = Duration::from_secs;
        assert_eq!(retry_after(1, secs(0)), Some(secs(10)));
        assert_eq!(retry_after(2, secs(10)), Some(secs(30)));
        assert_eq!(retry_after(7, secs(4_000)), Some(secs(3_600)));
        assert_eq!(retry_after(u32::MAX, secs(40_000)), Some(secs(3_600)));
        let near_end = RETRY_WINDOW - secs(5);
        assert_eq!(retry_after(30, near_end), Some(secs(5)));
        assert_eq!(retry_after(30, RETRY_WINDOW), None);
        assert_eq!(retry_after(30, RETRY_WINDOW + secs(1)), None);
    }
}
