// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a row of `query_history` says about its compute's size and slots, for every rule that reads it: Auto's
//! `concurrency` and the advice on a compute's size.

/// The error class of an out-of-memory abort.
pub const OOM_CLASS: &str = "KRISHIV_QUERY_ABORTED_OUT_OF_MEMORY";
/// The shortest wait for a slot that counts as a queue: 1 s.
pub const WAITED_NS: i64 = 1_000_000_000;
