// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Grants, roles, governed tags and the members of a workspace.

use krishiv_platform_types::{AccessRequestId, PlatformId as _, TableId, TagId, TagPolicyId};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{Area, TestResult, World};

pub(crate) const AREA: Area = Area {
    answers: ANSWERS,
    empty: &[],
    query,
    body,
};

/// See [`Area::answers`].
const ANSWERS: &[(&str, [u16; 4])] = &[
    ("add_grants", [403, 403, 404, 200]),
    ("add_member", [403, 403, 404, 201]),
    ("add_org_grants", [403, 403, 403, 200]),
    ("approve_access_request", [404, 404, 404, 409]),
    ("assign_tag", [404, 404, 404, 200]),
    ("create_access_request", [404, 404, 404, 400]),
    ("create_tag", [403, 403, 404, 201]),
    ("create_tag_policy", [404, 404, 404, 201]),
    ("decline_access_request", [404, 404, 404, 200]),
    ("delete_tag", [404, 404, 404, 412]),
    ("delete_tag_policy", [404, 404, 404, 204]),
    ("explain_access", [403, 403, 404, 200]),
    ("find_principals", [200, 200, 404, 200]),
    ("get_my_capabilities", [200, 200, 404, 200]),
    ("get_tag", [404, 404, 404, 200]),
    ("list_access_requests", [200, 200, 404, 200]),
    ("list_affected_views", [404, 404, 404, 200]),
    ("list_certifications", [200, 200, 404, 200]),
    ("list_grants", [200, 200, 404, 200]),
    ("list_members", [403, 403, 404, 200]),
    ("list_org_grants", [403, 403, 403, 200]),
    ("list_org_role_bindings", [403, 403, 403, 200]),
    ("list_policy_blocks", [404, 404, 404, 200]),
    ("list_role_bindings", [403, 403, 404, 200]),
    ("list_shared", [200, 200, 404, 200]),
    ("list_tag_assignments", [404, 404, 404, 200]),
    ("list_tag_policies", [404, 404, 404, 200]),
    ("list_tags", [200, 200, 404, 200]),
    ("release_policy_block", [404, 404, 404, 204]),
    ("remove_certification", [404, 404, 404, 204]),
    ("remove_grants", [403, 403, 404, 204]),
    ("remove_member", [403, 403, 404, 204]),
    ("remove_org_grants", [403, 403, 403, 204]),
    ("set_certification", [404, 404, 404, 200]),
    ("set_org_role_binding", [403, 403, 403, 200]),
    ("set_role_binding", [403, 403, 404, 200]),
    ("unassign_tag", [404, 404, 404, 204]),
    ("update_tag", [404, 404, 404, 412]),
];

/// Makes what the paths of this area name.
pub(crate) async fn fill(w: &mut World) -> TestResult {
    // A governed tag of the admin's: the member and the viewer have no `USE` on it.
    let tag = w
        .plant(
            "INSERT INTO tags (org_id, workspace_id, id, key, key_norm, owner_id, created_by) \
                 VALUES ($1, $2, gen_random_uuid(), 'planted', 'planted', $3, $3) RETURNING id",
        )
        .await?;
    w.name("tag", TagId::from_uuid(tag));
    // A request for that tag by someone who has left the workspace: an approval of it is a 409, so a decline
    // still finds it open.
    let request = w
        .plant(
            "INSERT INTO access_requests (org_id, workspace_id, id, requester_id, object_type, object_id, verbs) \
                 SELECT $1, $2, gen_random_uuid(), gen_random_uuid(), 'tag', id::text, ARRAY['READ'] \
                 FROM tags WHERE key_norm = 'planted' AND $3::uuid IS NOT NULL RETURNING id",
        )
        .await?;
    w.name("request", AccessRequestId::from_uuid(request));
    let policy = w
        .plant(&format!(
            "INSERT INTO tag_policies (org_id, workspace_id, id, tag_id, kind, expression, created_by) \
             VALUES ($1, $2, gen_random_uuid(), '{tag}', 'mask', 'NULL', $3) RETURNING id"
        ))
        .await?;
    w.name("delete_tag_policy.id", TagPolicyId::from_uuid(policy));
    // A view of a pipeline that reads the table above, and the policy blocks it.
    let source: Uuid = w.named["id"].parse()?;
    w.name("source", TableId::from_uuid(source));
    let blocked = w
        .plant(&format!(
            "WITH n AS (SELECT gen_random_uuid() AS id), \
             p AS (INSERT INTO pipelines (org_id, workspace_id, id, name, name_key, owner_principal, storage_uri, \
                                          current_version_id, created_by, sources_complete) \
                   SELECT $1, $2, id, 'blocked', 'blocked', $3, 's3://b/blocked', id, $3, true FROM n RETURNING id), \
             v AS (INSERT INTO pipeline_versions (org_id, workspace_id, id, pipeline_id, number, files, source, \
                                                  created_by) \
                   SELECT $1, $2, id, id, 1, '[]', 'api', $3 FROM p) \
             INSERT INTO pipeline_datasets (org_id, workspace_id, id, pipeline_id, name, kind, policy_block) \
             SELECT $1, $2, gen_random_uuid(), id, 'd', 'materialized_view', jsonb_build_array(jsonb_build_object( \
                 'id', '{policy}'::uuid, 'source', '{source}'::uuid, 'policy', '{policy}'::uuid, 'since', now(), 'released_at', NULL)) \
             FROM p RETURNING id"
        ))
        .await?;
    w.name("blocked", blocked);
    w.name("blocking", policy);
    // The kind word of a tag assignment's path; `{id}` is the table above.
    w.name("type", "table");
    Ok(())
}

/// See [`Area::query`].
fn query(w: &World, operation: &str) -> Option<String> {
    Some(match operation {
        "find_principals" => "?q=a".to_owned(),
        "list_grants" => format!("?object=workspace/{}", w.named["ws"]),
        "list_org_grants" => format!("?object=team/{}", w.named["team"]),
        "list_policy_blocks" => format!("?source={}", w.named["source"]),
        "list_shared" => "?direction=with_me".to_owned(),
        _ => return None,
    })
}

/// See [`Area::body`].
fn body(w: &World, operation: &str) -> Option<Value> {
    let ws = format!("workspace/{}", w.named["ws"]);
    let team = format!("team/{}", w.named["team"]);
    let person = &w.named["person"];
    Some(match operation {
        "add_org_grants" | "remove_org_grants" => {
            json!({"object": team, "grantee": person, "verbs": ["MANAGE"]})
        }
        "add_grants" | "remove_grants" => {
            json!({"object": ws, "grantee": person, "verbs": ["USE"]})
        }
        // The admin holds every verb on the tag, so theirs is a 400 of a good request.
        "create_access_request" => {
            json!({"object": format!("tag/{}", w.named["tag"]), "verbs": ["READ"]})
        }
        "approve_access_request" => json!({"verbs": ["READ"]}),
        "explain_access" => json!({"principal": person, "verb": "USE", "object": ws}),
        "set_org_role_binding" => json!({"roles": ["org_admin"]}),
        "set_role_binding" => json!({"roles": ["viewer"]}),
        "create_tag" => json!({"key": "walked", "allowed_values": ["a"]}),
        "create_tag_policy" => json!({"kind": "mask", "expression": "NULL"}),
        "list_affected_views" => {
            json!({"change": "create_policy", "policy": {"kind": "mask", "expression": "NULL"}})
        }
        "release_policy_block" => json!({
            "dataset_id": w.named["blocked"],
            "source": w.named["source"],
            "block_id": w.named["blocking"],
            "reason": "walked",
        }),
        "assign_tag" => json!({}),
        "set_certification" => json!({"status": "certified", "note": "walked"}),
        "update_tag" => json!({"description": "changed"}),
        "add_member" => json!({"principal": w.named["other"]}),
        _ => return None,
    })
}
