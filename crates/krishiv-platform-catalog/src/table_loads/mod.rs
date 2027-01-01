// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A table from a file in a volume (WR1-e2): `POST /api/v1/w/{ws}/table-loads` previews a CSV, JSON or Parquet
//! file, creates a managed table from it, or appends it to a table.

pub mod ingest;
pub mod recover;
pub mod request;
pub mod route;
mod run;
pub mod runner;
pub(crate) mod table;

/// The operation kind of a load.
pub const KIND: &str = "table.load";
