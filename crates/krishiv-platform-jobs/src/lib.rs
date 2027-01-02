// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The jobs module.
//!
//! A job is a named definition with immutable versions; a run executes one version; a task attempt is one try of
//! one task in one repair pass. The scheduler (Trigger, Dispatch, Executor, Reaper, Sweeper) runs in
//! `platformd`, stateless, over Postgres leases with a fencing epoch; `platformd` does not start it yet, so a run
//! stays `queued`. The tables are the store's migration `jobs_core`.
//!
//! **Draft:** the states, the definition and its checks, the cron and scheduler rules, the routes and bodies, and
//! the journey tests, `#[ignore]` until their step lands.

pub mod api;
pub mod backfill;
pub mod charge;
pub mod check;
pub mod condition;
mod cost;
pub mod cron;
pub mod dbt;
pub mod dbt_results;
pub mod definition;
pub mod dispatch;
mod errors;
pub mod executor;
pub mod feed;
pub mod fires;
pub mod granted;
mod held;
pub mod ingest_loads;
pub mod jobs;
pub mod logs;
pub mod loops;
pub mod managed;
mod metrics;
pub mod model;
mod new_run;
pub mod outcome;
pub mod output;
pub mod outside_task;
pub mod reaper;
mod record;
pub mod repair;
pub mod run_job_task;
pub mod run_tasks;
pub mod runs;
pub mod sandbox_output;
pub mod sandbox_task;
pub mod scheduler;
pub mod sql_task;
pub mod sweeper;
pub mod task_log;
pub mod trigger;

use krishiv_platform_store::owned::OwnedKind;

/// The jobs' owned kind (each module registers its owned kinds): a job and its `owner_principal`; a change of owner
/// raises `version`, the `ETag`. A job is deleted outright, so every row is live. The run-as identity stays.
pub const OWNED_KINDS: &[OwnedKind] = &[OwnedKind {
    table: "jobs",
    kind: "'job'",
    owner: "owner_principal",
    touch: "version = version + 1, updated_at = now()",
    live: "true",
}];

use krishiv_platform_api::{ApiRouter, MountError, RouteEntry};

/// Every route of the module, for the public table.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    let mut entries = jobs::job_entries();
    entries.extend(runs::run_entries());
    entries.extend(run_tasks::run_tasks_entries());
    entries.extend(check::check_entries());
    entries.extend(fires::fire_entries());
    entries.extend(backfill::backfill_entries());
    entries.extend(logs::log_entries());
    entries
}

/// Mounts every route of [`entries`].
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount<S>(
    router: ApiRouter<S>,
    jobs: &jobs::Jobs,
    logs: &logs::RunLogs,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let router = jobs::mount_jobs(router, jobs)?;
    let router = runs::mount_runs(router, jobs)?;
    let router = run_tasks::mount_run_tasks(router, jobs)?;
    let router = check::mount_check(router)?;
    let router = fires::mount_fires(router, jobs)?;
    let router = backfill::mount_backfills(router, jobs)?;
    logs::mount_logs(router, logs)
}

#[cfg(test)]
mod tests;
