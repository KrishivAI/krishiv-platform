// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Replication slots on a source database: what the slot monitor reads of one, and what that means.
//!
//! A slot keeps the source's write-ahead log until its reader confirms it, so a reader that stops can fill the
//! source's disk. [`assess`] turns the last checks of a slot into its [`Assessment`]: no I/O, no clock of its own.

mod assess;
pub mod routes;
pub mod script;
mod store;

pub use assess::{
    Alert, Assessment, CHECK_EVERY, Check, KEPT_FOR, Outcome, Reading, Severity, Slot, WalStatus,
    assess, write_rate,
};
