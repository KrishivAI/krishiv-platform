// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Projects, their bundles and deployments.

use krishiv_platform_types::{PlatformId as _, ProjectDeploymentId, ProjectPlanId};
use serde_json::{Value, json};

use crate::{Area, TestResult, World};

pub(crate) const AREA: Area = Area {
    answers: ANSWERS,
    empty: &[],
    query: |_, _| None,
    body,
};

/// See [`Area::answers`].
const ANSWERS: &[(&str, [u16; 4])] = &[
    ("cancel_project_deployment", [404, 404, 404, 409]),
    ("create_project_deployment", [404, 404, 404, 409]),
    ("get_project_deployment", [404, 404, 404, 200]),
    ("get_project_deployment_bundle", [404, 404, 404, 200]),
    ("get_project_drift", [404, 404, 404, 200]),
    ("get_project_target", [404, 404, 404, 200]),
    ("list_project_deployments", [404, 404, 404, 200]),
    ("list_project_targets", [200, 200, 404, 200]),
    ("make_project_suffix", [200, 200, 404, 200]),
    ("plan_project_deployment", [410, 410, 404, 200]),
    ("put_project_bundle", [404, 404, 404, 400]),
];

/// The admin's project `sales`, with a deployment of its target `prod` and an upload of the admin's to plan.
pub(crate) async fn fill(w: &mut World) -> TestResult {
    // The bytes of no tar: its hash only has to name the upload.
    let hash = "decode(repeat('11', 32), 'hex')";
    w.plant(&format!(
        "INSERT INTO project_blobs (org_id, workspace_id, hash, bytes, size) \
             VALUES ($1, $2, {hash}, 'tar'::bytea, 3) RETURNING $3::uuid"
    ))
    .await?;
    w.plant(&format!(
        "INSERT INTO project_bundles (org_id, workspace_id, id, project_name, uploaded_by, hash) \
             VALUES ($1, $2, gen_random_uuid(), 'sales', $3, {hash}) RETURNING id"
    ))
    .await?;
    let project = w
        .plant(
            "INSERT INTO projects (org_id, workspace_id, id, name, created_by) \
                 VALUES ($1, $2, gen_random_uuid(), 'sales', $3) RETURNING id",
        )
        .await?;
    let name = w
            .plant(&format!(
                "INSERT INTO project_target_names (org_id, workspace_id, id, project_id, name, per_person, \
                                                   created_by) \
                 VALUES ($1, $2, gen_random_uuid(), '{project}', 'prod', false, $3) RETURNING id"
            ))
            .await?;
    let target = w
            .plant(&format!(
                "INSERT INTO project_targets (org_id, workspace_id, id, target_name_id, per_person, owner_id) \
                 VALUES ($1, $2, gen_random_uuid(), '{name}', false, $3) RETURNING id"
            ))
            .await?;
    let deployment = w
            .plant(&format!(
                "INSERT INTO project_deployments (org_id, workspace_id, id, target_id, deployed_by, bundle_hash, \
                                                  resolved_hash, outcome, ended_at) \
                 VALUES ($1, $2, gen_random_uuid(), '{target}', $3, {hash}, {hash}, 'done', now()) RETURNING id"
            ))
            .await?;
    w.name("project", "sales");
    w.name("target", "prod");
    w.name("deployment", ProjectDeploymentId::from_uuid(deployment));
    w.name(
        "put_project_bundle.version",
        format!("sha256%3A{}", "11".repeat(32)),
    );
    Ok(())
}

/// See [`Area::body`].
fn body(_: &World, operation: &str) -> Option<Value> {
    Some(match operation {
        "plan_project_deployment" => json!({
            "bundle": format!("sha256:{}", "11".repeat(32)), "params": {}, "resources": [],
        }),
        // A plan that is not there: the right is checked before it is looked for.
        "create_project_deployment" => {
            json!({"plan": ProjectPlanId::from_uuid(Default::default()).to_string()})
        }
        _ => return None,
    })
}
