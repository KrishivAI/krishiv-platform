// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Where a share's rows come from: the statement API, which is another module's; `platformd` implements the trait.

use jiff::Timestamp;
use krishiv_platform_api::HttpError;
use serde_json::Value;
use uuid::Uuid;

use crate::table_loads::runner::Answer;

/// Whose statement is read: always the sharer, so the rows are the ones they see.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sharer {
    /// The organization.
    pub org_id: Uuid,
    /// The workspace.
    pub workspace_id: Uuid,
    /// The sharer's principal.
    pub principal: Uuid,
}

/// One page of a statement's result.
#[derive(Debug, Clone)]
pub struct SourcePage {
    /// The page as the result route answers it, in JSON, **without** its next page token: it is stored as it is, and
    /// the token belongs to the sharer's statement.
    pub body: Vec<u8>,
    /// The result's columns, as the page has them: a JSON array.
    pub columns: Value,
    /// The page's rows.
    pub rows: u64,
    /// The token of the next page; `None` on the last.
    pub next: Option<String>,
    /// Whether the page is one row that is over the page limit. Such a row is not shared.
    pub oversized: bool,
}

/// The statements a share copies from.
pub trait ShareSource: Send + Sync + 'static {
    /// When the sharer's own console statement finished. A statement that is another person's or not there is `404`,
    /// one whose result has expired `410`, one that has not succeeded what the result route answers.
    fn ran_at(
        &self,
        sharer: Sharer,
        statement: Uuid,
    ) -> Answer<'_, Result<Option<Timestamp>, HttpError>>;

    /// One page of the statement's result, the first without a token.
    fn page(
        &self,
        sharer: Sharer,
        statement: Uuid,
        token: Option<String>,
    ) -> Answer<'_, Result<SourcePage, HttpError>>;
}
