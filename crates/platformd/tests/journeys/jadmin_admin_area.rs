// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! J-ADMIN Admin area: an organization admin lands on Admin > Overview, invites a person, adds a team and turns a flag on for one workspace; a non-admin gets not found on /org. Checkpoint: Sat 01-23.
//! Steps 1 to 4 pass: README.md names the test of each.

use super::common::{Step, pending};

#[test]
#[ignore = "A1b"]
fn s05_an_admin_invites_a_person() -> Step {
    pending(
        "A1b",
        "an admin invites a person from the admin area; the invitation is listed",
    )
}

#[test]
#[ignore = "A1b"]
fn s06_an_admin_adds_a_team() -> Step {
    pending("A1b", "an admin adds a team and puts the person in it")
}

#[test]
#[ignore = "A4"]
fn s07_workspaces_and_settings_work() -> Step {
    pending(
        "A4",
        "the Workspaces page creates a workspace; the Settings page renames the org",
    )
}

#[test]
#[ignore = "PG-2"]
fn s08_a_flag_is_turned_on_for_one_workspace() -> Step {
    pending(
        "PG-2",
        "Admin > Feature flags turns a flag on for one workspace only",
    )
}

#[test]
#[ignore = "A3"]
fn s09_the_cli_matches_the_overview() -> Step {
    pending(
        "A3",
        "krishiv admin status prints the same counts as the overview",
    )
}

#[test]
#[ignore = "OP-1"]
fn s10_admin_actions_are_audited() -> Step {
    pending(
        "OP-1",
        "every admin action is in the audit log with its actor",
    )
}
