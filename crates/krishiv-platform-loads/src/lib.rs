// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `ingest` task: batch loads from a volume's files or a connection into tables.
//!
//! A task has streams; a stream copies one object of the source into one table. Its loads are numbered, and a load's
//! commit carries a write key with its number, so the table's own history says which loads it holds.
//!
//! This crate has the rules only: the definition with its checks ([`definition`]) and which load comes next
//! ([`next`]). It reads no database and starts no load; the jobs module does, for files of a volume so far.

pub mod definition;
pub mod load;
pub mod next;
pub mod overlap;
