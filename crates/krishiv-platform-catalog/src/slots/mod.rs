// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Replication slots on a source database: what the slot monitor reads of one, and what that means.
//!
//! A slot keeps the source's write-ahead log until its reader confirms it, so a reader that stops can fill the
//! source's disk. [`assess`] turns the last checks of a slot into its [`Assessment`], and [`check_setup`] says whether a
//! source is ready for a stream: no I/O, no clock of their own.

mod assess;
mod setup;

pub use assess::{
    Alert, Assessment, CHECK_EVERY, Check, KEPT_CHECKS, Outcome, Reading, Severity, Slot,
    WalStatus, assess, write_rate,
};
pub use setup::{
    Limit, Publication, RowIdentity, SetupFinding, SetupRequest, SourceFacts, SourceTable,
    TableFacts, check_setup, script,
};
