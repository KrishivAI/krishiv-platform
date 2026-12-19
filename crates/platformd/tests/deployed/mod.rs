// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A deployment as a row, for the reads: no route deploys yet.

use std::error::Error;

use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{PlatformId, ProjectDeploymentId};
use uuid::Uuid;

/// Makes the workspace's latest plan a `done` deployment of its target, deployed by `by`: its id.
pub(crate) async fn deployed(
    db: &TestDb,
    org: Uuid,
    ws: Uuid,
    by: Uuid,
) -> Result<String, Box<dyn Error>> {
    let id = Uuid::now_v7();
    let mut tx = db.store.workspace(org, ws).await?;
    let made = sqlx::query(
        "INSERT INTO project_deployments (org_id, workspace_id, id, target_id, bundle_hash, resolved_hash, outcome, \
           deployed_by, ended_at) \
         SELECT org_id, workspace_id, $1, target_id, bundle_hash, resolved_hash, 'done', $2, now() \
         FROM project_plans ORDER BY made_at DESC LIMIT 1",
    )
    .bind(id)
    .bind(by)
    .execute(&mut *tx)
    .await?;
    assert_eq!(made.rows_affected(), 1, "a plan to deploy");
    tx.commit().await?;
    Ok(ProjectDeploymentId::from_uuid(id).to_string())
}
