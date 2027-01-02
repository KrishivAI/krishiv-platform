// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Catalogs, schemas, objects, volumes and their files, branches, context items, connections, storage credentials,
//! external locations and the trash.

use krishiv_platform_types::{
    CdcSlotId, ConnectionId, ExternalLocationId, FileWriteHandleId, OperationId, PersonId,
    PlatformId as _, ResultShareId, StatementId, StorageCredentialId, VolumeId,
};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{Area, TestResult, World};

pub(crate) const AREA: Area = Area {
    answers: ANSWERS,
    empty: EMPTY,
    query,
    body,
};

/// See [`Area::answers`].
const ANSWERS: &[(&str, [u16; 4])] = &[
    ("abort_file_upload", [404, 404, 404, 404]),
    ("cdc_setup_script", [404, 404, 404, 404]),
    ("change_result_share", [404, 404, 404, 404]),
    ("complete_file_upload", [404, 404, 404, 404]),
    ("create_branch", [403, 403, 404, 201]),
    ("create_catalog", [403, 403, 404, 201]),
    ("create_connection", [403, 403, 404, 201]),
    ("create_context_item", [403, 403, 404, 201]),
    ("create_external_location", [400, 400, 404, 201]),
    ("create_result_share", [404, 404, 404, 404]),
    ("create_schema", [404, 403, 404, 201]),
    ("create_secret", [404, 404, 404, 503]),
    ("create_storage_credential", [403, 403, 404, 201]),
    ("create_volume", [404, 404, 404, 201]),
    ("delete_connection", [404, 404, 404, 404]),
    ("delete_context_item", [403, 403, 404, 404]),
    ("delete_external_location", [404, 404, 404, 404]),
    ("delete_file", [404, 404, 404, 404]),
    ("delete_storage_credential", [404, 404, 404, 404]),
    ("discard_branch", [403, 403, 404, 202]),
    ("drop_catalog", [404, 403, 404, 412]),
    ("drop_object", [404, 404, 404, 412]),
    ("drop_schema", [404, 404, 404, 412]),
    ("end_result_share", [404, 404, 404, 404]),
    ("get_branch", [200, 200, 404, 200]),
    ("get_catalog", [404, 200, 404, 200]),
    ("get_connection", [404, 404, 404, 404]),
    ("get_connector_manifest", [200, 200, 404, 200]),
    ("get_external_location", [404, 404, 404, 404]),
    ("get_file_upload", [404, 404, 404, 404]),
    // The catalog named here is a managed one, whose tables have ids.
    ("get_foreign_table", [404, 400, 404, 400]),
    ("get_object", [404, 404, 404, 200]),
    ("get_result_share", [404, 404, 404, 404]),
    ("get_schema", [404, 404, 404, 200]),
    ("get_storage_credential", [404, 404, 404, 404]),
    ("get_table_health", [404, 404, 404, 200]),
    ("get_table_load_preview", [404, 404, 404, 404]),
    ("get_table_maintenance", [404, 404, 404, 200]),
    ("get_table_stats", [404, 404, 404, 200]),
    ("get_volume_credentials", [404, 404, 404, 404]),
    ("get_workspace_maintenance", [200, 200, 404, 200]),
    ("install_samples", [403, 403, 404, 202]),
    ("list_alert_events", [200, 200, 404, 200]),
    ("list_branches", [200, 200, 404, 200]),
    ("list_catalogs", [200, 200, 404, 200]),
    ("list_cdc_slots", [200, 200, 404, 200]),
    ("list_connection_sessions", [404, 404, 404, 404]),
    ("list_connections", [200, 200, 404, 200]),
    ("list_connectors", [200, 200, 404, 200]),
    ("list_context_items", [200, 200, 404, 200]),
    ("list_dropped", [200, 200, 404, 200]),
    ("list_external_locations", [200, 200, 404, 200]),
    ("list_file_versions", [404, 404, 404, 404]),
    ("list_files", [404, 404, 404, 404]),
    ("list_foreign_tables", [404, 400, 404, 400]),
    ("list_objects", [404, 404, 404, 200]),
    ("list_result_shares", [404, 404, 404, 404]),
    ("list_schemas", [404, 200, 404, 200]),
    ("list_secrets", [200, 200, 404, 200]),
    ("list_storage_credentials", [200, 200, 404, 200]),
    ("list_table_commits", [404, 404, 404, 200]),
    ("load_table", [404, 404, 404, 404]),
    ("lookup_name", [404, 404, 404, 200]),
    ("move_file", [404, 404, 404, 404]),
    ("mute_table_stats", [404, 404, 404, 200]),
    ("patch_catalog", [404, 403, 404, 412]),
    ("patch_object", [404, 404, 404, 412]),
    ("patch_schema", [404, 404, 404, 412]),
    ("patch_secret", [404, 404, 404, 412]),
    ("purge_catalog", [404, 404, 404, 202]),
    ("purge_object", [404, 404, 404, 202]),
    ("purge_schema", [404, 404, 404, 202]),
    ("read_file", [404, 404, 404, 404]),
    ("read_result_share", [404, 404, 404, 404]),
    ("refresh_catalog", [404, 400, 404, 400]),
    ("rename_object", [404, 404, 404, 412]),
    ("restore_file", [404, 404, 404, 404]),
    ("rotate_connection", [404, 404, 404, 404]),
    // This install has no root key, so no secret gets a value here.
    ("rotate_secret", [404, 404, 404, 503]),
    ("search_names", [200, 200, 404, 200]),
    ("set_table_maintenance", [404, 404, 404, 412]),
    ("set_workspace_maintenance", [403, 403, 404, 412]),
    ("start_file_upload", [404, 404, 404, 404]),
    ("test_connection", [404, 404, 404, 404]),
    ("undrop_catalog", [404, 404, 404, 200]),
    ("undrop_object", [404, 404, 404, 200]),
    ("undrop_schema", [404, 404, 404, 200]),
    ("unmute_table_stats", [404, 404, 404, 200]),
    ("unwatch_cdc_slot", [404, 404, 404, 404]),
    ("update_connection", [404, 404, 404, 404]),
    ("update_context_item", [403, 403, 404, 404]),
    ("update_external_location", [404, 404, 404, 404]),
    ("update_storage_credential", [404, 404, 404, 404]),
    ("watch_cdc_slot", [404, 404, 404, 404]),
];

/// See [`Area::empty`].
const EMPTY: &[(&str, &[usize])] = &[
    ("list_catalogs", &[0]),
    ("list_dropped", &[0, 1]),
    ("list_schemas", &[1]),
    ("list_secrets", &[0, 1]),
    ("search_names", &[0, 1]),
];

/// Makes what the paths of this area name.
pub(crate) async fn fill(w: &mut World, boss: &str) -> TestResult {
    let trash = "now(), now() + interval '7 days'";
    let catalog = |name: &str, gone: &str| {
        format!(
            "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by, \
                 deleted_at, purge_after) \
                 VALUES ($1, $2, gen_random_uuid(), '{name}', '{name}', 'managed', $3, $3, {gone}) RETURNING id"
        )
    };
    let schema = |catalog: Uuid, name: &str, gone: &str| {
        format!(
            "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by, \
                 deleted_at, purge_after) \
                 VALUES ($1, $2, gen_random_uuid(), '{catalog}', '{name}', '{name}', $3, $3, {gone}) RETURNING id"
        )
    };
    let object = |schema: Uuid, name: &str, gone: &str| {
        format!(
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                 created_by, deleted_at, purge_after) \
                 VALUES ($1, $2, gen_random_uuid(), '{schema}', 'table', 'relation', '{name}', '{name}', $3, $3, \
                 {gone}) RETURNING id"
        )
    };
    let cat = w.plant(&catalog("main", "NULL, NULL")).await?;
    let sch = w.plant(&schema(cat, "sales", "NULL, NULL")).await?;
    let table = w.plant(&object(sch, "orders", "NULL, NULL")).await?;
    w.plant(&format!(
            "INSERT INTO tables (org_id, workspace_id, object_id, format, location, managed, created_by) \
             VALUES ($1, $2, '{table}', 'iceberg', 's3://b/orders', true, $3) RETURNING object_id"
        ))
        .await?;
    // The secret `create_connection` names.
    let secret = w.plant(&format!(
        "WITH made AS (INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, \
                                            owner_id, created_by) \
                       VALUES ($1, $2, gen_random_uuid(), '{sch}', 'secret', 'secret', 'pg', 'pg', $3, $3) \
                       RETURNING id) \
         INSERT INTO secrets (org_id, workspace_id, object_id, secret_kind, current_version, created_by) \
         SELECT $1, $2, id, 'generic', 1, $3 FROM made RETURNING object_id"
    ))
    .await?;
    w.name("rotate_secret.id", secret);
    w.name("patch_secret.id", secret);
    // The storage credential `create_external_location` names; the paths name one that is not there.
    let lake = w
        .plant(
            "INSERT INTO storage_credentials (org_id, workspace_id, id, name, name_key, cloud, identity, owner_id, \
                                              created_by) \
             VALUES ($1, $2, gen_random_uuid(), 'lake', 'lake', 'aws', \
                     '{\"role_arn\": \"arn:aws:iam::123456789012:role/lake\"}', $3, $3) RETURNING id",
        )
        .await?;
    w.name("lake", StorageCredentialId::from_uuid(lake));
    w.name("get_connector_manifest.kind", "postgres");
    w.name("cat", cat);
    w.name("sch", sch);
    w.name("tbl", "orders");
    w.name("id", table);
    for verb in ["purge", "undrop"] {
        let id = w.plant(&catalog(&format!("{verb}_c"), trash)).await?;
        w.name(&format!("{verb}_catalog.cat"), id);
        let id = w.plant(&schema(cat, &format!("{verb}_s"), trash)).await?;
        w.name(&format!("{verb}_schema.sch"), id);
        let id = w.plant(&object(sch, &format!("{verb}_o"), trash)).await?;
        w.name(&format!("{verb}_object.id"), id);
    }
    // Not a load, so there is no preview of it.
    w.name(
        "get_table_load_preview.operation",
        OperationId::from_uuid(Uuid::new_v4()),
    );
    w.name("vol", VolumeId::from_uuid(Uuid::new_v4()));
    w.name("path", "data/a.csv");
    w.name("handle", FileWriteHandleId::from_uuid(Uuid::new_v4()));
    let branch = w
        .make(
            boss,
            "/w/{ws}/branches",
            json!({"name": "fixture", "scope": "workspace"}),
        )
        .await?;
    w.name(
        "branch",
        branch["id"].as_str().ok_or("a branch with no id")?,
    );
    // As a webhook: a connection that is not there.
    w.name("con", ConnectionId::from_uuid(Uuid::new_v4()));
    w.name("slot", CdcSlotId::from_uuid(Uuid::new_v4()));
    w.name("scr", StorageCredentialId::from_uuid(Uuid::new_v4()));
    w.name("xlc", ExternalLocationId::from_uuid(Uuid::new_v4()));
    // As a webhook: a shared result that is not there.
    w.name("share", ResultShareId::from_uuid(Uuid::new_v4()));
    // As a webhook: a context item that is not there.
    w.name("item", Uuid::new_v4());
    Ok(())
}

/// See [`Area::query`].
fn query(_: &World, operation: &str) -> Option<String> {
    Some(match operation {
        "lookup_name" => "?name=main.sales.orders".to_owned(),
        "search_names" => "?q=orders".to_owned(),
        _ => return None,
    })
}

/// See [`Area::body`].
fn body(w: &World, operation: &str) -> Option<Value> {
    Some(match operation {
        "patch_object" | "patch_catalog" | "patch_schema" => json!({"comment": "changed"}),
        "create_catalog" | "create_schema" | "create_volume" => json!({"name": "walked"}),
        "create_secret" => {
            json!({"schema_id": w.named["sch"], "name": "walked", "value": "x"})
        }
        "rotate_secret" => json!({"value": "x"}),
        "patch_secret" => json!({"comment": "changed"}),
        "rename_object" => json!({"name": "walked"}),
        "set_table_maintenance" | "set_workspace_maintenance" => {
            json!({"snapshot_expiry": {"keep_days": 30}})
        }
        "create_result_share" => json!({
            "statement_id": StatementId::from_uuid(Uuid::new_v4()).to_string(),
            "title": "walked",
            "people": [PersonId::from_uuid(Uuid::new_v4()).to_string()],
        }),
        "change_result_share" => json!({"people": []}),
        "create_branch" => json!({"name": "walk", "scope": "workspace"}),
        "create_context_item" | "update_context_item" => json!({
            "name": "Churn", "source": "the data team", "published": true,
            "document": {"kind": "term", "definition": "Customers who left."},
        }),
        "watch_cdc_slot" => json!({"slot_name": "walked"}),
        "cdc_setup_script" => json!({
            "role": "krishiv_cdc", "publication_name": "shop",
            "tables": [{"schema": "public", "table": "orders"}],
        }),
        "create_connection" => json!({
            "name": "walked", "kind": "postgres",
            "options": {"host": "db.example.com", "database": "shop", "user": "reader"},
            "secret_refs": {"password": "main.sales.pg"},
        }),
        "rotate_connection" => json!({"value": "walked"}),
        "update_connection" | "update_storage_credential" | "update_external_location" => {
            json!({"name": "renamed"})
        }
        "create_storage_credential" => json!({
            "name": "walked", "cloud": "aws",
            "identity": {"role_arn": "arn:aws:iam::123456789012:role/lake"},
        }),
        "create_external_location" => json!({
            "name": "walked", "url": "s3://acme-data/walked", "credential_id": w.named["lake"],
        }),
        "get_volume_credentials" => json!({"prefix": "", "mode": "read"}),
        "undrop_catalog" | "undrop_schema" | "undrop_object" => json!({}),
        _ => return None,
    })
}
