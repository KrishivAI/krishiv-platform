// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the upgrade to policy blocks makes of the pipelines that are there (`KRISHIV_PLATFORM_TEST_DATABASE_URL`): the
//! tables that each dataset wrote before, and that the indirect sources are not known yet.

use std::error::Error;

use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;
use sqlx::{AssertSqlSafe, Connection as _, Executor as _};
use uuid::Uuid;

/// The migration under test.
const MIGRATION: i64 = 20_270_101_140_010;

const fn id(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

const NOW: Uuid = id(0xa1);
const OF_A_RETIRED_SOURCE: Uuid = id(0xa2);
const OF_LINEAGE: Uuid = id(0xa3);
const IN_THE_TRASH: Uuid = id(0xa4);
const OF_ANOTHER: Uuid = id(0xa5);
const OF_THE_VIEW: Uuid = id(0xa6);

#[tokio::test]
async fn the_upgrade_finds_the_tables_that_a_dataset_wrote_before() -> Result<(), Box<dyn Error>> {
    let db = TestDb::empty().await?;
    let mut before = sqlx::migrate!();
    before
        .migrations
        .to_mut()
        .retain(|migration| migration.version < MIGRATION);
    let mut owner = db.connect(Role::Owner).await?;
    before.run(&mut owner).await?;
    owner.close().await?;

    let (org, ws) = (Uuid::new_v4(), Uuid::new_v4());
    let sql = |text: &str| {
        AssertSqlSafe(
            text.replace("{org}", &format!("'{org}'::uuid"))
                .replace("{ws}", &format!("'{ws}'::uuid")),
        )
    };
    let mut tx = db.store.organization(org).await?;
    (&mut *tx)
        .execute(sql(
            "INSERT INTO organizations (id, name, name_key) VALUES ({org}, 'o', 'o'); \
             INSERT INTO endpoint_labels (region, label) VALUES ('local', 'w'); \
             INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ({org}, {ws}, 'w', 'w', 'w', 'local')",
        ))
        .await?;
    tx.commit().await?;
    let mut tx = db.store.workspace(org, ws).await?;
    (&mut *tx)
        .execute(sql(&format!(
            "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
             VALUES ({{org}}, {{ws}}, {{ws}}, 'main', 'main', 'managed', {{ws}}, {{ws}}); \
             INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
             VALUES ({{org}}, {{ws}}, {{ws}}, {{ws}}, 'sales', 'sales', {{ws}}, {{ws}}); \
             INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                                  created_by, deleted_at, purge_after) \
             SELECT {{org}}, {{ws}}, o.id, {{ws}}, 'table', 'relation', o.name, o.name, {{ws}}, {{ws}}, o.gone, \
                    o.gone + interval '7 days' \
             FROM (VALUES ('{IN_THE_TRASH}'::uuid, 'orders', now()), ('{NOW}', 'orders', NULL), \
                          ('{OF_ANOTHER}', 'items', NULL), ('{OF_THE_VIEW}', 'scratch', NULL)) AS o (id, name, gone); \
             WITH p AS (INSERT INTO pipelines (org_id, workspace_id, id, name, name_key, owner_principal, \
                                               storage_uri, current_version_id, created_by) \
                        VALUES ({{org}}, {{ws}}, {{ws}}, 'p', 'p', {{ws}}, 's3://b/p', {{ws}}, {{ws}}) RETURNING id) \
             INSERT INTO pipeline_versions (org_id, workspace_id, id, pipeline_id, number, files, source, created_by) \
             SELECT {{org}}, {{ws}}, id, id, 1, '[]', 'api', {{ws}} FROM p; \
             INSERT INTO pipeline_datasets (org_id, workspace_id, id, pipeline_id, name, kind, table_id) \
             VALUES ({{org}}, {{ws}}, '{}', {{ws}}, 'main.sales.orders', 'materialized_view', '{NOW}'), \
                    ({{org}}, {{ws}}, '{}', {{ws}}, 'main.sales.items', 'materialized_view', '{OF_ANOTHER}'), \
                    ({{org}}, {{ws}}, '{}', {{ws}}, 'main.sales.scratch', 'temporary_view', NULL); \
             INSERT INTO dataset_sources (org_id, workspace_id, id, pipeline_id, dataset_id, dataset_name, \
                                          target_table_id, source_name, version, retired_at) \
             VALUES ({{org}}, {{ws}}, {{ws}}, {{ws}}, '{}', 'main.sales.orders', '{OF_A_RETIRED_SOURCE}', 'raw', 1, \
                     now()); \
             INSERT INTO lineage_edges (org_id, workspace_id, source_node, target_node, kind, source_kind, source_id, \
                                        target_kind, target_id, target_name, first_seen_at, last_seen_at, event_count, \
                                        last_event_id, last_principal_id) \
             VALUES ({{org}}, {{ws}}, 's', 't', 'pipeline', 'table', {{ws}}, 'table', '{OF_LINEAGE}', \
                     'main.sales.orders', now(), now(), 1, {{ws}}, 'x')",
            id(1),
            id(2),
            id(3),
            id(1),
        )))
        .await?;
    tx.commit().await?;

    let mut owner = db.connect(Role::Owner).await?;
    sqlx::migrate!().run(&mut owner).await?;
    let open: Vec<String> = sqlx::query_scalar(
        "SELECT relname::text FROM pg_class WHERE relname IN ('pipeline_datasets', 'dataset_sources', \
         'lineage_edges', 'objects', 'schemas', 'catalogs') AND relkind IN ('r', 'p') AND NOT relforcerowsecurity",
    )
    .fetch_all(&mut owner)
    .await?;
    assert_eq!(open, [""; 0], "the policies hold for the owner again");
    owner.close().await?;

    let mut tx = db.store.workspace(org, ws).await?;
    let found: Vec<(String, Vec<Uuid>)> =
        sqlx::query_as("SELECT name, former_table_ids FROM pipeline_datasets ORDER BY name")
            .fetch_all(&mut *tx)
            .await?;
    let orders = vec![OF_A_RETIRED_SOURCE, OF_LINEAGE, IN_THE_TRASH];
    assert_eq!(
        found,
        [
            ("main.sales.items".to_owned(), Vec::new()),
            ("main.sales.orders".to_owned(), orders),
            ("main.sales.scratch".to_owned(), Vec::new()),
        ]
    );
    let complete: Vec<bool> = sqlx::query_scalar("SELECT sources_complete FROM pipelines")
        .fetch_all(&mut *tx)
        .await?;
    assert_eq!(complete, [false], "what each reads is not all known");
    Ok(())
}
