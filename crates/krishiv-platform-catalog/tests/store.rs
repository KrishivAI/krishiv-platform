// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The catalog's tables on a real Postgres: the stored fold version is this build's, uniqueness is on the key
//! over live rows in each name space, and the keys hold.

use std::error::Error;

use sqlx::PgConnection;
use uuid::Uuid;

use krishiv_platform_catalog::{
    FOLD_VERSION, FoldVersionError, Name, NameLevel, check_fold_version, name_key,
};
use krishiv_platform_testkit::TestDb;

type TestResult = Result<(), Box<dyn Error>>;

fn sqlstate<T>(result: Result<T, sqlx::Error>) -> Option<String> {
    match result {
        Err(sqlx::Error::Database(e)) => e.code().map(|c| c.into_owned()),
        _ => None,
    }
}

/// An organization with one workspace, a catalog and a schema in it; answers the ids.
struct Ws {
    org: Uuid,
    ws: Uuid,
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
    let catalog: Uuid = sqlx::query_scalar(
        "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, role, owner_id, created_by) \
         VALUES ($1, $2, gen_random_uuid(), 'w', 'w', 'managed', 'workspace', $3, $3) RETURNING id",
    )
    .bind(org)
    .bind(ws)
    .bind(owner)
    .fetch_one(&mut *tx)
    .await?;
    let schema: Uuid = sqlx::query_scalar(
        "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
         VALUES ($1, $2, gen_random_uuid(), $3, 'shared', 'shared', $4, $4) RETURNING id",
    )
    .bind(org)
    .bind(ws)
    .bind(catalog)
    .bind(owner)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Ws {
        org,
        ws,
        schema,
        owner,
    })
}

/// Inserts an object named `name` of `kind` (in name space `ns`), its key made by [`Name::new`].
async fn object(
    conn: &mut PgConnection,
    w: &Ws,
    kind: &str,
    ns: &str,
    name: &str,
) -> Result<Uuid, sqlx::Error> {
    let name =
        Name::new(NameLevel::Object, name).map_err(|e| sqlx::Error::Protocol(e.to_string()))?;
    sqlx::query_scalar(
        "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
         created_by) VALUES ($1, $2, gen_random_uuid(), $3, $4, $5, $6, $7, $8, $8) RETURNING id",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(w.schema)
    .bind(kind)
    .bind(ns)
    .bind(&name.name)
    .bind(&name.key)
    .bind(w.owner)
    .fetch_one(conn)
    .await
}

#[tokio::test]
async fn the_database_records_this_builds_fold_version() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    let stored: String =
        sqlx::query_scalar("SELECT value FROM install_settings WHERE key = 'catalog.fold_version'")
            .fetch_one(&mut admin)
            .await?;
    assert_eq!(stored, FOLD_VERSION.to_string());
    Ok(())
}

#[tokio::test]
async fn the_start_check_refuses_another_or_no_fold_version() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    check_fold_version(&mut admin).await?;
    sqlx::query("UPDATE install_settings SET value = '999' WHERE key = 'catalog.fold_version'")
        .execute(&mut admin)
        .await?;
    assert!(matches!(
        check_fold_version(&mut admin).await,
        Err(FoldVersionError::Differs { ref stored, built }) if stored == "999" && built == FOLD_VERSION
    ));
    sqlx::query("DELETE FROM install_settings WHERE key = 'catalog.fold_version'")
        .execute(&mut admin)
        .await?;
    assert!(matches!(
        check_fold_version(&mut admin).await,
        Err(FoldVersionError::Missing)
    ));
    Ok(())
}

/// The migration that recomputes the keys of fold version 1.
const FOLD_VERSION_2: &str = include_str!(
    "../../krishiv-platform-store/migrations/20261226204500_catalog_fold_version_2.sql"
);

#[tokio::test]
async fn the_fold_version_2_migration_recomputes_stored_keys() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db).await?;
    let mut admin = db.connect_admin().await?;
    // The letters that fold version 1 left as they were, so that the name is its own key of that version.
    let name = "\u{a7dd}\u{a7e2}\u{ab6c}\u{ab6d}\u{1df40}\u{1df48}\u{1df4a}\u{1df4d}\u{1df51}\u{1df68}\
                \u{1df6a}\u{1df6c}\u{1df6e}\u{1df72}\u{1df74}\u{1df76}\u{1df78}\u{1df7a}\u{1df7c}\u{1df7e}";
    let id = catalog(&mut admin, &w, name, "managed", None, None, None).await?;
    sqlx::query("UPDATE catalogs SET name_key = $2 WHERE id = $1")
        .bind(id)
        .bind(name)
        .execute(&mut admin)
        .await?;
    sqlx::raw_sql(FOLD_VERSION_2).execute(&mut admin).await?;
    let key: String = sqlx::query_scalar("SELECT name_key FROM catalogs WHERE id = $1")
        .bind(id)
        .fetch_one(&mut admin)
        .await?;
    assert_eq!(key, name_key(name));
    assert_ne!(key, name);
    check_fold_version(&mut admin).await?;
    Ok(())
}

#[tokio::test]
async fn the_fold_version_2_migration_stops_at_a_sigma_it_cannot_recompute() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db).await?;
    let mut admin = db.connect_admin().await?;
    // Fold version 1 ended the first word at the sigma before U+0558; version 2 does not.
    let id = catalog(&mut admin, &w, "sales", "managed", None, None, None).await?;
    sqlx::query("UPDATE catalogs SET name_key = $2 WHERE id = $1")
        .bind(id)
        .bind("\u{3b1}\u{3c2}\u{558}\u{3b2}")
        .execute(&mut admin)
        .await?;
    let refused = sqlx::raw_sql(FOLD_VERSION_2).execute(&mut admin).await;
    let message = refused.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(message.contains("rename or remove it"), "{message}");
    Ok(())
}

/// Inserts a catalog row; answers its id.
async fn catalog(
    conn: &mut PgConnection,
    w: &Ws,
    name: &str,
    kind: &str,
    role: Option<&str>,
    location: Option<Uuid>,
    connection: Option<Uuid>,
) -> Result<Uuid, sqlx::Error> {
    sqlx::query_scalar(
        "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, role, location_id, connection_id, \
         owner_id, created_by) VALUES ($1, $2, gen_random_uuid(), $3, lower($3), $4, $5, $6, $7, $8, $8) RETURNING id",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(name)
    .bind(kind)
    .bind(role)
    .bind(location)
    .bind(connection)
    .bind(w.owner)
    .fetch_one(conn)
    .await
}

/// Inserts a schema row in `catalog_id`; answers its id.
async fn schema(
    conn: &mut PgConnection,
    w: &Ws,
    catalog_id: Uuid,
    name: &str,
    personal_of: Option<Uuid>,
) -> Result<Uuid, sqlx::Error> {
    sqlx::query_scalar(
        "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, personal_of, \
         created_by) VALUES ($1, $2, gen_random_uuid(), $3, $4, lower($4), $5, $6, $5) RETURNING id",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(catalog_id)
    .bind(name)
    .bind(w.owner)
    .bind(personal_of)
    .fetch_one(conn)
    .await
}

/// A catalog row that must be refused, and the SQLSTATE it is refused with.
struct Case {
    what: &'static str,
    name: &'static str,
    kind: &'static str,
    role: Option<&'static str>,
    location: Option<Uuid>,
    connection: Option<Uuid>,
    code: &'static str,
}

#[tokio::test]
async fn catalog_and_schema_rows_hold_their_rules() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db).await?;
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    let some = Some(Uuid::new_v4());
    // Each case runs in a savepoint and must be refused with its SQLSTATE (the workspace's `workspace` catalog `w`
    // is there already).
    let catalog_cases = [
        Case {
            what: "a system catalog with no role",
            name: "s2",
            kind: "system",
            role: None,
            location: None,
            connection: None,
            code: "23514",
        },
        Case {
            what: "a managed catalog with the system role",
            name: "s3",
            kind: "managed",
            role: Some("system"),
            location: None,
            connection: None,
            code: "23514",
        },
        Case {
            what: "a second live workspace catalog",
            name: "w2",
            kind: "managed",
            role: Some("workspace"),
            location: None,
            connection: None,
            code: "23505",
        },
        Case {
            what: "a default catalog that is not managed",
            name: "u2",
            kind: "external",
            role: Some("users"),
            location: some,
            connection: None,
            code: "23514",
        },
        Case {
            what: "a foreign catalog with no connection",
            name: "f",
            kind: "foreign",
            role: None,
            location: None,
            connection: None,
            code: "23514",
        },
        Case {
            what: "a connection on a managed catalog",
            name: "m",
            kind: "managed",
            role: None,
            location: None,
            connection: some,
            code: "23514",
        },
        Case {
            what: "an external catalog with no location",
            name: "e",
            kind: "external",
            role: None,
            location: None,
            connection: None,
            code: "23514",
        },
        Case {
            what: "a second live catalog of one key",
            name: "W",
            kind: "managed",
            role: None,
            location: None,
            connection: None,
            code: "23505",
        },
    ];
    for c in catalog_cases {
        let mut sp = sqlx::Connection::begin(&mut *tx).await?;
        let refused = catalog(
            &mut sp,
            &w,
            c.name,
            c.kind,
            c.role,
            c.location,
            c.connection,
        )
        .await;
        assert_eq!(sqlstate(refused).as_deref(), Some(c.code), "{}", c.what);
        sp.rollback().await?;
    }
    let mut sp = sqlx::Connection::begin(&mut *tx).await?;
    let refused = catalog(&mut sp, &w, "", "managed", None, None, None).await;
    assert_eq!(sqlstate(refused).as_deref(), Some("23514"), "an empty name");
    sp.rollback().await?;
    // A foreign catalog is deleted hard (section 10): it never enters the trash.
    let foreign = catalog(&mut tx, &w, "crm", "foreign", None, None, some).await?;
    let mut sp = sqlx::Connection::begin(&mut *tx).await?;
    let refused = sqlx::query(
        "UPDATE catalogs SET deleted_at = now(), purge_after = now() + interval '7 days' WHERE id = $1",
    )
    .bind(foreign)
    .execute(&mut *sp)
    .await;
    assert_eq!(
        sqlstate(refused).as_deref(),
        Some("23514"),
        "a foreign catalog in the trash"
    );
    sp.rollback().await?;

    let sales = catalog(&mut tx, &w, "sales", "managed", None, None, None).await?;
    schema(&mut tx, &w, sales, "raw", None).await?;
    let person = Uuid::new_v4();
    schema(&mut tx, &w, sales, "ann", Some(person)).await?;
    for (what, name, personal_of) in [
        ("a second live schema of one key", "RAW", None),
        (
            "a second live personal schema of one person",
            "ann2",
            Some(person),
        ),
        ("an empty schema name", "", None),
    ] {
        let mut sp = sqlx::Connection::begin(&mut *tx).await?;
        let refused = schema(&mut sp, &w, sales, name, personal_of).await;
        let code = if name.is_empty() { "23514" } else { "23505" };
        assert_eq!(sqlstate(refused).as_deref(), Some(code), "{what}");
        sp.rollback().await?;
    }
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn names_are_unique_by_key_over_live_rows_in_each_name_space() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db).await?;
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    let orders = object(&mut tx, &w, "table", "relation", "Orders").await?;
    // Other case and the decomposed form are the same key: refused.
    for again in ["ORDERS", "orders"] {
        let mut sp = sqlx::Connection::begin(&mut *tx).await?;
        let refused = object(&mut sp, &w, "table", "relation", again).await;
        assert_eq!(sqlstate(refused).as_deref(), Some("23505"), "{again}");
        sp.rollback().await?;
    }
    let mut sp = sqlx::Connection::begin(&mut *tx).await?;
    object(&mut sp, &w, "table", "relation", "na\u{ef}ve").await?;
    let refused = object(&mut sp, &w, "view", "relation", "nai\u{308}ve").await;
    assert_eq!(
        sqlstate(refused).as_deref(),
        Some("23505"),
        "a view shares a table's name space"
    );
    sp.rollback().await?;
    // A function has a name space of its own.
    object(&mut tx, &w, "function", "function", "orders").await?;
    // A dropped object frees its name at once.
    sqlx::query(
        "UPDATE objects SET deleted_at = now(), purge_after = now() + interval '7 days' WHERE id = $1",
    )
    .bind(orders)
    .execute(&mut *tx)
    .await?;
    object(&mut tx, &w, "table", "relation", "orders").await?;
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn the_rows_hold_their_rules() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db).await?;
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    let view = object(&mut tx, &w, "view", "relation", "v").await?;
    let table = object(&mut tx, &w, "table", "relation", "t").await?;
    let tables_row = |object: Uuid, format: &'static str| {
        sqlx::query(
            "INSERT INTO tables (org_id, workspace_id, object_id, format, location, managed, created_by) \
             VALUES ($1, $2, $3, $4, 's3://x', true, $5)",
        )
        .bind(w.org)
        .bind(w.ws)
        .bind(object)
        .bind(format)
        .bind(w.owner)
    };

    // A kind's name space is fixed: a function is not a relation.
    let mut sp = sqlx::Connection::begin(&mut *tx).await?;
    let refused = object(&mut sp, &w, "function", "relation", "f").await;
    assert_eq!(
        sqlstate(refused).as_deref(),
        Some("23514"),
        "a function in the relation space"
    );
    sp.rollback().await?;
    // A `tables` row hangs on an object of kind `table` only (the key names the kind).
    let mut sp = sqlx::Connection::begin(&mut *tx).await?;
    let refused = tables_row(view, "iceberg").execute(&mut *sp).await;
    assert_eq!(
        sqlstate(refused).as_deref(),
        Some("23503"),
        "a tables row on a view"
    );
    sp.rollback().await?;
    // A managed table is Iceberg (MS9).
    let mut sp = sqlx::Connection::begin(&mut *tx).await?;
    let refused = tables_row(table, "delta").execute(&mut *sp).await;
    assert_eq!(
        sqlstate(refused).as_deref(),
        Some("23514"),
        "a managed delta table"
    );
    sp.rollback().await?;
    // A row in the trash has its purge time (section 10), a staged one its expiry (section 6.4), and a `MODEL`
    // is never in the trash.
    for (what, sql) in [
        (
            "deleted with no purge time",
            "UPDATE objects SET deleted_at = now() WHERE id = $1",
        ),
        (
            "staged with no expiry",
            "UPDATE objects SET state = 'staged' WHERE id = $1",
        ),
    ] {
        let mut sp = sqlx::Connection::begin(&mut *tx).await?;
        let refused = sqlx::query(sql).bind(view).execute(&mut *sp).await;
        assert_eq!(sqlstate(refused).as_deref(), Some("23514"), "{what}");
        sp.rollback().await?;
    }
    let model = object(&mut tx, &w, "model", "model", "m").await?;
    let refused = sqlx::query(
        "UPDATE objects SET deleted_at = now(), purge_after = now() + interval '7 days' WHERE id = $1",
    )
    .bind(model)
    .execute(&mut *tx)
    .await;
    assert_eq!(
        sqlstate(refused).as_deref(),
        Some("23514"),
        "a MODEL in the trash"
    );
    tx.rollback().await?;
    Ok(())
}
