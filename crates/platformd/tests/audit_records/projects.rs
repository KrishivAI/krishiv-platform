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
const OPERATIONS: [&str; 2] = ["get_project_deployment_bundle", "plan_project_deployment"];

/// No allowed call here, and why.
const WITHOUT_ALLOWED: [&str; 2] = [
    // Needs a deployment, which no route makes yet; the projects crate's `route/reads.rs` holds its record.
    "get_project_deployment_bundle",
    // Needs an uploaded tar, which these calls do not send; the projects crate's `route/plan.rs` holds its records.
    "plan_project_deployment",
];

/// No failing call here, and why.
const WITHOUT_FAILED: [&str; 2] = [
    // A read that fails answered nothing and leaves no record.
    "get_project_deployment_bundle",
    // Its records are of the rows it makes, and a plan that fails makes none.
    "plan_project_deployment",
];
