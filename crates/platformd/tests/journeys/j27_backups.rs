// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! J27 Backups: an admin of a self-hosted install schedules backups, takes one now and restores it on the host.
//! Needs the backup worker and routes (BKP-S) and the host's `restore` command.

use super::common::{Step, pending};

#[test]
#[ignore = "BKP-S"]
fn s01_a_schedule_is_set() -> Step {
    pending(
        "BKP-S",
        "an admin turns the schedule on with `If-Match`, and an unknown target is refused",
    )
}

#[test]
#[ignore = "BKP-S"]
fn s02_a_backup_is_taken_now() -> Step {
    pending(
        "BKP-S",
        "a backup asked for now appears in the list and ends as complete",
    )
}

#[test]
#[ignore = "BKP-S"]
fn s03_one_backup_runs_at_a_time() -> Step {
    pending(
        "BKP-S",
        "a second request while one runs is a conflict that names it",
    )
}

#[test]
#[ignore = "BKP-S"]
fn s04_a_backup_restores() -> Step {
    pending(
        "BKP-S",
        "the host's restore command brings the install back from the backup",
    )
}

#[test]
#[ignore = "BKP-S"]
fn s05_the_console_shows_the_backups() -> Step {
    pending(
        "BKP-S",
        "System health leads to Backups, which lists the backup and shows the restore command",
    )
}
