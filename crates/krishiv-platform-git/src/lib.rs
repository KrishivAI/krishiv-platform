// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The Git module: a person's copies of remote repositories in their personal folder, the operations on them and the
//! conflicts of a merge. A copy belongs to one person; to everybody else it doesn't exist. No commit message, no
//! content of a file and no raw output of Git is in a row, an audit record or a log line of this crate.

pub mod conflicts;
pub mod copies;
pub mod housekeeping;
pub mod operations;
pub mod routes;
pub mod seams;
pub mod shapes;

mod common;
mod names;

pub use common::Git;
