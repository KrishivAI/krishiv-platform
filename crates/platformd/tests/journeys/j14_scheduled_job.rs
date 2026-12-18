// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! J14 Scheduled job: a job runs on its schedule, and a person reads its runs, their logs and what each cost. Cost per run needs CO-1; backfill and notifications are JB-2 (after the checkpoint). Checkpoint: Sat 01-16.

use super::common::{Step, pending};

#[test]
#[ignore = "JP-1"]
fn s01_the_list_shows_schedule_and_next_run() -> Step {
    pending(
        "JP-1",
        "the jobs list shows the job with its schedule and next run time",
    )
}

#[test]
#[ignore = "JB-1"]
fn s02_a_run_starts_at_the_cron_time() -> Step {
    pending(
        "JB-1",
        "the scheduler starts a run at the cron time (the test moves the clock, it does not wait)",
    )
}

#[test]
#[ignore = "JP-1"]
fn s03_the_run_detail_shows_tasks_and_logs() -> Step {
    pending(
        "JP-1",
        "the run detail lists the tasks with state, duration and log",
    )
}

#[test]
#[ignore = "CO-1"]
fn s04_a_run_shows_what_it_cost() -> Step {
    pending(
        "CO-1",
        "each run shows its compute-seconds and its query_tag",
    )
}

#[test]
#[ignore = "CO-1"]
fn s05_the_cost_is_attributed_to_the_team() -> Step {
    pending(
        "CO-1",
        "the cost of the run is attributed to the owning team in the billing view",
    )
}

#[test]
#[ignore = "JP-1"]
fn s06_two_runs_are_compared() -> Step {
    pending("JP-1", "two runs are compared side by side")
}

#[test]
#[ignore = "JP-1"]
fn s07_a_run_is_cancelled() -> Step {
    pending(
        "JP-1",
        "a running run is cancelled; its task stops and the run says cancelled",
    )
}

#[test]
#[ignore = "JP-1"]
fn s08_a_run_is_replayed() -> Step {
    pending(
        "JP-1",
        "a finished run is replayed with the same parameters",
    )
}

#[test]
#[ignore = "JB-2"]
fn s09_a_backfill_creates_one_run_per_date() -> Step {
    pending(
        "JB-2",
        "a backfill over three dates creates three runs, each with its date parameter",
    )
}

#[test]
#[ignore = "JB-2"]
fn s10_a_failed_run_notifies() -> Step {
    pending(
        "JB-2",
        "a failed run sends its notification to the configured webhook",
    )
}
