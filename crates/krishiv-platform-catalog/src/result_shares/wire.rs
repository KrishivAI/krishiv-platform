// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the routes of shared results take and answer.

use krishiv_platform_types::{PageToken, PrincipalRef};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;

/// A result to share.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateResultShare {
    /// The statement whose result is shared: one of the caller's own, run in the console.
    pub statement_id: String,
    /// What the people see as its name.
    #[schema(min_length = 1, max_length = 200)]
    pub title: String,
    /// The ids of the people it is for: active members of the workspace.
    #[schema(min_items = 1, max_items = 20)]
    pub people: Vec<String>,
    /// When it ends. Between 1 hour and 30 days from now. Left out: 7 days from now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(format = DateTime, nullable = false)]
    pub ends_at: Option<String>,
}

/// Where a share is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ResultShareState {
    /// Its rows are being copied.
    Copying,
    /// The people it is for can read it.
    Ready,
    /// The copy did not succeed.
    Failed,
    /// It is over.
    Ended,
}

/// One result column.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = ResultColumn)]
pub struct ShareColumn {
    /// The name.
    pub name: String,
    /// The Spark SQL type name.
    #[serde(rename = "type")]
    pub type_name: String,
    /// Whether it may hold NULL.
    pub nullable: bool,
}

/// A shared result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ResultShare {
    /// Its id.
    pub id: String,
    /// Its name.
    pub title: String,
    /// Where it is.
    pub state: ResultShareState,
    /// Who shared it.
    pub shared_by: PrincipalRef,
    /// When the statement finished: the rows are of that time.
    #[schema(format = DateTime)]
    pub ran_at: String,
    /// When it was shared.
    #[schema(format = DateTime)]
    pub created_at: String,
    /// When it ends.
    #[schema(format = DateTime)]
    pub ends_at: String,
    /// The bytes it stores, once it is ready.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false, minimum = 0)]
    pub bytes: Option<i64>,
    /// Its rows, once it is ready.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false, minimum = 0)]
    pub row_count: Option<i64>,
    /// Its columns. Only the sharer and the people it is for see them.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub columns: Option<Vec<ShareColumn>>,
    /// Who it is for. Only the sharer and administrators see them.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub people: Option<Vec<PrincipalRef>>,
    /// The statement it was made from. Only the sharer sees it.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub statement_id: Option<String>,
    /// When it ended.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(format = DateTime, nullable = false)]
    pub ended_at: Option<String>,
    /// Why the share ended, once it has.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub end_reason: Option<String>,
}

/// What to change; a field left out stays as it is.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ChangeResultShare {
    /// At most 30 days after the share was made.
    #[serde(default)]
    #[schema(format = DateTime, nullable = false)]
    pub ends_at: Option<String>,
    /// The ids of everyone who can read the share from now on. An empty list ends the share.
    #[serde(default)]
    #[schema(max_items = 20, nullable = false)]
    pub people: Option<Vec<String>>,
}

/// One page of result shares.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct ResultSharePage {
    /// Newest first.
    pub items: Vec<ResultShare>,
    /// The next page's token; absent on the last page.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub next_page_token: Option<PageToken>,
    /// False when an admin of the workspace has switched result sharing off.
    pub sharing_enabled: bool,
}

/// One JSON page of a result. Its `Debug` leaves the rows out.
///
/// Only its schema is used: a page is sent as it was stored. The statement routes describe the same page, so every
/// description here is theirs to the letter, line breaks included.
#[derive(Serialize, ToSchema)]
#[schema(
    as = ResultPage,
    description = "One JSON page of a result. Its `Debug` leaves the rows out."
)]
pub(super) struct SharedRows {
    /// The columns.
    columns: Vec<ShareColumn>,
    /// The rows, values in column order. A cell is any JSON value: `null`, a boolean, a number, a string (a
    /// 64-bit integer, a decimal, a date, a time or a timestamp), or JSON text of a nested value.
    #[schema(value_type = Vec<Vec<Value>>)]
    rows: Vec<Vec<Value>>,
    /// The next page's token; absent after the last page.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    next_page_token: Option<String>,
    /// This page is one row over the page's byte limit.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    oversized_row: bool,
    /// The limits of this answer.
    limits: SharedLimits,
}

/// The page limits of an answer (the console's, stated in it).
#[derive(Serialize, ToSchema)]
#[schema(as = ResultLimits)]
pub(super) struct SharedLimits {
    /// Rows a page holds at most.
    rows: u32,
    /// Bytes a page holds at most.
    bytes: u64,
}
