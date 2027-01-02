// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Grants, roles, members, governed tags and certification marks.

use std::error::Error;

use krishiv_platform_types::{PersonId, PlatformId as _, ServicePrincipalId, TableId, TeamId};
use serde_json::json;
use uuid::Uuid;

use super::{Area, As, Run, TestResult, World, leaves_its_records, text, to, with};

pub(crate) const AREA: Area = Area {
    name: "access",
    operations: &OPERATIONS,
    without_allowed: &[],
    without_failed: &WITHOUT_FAILED,
    elsewhere: &[],
};

#[test]
fn each_operation_leaves_its_records() -> TestResult {
    leaves_its_records(&AREA, async |run| {
        tags(run).await?;
        certification(run).await?;
        let home = run.w.home();
        walk(run, &home).await
    })
}

/// The served operations of the area that record and need a caller, by name.
const OPERATIONS: [&str; 22] = [
    "add_grants",
    "add_member",
    "add_org_grants",
    "approve_access_request",
    "assign_tag",
    "create_access_request",
    "create_tag",
    "create_tag_policy",
    "decline_access_request",
    "delete_tag",
    "delete_tag_policy",
    "explain_access",
    "release_policy_block",
    "remove_certification",
    "remove_grants",
    "remove_member",
    "remove_org_grants",
    "set_certification",
    "set_org_role_binding",
    "set_role_binding",
    "unassign_tag",
    "update_tag",
];

/// No failing call here, and why.
const WITHOUT_FAILED: [&str; 10] = [
    // `400` for a value the tag does not take, before the write begins; else only an error of ours.
    "assign_tag",
    // `400` for a value, an expression or a team that is not good, and `409` for one policy too many: the access
    // crate's `tag_routes` tests.
    "create_tag_policy",
    // `404` for a tag that is not there or hidden; else only an error of ours.
    "delete_tag",
    // `404` for a policy that is not there; else only an error of ours.
    "delete_tag_policy",
    // A question it cannot answer (`400`, `404`) leaves none on purpose: only an answer tells what a principal may do.
    "explain_access",
    // `400` for a reason that is not good and `404` for a block that is not open: the access crate's `tag_routes` tests.
    "release_policy_block",
    // `404` for an object with no mark; else only an error of ours.
    "remove_certification",
    // `404` for one who is not a member; else only an error of ours.
    "remove_member",
    // `400` for a note or a replacement that is not good, before the write begins; else only an error of ours.
    "set_certification",
    // `404` for a tag that is not on the object; else only an error of ours.
    "unassign_tag",
];

/// A governed tag: a second tag of the key is refused, and so is a change that removes a value in use.
async fn tags(run: &mut Run<'_>) -> TestResult {
    let pii = json!({"key": "pii", "allowed_values": ["email", "phone"]});
    let tag = run.made("create_tag", with("", pii.clone())).await?;
    let tag = text(&tag, "id")?;
    run.fails("create_tag", with("", pii)).await?;
    run.made(
        "update_tag",
        with(&tag, json!({"description": "Personal data."})),
    )
    .await?;
    let on = format!("catalog/{}/{tag}", tagged_catalog(run.w).await?);
    run.made("assign_tag", with(&on, json!({"value": "phone"})))
        .await?;
    run.fails(
        "update_tag",
        with(&tag, json!({"allowed_values": ["email"]})),
    )
    .await?;
    run.made("unassign_tag", to(&on)).await?;
    requests(run, &tag).await?;
    let mask = json!({"kind": "mask", "expression": "NULL"});
    let policy = run.made("create_tag_policy", with(&tag, mask)).await?;
    let policy = format!("{tag}/{}", text(&policy, "id")?);
    run.made("delete_tag_policy", to(&policy)).await?;
    run.made("delete_tag", to(&tag)).await?;
    Ok(())
}

/// A person who sees the tag asks to read it, twice: one request is approved, the other declined.
async fn requests(run: &mut Run<'_>, tag: &str) -> TestResult {
    let home = run.w.home();
    let (nia, hers) = run.w.nia().await?;
    // The caller of a run outlives this call; a test may leak the token.
    let hers: &'static str = hers.leak();
    let (asha, nia) = (run.who, PersonId::from_uuid(nia).to_string());
    let the_tag = format!("tag/{tag}");
    for object in [&format!("workspace/{home}"), &the_tag] {
        run.made(
            "add_grants",
            with(
                "",
                json!({"object": object, "grantee": nia, "verbs": ["USE"]}),
            ),
        )
        .await?;
    }
    let ask = |verb: &str| with("", json!({"object": the_tag, "verbs": [verb]}));
    let verbs = json!({"verbs": ["READ"]});
    run.fails("create_access_request", ask("READ")).await?;
    run.who = As::Token(hers);
    let request = run.made("create_access_request", ask("READ")).await?;
    let request = text(&request, "id")?;
    run.who = asha;
    run.made("approve_access_request", with(&request, verbs.clone()))
        .await?;
    run.fails("approve_access_request", with(&request, verbs))
        .await?;
    run.who = As::Token(hers);
    let request = run.made("create_access_request", ask("WRITE")).await?;
    let request = text(&request, "id")?;
    run.who = asha;
    run.made("decline_access_request", to(&request)).await?;
    run.fails("decline_access_request", to(&request)).await?;
    Ok(())
}

/// A mark on a table, set and removed.
async fn certification(run: &mut Run<'_>) -> TestResult {
    let table = certified_table(run.w).await?;
    let on = format!("table/{table}");
    let body = json!({"status": "certified", "note": "Checked."});
    run.made("set_certification", with(&on, body)).await?;
    run.made("remove_certification", to(&on)).await?;
    release(run, table).await
}

/// The release of a view that reads `source` and that a policy blocks.
async fn release(run: &mut Run<'_>, source: Uuid) -> TestResult {
    let (policy, block) = (Uuid::now_v7(), Uuid::now_v7());
    let mut tx = run.w.db.store.workspace(run.w.org, run.w.ws).await?;
    let view: Uuid = sqlx::query_scalar(
        "WITH n AS (SELECT gen_random_uuid() AS id), \
         p AS (INSERT INTO pipelines (org_id, workspace_id, id, name, name_key, owner_principal, storage_uri, \
                                      current_version_id, created_by, sources_complete) \
               SELECT $1, $2, id, 'blocked', 'blocked', $3, 's3://b/blocked', id, $3, true FROM n RETURNING id), \
         v AS (INSERT INTO pipeline_versions (org_id, workspace_id, id, pipeline_id, number, files, source, \
                                              created_by) \
               SELECT $1, $2, id, id, 1, '[]', 'api', $3 FROM p) \
         INSERT INTO pipeline_datasets (org_id, workspace_id, id, pipeline_id, name, kind, policy_block) \
         SELECT $1, $2, gen_random_uuid(), id, 'd', 'materialized_view', jsonb_build_array(jsonb_build_object( \
             'id', $6::uuid, 'source', $4::uuid, 'policy', $5::uuid, 'since', now(), 'released_at', NULL)) \
         FROM p RETURNING id",
    )
    .bind(run.w.org)
    .bind(run.w.ws)
    .bind(run.w.person)
    .bind(source)
    .bind(policy)
    .bind(block)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    let body = json!({
        "dataset_id": view.to_string(),
        "source": TableId::from_uuid(source).to_string(),
        "block_id": block.to_string(),
        "reason": "Checked with the data office.",
    });
    run.made("release_policy_block", with("", body)).await?;
    Ok(())
}

/// A table of the caller's, to certify.
async fn certified_table(w: &World) -> Result<Uuid, Box<dyn Error>> {
    let (catalog, schema, table) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    for sql in [
        "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
         VALUES ($1, $2, $4, 'certified', 'certified', 'managed', $3, $3)",
        "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
         VALUES ($1, $2, $5, $4, 'sales', 'sales', $3, $3)",
        "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                              created_by) \
         VALUES ($1, $2, $6, $5, 'table', 'relation', 'orders', 'orders', $3, $3)",
        "INSERT INTO tables (org_id, workspace_id, object_id, format, location, managed, created_by) \
         VALUES ($1, $2, $6, 'iceberg', 's3://b/certified', true, $3)",
    ] {
        sqlx::query(sql)
            .bind(w.org)
            .bind(w.ws)
            .bind(w.person)
            .bind(catalog)
            .bind(schema)
            .bind(table)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(table)
}

/// Who may do what, for Ravi and the team Data, neither of them in the workspace.
async fn walk(run: &mut Run<'_>, home: &str) -> TestResult {
    let mut admin = run.w.db.connect_admin().await?;
    let (ravi, data) = (Uuid::now_v7(), Uuid::now_v7());
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key, state) VALUES \
         ($1, $2, 'person', 'Ravi', 'ravi', 'ravi@example.com', 'ravi@example.com', 'active'), \
         ($1, $3, 'team', 'Data', 'data', NULL, NULL, 'active')",
    )
    .bind(run.w.org)
    .bind(ravi)
    .bind(data)
    .execute(&mut admin)
    .await?;
    let person = PersonId::from_uuid(ravi).to_string();
    let team = TeamId::from_uuid(data).to_string();
    // His id as a service principal's, which he is not.
    let nobody = ServicePrincipalId::from_uuid(ravi).to_string();
    let grant = |object: &str, grantee: &str, verb: &str| {
        with(
            "",
            json!({"object": object, "grantee": grantee, "verbs": [verb]}),
        )
    };
    // A member for a moment: the grants below need no membership, and the refused role needs its absence.
    let member = || with("", json!({"principal": person}));
    run.made("add_member", member()).await?;
    run.fails("add_member", member()).await?;
    run.made("remove_member", to(&person)).await?;
    let here = format!("workspace/{home}");
    run.made("add_grants", grant(&here, &person, "USE")).await?;
    run.fails("add_grants", grant(&here, &nobody, "USE"))
        .await?;
    run.made(
        "explain_access",
        with(
            "",
            json!({"principal": person, "verb": "USE", "object": here}),
        ),
    )
    .await?;
    run.made("remove_grants", grant(&here, &person, "USE"))
        .await?;
    run.fails("remove_grants", grant(&here, &nobody, "USE"))
        .await?;
    let the_team = format!("team/{team}");
    run.made("add_org_grants", grant(&the_team, &person, "MANAGE"))
        .await?;
    run.fails("add_org_grants", grant(&the_team, &nobody, "MANAGE"))
        .await?;
    run.made("remove_org_grants", grant(&the_team, &person, "MANAGE"))
        .await?;
    run.fails("remove_org_grants", grant(&the_team, &nobody, "MANAGE"))
        .await?;
    run.made(
        "set_role_binding",
        with(&team, json!({"roles": ["viewer"]})),
    )
    .await?;
    // Only a member of the workspace has a role there.
    run.fails(
        "set_role_binding",
        with(&person, json!({"roles": ["viewer"]})),
    )
    .await?;
    // A new admin of the organization needs a credential the sign-in setting accepts.
    run.fails(
        "set_org_role_binding",
        with(&person, json!({"roles": ["org_admin"]})),
    )
    .await?;
    let mut tx = run.w.db.store.organization(run.w.org).await?;
    sqlx::query(
        "INSERT INTO credentials (org_id, id, principal_id, kind, secret, credential_id) \
         VALUES ($1, $2, $3, 'passkey', '\\x00', uuid_send($2))",
    )
    .bind(run.w.org)
    .bind(Uuid::new_v4())
    .bind(ravi)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    run.made(
        "set_org_role_binding",
        with(&person, json!({"roles": ["org_admin"]})),
    )
    .await?;
    // Only a person is an admin of the organization.
    run.fails(
        "set_org_role_binding",
        with(&team, json!({"roles": ["org_admin"]})),
    )
    .await?;
    Ok(())
}

/// A catalog of the caller's, for a tag to go on.
async fn tagged_catalog(w: &World) -> Result<Uuid, Box<dyn Error>> {
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let id = sqlx::query_scalar(
        "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
         VALUES ($1, $2, gen_random_uuid(), 'tagged', 'tagged', 'managed', $3, $3) RETURNING id",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(w.person)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}
