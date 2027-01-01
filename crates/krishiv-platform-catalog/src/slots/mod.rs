// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Replication slots on a source database: what the slot monitor reads of one, and what that means.
//!
//! A slot keeps the source's write-ahead log until its reader confirms it, so a reader that stops can fill the
//! source's disk. [`assess`] turns the last checks of a slot into its [`Assessment`]: no I/O, no clock of its own.
//!
//! [`life`] makes and drops the slots of the pipelines, [`monitor`] keeps the readings, [`setup_check`] looks at a source
//! before its first stream. All three reach a source only through [`tasks`].

mod assess;
pub mod drop_routes;
pub mod life;
mod life_store;
pub mod monitor;
pub mod routes;
pub mod script;
pub mod setup_check;
mod store;
pub mod tasks;

pub use assess::{
    Alert, Assessment, CHECK_EVERY, Check, KEPT_FOR, Outcome, Reading, Severity, Slot, WalStatus,
    assess, write_rate,
};
