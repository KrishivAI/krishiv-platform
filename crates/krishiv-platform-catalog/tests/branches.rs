// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! Zero-copy branches (C2): what is not tested yet of the journeys and the done criterion. Each test is ignored and fails
//! with what is missing when it is run. The rest is in `iceberg_routes/branch_warehouse.rs` (the warehouse and the
//! journey J14), `iceberg_commit.rs` (the cut and the pins) and `platformd/tests/branch_routes.rs` (the API and the
//! sweep).

use std::error::Error;

type Outcome = Result<(), Box<dyn Error>>;

fn not_built(what: &str) -> Outcome {
    Err(format!("C2 not built yet: {what}").into())
}

/// Done criterion: `POST /api/v1/w/{ws}/branches` on a workspace whose sample table is several
/// GB answers `201` in under 5 s, and writes no object (the store's object count before and after is equal).
#[test]
#[ignore = "C2 draft: measured on a server, not here"]
fn done_branch_create_under_5_s_on_a_multi_gb_table() -> Outcome {
    not_built("the measurement on a table of several GB")
}

/// J-DEV step "`krishiv dev` on a zero-copy branch of a multi-GB sample table": a workspace branch made by the CLI's
/// `dev`, the compute pointed at `<ws>@<branch>/workspace`, a job's write lands on the branch only; `krishiv test`
/// reads it there.
#[test]
#[ignore = "C2 draft: the CLI's dev does not make a branch yet"]
fn j_dev_dev_writes_to_a_workspace_branch_only() -> Outcome {
    not_built("krishiv dev on a branch")
}

/// `platformd`'s own expiry of a table with a live branch commits (it plans around the same pins) and keeps every file the
/// branch reads.
#[test]
#[ignore = "C2 draft: expiry planner's pins not built"]
fn platform_expiry_keeps_a_branch_files() -> Outcome {
    not_built("expiry planner with the branch pins as input")
}
