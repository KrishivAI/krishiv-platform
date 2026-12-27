// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! J26 Changed outside a project: after a deployment, an edit made in the workspace is listed field by field
//! against what was deployed. The page is on main and nothing leads to it while the server does not answer the
//! comparison.

use super::common::{Step, pending};

#[test]
#[ignore = "VC3-S"]
fn s01_nothing_differs_after_a_deployment() -> Step {
    pending(
        "VC3-S",
        "right after a deployment the comparison lists nothing",
    )
}

#[test]
#[ignore = "VC3-S"]
fn s02_an_edit_is_listed() -> Step {
    pending(
        "VC3-S",
        "a job edited in the workspace is listed with the deployed and the present value",
    )
}

#[test]
#[ignore = "VC3-S"]
fn s03_a_deleted_object_is_listed() -> Step {
    pending(
        "VC3-S",
        "an object deleted outside the project is listed as deleted",
    )
}

#[test]
#[ignore = "VC3-S"]
fn s04_a_secret_is_never_answered() -> Step {
    pending(
        "VC3-S",
        "a secret field is marked hidden and carries no value",
    )
}

#[test]
#[ignore = "VC3-S"]
fn s05_the_console_leads_to_the_changes() -> Step {
    pending(
        "VC3-S",
        "a target's page leads to the changes, and from a row on to the job",
    )
}
