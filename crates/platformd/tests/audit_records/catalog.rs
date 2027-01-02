// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! The catalog's objects, the trash, a volume's files, the samples, the context items, the connections and
//! the storage credentials with their external locations.

use std::error::Error;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_catalog::Level;
use krishiv_platform_catalog::trash::STOP_OBJECTS;
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{CdcSlotId, ConnectionId, PlatformId as _};
use platformd::trash::trash;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Area, Run, TestResult, World, leaves_its_records, stale, text, to, with};

pub(crate) const AREA: Area = Area {
    name: "catalog",
    operations: &OPERATIONS,
    // Nothing here reaches a source: `platformd`'s `connection_routes` tests hold the records of their allowed calls.
    without_allowed: &["check_cdc_setup", "drop_cdc_slot"],
    without_failed: &WITHOUT_FAILED,
    elsewhere: &[&FILES, &CATALOG, &RESULT_SHARES, &SECRETS],
};

#[test]
fn each_operation_leaves_its_records() -> TestResult {
    leaves_its_records(&AREA, async |run| {
        context(run).await?;
        objects(run).await?;
        connections(run).await?;
        storage(run).await
    })
}

/// The served operations of the area that record and need a caller, by name.
const OPERATIONS: [&str; 54] = [
    "abort_file_upload",
    "change_result_share",
    "check_cdc_setup",
    "complete_file_upload",
    "create_branch",
    "create_catalog",
    "create_connection",
    "create_context_item",
    "create_external_location",
    "create_result_share",
    "create_schema",
    "create_secret",
    "create_storage_credential",
    "create_volume",
    "delete_connection",
    "delete_context_item",
    "delete_external_location",
    "delete_file",
    "delete_storage_credential",
    "discard_branch",
    "drop_catalog",
    "drop_cdc_slot",
    "drop_object",
    "drop_schema",
    "end_result_share",
    "get_volume_credentials",
    "install_samples",
    "load_table",
    "mark_cdc_slot_handled",
    "move_file",
    "mute_table_stats",
    "patch_catalog",
    "patch_object",
    "patch_schema",
    "patch_secret",
    "purge_catalog",
    "purge_object",
    "purge_schema",
    "read_file",
    "read_result_share",
    "rename_object",
    "restore_file",
    "rotate_secret",
    "set_table_maintenance",
    "set_workspace_maintenance",
    "start_file_upload",
    "test_connection",
    "undrop_catalog",
    "undrop_object",
    "undrop_schema",
    "unmute_table_stats",
    "unwatch_cdc_slot",
    "update_connection",
    "update_context_item",
    "update_external_location",
    "update_storage_credential",
    "watch_cdc_slot",
];

/// No failing call here, and why.
const WITHOUT_FAILED: [&str; 1] = [
    // Fails above the purge safety stop, which one object reaches only beside running purges (`platformd`'s
    // `trash_routes` tests hold the `failed` record of a purge); else only an error of ours.
    "purge_object",
];

/// The catalog's writes over the REST API (drops, schema, catalog and volume create, comment changes of catalogs
/// and schemas, rename), the maintenance settings and a branch's create and discard, which have no call here yet.
/// `platformd`'s `browse_routes` and `branch_routes` tests hold the records of their allowed and refused calls. A
/// failed call of one (a stale `If-Match`, a name taken) leaves no record yet: when it does, its calls come here and
/// this list goes.
const CATALOG: [&str; 15] = [
    "create_branch",
    "create_catalog",
    "create_schema",
    "create_volume",
    "discard_branch",
    "drop_catalog",
    "drop_object",
    "drop_schema",
    "mute_table_stats",
    "patch_catalog",
    "patch_schema",
    "rename_object",
    "set_table_maintenance",
    "set_workspace_maintenance",
    "unmute_table_stats",
];

/// The secrets, which have no call here: this server has no root key, so none gets a value. `platformd`'s
/// `secret_routes` tests hold the records of their allowed, refused and failed calls.
const SECRETS: [&str; 3] = ["create_secret", "patch_secret", "rotate_secret"];

/// The shared results, which have no call here: a share is made from a finished statement of a running compute, and
/// this server has no compute. The catalog crate's `result_shares` tests hold the records of their allowed calls and of
/// a refused read.
const RESULT_SHARES: [&str; 4] = [
    "change_result_share",
    "create_result_share",
    "end_result_share",
    "read_result_share",
];

/// The operations on a volume's files and the load of one into a table, which have no call here: a folder install takes
/// no upload, so there is no file to call them on, and gives no storage keys (`volume_files::keys` holds a key's
/// records). The catalog crate's route and load tests hold the records of their allowed and failed calls.
const FILES: [&str; 9] = [
    "abort_file_upload",
    "complete_file_upload",
    "delete_file",
    "get_volume_credentials",
    "load_table",
    "move_file",
    "read_file",
    "restore_file",
    "start_file_upload",
];

/// The samples, and what the workspace wrote about its tables.
async fn context(run: &mut Run<'_>) -> TestResult {
    let mut admin = run.w.db.connect_admin().await?;
    // Another catalog has the name of the samples'.
    sqlx::query(
        "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
         VALUES ($1, $2, gen_random_uuid(), 'samples', 'samples', 'managed', $3, $3)",
    )
    .bind(run.w.org)
    .bind(run.w.ws)
    .bind(run.w.person)
    .execute(&mut admin)
    .await?;
    run.fails("install_samples", to("")).await?;
    sqlx::query("DELETE FROM catalogs WHERE name_key = 'samples'")
        .execute(&mut admin)
        .await?;
    run.made("install_samples", to("")).await?;

    // What the workspace wrote about its tables: a second item of the name is refused, and so is a change from an
    // old version.
    let term = |definition: &str| {
        json!({
            "name": "Churn", "source": "the data team", "published": true,
            "document": {"kind": "term", "definition": definition},
        })
    };
    let item = run
        .made("create_context_item", with("", term("Customers who left.")))
        .await?;
    let item = text(&item, "id")?;
    run.fails("create_context_item", with("", term("Another meaning.")))
        .await?;
    run.made("update_context_item", with(&item, term("Who left.")))
        .await?;
    run.fails("update_context_item", stale(&item, term("Who stayed.")))
        .await?;
    run.fails("delete_context_item", stale(&item, Value::Null))
        .await?;
    run.made("delete_context_item", to(&item)).await?;
    Ok(())
}

/// The catalog's comment change, and the trash's undrops and purges.
async fn objects(run: &mut Run<'_>) -> TestResult {
    let lake = Lake::new(run.w).await?;
    run.made("patch_object", with(&lake.notes, json!({"comment": "raw"})))
        .await?;
    run.fails("patch_object", stale(&lake.notes, json!({"comment": "x"})))
        .await?;
    for (operation, [back, twin]) in [
        ("undrop_catalog", &lake.catalogs),
        ("undrop_schema", &lake.schemas),
        ("undrop_object", &lake.views),
    ] {
        run.made(operation, with(back, json!({}))).await?;
        // A live one has its name.
        run.fails(operation, with(twin, json!({}))).await?;
    }
    for (operation, [gone, big]) in [
        ("purge_catalog", &lake.purged_catalogs),
        ("purge_schema", &lake.purged_schemas),
    ] {
        run.made(operation, to(gone)).await?;
        // Above the purge safety stop.
        run.fails(operation, to(big)).await?;
    }
    run.made("purge_object", to(&lake.gone)).await?;
    Ok(())
}

/// A connection, with a secret put in as the create would: the server here has no secrets store to make one.
async fn connections(run: &mut Run<'_>) -> TestResult {
    let mut tx = run.w.db.store.workspace(run.w.org, run.w.ws).await?;
    let mut rows = Rows {
        tx: &mut tx,
        w: run.w,
    };
    let vault = rows.catalog("vault").await?;
    let keys = rows.schema(vault, "keys").await?;
    sqlx::query(
        "WITH made AS (INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, \
                                            owner_id, created_by) \
                       VALUES ($1, $2, gen_random_uuid(), $3, 'secret', 'secret', 'pg', 'pg', $4, $4) RETURNING id) \
         INSERT INTO secrets (org_id, workspace_id, object_id, secret_kind, current_version, created_by) \
         SELECT $1, $2, id, 'generic', 1, $4 FROM made",
    )
    .bind(run.w.org)
    .bind(run.w.ws)
    .bind(keys)
    .bind(run.w.person)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let options = json!({"host": "db.example.com", "database": "shop", "user": "reader"});
    let connection = json!({
        "name": "shop", "kind": "postgres", "options": options,
        "secret_refs": {"password": "vault.keys.pg"},
    });
    let made = run
        .made("create_connection", with("", connection.clone()))
        .await?;
    let id = text(&made, "id")?;
    run.fails("create_connection", with("", connection)).await?;
    run.made("update_connection", with(&id, json!({"name": "till"})))
        .await?;
    run.fails("update_connection", stale(&id, json!({"name": "shop"})))
        .await?;
    run.made("test_connection", to(&id)).await?;
    run.fails(
        "test_connection",
        with(&id, json!({"options": {"port": 0}})),
    )
    .await?;
    run.fails("delete_connection", stale(&id, Value::Null))
        .await?;
    slots(run, &id).await?;
    run.made("delete_connection", to(&id)).await?;
    Ok(())
}

/// A slot watched on the connection `connection`, and one that the platform made, which cannot be unwatched.
async fn slots(run: &mut Run<'_>, connection: &str) -> TestResult {
    let watch = json!({"slot_name": "debezium"});
    let made = run
        .made("watch_cdc_slot", with(connection, watch.clone()))
        .await?;
    let watched = format!("{connection}/{}", text(&made, "id")?);
    run.fails("watch_cdc_slot", with(connection, watch)).await?;
    // Only a pipeline makes a managed slot, and there is none here.
    let mut admin = run.w.db.connect_admin().await?;
    let managed = CdcSlotId::from_uuid(Uuid::new_v4());
    sqlx::query(
        "INSERT INTO cdc_slots (org_id, workspace_id, id, connection_id, slot_name, origin, state, created_by) \
         VALUES ($1, $2, $3, $4, 'made', 'managed', 'created', $5)",
    )
    .bind(run.w.org)
    .bind(run.w.ws)
    .bind(managed.as_uuid())
    .bind(connection.parse::<ConnectionId>()?.as_uuid())
    .bind(run.w.person)
    .execute(&mut admin)
    .await?;
    run.fails("unwatch_cdc_slot", to(&format!("{connection}/{managed}")))
        .await?;
    let (slot, name) = (managed.to_string(), json!({"slot_name": "made"}));
    run.fails_with(409, "drop_cdc_slot", with(&slot, name.clone()))
        .await?;
    run.fails_with(409, "mark_cdc_slot_handled", with(&slot, name.clone()))
        .await?;
    let check = json!({
        "publication_name": "shop", "tables": [{"schema": "public", "table": "orders"}],
    });
    run.fails_with(409, "check_cdc_setup", with(connection, check))
        .await?;
    sqlx::query("UPDATE cdc_slots SET state = 'orphaned' WHERE origin = 'managed'")
        .execute(&mut admin)
        .await?;
    run.made("mark_cdc_slot_handled", with(&slot, name)).await?;
    run.made("unwatch_cdc_slot", to(&watched)).await?;
    Ok(())
}

/// A storage credential and an external location on it. The credential's delete is last: a location keeps it.
async fn storage(run: &mut Run<'_>) -> TestResult {
    let credential = json!({
        "name": "lake", "cloud": "aws", "identity": {"role_arn": "arn:aws:iam::123456789012:role/lake"},
    });
    let made = run
        .made("create_storage_credential", with("", credential.clone()))
        .await?;
    let lake = text(&made, "id")?;
    run.fails("create_storage_credential", with("", credential))
        .await?;
    let rename = json!({"name": "ocean"});
    run.made("update_storage_credential", with(&lake, rename.clone()))
        .await?;
    run.fails("update_storage_credential", stale(&lake, rename))
        .await?;
    let location =
        json!({"name": "landing", "url": "s3://acme-data/landing", "credential_id": lake});
    let made = run
        .made("create_external_location", with("", location.clone()))
        .await?;
    let id = text(&made, "id")?;
    run.fails("create_external_location", with("", location))
        .await?;
    let rename = json!({"name": "arrivals"});
    run.made("update_external_location", with(&id, rename.clone()))
        .await?;
    run.fails("update_external_location", stale(&id, rename))
        .await?;
    run.fails("delete_external_location", stale(&id, Value::Null))
        .await?;
    run.made("delete_external_location", to(&id)).await?;
    run.fails("delete_storage_credential", stale(&lake, Value::Null))
        .await?;
    run.made("delete_storage_credential", to(&lake)).await?;
    Ok(())
}

/// Catalog rows of the first workspace for the catalog's calls, made in SQL and dropped through the trash. Each pair
/// is one the call takes and one it refuses after the access check: a twin's name is taken by a live row, and a big
/// one holds more tables than the purge safety stop.
struct Lake {
    /// A live view.
    notes: String,
    /// Dropped catalogs, schemas and views: one to undrop and a twin.
    catalogs: [String; 2],
    schemas: [String; 2],
    views: [String; 2],
    /// Dropped catalogs and schemas: an empty one and a big one.
    purged_catalogs: [String; 2],
    purged_schemas: [String; 2],
    /// A dropped view to purge.
    gone: String,
}

impl Lake {
    async fn new(w: &World) -> Result<Self, Box<dyn Error>> {
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        let mut lake = Rows { tx: &mut tx, w };
        let main = lake.catalog("lake").await?;
        let sales = lake.schema(main, "sales").await?;
        let notes = lake.object(sales, "notes").await?;
        let mut catalogs = Vec::new();
        for name in ["c_back", "c_twin", "c_gone", "c_big"] {
            let id = lake.catalog(name).await?;
            if name == "c_big" {
                let big = lake.schema(id, "big").await?;
                lake.tables(big).await?;
            }
            lake.drop(Level::Catalog, id).await?;
            catalogs.push(id);
        }
        let mut schemas = Vec::new();
        for name in ["s_back", "s_twin", "s_gone", "s_big"] {
            let id = lake.schema(main, name).await?;
            if name == "s_big" {
                lake.tables(id).await?;
            }
            lake.drop(Level::Schema, id).await?;
            schemas.push(id);
        }
        let mut views = Vec::new();
        for name in ["v_back", "v_twin", "v_gone"] {
            let id = lake.object(sales, name).await?;
            lake.drop(Level::Object, id).await?;
            views.push(id);
        }
        // The twins' names, live again.
        lake.catalog("c_twin").await?;
        lake.schema(main, "s_twin").await?;
        lake.object(sales, "v_twin").await?;
        tx.commit().await?;
        let text = |ids: &[Uuid]| -> [String; 2] { [ids[0].to_string(), ids[1].to_string()] };
        Ok(Self {
            notes: notes.to_string(),
            catalogs: text(&catalogs[..2]),
            schemas: text(&schemas[..2]),
            views: text(&views[..2]),
            purged_catalogs: text(&catalogs[2..]),
            purged_schemas: text(&schemas[2..]),
            gone: views[2].to_string(),
        })
    }
}

/// Makes and drops catalog rows in one transaction.
struct Rows<'a> {
    tx: &'a mut TenantTx,
    w: &'a World,
}

impl Rows<'_> {
    async fn catalog(&mut self, name: &str) -> Result<Uuid, Box<dyn Error>> {
        Ok(sqlx::query_scalar(
            "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
             VALUES ($1, $2, gen_random_uuid(), $3, $3, 'managed', $4, $4) RETURNING id",
        )
        .bind(self.w.org)
        .bind(self.w.ws)
        .bind(name)
        .bind(self.w.person)
        .fetch_one(&mut **self.tx)
        .await?)
    }

    async fn schema(&mut self, catalog: Uuid, name: &str) -> Result<Uuid, Box<dyn Error>> {
        Ok(sqlx::query_scalar(
            "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
             VALUES ($1, $2, gen_random_uuid(), $3, $4, $4, $5, $5) RETURNING id",
        )
        .bind(self.w.org)
        .bind(self.w.ws)
        .bind(catalog)
        .bind(name)
        .bind(self.w.person)
        .fetch_one(&mut **self.tx)
        .await?)
    }

    /// A view.
    async fn object(&mut self, schema: Uuid, name: &str) -> Result<Uuid, Box<dyn Error>> {
        Ok(sqlx::query_scalar(
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                                  created_by) \
             VALUES ($1, $2, gen_random_uuid(), $3, 'view', 'relation', $4, $4, $5, $5) RETURNING id",
        )
        .bind(self.w.org)
        .bind(self.w.ws)
        .bind(schema)
        .bind(name)
        .bind(self.w.person)
        .fetch_one(&mut **self.tx)
        .await?)
    }

    /// One table more than the purge safety stop.
    async fn tables(&mut self, schema: Uuid) -> Result<(), Box<dyn Error>> {
        sqlx::query(
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                                  created_by) \
             SELECT $1, $2, gen_random_uuid(), $3, 'table', 'relation', 't' || n, 't' || n, $4, $4 \
             FROM generate_series(1, $5::bigint + 1) n",
        )
        .bind(self.w.org)
        .bind(self.w.ws)
        .bind(schema)
        .bind(self.w.person)
        .bind(STOP_OBJECTS)
        .execute(&mut **self.tx)
        .await?;
        Ok(())
    }

    /// Drops `id` with what lies in it.
    async fn drop(&mut self, level: Level, id: Uuid) -> Result<(), Box<dyn Error>> {
        let (by, now, period) = (
            self.w.person,
            Timestamp::now(),
            SignedDuration::from_hours(168),
        );
        let trash = trash();
        match level {
            Level::Catalog => trash.drop_catalog(self.tx, id, true, by, now, period).await,
            Level::Schema => trash.drop_schema(self.tx, id, true, by, now, period).await,
            Level::Object => trash.drop_object(self.tx, id, by, now, period).await,
        }?;
        Ok(())
    }
}
