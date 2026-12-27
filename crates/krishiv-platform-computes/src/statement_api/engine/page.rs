// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Result columns and pages.

use super::*;

/// A page's bounds, the console's: stated in the answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageLimits {
    /// Rows a page holds at most.
    pub rows: u32,
    /// Bytes a page holds at most; a single row over it is a page of its own (`oversized_row`).
    pub bytes: u64,
    /// A row over this is never sent (`KRISHIV_STATEMENT_ROW_TOO_LARGE`).
    pub row_bytes: u64,
    /// How long one read waits for a running statement's rows before it answers with those it has; an engine may
    /// wait less ([`PAGE_WAIT`](crate::statement_api::PAGE_WAIT)).
    pub wait: Duration,
}

/// The console's page bounds: 10,000 rows or 16 MiB, a single row up to 64 MiB.
pub const CONSOLE_PAGE: PageLimits = PageLimits {
    rows: 10_000,
    bytes: 16 << 20,
    row_bytes: 64 << 20,
    wait: super::connect::PAGE_WAIT,
};

/// One result column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    /// The column's name.
    pub name: String,
    /// The Spark SQL type name (`bigint`, `decimal(10,2)`).
    pub type_name: String,
    /// Whether it may hold NULL.
    pub nullable: bool,
}

/// One page of a result, as JSON values (decimals, dates, times and timestamps as the engine's strings, nested
/// values as JSON text), cut on a row boundary by the client. Its `Debug` leaves the rows out (rows are never
/// logged, rule 5).
#[derive(Clone, PartialEq)]
pub struct Page {
    /// The columns.
    pub columns: Vec<Column>,
    /// The rows, values in column order.
    pub rows: Vec<Vec<Value>>,
    /// The engine's cursor of the next page; `None` after the last.
    pub next_cursor: Option<String>,
    /// This page is one row over [`PageLimits::bytes`].
    pub oversized_row: bool,
    /// The result's types, when this page read the result's schema (the first page): kept for the later pages.
    pub types: Option<ResultTypes>,
    /// The same rows as the engine's record batches, in order, for a download; a result without rows keeps one
    /// empty batch, which has its schema.
    pub arrow: Vec<RecordBatch>,
}

impl std::fmt::Debug for Page {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Page")
            .field("columns", &self.columns)
            .field("rows", &self.rows.len())
            .field("next_cursor", &self.next_cursor.is_some())
            .field("oversized_row", &self.oversized_row)
            .field("types", &self.types.is_some())
            .finish()
    }
}

/// The engine's answer to a page read.
#[derive(Debug, Clone, PartialEq)]
pub enum PageRead {
    /// The page.
    Page(Page),
    /// The next row is over [`PageLimits::row_bytes`].
    RowTooLarge {
        /// The row's size.
        bytes: u64,
    },
    /// The member no longer holds the result (released, or the cursor is past its end).
    Gone,
    /// The operation lives but no longer holds the page's start: pages are read forward, and only the last one
    /// can be read again.
    PositionGone,
    /// The page's rows hold a type, or a value of one, the page does not show: the text names the type, never a
    /// value.
    NotShown(String),
    /// The result's stream ended with an error of the operation's own (it failed or was cancelled while its pages
    /// were read): ask the operation's end, as the state route does. The text is the error's class, for the log
    /// of a `503` when the engine still says the operation runs.
    Ended(String),
}
