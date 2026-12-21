// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! J-ADMIN Admin area: an organization admin lands on Admin > Overview, invites a person, adds a team and turns a flag on for one workspace; a non-admin gets not found on /org. Checkpoint: Sat 01-23.

use super::common::{Step, pending};

#[test]
#[ignore = "A3"]
fn s01_the_overview_answers_for_an_admin() -> Step {
    pending(
        "A3",
        "GET /api/v1/org/overview answers for an admin with the install's counts",
    )
}

#[test]
#[ignore = "A2"]
fn s02_an_admin_lands_on_the_overview() -> Step {
    pending("A2", "an admin lands on Admin > Overview from the menu")
}

#[test]
#[ignore = "A2"]
fn s03_the_entry_is_absent_for_a_person() -> Step {
    pending("A2", "the Admin entry is absent for a non-admin")
}

#[test]
#[ignore = "A2"]
fn s04_a_person_at_org_gets_not_found() -> Step {
    pending("A2", "a non-admin who opens /org gets not found")
}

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
