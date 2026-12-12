// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The trash and `UNDROP` on a real Postgres (CT-T9): soft and hard drops by kind, one stamp for a cascade,
//! `UNDROP` within the period only and of the children dropped with the parent, name reuse, and the purge:
//! rows-only kinds go, objects with files stay held without a folder purge, the safety stop, the hooks, and one
//! organization's purge never touching another's rows.

use std::error::Error;
use std::sync::{Arc, Mutex};

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_catalog::trash::{BoxFuture, OPEN_EDITION_PERIOD};
use krishiv_platform_catalog::{
    FolderPurge, Level, Name, NameLevel, PURGE_MARGIN, PurgeHook, Trash, TrashError, held_for_files,
};
use krishiv_platform_store::StoreError;
use krishiv_platform_store::queue::housekeeping::{Step, Work};
use krishiv_platform_testkit::TestDb;
use sqlx::PgConnection;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const DAY: SignedDuration = SignedDuration::from_hours(24);

/// One organization's workspace with a managed catalog and a schema in it.
struct Ws {
    org: Uuid,
    ws: Uuid,
    catalog: Uuid,
    schema: Uuid,
    owner: Uuid,
}

async fn workspace(db: &TestDb) -> Result<Ws, Box<dyn Error>> {
    let (org, ws, owner) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(ws.to_string())
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'w', 'w', $3, 'local')",
    )
    .bind(org)
    .bind(ws)
    .bind(ws.to_string())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut tx = db.store.workspace(org, ws).await?;
    let catalog = catalog(&mut tx, org, ws, owner, "w", "managed").await?;
    let schema = schema(&mut tx, org, ws, catalog, owner, "shared").await?;
    tx.commit().await?;
    Ok(Ws {
        org,
        ws,
        catalog,
        schema,
        owner,
    })
}

async fn catalog(
    conn: &mut PgConnection,
    org: Uuid,
    ws: Uuid,
    owner: Uuid,
    name: &str,
    kind: &str,
) -> Result<Uuid, sqlx::Error> {
    sqlx::query_scalar(
        "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, connection_id, owner_id, \
                               created_by) \
         VALUES ($1, $2, gen_random_uuid(), $3, $3, $4, \
                 CASE WHEN $4 = 'foreign' THEN gen_random_uuid() END, $5, $5) RETURNING id",
    )
    .bind(org)
    .bind(ws)
    .bind(name)
    .bind(kind)
    .bind(owner)
    .fetch_one(conn)
    .await
}

async fn schema(
    conn: &mut PgConnection,
    org: Uuid,
    ws: Uuid,
    catalog: Uuid,
    owner: Uuid,
    name: &str,
) -> Result<Uuid, sqlx::Error> {
    sqlx::query_scalar(
        "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
         VALUES ($1, $2, gen_random_uuid(), $3, $4, $4, $5, $5) RETURNING id",
    )
    .bind(org)
    .bind(ws)
    .bind(catalog)
    .bind(name)
    .bind(owner)
    .fetch_one(conn)
    .await
}

/// An object of `kind` named `name` in `schema`, with its kind row: a `table` is managed unless `external`.
async fn object(
    conn: &mut PgConnection,
    w: &Ws,
    schema: Uuid,
    kind: &str,
    name: &str,
) -> Result<Uuid, sqlx::Error> {
    let base = kind.strip_prefix("external_").unwrap_or(kind);
    let ns = match base {
        "table" | "view" | "metric_view" | "materialized_view" | "streaming_table" => "relation",
        "model" | "registered_model" => "model",
        "mcp_service" => "service",
        other => other,
    };
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                              created_by) \
         VALUES ($1, $2, gen_random_uuid(), $3, $4, $5, $6, $6, $7, $7) RETURNING id",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(schema)
    .bind(base)
    .bind(ns)
    .bind(name)
    .bind(w.owner)
    .fetch_one(&mut *conn)
    .await?;
    let kind_row = match base {
        "table" => Some(
            "INSERT INTO tables (org_id, workspace_id, object_id, format, location, managed, stored_bytes, \
                                 created_by) \
             VALUES ($1, $2, $3, 'iceberg', 's3://b/t', $4, 1000, $5)",
        ),
        "view" => Some(
            "INSERT INTO views (org_id, workspace_id, object_id, dialects, created_by) \
             VALUES ($1, $2, $3, '{\"spark\": \"SELECT 1\"}', $5) -- $4",
        ),
        "function" => Some(
            "INSERT INTO functions (org_id, workspace_id, object_id, language, signature, body, created_by) \
             VALUES ($1, $2, $3, 'sql', '[]', 'SELECT 1', $5) -- $4",
        ),
        _ => None,
    };
    if let Some(sql) = kind_row {
        let managed = !kind.starts_with("external_");
        sqlx::query(sql)
            .bind(w.org)
            .bind(w.ws)
            .bind(id)
            .bind(managed)
            .bind(w.owner)
            .execute(&mut *conn)
            .await?;
    }
    Ok(id)
}

/// `(deleted_at in microseconds, purge_after in microseconds, version)` of a row, or `None` when it is gone.
async fn state(
    conn: &mut PgConnection,
    table: &str,
    id: Uuid,
) -> Result<Option<(Option<i64>, Option<i64>, i64)>, sqlx::Error> {
    macro_rules! state_sql {
        ($table:literal) => {
            concat!(
                "SELECT (extract(epoch FROM deleted_at) * 1000000)::bigint, \
                 (extract(epoch FROM purge_after) * 1000000)::bigint, version FROM ",
                $table,
                " WHERE id = $1"
            )
        };
    }
    let sql = match table {
        "objects" => state_sql!("objects"),
        "schemas" => state_sql!("schemas"),
        "catalogs" => state_sql!("catalogs"),
        other => {
            return Err(sqlx::Error::Protocol(format!(
                "state: no such table {other}"
            )));
        }
    };
    sqlx::query_as(sql).bind(id).fetch_optional(conn).await
}

/// Who dropped the rows `ids`, objects and schemas and catalogs, in no order.
async fn dropped_by(
    conn: &mut PgConnection,
    ids: &[Uuid],
) -> Result<Vec<Option<Uuid>>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT deleted_by FROM objects WHERE id = ANY($1) \
         UNION ALL SELECT deleted_by FROM schemas WHERE id = ANY($1) \
         UNION ALL SELECT deleted_by FROM catalogs WHERE id = ANY($1)",
    )
    .bind(ids)
    .fetch_all(conn)
    .await
}

fn micros(t: Timestamp) -> i64 {
    t.as_microsecond()
}

/// Runs the purge to its `Done`, each step in its own cross-organization transaction.
async fn purge(db: &TestDb, trash: &Trash, now: Timestamp) -> Result<(), StoreError> {
    let work = trash.purge_work();
    loop {
        let mut tx = db.store.cross_organization().await?;
        let step = work.run(&mut tx, now).await?;
        tx.commit().await?;
        if step == Step::Done {
            return Ok(());
        }
    }
}

#[derive(Default)]
struct Hook(Mutex<Vec<(Level, Uuid)>>);

impl PurgeHook for Hook {
    fn purged<'a>(
        &'a self,
        _conn: &'a mut PgConnection,
        _org_id: Uuid,
        _workspace_id: Uuid,
        level: Level,
        id: Uuid,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async move {
            self.0
                .lock()
                .map_err(|_| StoreError::Refused("poisoned".into()))?
                .push((level, id));
            Ok(())
        })
    }
}

/// A folder purge that always finds the folder empty after purging it (or never, with `false`).
struct Folders(bool);

impl FolderPurge for Folders {
    fn purge<'a>(
        &'a self,
        _conn: &'a mut PgConnection,
        _org_id: Uuid,
        _workspace_id: Uuid,
        _object_id: Uuid,
    ) -> BoxFuture<'a, Result<bool, StoreError>> {
        Box::pin(async move { Ok(self.0) })
    }
}

#[tokio::test]
async fn drops_are_soft_or_hard_by_kind_and_the_period_is_fixed_at_the_drop() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db).await?;
    let now = Timestamp::now();
    let plan = DAY * 30;
    let trash = Trash::default();
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    let table = object(&mut tx, &w, w.schema, "table", "t").await?;
    let view = object(&mut tx, &w, w.schema, "view", "v").await?;
    let external = object(&mut tx, &w, w.schema, "external_table", "e").await?;
    let model = object(&mut tx, &w, w.schema, "model", "m").await?;
    for id in [table, view, external, model] {
        trash.drop_object(&mut tx, id, w.owner, now, plan).await?;
    }
    // A managed table keeps the plan's period; a view always 7 days.
    let t = state(&mut tx, "objects", table).await?;
    assert_eq!(
        t,
        Some((Some(micros(now)), Some(micros(now.checked_add(plan)?)), 2))
    );
    let v = state(&mut tx, "objects", view).await?;
    assert_eq!(
        v.and_then(|v| v.1),
        Some(micros(now.checked_add(OPEN_EDITION_PERIOD)?))
    );
    // External tables and models are gone, the table's kind row with it.
    assert_eq!(state(&mut tx, "objects", external).await?, None);
    assert_eq!(state(&mut tx, "objects", model).await?, None);
    let kind_rows: i64 = sqlx::query_scalar("SELECT count(*) FROM tables WHERE object_id = $1")
        .bind(external)
        .fetch_one(&mut *tx)
        .await?;
    assert_eq!(kind_rows, 0);
    // A second drop finds no live row; the period fixed at the first drop stays.
    let later = now.checked_add(DAY)?;
    assert!(matches!(
        trash.drop_object(&mut tx, table, w.owner, later, DAY).await,
        Err(TrashError::NotFound)
    ));
    assert_eq!(state(&mut tx, "objects", table).await?, t);
    // The name is free at once.
    object(&mut tx, &w, w.schema, "table", "t").await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn undrop_restores_within_the_period_and_refuses_a_reused_name() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db).await?;
    let now = Timestamp::now();
    let trash = Trash::default();
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    let table = object(&mut tx, &w, w.schema, "table", "t").await?;
    trash
        .drop_object(&mut tx, table, w.owner, now, DAY * 7)
        .await?;
    let reused = object(&mut tx, &w, w.schema, "table", "t").await?;
    tx.commit().await?;

    let mut tx = db.store.workspace(w.org, w.ws).await?;
    match trash.undrop_object(&mut tx, table, None, now).await {
        Err(TrashError::Conflict(m)) => assert!(m.contains("UNDROP ... AS"), "{m}"),
        other => return Err(format!("expected a conflict, got {other:?}").into()),
    }
    tx.rollback().await?;

    let mut tx = db.store.workspace(w.org, w.ws).await?;
    let new_name = Name::new(NameLevel::Object, "T_Old")?;
    trash
        .undrop_object(&mut tx, table, Some(&new_name), now)
        .await?;
    assert_eq!(
        state(&mut tx, "objects", table).await?,
        Some((None, None, 3))
    );
    let (name, key): (String, String) =
        sqlx::query_as("SELECT name, name_key FROM objects WHERE id = $1")
            .bind(table)
            .fetch_one(&mut *tx)
            .await?;
    assert_eq!((name.as_str(), key.as_str()), ("T_Old", "t_old"));
    // The kind row came back unchanged.
    let bytes: i64 = sqlx::query_scalar("SELECT stored_bytes FROM tables WHERE object_id = $1")
        .bind(table)
        .fetch_one(&mut *tx)
        .await?;
    assert_eq!(bytes, 1000);
    // An undrop of a live object finds nothing in the trash.
    assert!(matches!(
        trash.undrop_object(&mut tx, reused, None, now).await,
        Err(TrashError::NotFound)
    ));
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn undrop_past_purge_after_is_not_found_before_the_purge_runs() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db).await?;
    let now = Timestamp::now();
    let trash = Trash::default();
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    let view = object(&mut tx, &w, w.schema, "view", "v").await?;
    trash.drop_object(&mut tx, view, w.owner, now, DAY).await?;
    let past = now.checked_add(OPEN_EDITION_PERIOD)?;
    assert!(matches!(
        trash.undrop_object(&mut tx, view, None, past).await,
        Err(TrashError::NotFound)
    ));
    // Its row is still there: only the purge deletes it.
    assert!(state(&mut tx, "objects", view).await?.is_some());
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn a_cascade_drop_stamps_one_time_and_undrop_restores_only_what_went_with_it() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db).await?;
    let earlier = Timestamp::now();
    let now = earlier.checked_add(SignedDuration::from_mins(5))?;
    let trash = Trash::default();
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    let dropper = Uuid::now_v7();
    let dropped_before = object(&mut tx, &w, w.schema, "table", "old").await?;
    trash
        .drop_object(&mut tx, dropped_before, w.owner, earlier, DAY * 7)
        .await?;
    let table = object(&mut tx, &w, w.schema, "table", "t").await?;
    let view = object(&mut tx, &w, w.schema, "view", "v").await?;
    let function = object(&mut tx, &w, w.schema, "function", "f").await?;
    let secret = object(&mut tx, &w, w.schema, "secret", "s").await?;
    assert!(matches!(
        trash
            .drop_schema(&mut tx, w.schema, false, w.owner, now, DAY * 7)
            .await,
        Err(TrashError::NotEmpty("schema"))
    ));
    trash
        .drop_schema(&mut tx, w.schema, true, dropper, now, DAY * 7)
        .await?;
    // One stamp for the schema and every child it took; the secret is gone; the earlier drop keeps its own.
    let stamps: Vec<Option<i64>> = sqlx::query_scalar(
        "SELECT (extract(epoch FROM deleted_at) * 1000000)::bigint FROM objects WHERE id = ANY($1) \
         UNION ALL SELECT (extract(epoch FROM deleted_at) * 1000000)::bigint FROM schemas WHERE id = $2",
    )
    .bind(&[table, view, function][..])
    .bind(w.schema)
    .fetch_all(&mut *tx)
    .await?;
    assert_eq!(stamps, vec![Some(micros(now)); 4]);
    let tree = [w.schema, table, view, function];
    assert_eq!(dropped_by(&mut tx, &tree).await?, vec![Some(dropper); 4]);
    assert_eq!(
        dropped_by(&mut tx, &[dropped_before]).await?,
        [Some(w.owner)]
    );
    assert_eq!(state(&mut tx, "objects", secret).await?, None);
    // An object cannot come back while its schema is in the trash.
    assert!(matches!(
        trash.undrop_object(&mut tx, table, None, now).await,
        Err(TrashError::Conflict(_))
    ));
    trash.undrop_schema(&mut tx, w.schema, None, now).await?;
    assert_eq!(dropped_by(&mut tx, &tree).await?, vec![None; 4]);
    for id in [table, view, function] {
        assert_eq!(
            state(&mut tx, "objects", id).await?.map(|s| s.0),
            Some(None)
        );
    }
    assert_eq!(
        state(&mut tx, "objects", dropped_before)
            .await?
            .and_then(|s| s.0),
        Some(micros(earlier))
    );
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn a_catalog_cascade_drop_and_undrop_and_a_foreign_catalog_is_hard() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db).await?;
    let now = Timestamp::now();
    let trash = Trash::default();
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    let table = object(&mut tx, &w, w.schema, "table", "t").await?;
    assert!(matches!(
        trash
            .drop_catalog(&mut tx, w.catalog, false, w.owner, now, DAY)
            .await,
        Err(TrashError::NotEmpty("catalog"))
    ));
    trash
        .drop_catalog(&mut tx, w.catalog, true, w.owner, now, DAY)
        .await?;
    assert_eq!(
        state(&mut tx, "catalogs", w.catalog)
            .await?
            .and_then(|s| s.0),
        Some(micros(now))
    );
    assert!(matches!(
        trash.undrop_schema(&mut tx, w.schema, None, now).await,
        Err(TrashError::Conflict(_))
    ));
    let tree = [w.catalog, w.schema, table];
    assert_eq!(dropped_by(&mut tx, &tree).await?, vec![Some(w.owner); 3]);
    trash.undrop_catalog(&mut tx, w.catalog, None, now).await?;
    assert_eq!(dropped_by(&mut tx, &tree).await?, vec![None; 3]);
    for (table_name, id) in [
        ("catalogs", w.catalog),
        ("schemas", w.schema),
        ("objects", table),
    ] {
        assert_eq!(
            state(&mut tx, table_name, id).await?.map(|s| s.0),
            Some(None)
        );
    }

    let foreign = catalog(&mut tx, w.org, w.ws, w.owner, "f", "foreign").await?;
    let fs = schema(&mut tx, w.org, w.ws, foreign, w.owner, "s").await?;
    let ft = object(&mut tx, &w, fs, "external_table", "t").await?;
    trash
        .drop_catalog(&mut tx, foreign, true, w.owner, now, DAY)
        .await?;
    assert_eq!(state(&mut tx, "catalogs", foreign).await?, None);
    assert_eq!(state(&mut tx, "schemas", fs).await?, None);
    assert_eq!(state(&mut tx, "objects", ft).await?, None);
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn the_purge_deletes_rows_only_kinds_and_holds_objects_with_files() -> TestResult {
    let db = TestDb::new().await?;
    let a = workspace(&db).await?;
    let b = workspace(&db).await?;
    let now = Timestamp::now();
    let hook = Arc::new(Hook::default());
    let trash = Trash::default().with_hook(hook.clone()).with_batch(2);
    let mut ids = Vec::new();
    for w in [&a, &b] {
        let mut tx = db.store.workspace(w.org, w.ws).await?;
        let view = object(&mut tx, w, w.schema, "view", "v").await?;
        let function = object(&mut tx, w, w.schema, "function", "f").await?;
        let table = object(&mut tx, w, w.schema, "table", "t").await?;
        let fresh = object(&mut tx, w, w.schema, "view", "fresh").await?;
        for id in [view, function, table] {
            trash.drop_object(&mut tx, id, a.owner, now, DAY).await?;
        }
        let later = now.checked_add(DAY * 6)?;
        trash
            .drop_object(&mut tx, fresh, a.owner, later, DAY)
            .await?;
        tx.commit().await?;
        ids.push((view, function, table, fresh));
    }
    // A's rows are due; B's were dropped a week later. One purge at A's due time.
    let due = now.checked_add(OPEN_EDITION_PERIOD)?;
    let mut tx = db.store.workspace(b.org, b.ws).await?;
    sqlx::query(
        "UPDATE objects SET deleted_at = deleted_at + interval '30 days', \
                            purge_after = purge_after + interval '30 days' WHERE deleted_at IS NOT NULL",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    purge(&db, &trash, due.checked_add(PURGE_MARGIN)?).await?;

    let (view, function, table, fresh) = ids[0];
    let mut tx = db.store.workspace(a.org, a.ws).await?;
    assert_eq!(state(&mut tx, "objects", view).await?, None);
    assert_eq!(state(&mut tx, "objects", function).await?, None);
    let kind_rows: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM views) + (SELECT count(*) FROM functions WHERE object_id = $1)",
    )
    .bind(function)
    .fetch_one(&mut *tx)
    .await?;
    // Only the undue `fresh` view's kind row is left in A.
    assert_eq!(kind_rows, 1);
    assert!(state(&mut tx, "objects", table).await?.is_some());
    assert!(state(&mut tx, "objects", fresh).await?.is_some());
    // The held table can no longer be undropped.
    assert!(matches!(
        trash.undrop_object(&mut tx, table, None, due).await,
        Err(TrashError::NotFound)
    ));
    tx.commit().await?;
    let mut tx = db.store.cross_organization().await?;
    assert_eq!(held_for_files(&mut tx, due).await?, 1);
    tx.commit().await?;
    // B's rows, not yet due, stay.
    let mut tx = db.store.workspace(b.org, b.ws).await?;
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM objects WHERE deleted_at IS NOT NULL")
        .fetch_one(&mut *tx)
        .await?;
    assert_eq!(left, 4);
    tx.commit().await?;
    let mut seen = hook.0.lock().map_err(|_| "poisoned")?.clone();
    seen.sort();
    let mut want = vec![(Level::Object, view), (Level::Object, function)];
    want.sort();
    assert_eq!(seen, want);

    // With a folder purge the table goes, then its schema and catalog once they are due and empty.
    let mut tx = db.store.workspace(a.org, a.ws).await?;
    trash
        .drop_object(&mut tx, fresh, a.owner, now, DAY)
        .await
        .or_else(|e| match e {
            TrashError::NotFound => Ok(()),
            e => Err(e),
        })?;
    trash
        .drop_catalog(&mut tx, a.catalog, true, a.owner, now, DAY)
        .await?;
    tx.commit().await?;
    let with_folders = trash.with_folder_purge(Arc::new(Folders(true)));
    purge(&db, &with_folders, due.checked_add(DAY * 30)?).await?;
    let mut tx = db.store.workspace(a.org, a.ws).await?;
    assert_eq!(state(&mut tx, "objects", table).await?, None);
    assert_eq!(state(&mut tx, "schemas", a.schema).await?, None);
    assert_eq!(state(&mut tx, "catalogs", a.catalog).await?, None);
    tx.commit().await?;
    let seen = hook.0.lock().map_err(|_| "poisoned")?.clone();
    assert!(seen.contains(&(Level::Object, table)));
    assert!(seen.contains(&(Level::Schema, a.schema)));
    assert!(seen.contains(&(Level::Catalog, a.catalog)));
    Ok(())
}

#[tokio::test]
async fn the_safety_stop_holds_a_run_over_fifty_tables_and_a_kept_folder_keeps_its_row()
-> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db).await?;
    let now = Timestamp::now();
    let trash = Trash::default();
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    let mut tables = Vec::new();
    for i in 0..51 {
        let id = object(&mut tx, &w, w.schema, "table", &format!("t{i}")).await?;
        trash.drop_object(&mut tx, id, w.owner, now, DAY).await?;
        tables.push(id);
    }
    tx.commit().await?;
    let due = now.checked_add(DAY * 2)?;
    let stopped = trash.clone().with_folder_purge(Arc::new(Folders(true)));
    match purge(&db, &stopped, due).await {
        Err(StoreError::Refused(m)) => assert!(m.contains("51 tables or volumes"), "{m}"),
        other => return Err(format!("expected the safety stop, got {other:?}").into()),
    }
    // Under the stop: a folder that is not empty keeps the row, and the run ends.
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    sqlx::query("DELETE FROM objects WHERE id = $1")
        .bind(tables[0])
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let kept = trash.with_folder_purge(Arc::new(Folders(false)));
    purge(&db, &kept, due).await?;
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM objects")
        .fetch_one(&mut *tx)
        .await?;
    assert_eq!(left, 50);
    tx.commit().await?;
    Ok(())
}

/// A folder purge that, at its first call, undrops `other` in its own transaction on the caller's earlier clock
/// (an API node behind the housekeeping loop's), then records every object it is asked to purge.
struct UndropOnFirstCall {
    db_store: krishiv_platform_store::Store,
    trash: Trash,
    org: Uuid,
    ws: Uuid,
    other: Uuid,
    clock: Timestamp,
    called: Mutex<Vec<Uuid>>,
}

impl FolderPurge for UndropOnFirstCall {
    fn purge<'a>(
        &'a self,
        _conn: &'a mut PgConnection,
        _org_id: Uuid,
        _workspace_id: Uuid,
        object_id: Uuid,
    ) -> BoxFuture<'a, Result<bool, StoreError>> {
        Box::pin(async move {
            let first = {
                let mut called = self
                    .called
                    .lock()
                    .map_err(|_| StoreError::Refused("poisoned".into()))?;
                called.push(object_id);
                called.len() == 1
            };
            if first {
                let mut tx = self.db_store.workspace(self.org, self.ws).await?;
                self.trash
                    .undrop_object(&mut tx, self.other, None, self.clock)
                    .await
                    .map_err(|e| StoreError::Refused(e.to_string()))?;
                tx.commit().await?;
            }
            Ok(true)
        })
    }
}

#[tokio::test]
async fn the_purge_never_purges_the_folder_of_a_row_undropped_after_its_read() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db).await?;
    let now = Timestamp::now();
    let trash = Trash::default();
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    let first = object(&mut tx, &w, w.schema, "table", "a").await?;
    let second = object(&mut tx, &w, w.schema, "table", "b").await?;
    trash.drop_object(&mut tx, first, w.owner, now, DAY).await?;
    let later = now.checked_add(SignedDuration::from_secs(1))?;
    trash
        .drop_object(&mut tx, second, w.owner, later, DAY)
        .await?;
    tx.commit().await?;
    // The loop's clock has passed both rows' `purge_after` and the margin; the API node's clock is behind the second
    // one's, further than the margin allows for: the lock and the check under it hold there too.
    let loop_clock = later
        .checked_add(DAY)?
        .checked_add(PURGE_MARGIN)?
        .checked_add(SignedDuration::from_millis(200))?;
    let api_clock = later
        .checked_add(DAY)?
        .checked_sub(SignedDuration::from_millis(300))?;
    let folders = Arc::new(UndropOnFirstCall {
        db_store: db.store.clone(),
        trash: trash.clone(),
        org: w.org,
        ws: w.ws,
        other: second,
        clock: api_clock,
        called: Mutex::new(Vec::new()),
    });
    purge(&db, &trash.with_folder_purge(folders.clone()), loop_clock).await?;
    assert_eq!(*folders.called.lock().map_err(|_| "poisoned")?, vec![first]);
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    assert_eq!(state(&mut tx, "objects", first).await?, None);
    assert_eq!(
        state(&mut tx, "objects", second).await?.map(|s| s.0),
        Some(None)
    );
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn held_rows_do_not_keep_the_purge_from_the_due_rows_behind_them() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db).await?;
    let now = Timestamp::now();
    let trash = Trash::default().with_batch(2);
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    let mut tables = Vec::new();
    for name in ["t1", "t2"] {
        let id = object(&mut tx, &w, w.schema, "table", name).await?;
        trash.drop_object(&mut tx, id, w.owner, now, DAY).await?;
        tables.push(id);
    }
    // Strictly after the two tables' `now + 1 day`: a view always gets 7 days, so `now + 1 day + 1 hour`.
    let view = object(&mut tx, &w, w.schema, "view", "v").await?;
    trash
        .drop_object(
            &mut tx,
            view,
            w.owner,
            now.checked_sub(DAY * 6)?
                .checked_add(SignedDuration::from_hours(1))?,
            DAY,
        )
        .await?;
    tx.commit().await?;
    let held = trash.with_folder_purge(Arc::new(Folders(false)));
    purge(&db, &held, now.checked_add(DAY * 2)?).await?;
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    assert_eq!(state(&mut tx, "objects", view).await?, None);
    for id in tables {
        assert!(state(&mut tx, "objects", id).await?.is_some());
    }
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn a_row_due_by_less_than_the_margin_is_not_purged() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db).await?;
    let now = Timestamp::now();
    let trash = Trash::default();
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    let table = object(&mut tx, &w, w.schema, "table", "t").await?;
    let view = object(&mut tx, &w, w.schema, "view", "v").await?;
    trash
        .drop_catalog(&mut tx, w.catalog, true, w.owner, now, OPEN_EDITION_PERIOD)
        .await?;
    tx.commit().await?;
    let purge_after = now.checked_add(OPEN_EDITION_PERIOD)?;
    let taken_at = purge_after.checked_add(PURGE_MARGIN)?;
    let folders = trash.clone().with_folder_purge(Arc::new(Folders(true)));
    // Past `purge_after`, one millisecond short of the margin: nothing goes, and nothing can be undropped.
    let short = taken_at.checked_sub(SignedDuration::from_millis(1))?;
    purge(&db, &folders, short).await?;
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    for id in [table, view] {
        assert!(state(&mut tx, "objects", id).await?.is_some());
        assert!(matches!(
            trash.undrop_object(&mut tx, id, None, purge_after).await,
            Err(TrashError::NotFound)
        ));
    }
    assert!(state(&mut tx, "schemas", w.schema).await?.is_some());
    assert!(state(&mut tx, "catalogs", w.catalog).await?.is_some());
    tx.commit().await?;
    purge(&db, &folders, taken_at).await?;
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    for id in [table, view] {
        assert_eq!(state(&mut tx, "objects", id).await?, None);
    }
    assert_eq!(state(&mut tx, "schemas", w.schema).await?, None);
    assert_eq!(state(&mut tx, "catalogs", w.catalog).await?, None);
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn a_cascade_drop_keeps_seven_days_for_the_fixed_period_kinds() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db).await?;
    let now = Timestamp::now();
    let plan = DAY * 30;
    let trash = Trash::default();
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    let table = object(&mut tx, &w, w.schema, "table", "t").await?;
    let view = object(&mut tx, &w, w.schema, "view", "v").await?;
    let function = object(&mut tx, &w, w.schema, "function", "f").await?;
    trash
        .drop_schema(&mut tx, w.schema, true, w.owner, now, plan)
        .await?;
    let week = micros(now.checked_add(OPEN_EDITION_PERIOD)?);
    let month = micros(now.checked_add(plan)?);
    assert_eq!(
        state(&mut tx, "objects", table).await?,
        Some((Some(micros(now)), Some(month), 2))
    );
    for id in [view, function] {
        assert_eq!(
            state(&mut tx, "objects", id).await?,
            Some((Some(micros(now)), Some(week), 2))
        );
    }
    // Past the view's and function's week, the schema comes back with its table only.
    let day_ten = now.checked_add(DAY * 10)?;
    trash
        .undrop_schema(&mut tx, w.schema, None, day_ten)
        .await?;
    assert_eq!(
        state(&mut tx, "objects", table).await?.map(|s| s.0),
        Some(None)
    );
    for id in [view, function] {
        assert_eq!(
            state(&mut tx, "objects", id).await?.map(|s| s.0),
            Some(Some(micros(now)))
        );
    }
    tx.commit().await?;
    Ok(())
}

/// The kinds the API lists are the kinds the `objects` table takes, read from its `CHECK` in the migrated database.
#[tokio::test]
async fn the_api_names_every_kind_of_the_table() -> TestResult {
    let db = TestDb::new().await?;
    let mut tx = db.store.organization(Uuid::new_v4()).await?;
    let check: String = sqlx::query_scalar(
        "SELECT pg_get_constraintdef(oid) FROM pg_constraint \
         WHERE conrelid = 'objects'::regclass AND conname = 'objects_kind_check'",
    )
    .fetch_one(&mut *tx)
    .await?;
    let mut table: Vec<&str> = check.split('\'').skip(1).step_by(2).collect();
    let mut api = krishiv_platform_catalog::api::routes::KINDS.to_vec();
    table.sort_unstable();
    api.sort_unstable();
    assert_eq!(api, table, "{check}");
    Ok(())
}

/// The purge waits for no other transaction: it passes over an object, a schema or a catalog that one holds, deletes
/// nothing of it (no hook is called), and takes it in a later run.
#[tokio::test]
async fn the_purge_passes_over_a_row_another_transaction_holds() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db).await?;
    let now = Timestamp::now();
    let hook = Arc::new(Hook::default());
    let trash = Trash::default().with_hook(hook.clone());
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    let view = object(&mut tx, &w, w.schema, "view", "v").await?;
    trash
        .drop_catalog(&mut tx, w.catalog, true, w.owner, now, DAY)
        .await?;
    tx.commit().await?;
    let due = now.checked_add(DAY * 8)?;
    let rows = [
        (
            Level::Object,
            view,
            "SELECT id FROM objects WHERE id = $1 FOR SHARE",
        ),
        (
            Level::Schema,
            w.schema,
            "SELECT id FROM schemas WHERE id = $1 FOR SHARE",
        ),
        (
            Level::Catalog,
            w.catalog,
            "SELECT id FROM catalogs WHERE id = $1 FOR SHARE",
        ),
    ];
    for (i, (_, id, lock)) in rows.into_iter().enumerate() {
        let mut holder = db.store.workspace(w.org, w.ws).await?;
        let held: Uuid = sqlx::query_scalar(lock)
            .bind(id)
            .fetch_one(&mut *holder)
            .await?;
        assert_eq!(held, id);
        tokio::time::timeout(std::time::Duration::from_secs(20), purge(&db, &trash, due)).await??;
        holder.commit().await?;
        // Everything below the held row is gone, the held row and its parents are not.
        let purged = hook.0.lock().map_err(|_| "poisoned")?.clone();
        let expected: Vec<(Level, Uuid)> = rows.iter().take(i).map(|r| (r.0, r.1)).collect();
        assert_eq!(purged, expected);
    }
    purge(&db, &trash, due).await?;
    let purged = hook.0.lock().map_err(|_| "poisoned")?.clone();
    assert_eq!(purged, rows.map(|r| (r.0, r.1)));
    Ok(())
}

/// The database's error code of a refused undrop.
fn code(refused: &Result<(), TrashError>) -> Option<String> {
    match refused {
        Err(TrashError::Store(StoreError::Database(sqlx::Error::Database(e)))) => {
            e.code().map(std::borrow::Cow::into_owned)
        }
        _ => None,
    }
}

/// An undrop waits for a drop of its parent under way, so it never leaves a live row under a parent in the trash.
#[tokio::test]
async fn an_undrop_waits_for_a_drop_of_its_parent() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db).await?;
    let now = Timestamp::now();
    let trash = Trash::default();
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    let view = object(&mut tx, &w, w.schema, "view", "v").await?;
    trash.drop_object(&mut tx, view, w.owner, now, DAY).await?;
    let gone = schema(&mut tx, w.org, w.ws, w.catalog, w.owner, "gone").await?;
    trash
        .drop_schema(&mut tx, gone, false, w.owner, now, DAY)
        .await?;
    tx.commit().await?;

    let mut dropping = db.store.workspace(w.org, w.ws).await?;
    trash
        .drop_catalog(&mut dropping, w.catalog, true, w.owner, now, DAY)
        .await?;
    for object in [true, false] {
        let mut tx = db.store.workspace(w.org, w.ws).await?;
        sqlx::query("SELECT set_config('lock_timeout', '200ms', true)")
            .execute(&mut *tx)
            .await?;
        let refused = if object {
            trash.undrop_object(&mut tx, view, None, now).await
        } else {
            trash.undrop_schema(&mut tx, gone, None, now).await
        };
        assert_eq!(code(&refused).as_deref(), Some("55P03"), "{refused:?}");
        tx.rollback().await?;
    }
    dropping.commit().await?;
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    for refused in [
        trash.undrop_object(&mut tx, view, None, now).await,
        trash.undrop_schema(&mut tx, gone, None, now).await,
    ] {
        assert!(
            matches!(refused, Err(TrashError::Conflict(_))),
            "{refused:?}"
        );
    }
    tx.commit().await?;
    Ok(())
}

/// At every call, how many objects of the workspace another transaction could still lock.
struct Lockable {
    db_store: krishiv_platform_store::Store,
    free: Mutex<Vec<usize>>,
}

impl PurgeHook for Lockable {
    fn purged<'a>(
        &'a self,
        _conn: &'a mut PgConnection,
        org_id: Uuid,
        workspace_id: Uuid,
        _level: Level,
        _id: Uuid,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async move {
            let mut tx = self.db_store.workspace(org_id, workspace_id).await?;
            let free: Vec<Uuid> =
                sqlx::query_scalar("SELECT id FROM objects FOR UPDATE SKIP LOCKED")
                    .fetch_all(&mut *tx)
                    .await?;
            tx.rollback().await?;
            self.free
                .lock()
                .map_err(|_| StoreError::Refused("poisoned".into()))?
                .push(free.len());
            Ok(())
        })
    }
}

/// A cascade drop holds every object before the first hook runs: a hook locks `grant_versions`, which come last in
/// the lock order.
#[tokio::test]
async fn a_cascade_drop_locks_its_objects_before_its_hooks_run() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db).await?;
    let now = Timestamp::now();
    let hook = Arc::new(Lockable {
        db_store: db.store.clone(),
        free: Mutex::new(Vec::new()),
    });
    let trash = Trash::default().with_hook(hook.clone());
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    for (kind, name) in [("external_table", "x"), ("view", "v"), ("table", "t")] {
        object(&mut tx, &w, w.schema, kind, name).await?;
    }
    let foreign = catalog(&mut tx, w.org, w.ws, w.owner, "f", "foreign").await?;
    let in_foreign = schema(&mut tx, w.org, w.ws, foreign, w.owner, "fs").await?;
    object(&mut tx, &w, in_foreign, "external_table", "fx").await?;
    tx.commit().await?;

    let mut tx = db.store.workspace(w.org, w.ws).await?;
    trash
        .drop_schema(&mut tx, w.schema, true, w.owner, now, DAY)
        .await?;
    tx.commit().await?;
    // The foreign catalog's one object is free here; the schema's three are held.
    assert_eq!(*hook.free.lock().map_err(|_| "poisoned")?, [1]);

    let mut tx = db.store.workspace(w.org, w.ws).await?;
    trash
        .drop_catalog(&mut tx, foreign, true, w.owner, now, DAY)
        .await?;
    tx.commit().await?;
    // The schema's two objects in the trash are free; the foreign catalog's one is held through its three hooks.
    assert_eq!(*hook.free.lock().map_err(|_| "poisoned")?, [1, 2, 2, 2]);
    Ok(())
}
