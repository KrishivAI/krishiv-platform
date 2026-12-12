// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! Lists: cursor paging only. A request carries `page_size` (default 50, at most 1,000) and `page_token`; the answer
//! is `{"items": [...], "next_page_token": "..."}`, the token absent on the last page. No total count.
//!
//! The token is opaque here; what it carries (the sort key, the filters, its age) and its checks are the API
//! crate's `page` module (`400` when used with other filters or after 24 hours).

use serde::{Deserialize, Serialize};

use crate::error::{ApiError, FieldProblem};

/// The page size when a request names none.
pub const DEFAULT_PAGE_SIZE: u32 = 50;

/// The largest page a request may ask for.
pub const MAX_PAGE_SIZE: u32 = 1_000;

/// A checked page size, 1 to [`MAX_PAGE_SIZE`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageSize(u32);

impl PageSize {
    /// The size a request asked for, or the default when it named none.
    ///
    /// # Errors
    /// `400 invalid_request` on the field `page_size` for 0 or more than [`MAX_PAGE_SIZE`]: a larger request is
    /// refused, not cut, so a client never takes a short page for the end of the list.
    pub fn new(requested: Option<u32>) -> Result<Self, ApiError> {
        match requested {
            None => Ok(Self(DEFAULT_PAGE_SIZE)),
            Some(size @ 1..=MAX_PAGE_SIZE) => Ok(Self(size)),
            Some(_) => Err(ApiError::invalid_fields(
                "The page size is out of range.",
                vec![FieldProblem {
                    field: "page_size".into(),
                    problem: format!("must be 1 to {MAX_PAGE_SIZE}"),
                }],
            )),
        }
    }

    /// The number of items.
    #[must_use]
    pub fn get(self) -> u32 {
        self.0
    }
}

impl Default for PageSize {
    fn default() -> Self {
        Self(DEFAULT_PAGE_SIZE)
    }
}

/// An opaque page token, as the server wrote it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(transparent)]
pub struct PageToken(String);

impl PageToken {
    /// Wraps a token the API crate encoded.
    #[must_use]
    pub fn new(token: impl Into<String>) -> Self {
        Self(token.into())
    }

    /// The token's text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The paging part of a list request's query (its filters are the list's own fields).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageRequest {
    /// Items asked for; absent means [`DEFAULT_PAGE_SIZE`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
    /// The previous answer's `next_page_token`; absent for the first page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_token: Option<PageToken>,
}

impl PageRequest {
    /// The checked page size.
    ///
    /// # Errors
    /// As [`PageSize::new`].
    pub fn size(&self) -> Result<PageSize, ApiError> {
        PageSize::new(self.page_size)
    }
}

/// One page of a list answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Page<T> {
    /// The items, in the list's stated total order.
    pub items: Vec<T>,
    /// The token for the next page; absent on the last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub next_page_token: Option<PageToken>,
}

impl<T> Page<T> {
    /// The last page.
    #[must_use]
    pub fn last(items: Vec<T>) -> Self {
        Self {
            items,
            next_page_token: None,
        }
    }

    /// A page with more after it.
    #[must_use]
    pub fn with_next(items: Vec<T>, next: PageToken) -> Self {
        Self {
            items,
            next_page_token: Some(next),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::error::ErrorCode;

    #[test]
    fn sizes() {
        assert_eq!(PageSize::new(None).map(PageSize::get), Ok(50));
        assert_eq!(PageSize::new(Some(1)).map(PageSize::get), Ok(1));
        assert_eq!(PageSize::new(Some(1_000)).map(PageSize::get), Ok(1_000));
        for bad in [0, 1_001, u32::MAX] {
            let error = PageSize::new(Some(bad)).err();
            assert_eq!(
                error.map(|e| (e.code(), e.status())),
                Some((ErrorCode::InvalidRequest, 400)),
                "{bad}"
            );
        }
        assert_eq!(PageSize::default().get(), DEFAULT_PAGE_SIZE);
    }

    #[test]
    fn answer_shape() {
        let last = serde_json::to_value(Page::last(vec![1, 2])).ok();
        assert_eq!(last, Some(json!({"items": [1, 2]})));
        let more = serde_json::to_value(Page::with_next(vec!["a"], PageToken::new("t1"))).ok();
        assert_eq!(more, Some(json!({"items": ["a"], "next_page_token": "t1"})));
    }

    #[test]
    fn request_shape() {
        let request: Option<PageRequest> =
            serde_json::from_value(json!({"page_size": 10, "page_token": "t"})).ok();
        let size = request.as_ref().map(|r| r.size().map(PageSize::get));
        assert_eq!(size, Some(Ok(10)));
        assert_eq!(
            request
                .and_then(|r| r.page_token)
                .as_ref()
                .map(PageToken::as_str),
            Some("t")
        );
        assert_eq!(PageRequest::default().size().map(PageSize::get), Ok(50));
    }
}
