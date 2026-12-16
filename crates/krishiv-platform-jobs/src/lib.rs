// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The jobs module.
//!
//! A job is a named definition with immutable versions; a run executes one version; a task attempt is one try of
//! one task in one repair pass. The scheduler (Trigger, Dispatch, Executor, Reaper) runs in `platformd`, stateless,
//! over Postgres leases with a fencing epoch. The tables are the store's migration `jobs_core`.
//!
//! **Draft:** the states, the definition and its checks, the cron and scheduler rules, the routes and bodies, and
//! the journey tests, `#[ignore]` until their step lands.

pub mod api;
pub mod cron;
pub mod definition;
pub mod dispatch;
pub mod executor;
pub mod fires;
pub mod jobs;
pub mod model;
pub mod outcome;
pub mod reaper;
pub mod runs;
pub mod scheduler;
pub mod trigger;
