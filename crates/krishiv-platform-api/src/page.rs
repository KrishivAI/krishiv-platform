// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Page tokens (`api.md` section 1 item 3): what a `next_page_token` carries and the checks on the way back in.
//! The types of a page are `krishiv_platform_types::page`'s.
//!
//! A token carries the sort key of the page's last item (the list's stated total order, ending in the id, so no
//! two items share one and an insert or delete between pages neither repeats nor skips an item), the list's
//! filters, and when it was issued. Back in, it is `400 invalid_request` on the field `page_token` when it is not
//! a token of this format, names other filters than the request's, or is older than [`TOKEN_LIFETIME`]. A token
//! issued up to [`CLOCK_SKEW`] in the future counts as just issued: the replica that wrote it may have a clock a
//! little ahead of the one that reads it.
//!
//! The token is opaque to clients, not secret: it is not signed, because it is not a credential. Every page is
//! read under the caller's own access check, so an edited token reaches no item the caller could not list from
//! the start; the filter and age checks are there so a client's mistake (a token reused with other filters, a
//! tab left open for a day) is refused instead of answered with a wrong page. It is text a server of any
//! replica reads alike: nothing in it depends on the process that wrote it.

use std::fmt::Write as _;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_types::{ApiError, FieldProblem, PageToken};
use serde::{Deserialize, Serialize};

/// How long a token is good for.
pub const TOKEN_LIFETIME: SignedDuration = SignedDuration::from_hours(24);

/// How far ahead of the reader's clock another replica's clock may be: a token issued less than this in the
/// future is good (its age counts as zero); one issued further ahead is refused as not this server's. NTP keeps
/// replicas within milliseconds; five minutes leaves room for a clock that has not converged yet.
pub const CLOCK_SKEW: SignedDuration = SignedDuration::from_mins(5);

/// The query parameters that page a list, which are not its filters.
const PAGING: [&str; 2] = ["page_size", "page_token"];

/// The format's version, the first field of every token.
const FORMAT: u8 = 1;

/// What a token carries.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Body {
    /// [`FORMAT`].
    v: u8,
    /// The sort key of the last item of the page, one value a field of the list's order.
    k: Vec<serde_json::Value>,
    /// The filters, as [`filters_of`] writes them.
    f: String,
    /// When it was issued, microseconds since the epoch.
    t: i64,
}

/// A list's filters from a request's query: every pair but the paging ones, sorted, so the same filters in
/// another order are the same filters. The text of each pair is kept as sent.
#[must_use]
pub fn filters_of(query: Option<&str>) -> String {
    let mut pairs: Vec<&str> = query
        .unwrap_or_default()
        .split('&')
        .filter(|pair| !pair.is_empty())
        .filter(|pair| {
            let name = pair.split_once('=').map_or(*pair, |(name, _)| name);
            !PAGING.contains(&name)
        })
        .collect();
    pairs.sort_unstable();
    pairs.join("&")
}

/// The token for the page after the one whose last item has the sort key `after`, for a list read with
/// `filters` ([`filters_of`]) at `now`.
#[must_use]
pub fn encode(after: Vec<serde_json::Value>, filters: &str, now: Timestamp) -> PageToken {
    let body = Body {
        v: FORMAT,
        k: after,
        f: filters.to_owned(),
        t: now.as_microsecond(),
    };
    // Serializing values that came from JSON cannot fail; an empty token would be refused on the way back in.
    let text = serde_json::to_vec(&body).unwrap_or_default();
    let mut token = String::with_capacity(text.len() * 2);
    for byte in text {
        let _ = write!(token, "{byte:02x}");
    }
    PageToken::new(token)
}

/// The sort key a token resumes after, for a request with `filters` ([`filters_of`]) at `now`.
///
/// # Errors
/// `400 invalid_request` on the field `page_token`: not a token of this server, issued for other filters, or
/// older than [`TOKEN_LIFETIME`] (or issued more than [`CLOCK_SKEW`] in the future).
pub fn decode(
    token: &PageToken,
    filters: &str,
    now: Timestamp,
) -> Result<Vec<serde_json::Value>, ApiError> {
    let body: Body = unhex(token.as_str())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .filter(|b: &Body| b.v == FORMAT)
        .ok_or_else(|| {
            refused(
                "The page token is not one this server wrote.",
                "is not valid",
            )
        })?;
    if body.f != filters {
        return Err(refused(
            "The page token was issued for other filters.",
            "was issued for other filters",
        ));
    }
    let issued = Timestamp::from_microsecond(body.t).map_err(|_| {
        refused(
            "The page token is not one this server wrote.",
            "is not valid",
        )
    })?;
    let age = now.duration_since(issued);
    if age < -CLOCK_SKEW {
        return Err(refused(
            "The page token is not one this server wrote.",
            "is not valid",
        ));
    }
    if age > TOKEN_LIFETIME {
        return Err(
            refused("The page token has expired.", "is older than 24 hours")
                .with_hint("Start the list again without a page token."),
        );
    }
    Ok(body.k)
}

/// The refusal of a token this server wrote whose list cannot go on, for example because what it was read from is gone.
#[must_use]
pub fn no_longer_valid() -> ApiError {
    refused("The page token is no longer valid.", "is no longer valid")
        .with_hint("Start the list again without a page token.")
}

fn refused(message: &str, problem: &str) -> ApiError {
    ApiError::invalid_fields(
        message,
        vec![FieldProblem {
            field: "page_token".into(),
            problem: problem.into(),
        }],
    )
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if text.is_empty() || !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|at| {
            text.get(at..at + 2)
                .and_then(|pair| u8::from_str_radix(pair, 16).ok())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use krishiv_platform_types::ErrorCode;
    use serde_json::json;

    use super::*;

    fn at(seconds: i64) -> Timestamp {
        Timestamp::from_second(1_800_000_000 + seconds).unwrap_or(Timestamp::UNIX_EPOCH)
    }

    fn problem(error: &ApiError) -> (ErrorCode, u16) {
        (error.code(), error.status())
    }

    #[test]
    fn a_token_resumes_after_its_key_with_the_same_filters_for_a_day() {
        let filters = filters_of(Some("state=running&page_size=2&kind=sql"));
        assert_eq!(filters, "kind=sql&state=running");
        assert_eq!(
            filters_of(Some("kind=sql&page_token=x&state=running")),
            filters
        );
        let token = encode(vec![json!("b"), json!("wid_2")], &filters, at(0));
        assert_eq!(
            decode(&token, &filters, at(3_600)).ok(),
            Some(vec![json!("b"), json!("wid_2")])
        );
        assert!(
            decode(&token, &filters, at(86_400)).is_ok(),
            "exactly a day"
        );
        // Read by a replica whose clock is behind the writer's, within the allowance.
        assert!(decode(&token, &filters, at(-1)).is_ok(), "a second behind");
        assert!(
            decode(&token, &filters, at(-300)).is_ok(),
            "the whole allowance"
        );
    }

    #[test]
    fn other_filters_an_old_token_and_a_forged_one_are_400() {
        let token = encode(vec![json!(1)], "kind=sql", at(0));
        for error in [
            decode(&token, "kind=spark", at(1)).err(),
            decode(&token, "", at(1)).err(),
            decode(&token, "kind=sql", at(86_401)).err(),
            decode(&token, "kind=sql", at(-301)).err(),
            decode(&PageToken::new("zz"), "kind=sql", at(1)).err(),
            decode(&PageToken::new(""), "kind=sql", at(1)).err(),
            decode(&PageToken::new("7b7d"), "kind=sql", at(1)).err(),
        ] {
            assert_eq!(
                error.as_ref().map(problem),
                Some((ErrorCode::InvalidRequest, 400))
            );
        }
        let old = decode(&token, "kind=sql", at(90_000)).err();
        assert_eq!(
            old.as_ref().map(ApiError::message),
            Some("The page token has expired.")
        );
    }
}
