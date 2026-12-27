// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The Iceberg REST surface's rows on a real Postgres: warehouses, namespaces and tables through the
//! store's wall.

use std::collections::BTreeMap;
use std::error::Error;
use std::sync::{Arc, Mutex};

use sqlx::PgConnection;
use uuid::Uuid;

use krishiv_platform_catalog::api::browse;
use krishiv_platform_catalog::iceberg::address::{CatalogRef, PageToken};
use krishiv_platform_catalog::iceberg::error::IcebergError;
use krishiv_platform_catalog::iceberg::gate::Children;
use krishiv_platform_catalog::iceberg::store::{
    self, CatalogRow, LIST_ROUND, LIST_ROUNDS, SchemaRow, TableRow, WorkspaceLookup, Writer,
};
use krishiv_platform_catalog::iceberg::views::store as views;
use krishiv_platform_catalog::trash::BoxFuture;
use krishiv_platform_catalog::{Level, PurgeHook, Trash};
use krishiv_platform_store::StoreError;
use krishiv_platform_testkit::TestDb;

type TestResult = Result<(), Box<dyn Error>>;

const WEEK_MICROS: i64 = 7 * 24 * 3600 * 1_000_000;

/// What the hooks were told: organization, workspace, level and id.
#[derive(Default)]
struct Purged(Mutex<Vec<(Uuid, Uuid, Level, Uuid)>>);

impl PurgeHook for Purged {
    fn purged<'a>(
        &'a self,
        _conn: &'a mut PgConnection,
        org_id: Uuid,
        workspace_id: Uuid,
        level: Level,
        id: Uuid,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async move {
            self.0
                .lock()
                .map_err(|_| StoreError::Refused("poisoned".into()))?
                .push((org_id, workspace_id, level, id));
            Ok(())
        })
    }
}

/// An organization with one workspace and its `workspace`, `users` and `system` catalogs.
struct Ws {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    owner: Uuid,
    catalog: Uuid,
}

impl Ws {
    fn writer(&self) -> Writer {
        Writer {
            org_id: self.org,
            workspace_id: self.ws,
            principal: self.owner,
        }
    }

    async fn catalog(&self, name: &str) -> Result<CatalogRow, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let row = store::resolve_catalog(&mut tx, &CatalogRef::Named(name.into()))
            .await?
            .ok_or("no catalog")?;
        tx.commit().await?;
        Ok(row)
    }
}

async fn workspace() -> Result<Ws, Box<dyn Error>> {
    let db = TestDb::new().await?;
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
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region, state) \
         VALUES ($1, $2, 'Acme', 'acme', $3, 'local', 'active')",
    )
    .bind(org)
    .bind(ws)
    .bind(ws.to_string())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut tx = db.store.workspace(org, ws).await?;
    let mut catalog = Uuid::nil();
    for (name, kind, role) in [
        ("Acme", "managed", "workspace"),
        ("users", "managed", "users"),
        ("system", "system", "system"),
    ] {
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, role, owner_id, created_by) \
             VALUES ($1, $2, gen_random_uuid(), $3, lower($3), $4, $5, $6, $6) RETURNING id",
        )
        .bind(org)
        .bind(ws)
        .bind(name)
        .bind(kind)
        .bind(role)
        .bind(owner)
        .fetch_one(&mut *tx)
        .await?;
        if role == "workspace" {
            catalog = id;
        }
    }
    tx.commit().await?;
    Ok(Ws {
        db,
        org,
        ws,
        owner,
        catalog,
    })
}

async fn namespace(w: &Ws, name: &str) -> Result<SchemaRow, Box<dyn Error>> {
    let catalog = w.catalog("acme").await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let row = store::create_schema(&mut tx, w.writer(), &catalog, name, BTreeMap::new()).await?;
    tx.commit().await?;
    Ok(row)
}

/// Inserts a table row of `format` (`managed` or not, `state` live or staged) and answers its id.
async fn table(
    w: &Ws,
    schema: Uuid,
    name: &str,
    format: &str,
    managed: bool,
    state: &str,
) -> Result<Uuid, Box<dyn Error>> {
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
         created_by, state, expires_at) VALUES ($1, $2, gen_random_uuid(), $3, 'table', 'relation', $4, lower($4), \
         $5, $5, $6, CASE WHEN $6 = 'staged' THEN now() + interval '1 hour' END) RETURNING id",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(schema)
    .bind(name)
    .bind(w.owner)
    .bind(state)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO tables (org_id, workspace_id, object_id, format, location, metadata_location, managed, \
         created_by) VALUES ($1, $2, $3, $4, 's3://b/' || $3::text, 's3://b/' || $3::text || '/m.json', $5, $6)",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(id)
    .bind(format)
    .bind(managed)
    .bind(w.owner)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

fn all<T>(_: &T) -> bool {
    true
}

#[tokio::test]
async fn a_warehouse_finds_its_workspace_and_a_renamed_one_names_the_new() -> TestResult {
    let w = workspace().await?;
    let mut tx = w.db.store.organization(w.org).await?;
    assert_eq!(
        store::resolve_workspace(&mut tx, "ACME").await?,
        WorkspaceLookup::Live { id: w.ws }
    );
    assert_eq!(
        store::resolve_workspace(&mut tx, "nope").await?,
        WorkspaceLookup::Absent
    );
    sqlx::query(
        "INSERT INTO workspace_old_names (org_id, renamed_workspace_id, name_key, until) \
         VALUES ($1, $2, 'old', now() + interval '90 days'), ($1, $2, 'older', now() - interval '1 day')",
    )
    .bind(w.org)
    .bind(w.ws)
    .execute(&mut *tx)
    .await?;
    assert_eq!(
        store::resolve_workspace(&mut tx, "Old").await?,
        WorkspaceLookup::Renamed {
            id: w.ws,
            name: "Acme".into()
        }
    );
    assert_eq!(
        store::resolve_workspace(&mut tx, "older").await?,
        WorkspaceLookup::Absent,
        "past `until` the old name is plain absent"
    );
    tx.rollback().await?;

    // Another organization sees none of it (the wall).
    let mut tx = w.db.store.organization(Uuid::new_v4()).await?;
    assert_eq!(
        store::resolve_workspace(&mut tx, "acme").await?,
        WorkspaceLookup::Absent
    );
    Ok(())
}

#[tokio::test]
async fn catalogs_resolve_by_folded_name_alias_and_id() -> TestResult {
    let w = workspace().await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let named = store::resolve_catalog(&mut tx, &CatalogRef::Named("ACME".into()))
        .await?
        .ok_or("named")?;
    assert_eq!((named.id, named.name.as_str()), (w.catalog, "Acme"));
    let alias = store::resolve_catalog(&mut tx, &CatalogRef::Workspace)
        .await?
        .ok_or("alias")?;
    assert_eq!(alias.id, w.catalog);
    let me = store::resolve_catalog(&mut tx, &CatalogRef::Me)
        .await?
        .ok_or("me")?;
    assert_eq!(me.role.as_deref(), Some("users"));
    assert_eq!(
        store::catalog_by_id(&mut tx, w.catalog)
            .await?
            .map(|c| c.id),
        Some(w.catalog)
    );
    assert!(
        store::resolve_catalog(&mut tx, &CatalogRef::Named("nope".into()))
            .await?
            .is_none()
    );
    assert!(
        store::resolve_catalog(&mut tx, &CatalogRef::Named("a\u{0}b".into()))
            .await?
            .is_none(),
        "a name no row can hold is absent without a query error"
    );
    tx.rollback().await?;

    // Another workspace of the same organization sees none of them.
    let mut tx = w.db.store.workspace(w.org, Uuid::new_v4()).await?;
    assert!(store::catalog_by_id(&mut tx, w.catalog).await?.is_none());
    Ok(())
}

#[tokio::test]
async fn a_namespace_lives_and_drops_by_the_iceberg_rules() -> TestResult {
    let w = workspace().await?;
    let catalog = w.catalog("acme").await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let props = BTreeMap::from([
        ("owner".to_owned(), "sk3".to_owned()),
        ("comment".to_owned(), "sales data".to_owned()),
    ]);
    let made = store::create_schema(&mut tx, w.writer(), &catalog, "Sales", props.clone()).await?;
    assert_eq!(
        made.properties, props,
        "the comment reads back as a property"
    );
    let stored: Option<String> = sqlx::query_scalar("SELECT comment FROM schemas WHERE id = $1")
        .bind(made.id)
        .fetch_one(&mut *tx)
        .await?;
    assert_eq!(stored.as_deref(), Some("sales data"));

    let again = store::create_schema(&mut tx, w.writer(), &catalog, "SALES", BTreeMap::new()).await;
    assert!(
        matches!(again, Err(IcebergError::NamespaceExists(_))),
        "{again:?}"
    );
    tx.rollback().await?;

    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let made = store::create_schema(&mut tx, w.writer(), &catalog, "Sales", props).await?;
    for reserved in ["__x", "information_schema", ".."] {
        let refused =
            store::create_schema(&mut tx, w.writer(), &catalog, reserved, BTreeMap::new()).await;
        match refused {
            Err(e @ IcebergError::BadName(_)) => {
                assert_eq!(e.error_class(), Some("KRISHIV_NAME_RESERVED"), "{reserved}");
                assert_eq!(e.status(), 400);
            }
            other => return Err(format!("{reserved}: {other:?}").into()),
        }
    }
    let found = store::find_schema(&mut tx, catalog.id, "sAlEs")
        .await?
        .ok_or("found")?;
    assert_eq!(found.id, made.id);

    // Properties: set, remove, missing; the comment goes to its column.
    let update = store::update_schema_properties(
        &mut tx,
        &catalog,
        &found,
        BTreeMap::from([("c".to_owned(), "3".to_owned())]),
        vec!["owner".into(), "missing".into(), "comment".into()],
    )
    .await?;
    assert_eq!(update.updated, vec!["c".to_owned()]);
    assert_eq!(
        update.removed,
        vec!["comment".to_owned(), "owner".to_owned()]
    );
    assert_eq!(update.missing, Some(vec!["missing".to_owned()]));
    let now = store::find_schema(&mut tx, catalog.id, "sales")
        .await?
        .ok_or("now")?;
    assert_eq!(
        now.properties,
        BTreeMap::from([("c".to_owned(), "3".to_owned())])
    );
    let both = store::update_schema_properties(
        &mut tx,
        &catalog,
        &now,
        BTreeMap::from([("b".to_owned(), "x".to_owned())]),
        vec!["b".into()],
    )
    .await;
    match both {
        Err(e @ IcebergError::UpdatedAndRemoved(_)) => assert_eq!(e.status(), 422),
        other => return Err(format!("{other:?}").into()),
    }

    // A namespace with a table is not dropped; an empty one goes to the trash and frees its name.
    tx.commit().await?;
    let t = table(&w, now.id, "orders", "iceberg", true, "live").await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let refused = store::drop_schema(&mut tx, w.writer(), &catalog, &now, WEEK_MICROS).await;
    assert!(
        matches!(refused, Err(IcebergError::NamespaceNotEmpty(_))),
        "{refused:?}"
    );
    sqlx::query("DELETE FROM objects WHERE id = $1")
        .bind(t)
        .execute(&mut *tx)
        .await?;
    store::drop_schema(&mut tx, w.writer(), &catalog, &now, WEEK_MICROS).await?;
    assert!(
        store::find_schema(&mut tx, catalog.id, "sales")
            .await?
            .is_none()
    );
    let trash: bool = sqlx::query_scalar(
        "SELECT purge_after - deleted_at = interval '7 days' AND deleted_by = $2 FROM schemas WHERE id = $1",
    )
    .bind(now.id)
    .bind(w.writer().principal)
    .fetch_one(&mut *tx)
    .await?;
    assert!(
        trash,
        "purge_after and who dropped it are fixed at the drop"
    );
    let gone = store::drop_schema(&mut tx, w.writer(), &catalog, &now, WEEK_MICROS).await;
    assert!(
        matches!(gone, Err(IcebergError::NoSuchNamespace(_))),
        "{gone:?}"
    );
    store::create_schema(&mut tx, w.writer(), &catalog, "sales", BTreeMap::new()).await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn the_system_catalog_takes_no_write() -> TestResult {
    let w = workspace().await?;
    let system = w.catalog("system").await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let refused = store::create_schema(&mut tx, w.writer(), &system, "x", BTreeMap::new()).await;
    match refused {
        Err(e @ IcebergError::ReadOnlyCatalog) => assert_eq!(e.status(), 403),
        other => return Err(format!("{other:?}").into()),
    }
    Ok(())
}

#[tokio::test]
async fn namespace_pages_count_after_the_filter_and_skip_hidden_names() -> TestResult {
    let w = workspace().await?;
    for name in ["a", "b", "c", "d", "e", "secret"] {
        namespace(&w, name).await?;
    }
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
         VALUES ($1, $2, gen_random_uuid(), $3, '__workspace', '__workspace', $4, $4)",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(w.catalog)
    .bind(w.owner)
    .execute(&mut *tx)
    .await?;
    assert!(
        store::find_schema(&mut tx, w.catalog, "__workspace")
            .await?
            .is_none()
    );
    let visible = |s: &SchemaRow| s.name != "secret";
    let (mut seen, mut after, mut pages) = (Vec::new(), None, 0);
    loop {
        let page =
            store::list_schemas(&mut tx, w.catalog, after, 2, &Children::All, &visible).await?;
        assert!(page.items.len() <= 2);
        seen.extend(page.items.into_iter().map(|s| s.name));
        pages += 1;
        let Some(token) = page.next else { break };
        after = Some(PageToken::decode(&token, w.catalog)?.after);
        assert!(pages < 10);
    }
    assert_eq!(seen, ["a", "b", "c", "d", "e"]);
    assert_eq!(pages, 3, "the last page holds one and ends without a token");
    // A full page with only the hidden `secret` behind it is the last one.
    let page = store::list_schemas(&mut tx, w.catalog, None, 5, &Children::All, &visible).await?;
    assert_eq!((page.items.len(), page.next), (5, None));
    Ok(())
}

#[tokio::test]
async fn a_list_reads_in_bounded_rounds() -> TestResult {
    let w = workspace().await?;
    let total = LIST_ROUND * i64::try_from(LIST_ROUNDS)? + 50;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
         SELECT $1, $2, gen_random_uuid(), $3, 's' || lpad(n::text, 5, '0'), 's' || lpad(n::text, 5, '0'), $4, $4 \
         FROM generate_series(1, $5) AS n",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(w.catalog)
    .bind(w.owner)
    .bind(total)
    .execute(&mut *tx)
    .await?;

    // One visible row in the second round is found.
    let one = |s: &SchemaRow| s.name == "s00300";
    let page = store::list_schemas(&mut tx, w.catalog, None, 10, &Children::All, &one).await?;
    assert_eq!(
        page.items
            .iter()
            .map(|s| s.name.as_str())
            .collect::<Vec<_>>(),
        ["s00300"]
    );
    assert!(
        page.next.is_some(),
        "the bound ended the page short, with a token after its returned row"
    );
    assert!(!page.truncated);

    // None visible within the bound: the page ends empty and without a token.
    let none = |_: &SchemaRow| false;
    let page = store::list_schemas(&mut tx, w.catalog, None, 10, &Children::All, &none).await?;
    assert!(page.items.is_empty() && page.next.is_none());
    assert!(page.truncated, "the cut is recorded");

    // A caller who sees two rows, both behind the bound, gets them: one by its id, one as its owner.
    let me = Uuid::new_v4();
    sqlx::query("UPDATE schemas SET owner_id = $2 WHERE catalog_id = $1 AND name = 's01049'")
        .bind(w.catalog)
        .bind(me)
        .execute(&mut *tx)
        .await?;
    let last: Uuid =
        sqlx::query_scalar("SELECT id FROM schemas WHERE catalog_id = $1 AND name = 's01050'")
            .bind(w.catalog)
            .fetch_one(&mut *tx)
            .await?;
    let mine = |s: &SchemaRow| s.owner_id == me || s.id == last;
    let page = store::list_schemas(&mut tx, w.catalog, None, 10, &Children::All, &mine).await?;
    assert!(page.items.is_empty() && page.truncated, "the case at hand");
    let reads = Children::Only {
        ids: vec![last, Uuid::new_v4()],
        owner: Some(me),
    };
    let page = store::list_schemas(&mut tx, w.catalog, None, 10, &reads, &mine).await?;
    let names: Vec<_> = page.items.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["s01049", "s01050"]);
    assert_eq!((page.next, page.truncated), (None, false));
    // Pages of them go on from the token, and `visible` still decides.
    let page = store::list_schemas(&mut tx, w.catalog, None, 1, &reads, &mine).await?;
    let token = page.next.ok_or("a second page")?;
    let after = Some(PageToken::decode(&token, w.catalog)?.after);
    let page = store::list_schemas(&mut tx, w.catalog, after, 1, &reads, &mine).await?;
    assert_eq!(page.items.first().map(|s| s.id), Some(last));
    assert_eq!(page.next, None);
    let page = store::list_schemas(&mut tx, w.catalog, None, 10, &reads, &none).await?;
    assert!(page.items.is_empty() && !page.truncated);
    // Nothing to read is a complete answer, not a cut one.
    let page = store::list_schemas(&mut tx, w.catalog, None, 10, &Children::None, &all).await?;
    assert!(page.items.is_empty() && page.next.is_none() && !page.truncated);

    // Every row visible: full pages, and the last one ends without a token.
    let mut after = None;
    let mut count = 0;
    loop {
        let page =
            store::list_schemas(&mut tx, w.catalog, after, 1_000, &Children::All, &all).await?;
        assert!(!page.truncated);
        count += page.items.len();
        let Some(token) = page.next else { break };
        after = Some(PageToken::decode(&token, w.catalog)?.after);
    }
    assert_eq!(i64::try_from(count)?, total);
    Ok(())
}

/// A live view, as the catalog's own `CREATE VIEW` leaves it.
async fn view(w: &Ws, schema: Uuid, name: &str, owner: Uuid) -> Result<Uuid, Box<dyn Error>> {
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
         created_by) VALUES ($1, $2, gen_random_uuid(), $3, 'view', 'relation', $4, lower($4), $5, $5) RETURNING id",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(schema)
    .bind(name)
    .bind(owner)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO views (org_id, workspace_id, object_id, dialects, created_by) \
         VALUES ($1, $2, $3, '{\"spark\": \"SELECT 1\"}', $4)",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(id)
    .bind(owner)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

#[tokio::test]
async fn views_are_listed_by_what_the_caller_reads_and_owns() -> TestResult {
    let w = workspace().await?;
    let sales = namespace(&w, "sales").await?;
    let shared = view(&w, sales.id, "Shared", w.owner).await?;
    view(&w, sales.id, "daily", w.owner).await?;
    // Neither a table nor a name of the platform's own is a view to list.
    table(&w, sales.id, "orders", "iceberg", true, "live").await?;
    view(&w, sales.id, "__own", w.owner).await?;

    let stranger = Uuid::new_v4();
    let only = |ids, owner| Children::Only { ids, owner };
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    for (reads, listed) in [
        (Children::All, vec!["daily", "Shared"]),
        (Children::None, vec![]),
        (only(vec![shared], Some(stranger)), vec!["Shared"]),
        (only(vec![], Some(stranger)), vec![]),
        (only(vec![], Some(w.owner)), vec!["daily", "Shared"]),
        // An agent: no owner is named, and that matches no row.
        (only(vec![shared], None), vec!["Shared"]),
        (only(vec![], None), vec![]),
    ] {
        let page = views::list_views(&mut tx, sales.id, None, 10, &reads, &|_| true).await?;
        let names: Vec<_> = page.items.iter().map(|v| v.name.as_str()).collect();
        assert_eq!(names, listed, "{reads:?}");
    }
    Ok(())
}

#[tokio::test]
async fn tables_list_find_rename_and_drop() -> TestResult {
    let w = workspace().await?;
    let sales = namespace(&w, "sales").await?;
    let other = namespace(&w, "other").await?;
    let managed = table(&w, sales.id, "orders", "iceberg", true, "live").await?;
    let external = table(&w, sales.id, "ext", "iceberg", false, "live").await?;
    table(&w, sales.id, "staged", "iceberg", true, "staged").await?;
    table(&w, sales.id, "deltas", "delta", false, "live").await?;
    let catalog = w.catalog("acme").await?;

    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let page = store::list_tables(&mut tx, sales.id, None, None, 10, &Children::All, &all).await?;
    let names: Vec<_> = page.items.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(
        names,
        ["ext", "orders"],
        "staged creates and other formats are not listed"
    );
    assert!(page.next.is_none());
    let hidden = |t: &TableRow| t.name != "ext";
    let page =
        store::list_tables(&mut tx, sales.id, None, None, 10, &Children::All, &hidden).await?;
    assert_eq!(page.items.len(), 1);

    let stranger = Uuid::new_v4();
    for (ids, owner, listed) in [
        (vec![external], Some(stranger), vec!["ext"]),
        (Vec::new(), Some(stranger), Vec::new()),
        (Vec::new(), Some(w.owner), vec!["ext", "orders"]),
        // An agent: no owner is named, and that matches no row.
        (vec![external], None, vec!["ext"]),
        (Vec::new(), None, Vec::new()),
    ] {
        let reads = Children::Only { ids, owner };
        let page = store::list_tables(&mut tx, sales.id, None, None, 10, &reads, &all).await?;
        let names: Vec<_> = page.items.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, listed, "{reads:?}");
    }
    let page = store::list_tables(&mut tx, sales.id, None, None, 10, &Children::None, &all).await?;
    assert!(page.items.is_empty() && !page.truncated);

    let orders = store::find_table(&mut tx, sales.id, "ORDERS")
        .await?
        .ok_or("orders")?;
    assert_eq!((orders.id, orders.managed), (managed, true));
    assert_eq!(
        orders.metadata_location.as_deref(),
        Some(format!("s3://b/{managed}/m.json").as_str())
    );
    assert!(
        store::find_table(&mut tx, sales.id, "staged")
            .await?
            .is_none()
    );
    assert!(
        store::find_table(&mut tx, sales.id, "deltas")
            .await?
            .is_none()
    );

    // Rename into another schema keeps the id; a taken name in the target is a conflict; a reserved one a 400.
    sqlx::query(
        "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
         created_by) VALUES ($1, $2, gen_random_uuid(), $3, 'view', 'relation', 'v', 'v', $4, $4)",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(other.id)
    .bind(w.owner)
    .execute(&mut *tx)
    .await?;
    let taken = store::rename_table(&mut tx, &catalog, &orders, &other, "V").await;
    assert!(
        matches!(taken, Err(IcebergError::TableExists(_))),
        "{taken:?}"
    );
    tx.rollback().await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let reserved = store::rename_table(&mut tx, &catalog, &orders, &other, "__x").await;
    assert!(
        matches!(reserved, Err(IcebergError::BadName(_))),
        "{reserved:?}"
    );
    store::rename_table(&mut tx, &catalog, &orders, &other, "Orders2").await?;
    let moved = store::find_table(&mut tx, other.id, "orders2")
        .await?
        .ok_or("moved")?;
    assert_eq!((moved.id, moved.name.as_str()), (managed, "Orders2"));

    // A managed table goes to the trash; an external one's rows go, files untouched, and the hooks are told of
    // the deleted one only.
    let hook = Arc::new(Purged::default());
    let trash = Trash::default().with_hook(hook.clone());
    store::drop_table(&mut tx, &trash, w.writer(), &catalog, &moved, WEEK_MICROS).await?;
    let soft: bool = sqlx::query_scalar(
        "SELECT deleted_at IS NOT NULL AND deleted_by = $2 FROM objects WHERE id = $1",
    )
    .bind(managed)
    .bind(w.writer().principal)
    .fetch_one(&mut *tx)
    .await?;
    assert!(soft);
    let ext = store::find_table(&mut tx, sales.id, "ext")
        .await?
        .ok_or("ext")?;
    store::drop_table(&mut tx, &trash, w.writer(), &catalog, &ext, WEEK_MICROS).await?;
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM tables WHERE object_id = $1")
        .bind(external)
        .fetch_one(&mut *tx)
        .await?;
    assert_eq!(rows, 0);
    let again = store::drop_table(&mut tx, &trash, w.writer(), &catalog, &ext, WEEK_MICROS).await;
    assert!(
        matches!(again, Err(IcebergError::NoSuchTable(_))),
        "{again:?}"
    );
    tx.commit().await?;
    let told = hook.0.lock().map_err(|_| "poisoned")?.clone();
    assert_eq!(told, [(w.org, w.ws, Level::Object, external)]);
    Ok(())
}

#[tokio::test]
async fn a_rename_into_a_schema_dropped_meanwhile_is_refused() -> TestResult {
    let w = workspace().await?;
    let sales = namespace(&w, "sales").await?;
    let target = namespace(&w, "target").await?;
    table(&w, sales.id, "orders", "iceberg", true, "live").await?;
    let catalog = w.catalog("acme").await?;

    // Session A reads the table and the target; session B drops the empty target and commits; A renames.
    let mut a = w.db.store.workspace(w.org, w.ws).await?;
    let orders = store::find_table(&mut a, sales.id, "orders")
        .await?
        .ok_or("orders")?;
    let seen = store::find_schema(&mut a, catalog.id, "target")
        .await?
        .ok_or("target")?;
    assert_eq!(seen.id, target.id);
    let mut b = w.db.store.workspace(w.org, w.ws).await?;
    store::drop_schema(&mut b, w.writer(), &catalog, &target, WEEK_MICROS).await?;
    b.commit().await?;
    let refused = store::rename_table(&mut a, &catalog, &orders, &seen, "orders").await;
    assert!(
        matches!(refused, Err(IcebergError::NoSuchNamespace(_))),
        "{refused:?}"
    );
    a.rollback().await?;

    // A target of another catalog is refused before any write.
    let users = w.catalog("users").await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let elsewhere =
        store::create_schema(&mut tx, w.writer(), &users, "mine", BTreeMap::new()).await?;
    let orders = store::find_table(&mut tx, sales.id, "orders")
        .await?
        .ok_or("orders")?;
    let refused = store::rename_table(&mut tx, &catalog, &orders, &elsewhere, "orders").await;
    assert!(
        matches!(refused, Err(IcebergError::NoSuchNamespace(_))),
        "{refused:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_namespace_create_in_a_catalog_dropped_meanwhile_is_refused() -> TestResult {
    let w = workspace().await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let lab: Uuid = sqlx::query_scalar(
        "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
         VALUES ($1, $2, gen_random_uuid(), 'lab', 'lab', 'managed', $3, $3) RETURNING id",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(w.owner)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut a = w.db.store.workspace(w.org, w.ws).await?;
    let seen = store::catalog_by_id(&mut a, lab).await?.ok_or("lab")?;
    let mut b = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query("UPDATE catalogs SET deleted_at = now(), purge_after = now() + interval '7 days' WHERE id = $1")
        .bind(lab)
        .execute(&mut *b)
        .await?;
    b.commit().await?;
    let refused = store::create_schema(&mut a, w.writer(), &seen, "x", BTreeMap::new()).await;
    match refused {
        Err(e @ IcebergError::NoSuchWarehouse(_)) => assert_eq!(e.status(), 404),
        other => return Err(format!("{other:?}").into()),
    }
    Ok(())
}

#[tokio::test]
async fn u0000_from_the_client_is_a_bad_request_not_a_store_failure() -> TestResult {
    let w = workspace().await?;
    let catalog = w.catalog("acme").await?;
    let made = namespace(&w, "sales").await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let nul = "a\u{0}b".to_owned();
    for props in [
        BTreeMap::from([(nul.clone(), "1".to_owned())]),
        BTreeMap::from([("k".to_owned(), nul.clone())]),
        BTreeMap::from([("comment".to_owned(), nul.clone())]),
    ] {
        let refused = store::create_schema(&mut tx, w.writer(), &catalog, "x", props.clone()).await;
        assert!(
            matches!(refused, Err(IcebergError::BadRequest(_))),
            "{refused:?}"
        );
        let refused =
            store::update_schema_properties(&mut tx, &catalog, &made, props, Vec::new()).await;
        assert!(
            matches!(refused, Err(IcebergError::BadRequest(_))),
            "{refused:?}"
        );
    }
    let refused = store::update_schema_properties(
        &mut tx,
        &catalog,
        &made,
        BTreeMap::new(),
        vec![nul.clone()],
    )
    .await;
    assert!(
        matches!(refused, Err(IcebergError::BadRequest(_))),
        "{refused:?}"
    );
    // The transaction is still usable: nothing reached Postgres.
    store::find_schema(&mut tx, catalog.id, "sales")
        .await?
        .ok_or("sales")?;

    // A token whose key holds U+0000 is refused as a token, before any statement.
    let forged = format!(
        "{}00",
        catalog
            .id
            .as_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    assert!(matches!(
        PageToken::decode(&forged, catalog.id),
        Err(IcebergError::BadRequest(_))
    ));
    Ok(())
}

#[tokio::test]
async fn a_managed_catalog_is_made_once_by_name_key_and_never_reserved() -> TestResult {
    let w = workspace().await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let made = store::create_managed_catalog(&mut tx, w.writer(), "Samples").await?;
    assert_eq!(made.name, "Samples");
    assert_eq!(made.kind, "managed");
    assert_eq!(made.role, None);
    assert_eq!(made.owner_id, w.writer().principal);
    let found = store::catalog_by_id(&mut tx, made.id).await?;
    assert_eq!(found, Some(made));

    let again = store::create_managed_catalog(&mut tx, w.writer(), "SAMPLES").await;
    assert!(
        matches!(again, Err(IcebergError::CatalogExists(ref n)) if n == "SAMPLES"),
        "{again:?}"
    );
    tx.rollback().await?;

    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    for reserved in ["system", "Users", "__x", "share:x"] {
        let refused = store::create_managed_catalog(&mut tx, w.writer(), reserved).await;
        assert!(
            matches!(refused, Err(IcebergError::BadName(_))),
            "{reserved}: {refused:?}"
        );
    }
    tx.rollback().await?;
    Ok(())
}

/// A schema `big` with 20,000 tables, in a catalog with 20,000 more schemas.
async fn many_rows(w: &Ws) -> Result<Uuid, Box<dyn Error>> {
    const ROWS: i32 = 20_000;
    let schema = namespace(w, "big").await?.id;
    let mut admin = w.db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
         SELECT $1, $2, gen_random_uuid(), $3, 's' || n, 's' || n, $4, $4 FROM generate_series(1, $5) n",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(w.catalog)
    .bind(w.owner)
    .bind(ROWS)
    .execute(&mut admin)
    .await?;
    sqlx::query(
        "WITH o AS (INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, \
                                         owner_id, created_by) \
                    SELECT $1, $2, gen_random_uuid(), $3, 'table', 'relation', 't' || n, 't' || n, $4, $4 \
                    FROM generate_series(1, $5) n RETURNING id) \
         INSERT INTO tables (org_id, workspace_id, object_id, format, location, metadata_location, managed, created_by) \
         SELECT $1, $2, id, 'iceberg', 's3://b/' || id, 's3://b/' || id || '/m.json', true, $4 FROM o",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(schema)
    .bind(w.owner)
    .bind(ROWS)
    .execute(&mut admin)
    .await?;
    sqlx::query("ANALYZE schemas, objects, tables")
        .execute(&mut admin)
        .await?;
    Ok(schema)
}

/// The lists of schemas and of a schema's objects, of the Iceberg REST catalog and of the Platform API, read a page
/// from their index in its order: no list reads and sorts every name of its parent.
#[tokio::test]
async fn the_lists_are_served_in_order_by_their_indexes() -> TestResult {
    let w = workspace().await?;
    let schema = many_rows(&w).await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    // The first page and one from the middle of the names.
    for after in [None, Some("5")] {
        let mut plans = Vec::new();
        for (sql, parent, prefix, index) in [
            (store::LIST_SCHEMAS, w.catalog, "s", "schemas_list"),
            (store::LIST_TABLES, schema, "t", "objects_list"),
        ] {
            let explain = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("EXPLAIN {sql}")))
                .bind(parent)
                .bind(after.map(|key| format!("{prefix}{key}")))
                .bind(LIST_ROUND);
            let explain = if sql == store::LIST_TABLES {
                explain.bind(None::<Uuid>)
            } else {
                explain
            };
            let plan: Vec<String> = explain.fetch_all(&mut *tx).await?;
            plans.push((index, plan.join("\n")));
        }
        for (sql, parent, prefix, index) in [
            (browse::LIST_SCHEMAS, w.catalog, "s", "schemas_list"),
            (browse::LIST_OBJECTS, schema, "t", "objects_list"),
        ] {
            let plan: Vec<String> =
                sqlx::query_scalar(sqlx::AssertSqlSafe(format!("EXPLAIN {sql}")))
                    .bind(parent)
                    .bind(None::<String>)
                    .bind(after.map(|key| format!("{prefix}{key}")))
                    .bind(after.map(|_| Uuid::nil()))
                    .bind(1_001_i64)
                    .fetch_all(&mut *tx)
                    .await?;
            plans.push((index, plan.join("\n")));
        }
        for (index, plan) in plans {
            assert!(
                plan.contains(index),
                "{index} is not used after {after:?}:\n{plan}"
            );
            assert!(!plan.contains("Sort"), "a sort after {after:?}:\n{plan}");
        }
    }
    Ok(())
}

/// A list for a caller who sees few of many rows finds them by id and by owner, without reading the others.
#[tokio::test]
async fn a_filtered_list_reads_by_id_and_by_owner() -> TestResult {
    let w = workspace().await?;
    let schema = many_rows(&w).await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let ids = vec![Uuid::new_v4(), Uuid::new_v4()];
    let schemas: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "EXPLAIN {}",
        store::LIST_ONLY_SCHEMAS
    )))
    .bind(w.catalog)
    .bind(None::<String>)
    .bind(LIST_ROUND)
    .bind(&ids)
    .bind(Uuid::new_v4())
    .fetch_all(&mut *tx)
    .await?;
    let tables: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "EXPLAIN {}",
        store::LIST_ONLY_TABLES
    )))
    .bind(schema)
    .bind(None::<String>)
    .bind(LIST_ROUND)
    .bind(None::<Uuid>)
    .bind(&ids)
    .bind(Uuid::new_v4())
    .fetch_all(&mut *tx)
    .await?;
    let mut plans = vec![("schemas_owner", schemas), ("objects_owner", tables)];
    // The lists of the browse API.
    for (index, sql, parent) in [
        ("schemas_owner", browse::LIST_ONLY_SCHEMAS, w.catalog),
        ("objects_owner", browse::LIST_ONLY_OBJECTS, schema),
    ] {
        let plan = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("EXPLAIN {sql}")))
            .bind(parent)
            .bind(None::<String>)
            .bind(None::<String>)
            .bind(None::<Uuid>)
            .bind(1_001_i64)
            .bind(&ids)
            .bind(Uuid::new_v4())
            .bind(Vec::<String>::new())
            .fetch_all(&mut *tx)
            .await?;
        plans.push((index, plan));
    }
    for (index, plan) in plans {
        let plan = plan.join("\n");
        assert!(plan.contains(index), "{index} is not used:\n{plan}");
    }
    Ok(())
}
