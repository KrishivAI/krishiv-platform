// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! J26 Changed outside a project: after a deployment, an edit made in the workspace is listed field by field
//! against what was deployed. The server answers the comparison and a target's page leads to it; the steps wait for
//! the first kind of object that `platformd serve` can deploy. Until then the comparison is tested with a test kind in
//! `krishiv-platform-projects/tests/route/drift.rs`.

use super::common::{Step, pending};

#[test]
#[ignore = "needs a kind of object that a deployment can change; none is served yet"]
fn s01_nothing_differs_after_a_deployment() -> Step {
    pending(
        "a deployable kind of object",
        "right after a deployment the comparison lists nothing",
    )
}

#[test]
#[ignore = "needs a kind of object that a deployment can change; none is served yet"]
fn s02_an_edit_is_listed() -> Step {
    pending(
        "a deployable kind of object",
        "a job edited in the workspace is listed with the deployed and the present value",
    )
}

#[test]
#[ignore = "needs a kind of object that a deployment can change; none is served yet"]
fn s03_a_deleted_object_is_listed() -> Step {
    pending(
        "a deployable kind of object",
        "an object deleted outside the project is listed as deleted",
    )
}

#[test]
#[ignore = "needs a kind of object that a deployment can change; none is served yet"]
fn s04_a_secret_is_never_answered() -> Step {
    pending(
        "a deployable kind of object",
        "a secret field is marked hidden and carries no value",
    )
}

#[test]
#[ignore = "needs a kind of object that a deployment can change; none is served yet"]
fn s05_the_console_leads_to_the_changes() -> Step {
    pending(
        "a deployable kind of object",
        "a target's page leads to the changes, and from a row on to the job",
    )
}
