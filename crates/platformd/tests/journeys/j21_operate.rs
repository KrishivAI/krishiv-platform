// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! J21 Operate: an administrator watches and diagnoses the install: health page, log levels, alerts, diagnostic bundle, freshness and volume of tables. No automatic maintenance in 0.2. Checkpoint: Sat 01-23.

use super::common::{Step, pending};

#[test]
#[ignore = "OP-1"]
fn s01_the_health_page_lists_components() -> Step {
    pending(
        "OP-1",
        "the health page lists each component with its state",
    )
}

#[test]
#[ignore = "OP-1: needs an engine call that does not exist yet, not promised for 0.2"]
fn s02_a_tenant_log_level_changes() -> Step {
    pending(
        "OP-1",
        "the log level of one tenant is raised and lowered; only its lines change",
    )
}

#[test]
#[ignore = "OP-1"]
fn s03_an_alert_fires_on_failure() -> Step {
    pending(
        "OP-1",
        "a customer alert is created and fires when a compute stops",
    )
}

#[test]
#[ignore = "OP-1: needs an engine call that does not exist yet, not promised for 0.2"]
fn s04_the_bundle_holds_no_secret() -> Step {
    pending(
        "OP-1",
        "the diagnostic bundle downloads and holds no secret",
    )
}

#[test]
#[ignore = "OP-1"]
fn s05_a_failed_query_is_diagnosed() -> Step {
    pending(
        "OP-1",
        "a rules-first diagnosis of a failed query names its cause, whose problem it is and the next action",
    )
}

#[test]
#[ignore = "OP-2"]
fn s06_freshness_without_a_scan() -> Step {
    pending(
        "OP-2",
        "freshness of a table comes from its snapshot summaries without a scan",
    )
}

#[test]
#[ignore = "OP-2"]
fn s07_volume_without_a_scan() -> Step {
    pending(
        "OP-2",
        "volume of a table comes from the Delta log or snapshot summary without a scan",
    )
}

#[test]
#[ignore = "OP-2"]
fn s08_a_stale_table_alerts() -> Step {
    pending(
        "OP-2",
        "a freshness rule fires its alert when a table goes stale",
    )
}

#[test]
#[ignore = "OP-1"]
fn s09_counters_stay_local() -> Step {
    pending(
        "OP-1",
        "local usage counters show on the system page and nothing is sent out",
    )
}

#[test]
#[ignore = "FA-1"]
fn s10_a_flag_is_per_workspace() -> Step {
    pending(
        "FA-1",
        "a feature flag turned on for one workspace changes only that workspace",
    )
}
