// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The scheduled-job journey, one test per step. Each is ignored until its step lands in this bundle; the
//! integration ones then run against the test Postgres (`KRISHIV_PLATFORM_TEST_DATABASE_URL`) and a real engine.
//!
//! Steps that need other modules are not here.

// journey step 1 (create a SQL job on cron) is `tests/jobs.rs`: `step_1_create_a_sql_job_on_cron`.
// Steps 2 (a cron fires once per instant) and 8 (overlap `skip`) are `tests/trigger.rs`.

#[test]
#[ignore = "journey step 3: Dispatch claims the run with a lease; the SQL task's statements run in one engine session"]
fn step_3_dispatch_leases_and_runs_the_sql_task() -> Result<(), &'static str> {
    Err("journey step 3 is not built yet")
}

#[test]
#[ignore = "journey step 4: a manual run (POST /jobs/{job}:run) with a parameter override answers 202 and succeeds"]
fn step_4_manual_run_with_parameters() -> Result<(), &'static str> {
    Err("journey step 4 is not built yet")
}

#[test]
#[ignore = "journey step 5: a failed statement fails the attempt; retries with backoff; the run ends failed with the class"]
fn step_5_failure_retries_then_fails_the_run() -> Result<(), &'static str> {
    Err("journey step 5 is not built yet")
}

#[test]
#[ignore = "journey step 6: a copy killed mid-attempt: the Reaper takes the lease over, the old holder's writes match nothing"]
fn step_6_reaper_fences_a_dead_holder() -> Result<(), &'static str> {
    Err("journey step 6 is not built yet")
}

#[test]
#[ignore = "journey step 7: run history: GET /runs?job= newest first, GET /runs/{run}/tasks and /events show every move"]
fn step_7_run_history_and_timeline() -> Result<(), &'static str> {
    Err("journey step 7 is not built yet")
}

#[test]
#[ignore = "journey step 9: a second workspace sees no job, run, attempt or event of the first (RLS)"]
fn step_9_workspaces_are_isolated() -> Result<(), &'static str> {
    Err("journey step 9 is not built yet")
}
