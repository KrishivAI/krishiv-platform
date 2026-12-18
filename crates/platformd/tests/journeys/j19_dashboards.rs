// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! J19 Dashboards: dashboards as code and in the console, with history and an alert. Checkpoint: Sat 01-16.

use super::common::{Step, pending};

#[test]
#[ignore = "DB-1"]
fn s01_a_dashboard_as_code_is_created() -> Step {
    pending(
        "DB-1",
        "a dashboard declared in krishiv.yaml is created by a deploy and listed",
    )
}

#[test]
#[ignore = "DB-2"]
fn s02_the_dashboard_renders_its_panels() -> Step {
    pending(
        "DB-2",
        "the dashboard renders its panels from their queries",
    )
}

#[test]
#[ignore = "DB-2"]
fn s03_a_variable_changes_the_panels() -> Step {
    pending(
        "DB-2",
        "a time range and a variable change every panel that uses them",
    )
}

#[test]
#[ignore = "DB-1"]
fn s04_an_edit_makes_a_version() -> Step {
    pending(
        "DB-1",
        "an edit saves a new version; the history lists both with their authors",
    )
}

#[test]
#[ignore = "DB-1"]
fn s05_the_diff_shows_the_change() -> Step {
    pending(
        "DB-1",
        "the diff between two versions shows the changed query",
    )
}

#[test]
#[ignore = "DB-1"]
fn s06_restore_brings_the_old_version_back() -> Step {
    pending(
        "DB-1",
        "restoring the first version brings its definition back as a new version",
    )
}

#[test]
#[ignore = "DB-1"]
fn s07_an_alert_fires() -> Step {
    pending(
        "DB-1",
        "an alert on a query result fires when the result crosses its line",
    )
}

#[test]
#[ignore = "JB-2: notification channels"]
fn s08_the_alert_posts_to_its_webhook() -> Step {
    pending("JB-2", "the fired alert posts to its webhook")
}

#[test]
#[ignore = "DB-2"]
fn s09_history_is_on_every_editable_object() -> Step {
    pending(
        "DB-2",
        "the History panel is on a dashboard, a query and an alert",
    )
}

#[test]
#[ignore = "DB-1"]
fn s10_grafana_reads_through_flight_sql() -> Step {
    pending(
        "DB-1",
        "Grafana reads the platform through its Flight SQL data source",
    )
}

#[test]
#[ignore = "DB-1"]
fn s11_no_access_is_not_found() -> Step {
    pending(
        "DB-1",
        "a person without access to the dashboard gets not found",
    )
}
