// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Sandboxes.

use krishiv_platform_types::{PlatformId as _, SandboxId};
use uuid::Uuid;

use super::{Area, Run, TestResult, to};

pub(crate) const AREA: Area = Area {
    name: "sandboxes",
    operations: 1,
    without_allowed: &[],
    without_failed: &WITHOUT_FAILED,
    elsewhere: &[],
};

/// No failing call here, and why.
const WITHOUT_FAILED: [&str; 1] = [
    // `404` for a sandbox that is not there or that the caller may not stop; else only an error of ours.
    "stop_sandbox",
];

/// A sandbox that is gone already, so its stop has nothing to wait for.
pub(crate) async fn walk(run: &mut Run<'_>) -> TestResult {
    run.area = AREA.name;
    let sandbox = Uuid::now_v7();
    let mut admin = run.w.db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO sandboxes (org_id, workspace_id, id, profile, owner_principal_id, requested_by, cpu_millis, \
         memory_bytes, disk_bytes, network_policy, lease_until, hard_limit_at, state) \
         VALUES ($1, $2, $3, 'session', $4, jsonb_build_object('kind', 'notebook', 'session', $3::text), 1000, \
         1073741824, 1073741824, '{}', now(), now(), 'destroyed')",
    )
    .bind(run.w.org)
    .bind(run.w.ws)
    .bind(sandbox)
    .bind(run.w.person)
    .execute(&mut admin)
    .await?;
    let sandbox = SandboxId::from_uuid(sandbox).to_string();
    run.made("stop_sandbox", to(&sandbox)).await?;
    Ok(())
}
