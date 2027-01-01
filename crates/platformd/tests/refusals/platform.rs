// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Operations, home, health, usage, webhooks, feature flags and backups.

use krishiv_platform_types::{OperationId, PlatformId as _, WebhookId, WorkspaceId};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{Area, TestResult, World};

pub(crate) const AREA: Area = Area {
    answers: ANSWERS,
    empty: &[],
    query: |_, _| None,
    body,
};

/// See [`Area::answers`].
const ANSWERS: &[(&str, [u16; 4])] = &[
    ("cancel_operation", [409, 409, 404, 409]),
    ("cancel_org_operation", [403, 403, 403, 409]),
    ("create_backup", [403, 403, 403, 409]),
    ("create_webhook", [403, 403, 404, 400]),
    ("delete_flag", [403, 403, 403, 404]),
    ("delete_flag_rule", [403, 403, 403, 404]),
    ("delete_webhook", [403, 403, 404, 404]),
    ("dismiss_onboarding", [204, 204, 404, 204]),
    ("get_backup_schedule", [403, 403, 403, 200]),
    ("get_flag", [403, 403, 403, 404]),
    ("get_home", [200, 200, 404, 200]),
    ("get_onboarding", [200, 200, 404, 200]),
    ("get_lineage_export", [403, 403, 404, 200]),
    ("get_operation", [200, 200, 404, 200]),
    ("get_org_operation", [403, 403, 403, 200]),
    ("get_system_health", [403, 403, 403, 200]),
    ("get_usage", [200, 200, 404, 200]),
    ("get_webhook", [403, 403, 404, 404]),
    ("get_workspace_flags", [200, 200, 404, 200]),
    ("get_workspace_health", [200, 200, 404, 200]),
    ("list_backups", [403, 403, 403, 200]),
    ("list_flags", [403, 403, 403, 200]),
    ("list_webhook_deliveries", [403, 403, 404, 404]),
    ("list_webhooks", [403, 403, 404, 200]),
    ("restore_onboarding", [204, 204, 404, 204]),
    ("send_product_events", [202, 202, 202, 202]),
    ("set_flag_rule", [403, 403, 403, 404]),
    ("test_lineage_export", [403, 403, 404, 409]),
    ("update_backup_schedule", [403, 403, 403, 412]),
    ("update_flag", [403, 403, 403, 404]),
    ("update_lineage_export", [403, 403, 404, 412]),
    ("update_webhook", [403, 403, 404, 404]),
];

/// Makes what the paths of this area name.
pub(crate) async fn fill(w: &mut World) -> TestResult {
    w.name("flag", "old.flag");
    w.name("scope", "workspace");
    w.name("scope_id", WorkspaceId::from_uuid(w.ws));
    let operation = w
            .plant(
                "INSERT INTO operations (org_id, workspace_id, id, kind, target_type, target_id, created_by) \
                 VALUES ($1, $2, gen_random_uuid(), 'walk', 'workspace', $2, $3) RETURNING id",
            )
            .await?;
    w.name("op", OperationId::from_uuid(operation));
    // A refusal comes before the lookup, so a webhook that is not there is as good as one that is.
    w.name("webhook", WebhookId::from_uuid(Uuid::new_v4()));
    let operation = w
        .plant(
            "INSERT INTO org_operations (org_id, id, kind, target_type, target_id, created_by) \
                 VALUES ($1, gen_random_uuid(), 'walk', 'workspace', $2, $3) RETURNING id",
        )
        .await?;
    for id in ["get_org_operation.op", "cancel_org_operation.op"] {
        w.name(id, OperationId::from_uuid(operation));
    }
    Ok(())
}

/// See [`Area::body`].
fn body(_: &World, operation: &str) -> Option<Value> {
    Some(match operation {
        "create_webhook" => json!({
            "name": "walk", "url": "https://hooks.example.com/walk", "events": ["compute.started"],
        }),
        "update_webhook" => json!({"name": "renamed"}),
        "update_backup_schedule" => json!({
            "enabled": false, "cron": "0 2 * * *", "timezone": "UTC", "keep": 7, "target": "nas",
        }),
        "update_lineage_export" => json!({
            "enabled": false, "include_sql": false, "include_personal": false,
        }),
        "update_flag" => json!({"description": "changed"}),
        "set_flag_rule" => json!({"value": true}),
        "send_product_events" => json!({"events": []}),
        _ => return None,
    })
}
