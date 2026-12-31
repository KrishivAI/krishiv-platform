// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Request extractors and answer parts with the API's refusals: a JSON body or a query that does not parse is
//! `400 invalid_request` (request types say `#[serde(deny_unknown_fields)]`, so an unknown field is one), a
//! body over the limit is `413`, and `If-Match` against a resource's version is `412`.

use axum::body::{Body, Bytes};
use axum::extract::rejection::{FormRejection, JsonRejection, QueryRejection};
use axum::extract::{FromRequest, FromRequestParts, Request};
use axum::http::request::Parts;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, IntoResponseParts, Response, ResponseParts};
use krishiv_platform_types::{ApiError, ErrorCode};
use serde::de::DeserializeOwned;

use crate::respond::HttpError;

/// A JSON body; any refusal is the API's (`400`, or `413` over the limit).
#[derive(Debug, Clone, Copy, Default)]
pub struct ApiJson<T>(pub T);

impl<T, S> FromRequest<S> for ApiJson<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = HttpError;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        match axum::Json::<T>::from_request(request, state).await {
            Ok(axum::Json(value)) => Ok(Self(value)),
            Err(rejection) => Err(HttpError(json_refusal(&rejection))),
        }
    }
}

/// A JSON body that may be left out: a body of no bytes is `T`'s default, whatever its `Content-Type` says (many
/// clients send the header always). Any other body is read as [`ApiJson`], and an array is refused: serde would read
/// `[]` as a struct whose fields are all left out.
#[derive(Debug, Clone, Copy, Default)]
pub struct OptionalJson<T>(pub T);

impl<T, S> FromRequest<S> for OptionalJson<T>
where
    T: DeserializeOwned + Default,
    S: Send + Sync,
{
    type Rejection = HttpError;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        let (parts, body) = request.into_parts();
        let bytes = Bytes::from_request(Request::from_parts(parts.clone(), body), state)
            .await
            .map_err(|rejection| {
                HttpError(if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
                    ApiError::payload_too_large()
                } else {
                    ApiError::new(ErrorCode::InvalidRequest, "The body cannot be read.")
                })
            })?;
        if bytes.is_empty() {
            return Ok(Self(T::default()));
        }
        if bytes.trim_ascii_start().starts_with(b"[") {
            return Err(HttpError(ApiError::new(
                ErrorCode::InvalidRequest,
                "The body must be a JSON object.",
            )));
        }
        let request = Request::from_parts(parts, Body::from(bytes));
        let ApiJson(value) = ApiJson::from_request(request, state).await?;
        Ok(Self(value))
    }
}

impl<T: serde::Serialize> IntoResponse for ApiJson<T> {
    fn into_response(self) -> Response {
        axum::Json(self.0).into_response()
    }
}

fn json_refusal(rejection: &JsonRejection) -> ApiError {
    if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
        return ApiError::payload_too_large();
    }
    match rejection {
        JsonRejection::MissingJsonContentType(_) => ApiError::new(
            ErrorCode::InvalidRequest,
            "The body must be JSON, with `Content-Type: application/json`.",
        ),
        JsonRejection::JsonDataError(e) => ApiError::new(
            ErrorCode::InvalidRequest,
            format!("The body does not fit this operation: {}.", e.body_text()),
        ),
        _ => ApiError::new(ErrorCode::InvalidRequest, "The body is not valid JSON."),
    }
}

/// A form body (`application/x-www-form-urlencoded`); any refusal is the API's (`400`, or `413` over the limit). Its
/// messages name no value: an OAuth form carries credentials.
#[derive(Debug, Clone, Copy, Default)]
pub struct ApiForm<T>(pub T);

impl<T, S> FromRequest<S> for ApiForm<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = HttpError;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        match axum::Form::<T>::from_request(request, state).await {
            Ok(axum::Form(value)) => Ok(Self(value)),
            Err(rejection) => Err(HttpError(form_refusal(&rejection))),
        }
    }
}

fn form_refusal(rejection: &FormRejection) -> ApiError {
    if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
        return ApiError::payload_too_large();
    }
    let message = match rejection {
        FormRejection::InvalidFormContentType(_) => {
            "The body must be a form, with `Content-Type: application/x-www-form-urlencoded`."
        }
        _ => "The body is not a valid form, or gives a field twice.",
    };
    ApiError::new(ErrorCode::InvalidRequest, message)
}

/// Query parameters; a refusal is `400 invalid_request`.
#[derive(Debug, Clone, Copy, Default)]
pub struct ApiQuery<T>(pub T);

impl<T, S> FromRequestParts<S> for ApiQuery<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = HttpError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        match axum::extract::Query::<T>::from_request_parts(parts, state).await {
            Ok(axum::extract::Query(value)) => Ok(Self(value)),
            Err(rejection) => Err(HttpError(query_refusal(&rejection))),
        }
    }
}

fn query_refusal(rejection: &QueryRejection) -> ApiError {
    ApiError::new(
        ErrorCode::InvalidRequest,
        format!(
            "The query parameters do not fit this operation: {}.",
            rejection.body_text()
        ),
    )
}

/// `If-Match` on `PATCH`, `PUT` and `DELETE`. Absent, or `*`, accepts any version: the last write wins.
/// Otherwise one or more strong tags of versions; a weak tag never matches.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IfMatch(Option<Vec<u64>>);

impl IfMatch {
    /// Parses the header's value; `None` for an absent header.
    ///
    /// # Errors
    /// `400 invalid_request` for a value that is not `*` or a list of quoted versions.
    pub fn parse(value: Option<&HeaderValue>) -> Result<Self, ApiError> {
        let Some(value) = value else {
            return Ok(Self(None));
        };
        let malformed = || {
            ApiError::new(
                ErrorCode::InvalidRequest,
                "`If-Match` takes the `ETag` of a read, as `\"7\"`.",
            )
        };
        let text = value.to_str().map_err(|_| malformed())?.trim();
        if text == "*" {
            return Ok(Self(None));
        }
        let mut versions = Vec::new();
        for tag in text.split(',').map(str::trim) {
            if tag.starts_with("W/") {
                // A weak tag never matches under strong comparison (RFC 9110 section 13.1.1).
                continue;
            }
            let digits = tag
                .strip_prefix('"')
                .and_then(|t| t.strip_suffix('"'))
                .filter(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
                .ok_or_else(malformed)?;
            versions.push(digits.parse::<u64>().map_err(|_| malformed())?);
        }
        Ok(Self(Some(versions)))
    }

    /// Whether the request named a version.
    #[must_use]
    pub fn is_present(&self) -> bool {
        self.0.is_some()
    }

    /// Accepts the write against the resource's `current` version.
    ///
    /// # Errors
    /// `412 conflict` when the request named versions and `current` is not one of them.
    pub fn check(&self, current: u64) -> Result<(), HttpError> {
        match &self.0 {
            Some(versions) if !versions.contains(&current) => {
                Err(HttpError(ApiError::stale_version()))
            }
            _ => Ok(()),
        }
    }
}

impl<S: Send + Sync> FromRequestParts<S> for IfMatch {
    type Rejection = HttpError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Self::parse(parts.headers.get(header::IF_MATCH)).map_err(HttpError)
    }
}

/// The `ETag` of a resource's version, a strong tag: `"7"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ETag(pub u64);

impl ETag {
    /// The tag's text, the version between quotes: what [`ETag::value`] holds, for an answer stored as text.
    #[must_use]
    pub fn text(self) -> String {
        format!("\"{}\"", self.0)
    }

    /// The header value.
    #[must_use]
    pub fn value(self) -> HeaderValue {
        // Digits between quotes are always a valid header value.
        HeaderValue::from_str(&self.text()).unwrap_or_else(|_| HeaderValue::from_static("\"0\""))
    }
}

impl IntoResponseParts for ETag {
    type Error = std::convert::Infallible;

    fn into_response_parts(self, mut res: ResponseParts) -> Result<ResponseParts, Self::Error> {
        res.headers_mut().insert(header::ETAG, self.value());
        Ok(res)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &'static str) -> Result<IfMatch, ApiError> {
        IfMatch::parse(Some(&HeaderValue::from_static(text)))
    }

    #[test]
    fn if_match_forms() {
        assert!(!IfMatch::parse(None).is_ok_and(|m| m.is_present()));
        assert!(parse("*").is_ok_and(|m| m.check(9).is_ok()));
        assert!(parse("\"7\"").is_ok_and(|m| m.check(7).is_ok()));
        assert!(parse("\"7\", \"8\"").is_ok_and(|m| m.check(8).is_ok()));
        let stale = parse("\"6\"").map(|m| m.check(7));
        assert!(matches!(stale, Ok(Err(HttpError(e))) if e.status() == 412));
        assert!(parse("W/\"7\"").is_ok_and(|m| m.check(7).is_err()));
        for bad in ["7", "\"\"", "\"x\"", "\"-1\""] {
            assert!(
                parse(bad).is_err_and(|e| e.code() == ErrorCode::InvalidRequest),
                "{bad}"
            );
        }
    }

    #[test]
    fn etag_is_strong_and_quoted() {
        assert_eq!(ETag(42).value(), HeaderValue::from_static("\"42\""));
        assert_eq!(ETag(42).text(), "\"42\"");
        assert!(parse("\"42\"").is_ok_and(|m| m.check(42).is_ok()));
    }
}
