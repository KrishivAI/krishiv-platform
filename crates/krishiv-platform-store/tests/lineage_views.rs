// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Which writes make a view's lineage unknown again (LI-1e; `KRISHIV_PLATFORM_TEST_DATABASE_URL`): a commit of the
//! view, and any write of the catalog that changes what a name of the view means, at any depth of views on views. A
//! commit of a table's data and the background deletes change no name.

use std::error::Error;

use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;
use sqlx::{AssertSqlSafe, Connection as _, Executor};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

struct World {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
}

const fn id(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

const CATALOG: Uuid = id(0xc1);
const SCHEMA: Uuid = id(0x51);
const OTHER_SCHEMA: Uuid = id(0x52);
const TABLE: Uuid = id(0x71);
const OTHER_TABLE: Uuid = id(0x72);
/// Reads `main.sales.orders`.
const VIEW: Uuid = id(0xe1);
/// Reads the view `main.sales.v1`.
const READER: Uuid = id(0xe2);
/// Reads `main.other.items`.
const APART: Uuid = id(0xe3);

impl World {
    /// `main.sales` with the table `orders`, the view `v1` on it and the view `v2` on that; `main.other` with the table
    /// `items` and the view `v3` on it. Every view's lineage is known.
    async fn new() -> Result<Self, Box<dyn Error>> {
        let w = Self::on(TestDb::new().await?).await?;
        w.known().await?;
        Ok(w)
    }

    /// The same names in `db`, with no lineage written.
    async fn on(db: TestDb) -> Result<Self, Box<dyn Error>> {
        let w = Self {
            db,
            org: Uuid::new_v4(),
            ws: Uuid::new_v4(),
        };
        let mut tx = w.db.store.organization(w.org).await?;
        (&mut *tx)
            .execute(w.sql(
                "INSERT INTO organizations (id, name, name_key) VALUES ({org}, 'o', 'o'); \
                 INSERT INTO endpoint_labels (region, label) VALUES ('local', 'w'); \
                 INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
                 VALUES ({org}, {ws}, 'w', 'w', 'w', 'local')",
            ))
            .await?;
        tx.commit().await?;
        w.write(&format!(
            "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
             VALUES ({{org}}, {{ws}}, '{CATALOG}', 'main', 'main', 'managed', {{ws}}, {{ws}}); \
             INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
             SELECT {{org}}, {{ws}}, s.id, '{CATALOG}', s.name, s.name, {{ws}}, {{ws}} \
             FROM (VALUES ('{SCHEMA}'::uuid, 'sales'), ('{OTHER_SCHEMA}', 'other')) AS s (id, name)"
        ))
        .await?;
        w.table(TABLE, SCHEMA, "orders").await?;
        w.table(OTHER_TABLE, OTHER_SCHEMA, "items").await?;
        w.view(VIEW, SCHEMA, "v1").await?;
        w.view(READER, SCHEMA, "v2").await?;
        w.view(APART, OTHER_SCHEMA, "v3").await?;
        Ok(w)
    }

    fn sql(&self, template: &str) -> AssertSqlSafe<String> {
        AssertSqlSafe(
            template
                .replace("{org}", &format!("'{}'", self.org))
                .replace("{ws}", &format!("'{}'", self.ws)),
        )
    }

    /// Runs the statements in one transaction of the app role.
    async fn write(&self, statements: &str) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        (&mut *tx).execute(self.sql(statements)).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn object(&self, id: Uuid, schema: Uuid, kind: &str, name: &str) -> TestResult {
        self.write(&format!(
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                                  created_by) \
             VALUES ({{org}}, {{ws}}, '{id}', '{schema}', '{kind}', 'relation', '{name}', '{name}', {{ws}}, {{ws}})"
        ))
        .await
    }

    async fn table(&self, id: Uuid, schema: Uuid, name: &str) -> TestResult {
        self.object(id, schema, "table", name).await?;
        self.write(&format!(
            "INSERT INTO tables (org_id, workspace_id, object_id, format, location, managed, created_by) \
             VALUES ({{org}}, {{ws}}, '{id}', 'iceberg', 's3://x/{id}', true, {{ws}})"
        ))
        .await
    }

    async fn view(&self, id: Uuid, schema: Uuid, name: &str) -> TestResult {
        self.object(id, schema, "view", name).await?;
        self.write(&format!(
            "INSERT INTO views (org_id, workspace_id, object_id, dialects, created_by) \
             VALUES ({{org}}, {{ws}}, '{id}', '{{\"spark\": \"SELECT 1\"}}', {{ws}})"
        ))
        .await
    }

    /// Writes the edges and state of an analysis that covered every view.
    async fn known(&self) -> TestResult {
        self.write(&format!(
            "DELETE FROM lineage_view_edges; \
             INSERT INTO lineage_view_edges (org_id, workspace_id, view_id, view_version, source_node, source_kind, \
                                             source_id, source_catalog, source_schema, source_object) \
             SELECT {{org}}, {{ws}}, e.view, 1, 'table:' || e.source, 'table', e.source, 'main', e.schema, e.name \
             FROM (VALUES ('{VIEW}'::uuid, '{TABLE}'::uuid, 'sales', 'orders'), ('{READER}', '{VIEW}', 'sales', 'v1'), \
                          ('{APART}', '{OTHER_TABLE}', 'other', 'items')) AS e (view, source, schema, name); \
             UPDATE lineage_views SET incomplete = false, reason = NULL, next_attempt_at = NULL, attempts = 3, \
                                      view_version = 1, analysed_at = now()"
        ))
        .await
    }

    /// The incomplete views as `<name> <reason>`, by name. Checks that each is due and starts its attempts anew.
    async fn incomplete(&self) -> Result<Vec<String>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let wrong: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM lineage_views \
             WHERE incomplete AND (attempts <> 0 OR next_attempt_at IS NULL OR next_attempt_at > now())",
        )
        .fetch_one(&mut *tx)
        .await?;
        assert_eq!(wrong, 0, "an incomplete view that is not due");
        Ok(sqlx::query_scalar(
            "SELECT o.name || ' ' || v.reason FROM lineage_views v \
             JOIN objects o ON o.org_id = v.org_id AND o.workspace_id = v.workspace_id AND o.id = v.view_id \
             WHERE v.incomplete ORDER BY o.name",
        )
        .fetch_all(&mut *tx)
        .await?)
    }

    /// The incomplete edges' source names.
    async fn incomplete_edges(&self) -> Result<Vec<String>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        Ok(sqlx::query_scalar(
            "SELECT source_object FROM lineage_view_edges WHERE incomplete ORDER BY source_object",
        )
        .fetch_all(&mut *tx)
        .await?)
    }
}

/// The migration that adds the tables.
const MIGRATION: i64 = 20_261_223_120_000;

#[tokio::test]
async fn a_view_that_exists_at_the_upgrade_is_due() -> TestResult {
    let db = TestDb::empty().await?;
    let mut before = sqlx::migrate!();
    before
        .migrations
        .to_mut()
        .retain(|migration| migration.version < MIGRATION);
    let mut owner = db.connect(Role::Owner).await?;
    before.run(&mut owner).await?;
    owner.close().await?;
    let w = World::on(db).await?;

    let mut owner = w.db.connect(Role::Owner).await?;
    sqlx::migrate!().run(&mut owner).await?;
    assert_eq!(
        w.incomplete().await?,
        ["v1 changed", "v2 changed", "v3 changed"]
    );
    let forced: bool = sqlx::query_scalar(
        "SELECT relforcerowsecurity FROM pg_class WHERE oid = 'views'::regclass",
    )
    .fetch_one(&mut owner)
    .await?;
    assert!(forced, "the policies hold for the owner again");
    owner.close().await?;
    Ok(())
}

const TRASH: &str = "SET deleted_at = now(), purge_after = now() + interval '7 days'";

#[tokio::test]
async fn a_new_view_is_incomplete_and_a_commit_of_it_makes_it_and_its_readers_incomplete()
-> TestResult {
    let w = World::new().await?;
    assert!(w.incomplete().await?.is_empty());
    w.view(id(0xe9), SCHEMA, "v9").await?;
    assert_eq!(w.incomplete().await?, ["v9 changed"]);

    w.known().await?;
    w.write(&format!(
        "UPDATE views SET dialects = '{{\"spark\": \"SELECT 2\"}}', version = version + 1 WHERE object_id = '{VIEW}'"
    ))
    .await?;
    assert_eq!(w.incomplete().await?, ["v1 changed", "v2 changed"]);
    assert!(
        w.incomplete_edges().await?.is_empty(),
        "the names of the edges still mean the same"
    );

    // The schema text alone is not the definition.
    w.known().await?;
    w.write(&format!(
        "UPDATE views SET schema_json = '{{}}', updated_at = now() WHERE object_id = '{VIEW}'"
    ))
    .await?;
    assert!(w.incomplete().await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_table_dropped_and_made_again_makes_its_readers_incomplete() -> TestResult {
    let w = World::new().await?;
    w.write(&format!("UPDATE objects {TRASH} WHERE id = '{TABLE}'"))
        .await?;
    assert_eq!(w.incomplete().await?, ["v1 name", "v2 name"]);
    assert_eq!(w.incomplete_edges().await?, ["orders"]);

    w.known().await?;
    w.table(id(0x79), SCHEMA, "orders").await?;
    assert_eq!(w.incomplete().await?, ["v1 name", "v2 name"]);

    // Taken out of the trash under its old name.
    w.write(&format!("UPDATE objects {TRASH} WHERE id = '{}'", id(0x79)))
        .await?;
    w.known().await?;
    w.write(&format!(
        "UPDATE objects SET deleted_at = NULL, purge_after = NULL WHERE id = '{TABLE}'"
    ))
    .await?;
    assert_eq!(w.incomplete().await?, ["v1 name", "v2 name"]);
    Ok(())
}

#[tokio::test]
async fn another_table_that_takes_the_name_makes_the_readers_incomplete() -> TestResult {
    let w = World::new().await?;
    w.write(&format!(
        "UPDATE objects SET name = 'old', name_key = 'old' WHERE id = '{TABLE}'"
    ))
    .await?;
    assert_eq!(
        w.incomplete().await?,
        ["v1 name", "v2 name"],
        "the old name"
    );
    w.known().await?;
    // From another schema, so that the move is seen by the readers of both names.
    w.write(&format!(
        "UPDATE objects SET name = 'orders', name_key = 'orders', schema_id = '{SCHEMA}' WHERE id = '{OTHER_TABLE}'"
    ))
    .await?;
    assert_eq!(w.incomplete().await?, ["v1 name", "v2 name", "v3 name"]);
    assert_eq!(w.incomplete_edges().await?, ["items", "orders"]);
    Ok(())
}

#[tokio::test]
async fn a_staged_table_takes_its_name_when_it_goes_live() -> TestResult {
    let w = World::new().await?;
    w.write(&format!("UPDATE objects {TRASH} WHERE id = '{TABLE}'"))
        .await?;
    w.known().await?;
    let staged = id(0x7a);
    w.write(&format!(
        "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                              created_by, state, expires_at) \
         VALUES ({{org}}, {{ws}}, '{staged}', '{SCHEMA}', 'table', 'relation', 'orders', 'orders', {{ws}}, {{ws}}, \
                 'staged', now() + interval '1 hour')"
    ))
    .await?;
    assert!(w.incomplete().await?.is_empty(), "staged");
    w.write(&format!(
        "UPDATE objects SET state = 'live', expires_at = NULL WHERE id = '{staged}'"
    ))
    .await?;
    assert_eq!(w.incomplete().await?, ["v1 name", "v2 name"]);
    Ok(())
}

#[tokio::test]
async fn a_schema_renamed_or_dropped_makes_the_readers_of_every_name_in_it_incomplete() -> TestResult
{
    let w = World::new().await?;
    w.write(&format!(
        "UPDATE schemas SET name = 'sold', name_key = 'sold' WHERE id = '{SCHEMA}'"
    ))
    .await?;
    assert_eq!(w.incomplete().await?, ["v1 name", "v2 name"]);
    w.known().await?;
    w.write(&format!(
        "UPDATE schemas {TRASH} WHERE id = '{OTHER_SCHEMA}'"
    ))
    .await?;
    assert_eq!(w.incomplete().await?, ["v3 name"]);
    // `main.other` again, now another schema.
    w.known().await?;
    w.write(&format!(
        "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
         VALUES ({{org}}, {{ws}}, gen_random_uuid(), '{CATALOG}', 'other', 'other', {{ws}}, {{ws}})"
    ))
    .await?;
    assert_eq!(w.incomplete().await?, ["v3 name"]);
    Ok(())
}

#[tokio::test]
async fn a_catalog_made_renamed_or_dropped_makes_every_view_incomplete() -> TestResult {
    let w = World::new().await?;
    let all = ["v1 name", "v2 name", "v3 name"];
    w.write(
        "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
         VALUES ({org}, {ws}, gen_random_uuid(), 'sales', 'sales', 'managed', {ws}, {ws})",
    )
    .await?;
    assert_eq!(
        w.incomplete().await?,
        all,
        "`sales.orders` may now mean another schema"
    );
    w.known().await?;
    w.write(&format!(
        "UPDATE catalogs SET name = 'm', name_key = 'm' WHERE id = '{CATALOG}'"
    ))
    .await?;
    assert_eq!(w.incomplete().await?, all);
    w.known().await?;
    w.write(&format!("UPDATE catalogs {TRASH} WHERE id = '{CATALOG}'"))
        .await?;
    assert_eq!(w.incomplete().await?, all);
    Ok(())
}

#[tokio::test]
async fn a_new_owner_of_a_view_makes_it_incomplete_and_a_plain_commit_changes_nothing() -> TestResult
{
    let w = World::new().await?;
    w.write(&format!(
        "UPDATE objects SET version = version + 1, updated_at = now(), comment = 'c' WHERE id IN ('{TABLE}', '{VIEW}'); \
         UPDATE schemas SET version = version + 1, comment = 'c'; \
         UPDATE catalogs SET version = version + 1, comment = 'c'"
    ))
    .await?;
    assert!(w.incomplete().await?.is_empty());
    w.write(&format!(
        "UPDATE objects SET owner_id = gen_random_uuid() WHERE id = '{READER}'"
    ))
    .await?;
    assert_eq!(w.incomplete().await?, ["v2 changed"]);
    Ok(())
}

#[tokio::test]
async fn a_background_delete_marks_nothing_and_takes_the_views_own_rows_with_it() -> TestResult {
    let w = World::new().await?;
    w.write(&format!(
        "UPDATE objects {TRASH} WHERE id IN ('{TABLE}', '{APART}')"
    ))
    .await?;
    w.known().await?;
    let mut xorg = w.db.connect(Role::CrossOrg).await?;
    // As a background task writes: with the workspace set as the holder of the transaction.
    let mut tx = xorg.begin().await?;
    sqlx::query(
        "SELECT set_config('krishiv.org_id', $1, true), set_config('krishiv.workspace_id', $2, true)",
    )
    .bind(w.org.to_string())
    .bind(w.ws.to_string())
    .execute(&mut *tx)
    .await?;
    let gone = sqlx::query("DELETE FROM objects WHERE id = ANY($1)")
        .bind([TABLE, APART])
        .execute(&mut *tx)
        .await?;
    assert_eq!(gone.rows_affected(), 2);
    tx.commit().await?;
    assert!(w.incomplete().await?.is_empty());
    let mut admin = w.db.connect_admin().await?;
    let left: Vec<Uuid> = sqlx::query_scalar(
        "SELECT view_id FROM lineage_views UNION SELECT view_id FROM lineage_view_edges ORDER BY 1",
    )
    .fetch_all(&mut admin)
    .await?;
    assert_eq!(left, [VIEW, READER]);
    Ok(())
}

#[tokio::test]
async fn views_that_read_each_other_are_marked_once() -> TestResult {
    let w = World::new().await?;
    // The catalog cannot make a circle at once, but edges of two analyses can show one.
    w.write(&format!(
        "INSERT INTO lineage_view_edges (org_id, workspace_id, view_id, view_version, source_node, source_kind, \
                                         source_id, source_catalog, source_schema, source_object) \
         VALUES ({{org}}, {{ws}}, '{VIEW}', 1, 'table:{READER}', 'table', '{READER}', 'main', 'sales', 'v2')"
    ))
    .await?;
    w.write(&format!(
        "UPDATE views SET security = 'invoker' WHERE object_id = '{READER}'"
    ))
    .await?;
    assert_eq!(w.incomplete().await?, ["v1 changed", "v2 changed"]);
    Ok(())
}
