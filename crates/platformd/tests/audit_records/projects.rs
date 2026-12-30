// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Projects: no route here has a call yet.

use super::{Area, Run, TestResult, leaves_its_records};

pub(crate) const AREA: Area = Area {
    name: "projects",
    operations: &OPERATIONS,
    without_allowed: &WITHOUT_ALLOWED,
    without_failed: &WITHOUT_FAILED,
    elsewhere: &[],
};

#[test]
fn each_operation_leaves_its_records() -> TestResult {
    leaves_its_records(&AREA, async |_: &mut Run<'_>| Ok(()))
}

/// The served operations of the area that record and need a caller, by name.
const OPERATIONS: [&str; 4] = [
    "cancel_project_deployment",
    "create_project_deployment",
    "get_project_deployment_bundle",
    "plan_project_deployment",
];

/// No allowed call here, and why.
const WITHOUT_ALLOWED: [&str; 4] = [
    // Needs a deployment that is applying; the projects crate's `route/deploy.rs` holds its record.
    "cancel_project_deployment",
    // Needs a stored plan, so an uploaded tar; the projects crate's `route/deploy.rs` holds its record.
    "create_project_deployment",
    // Needs a deployment, so an uploaded tar; the projects crate's `route/reads.rs` holds its record.
    "get_project_deployment_bundle",
    // Needs an uploaded tar, which these calls do not send; the projects crate's `route/plan.rs` holds its records.
    "plan_project_deployment",
];

/// No failing call here, and why.
const WITHOUT_FAILED: [&str; 4] = [
    // Its record is of the cancel it takes, and a cancel that is refused takes none.
    "cancel_project_deployment",
    // Its record is of the deployment it accepts, and a refused one accepts none.
    "create_project_deployment",
    // A read that fails answered nothing and leaves no record.
    "get_project_deployment_bundle",
    // Its records are of the rows it makes, and a plan that fails makes none.
    "plan_project_deployment",
];
