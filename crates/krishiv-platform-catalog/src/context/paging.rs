// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! One page of context items: how many, and after which item. The route and the MCP tools page the same way.

use jiff::Timestamp;
use krishiv_platform_api::page;
use krishiv_platform_types::{ApiError, PageSize, PageToken};
use serde_json::{Value, json};
use uuid::Uuid;

use super::store::Position;

/// One page's request.
#[derive(Debug)]
pub struct Paging {
    /// The most items of the page.
    pub size: usize,
    /// The item the page starts after.
    pub after: Option<Position>,
    filters: String,
    now: Timestamp,
}

impl Paging {
    /// The page asked for. `filters` names everything else the request chose: a token is good only for a request
    /// with the same filters.
    ///
    /// # Errors
    /// `400` for a size out of range, and for a token that is too old, of another request or not ours.
    pub fn new(
        filters: String,
        size: Option<u32>,
        token: Option<&PageToken>,
    ) -> Result<Self, ApiError> {
        let size = usize::try_from(PageSize::new(size)?.get()).unwrap_or(usize::MAX);
        let now = Timestamp::now();
        let after = match token {
            Some(token) => Some(position(&page::decode(token, &filters, now)?)?),
            None => None,
        };
        Ok(Self {
            size,
            after,
            filters,
            now,
        })
    }

    /// The token of the page after `next`.
    #[must_use]
    pub fn token(&self, next: &Position) -> PageToken {
        let after = vec![json!(next.name_key), json!(next.id.to_string())];
        page::encode(after, &self.filters, self.now)
    }
}

/// The position that a token's values name.
fn position(values: &[Value]) -> Result<Position, ApiError> {
    let found = match values {
        [Value::String(name_key), Value::String(id)] => {
            Uuid::parse_str(id).ok().map(|id| Position {
                name_key: name_key.clone(),
                id,
            })
        }
        _ => None,
    };
    found.ok_or_else(|| super::field("page_token", "It is not a token of this list."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_leads_to_the_item_it_was_made_for_and_only_with_the_same_filters()
    -> Result<(), String> {
        let first = Paging::new("a=1".to_owned(), None, None).map_err(|e| e.to_string())?;
        let last = Position {
            name_key: "revenue".to_owned(),
            id: Uuid::from_u128(7),
        };
        let token = first.token(&last);
        let next =
            Paging::new("a=1".to_owned(), Some(5), Some(&token)).map_err(|e| e.to_string())?;
        assert_eq!((next.size, next.after), (5, Some(last)));
        assert!(Paging::new("a=2".to_owned(), None, Some(&token)).is_err());
        Ok(())
    }

    #[test]
    fn values_of_another_list_are_refused() {
        for values in [
            vec![],
            vec![json!("a")],
            vec![json!("a"), json!("no id")],
            vec![json!(1), json!(2)],
        ] {
            assert!(position(&values).is_err(), "{values:?}");
        }
    }
}
