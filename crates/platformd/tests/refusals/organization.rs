// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The organization, its people, teams, service principals, identity providers and workspaces.

use krishiv_platform_types::{OidcProviderId, PlatformId as _, TeamId, WorkspaceId};
use serde_json::{Value, json};

use crate::{Area, TestResult, World};

pub(crate) const AREA: Area = Area {
    answers: ANSWERS,
    empty: EMPTY,
    query: |_, _| None,
    body,
};

/// See [`Area::answers`].
const ANSWERS: &[(&str, [u16; 4])] = &[
    ("add_person", [403, 403, 403, 201]),
    ("add_team_member", [403, 403, 403, 201]),
    ("create_oidc_provider", [403, 403, 403, 201]),
    ("create_service_principal", [403, 403, 403, 201]),
    ("create_service_token", [403, 403, 403, 201]),
    ("create_team", [403, 403, 403, 201]),
    ("create_trust_rule", [403, 403, 403, 201]),
    ("create_workspace", [403, 403, 403, 409]),
    ("deactivate_person", [403, 403, 403, 200]),
    ("deactivate_service_principal", [403, 403, 403, 200]),
    ("delete_oidc_provider", [403, 403, 403, 412]),
    ("delete_org_mail", [403, 403, 403, 412]),
    ("delete_service_principal", [403, 403, 403, 412]),
    ("delete_service_token", [403, 403, 403, 204]),
    ("delete_team", [403, 403, 403, 412]),
    ("delete_trust_rule", [403, 403, 403, 204]),
    ("delete_workspace", [403, 403, 403, 412]),
    ("get_oidc_provider", [403, 403, 403, 200]),
    ("get_org_mail", [403, 403, 403, 200]),
    ("get_org_overview", [403, 403, 403, 200]),
    ("get_org_setting", [403, 403, 403, 200]),
    ("get_organization", [200, 200, 200, 200]),
    ("get_organization_quotas", [200, 200, 200, 200]),
    ("get_person", [403, 403, 403, 200]),
    ("get_service_principal", [403, 403, 403, 200]),
    ("get_team", [403, 403, 403, 200]),
    ("get_workspace", [200, 200, 404, 200]),
    ("get_workspace_setting", [200, 200, 404, 200]),
    ("list_oidc_providers", [403, 403, 403, 200]),
    ("list_people", [403, 403, 403, 200]),
    ("list_person_owned", [403, 403, 403, 200]),
    ("list_service_principals", [403, 403, 403, 200]),
    ("list_service_tokens", [403, 403, 403, 200]),
    ("list_team_members", [403, 403, 403, 200]),
    ("list_teams", [403, 403, 403, 200]),
    ("list_trust_rules", [403, 403, 403, 200]),
    ("list_workspace_quotas", [200, 200, 404, 200]),
    ("list_workspaces", [200, 200, 200, 200]),
    ("reactivate_person", [403, 403, 403, 200]),
    ("reset_person_credentials", [403, 403, 403, 409]),
    ("reset_person_second_step", [403, 403, 403, 409]),
    ("reactivate_service_principal", [403, 403, 403, 200]),
    ("reinvite_person", [403, 403, 403, 200]),
    ("remove_team_member", [403, 403, 403, 204]),
    ("restore_workspace", [403, 403, 403, 409]),
    ("retry_workspace", [403, 403, 403, 409]),
    ("revoke_person_sessions", [403, 403, 403, 204]),
    ("set_org_mail", [403, 403, 403, 412]),
    ("set_org_setting", [403, 403, 403, 412]),
    ("set_organization_quotas", [403, 403, 403, 412]),
    ("set_workspace_quota", [403, 403, 404, 412]),
    ("set_workspace_setting", [403, 403, 404, 412]),
    ("test_oidc_provider", [403, 403, 403, 200]),
    ("test_org_mail", [403, 403, 403, 200]),
    ("update_oidc_provider", [403, 403, 403, 412]),
    ("update_organization", [403, 403, 403, 412]),
    ("update_person", [403, 403, 403, 412]),
    ("update_service_principal", [403, 403, 403, 412]),
    ("update_team", [403, 403, 403, 412]),
    ("update_workspace", [403, 403, 404, 412]),
];

/// See [`Area::empty`].
const EMPTY: &[(&str, &[usize])] = &[("list_workspaces", &[2])];

/// A trust rule any manager of a service principal may make.
fn trust_rule() -> Value {
    json!({
        "provider": "github",
        "claims": {"repository_id": "1", "repository_owner_id": "2", "ref": "refs/heads/main"},
        "scope": "run",
    })
}

/// Makes what the paths of this area name.
pub(crate) async fn fill(w: &mut World, boss: &str) -> TestResult {
    w.name("key", "schema.personal_quota_bytes");
    w.name("quota", "personal_storage");
    w.name("holder", "default");
    let dropped = w
            .plant(
                "WITH label AS (INSERT INTO endpoint_labels (region, label) VALUES ('eu-1', 'dropped') RETURNING label) \
                 INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region, state, created_by, \
                 deleted_at, purge_after) \
                 SELECT $1, gen_random_uuid(), 'dropped', 'dropped', label, 'eu-1', 'deleting', $3, now(), \
                 now() + interval '7 days' FROM label WHERE $2::uuid IS NOT NULL RETURNING id",
            )
            .await?;
    w.name("restore_workspace.ws", WorkspaceId::from_uuid(dropped));
    let provider = w
            .plant(
                "INSERT INTO oidc_providers (org_id, id, name, issuer, client_id, client_secret_ref) \
                 SELECT $1, gen_random_uuid(), 'Corp', 'https://idp.example.com', 'krishiv', 'env:WALK' \
                 WHERE $2::uuid IS NOT NULL AND $3::uuid IS NOT NULL RETURNING id",
            )
            .await?;
    w.name("provider", OidcProviderId::from_uuid(provider));
    // Two, because the admin deactivates the first, which revokes its tokens.
    let mut service = String::new();
    for (key, name) in [
        ("service_principal", "loader"),
        ("delete_service_token.service_principal", "reader"),
    ] {
        let made = w
            .make(boss, "/org/service-principals", json!({"name": name}))
            .await?;
        made["id"].as_str().ok_or("no id")?.clone_into(&mut service);
        w.name(key, &service);
    }
    let made = w
        .make(
            boss,
            &format!("/org/service-principals/{service}/tokens"),
            json!({"name": "ci"}),
        )
        .await?;
    // The second one keeps its rules: the first is deactivated during the walk.
    w.name("create_trust_rule.service_principal", &service);
    w.name("delete_trust_rule.service_principal", &service);
    let rule = w
        .make(
            boss,
            &format!("/org/service-principals/{service}/trust-rules"),
            trust_rule(),
        )
        .await?;
    w.name(
        "rule",
        rule["rule"]["id"]
            .as_str()
            .ok_or_else(|| rule.to_string())?,
    );
    w.name(
        "delete_service_token.token",
        made["id"]
            .as_str()
            .or(made["token"]["id"].as_str())
            .ok_or_else(|| made.to_string())?,
    );
    let made = w.make(boss, "/org/teams", json!({"name": "data"})).await?;
    let team = made["id"].as_str().ok_or("no id")?.to_owned();
    w.make(
        boss,
        &format!("/org/teams/{team}/members"),
        json!({"principal": w.named["person"]}),
    )
    .await?;
    w.name("team", &team);
    let _: TeamId = team.parse()?;
    // No request may reach this address, so the test email is not sent, and no name is looked up.
    w.plant(
        "INSERT INTO org_mail (org_id, host, port, encryption, from_address, from_name) \
         SELECT $1, '127.0.0.1', 587, 'starttls', 'krishiv@example.com', '' \
         WHERE $2::uuid IS NOT NULL AND $3::uuid IS NOT NULL RETURNING org_id",
    )
    .await?;
    w.name("get_org_setting.key", "session.idle_minutes");
    w.name("set_org_setting.key", "session.idle_minutes");
    Ok(())
}

/// See [`Area::body`].
fn body(w: &World, operation: &str) -> Option<Value> {
    Some(match operation {
        "set_workspace_setting" => json!({"value": 1000}),
        "set_org_mail" => json!({
            "host": "mail.example.com", "port": 587, "encryption": "starttls",
            "from_address": "krishiv@example.com",
        }),
        "set_org_setting" => json!({"value": 60}),
        "add_person" => json!({"name": "New", "email": "new@example.com"}),
        "create_oidc_provider" => json!({
            "name": "Other", "issuer": "https://other.example.com", "client_id": "krishiv",
            "client_secret_ref": "env:WALK",
        }),
        "update_oidc_provider" => json!({"name": "Renamed"}),
        "set_organization_quotas" => json!({"compute_vcpus": 64}),
        "set_workspace_quota" => json!({"limit": 1000}),
        "add_team_member" => json!({"principal": w.named["other"]}),
        "create_service_token" => json!({"name": "second"}),
        "create_trust_rule" => trust_rule(),
        "deactivate_person" => json!({}),
        "create_service_principal"
        | "create_team"
        | "create_workspace"
        | "update_organization"
        | "update_person"
        | "update_service_principal"
        | "update_team"
        | "update_workspace" => json!({"name": "renamed"}),
        _ => return None,
    })
}
