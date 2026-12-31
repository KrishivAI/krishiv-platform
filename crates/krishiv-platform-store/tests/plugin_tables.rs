// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A plug-in's schema in the database: `migrate` and the start refuse one that would not keep the tenants apart, or
//! that a restore or a purge could not empty.

use std::error::Error;

use krishiv_platform_store::migrate::{Release, migrate_with};
use krishiv_platform_store::plugin::{PluginSchema, PluginTable, Purge, database_faults};
use krishiv_platform_store::restore::{Rule, TableRule};
use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;
use sqlx::AssertSqlSafe;
use sqlx::migrate::{Migration, MigrationType, Migrator};

type TestResult = Result<(), Box<dyn Error>>;

const COLUMNS: &str = "org_id uuid NOT NULL, workspace_id uuid NOT NULL, id uuid NOT NULL, \
                       PRIMARY KEY (org_id, workspace_id, id)";
const WORKSPACE: &str = "SELECT tenancy_apply('ext_abc_a', 'workspace');";

const PURGED: &[PluginTable] = &[PluginTable {
    rule: TableRule::new("ext_abc_a", Rule::Keep),
    purge: Purge::Rows,
}];
const KEPT: &[PluginTable] = &[PluginTable {
    rule: TableRule::new("ext_abc_a", Rule::Keep),
    purge: Purge::Keep,
}];

/// The plug-in `abc` with these migrations, versions 1 and on.
fn schema(migrations: &[&str], tables: &'static [PluginTable]) -> PluginSchema {
    let migrations = (1..).zip(migrations).map(|(version, sql)| {
        let sql = sqlx::SqlSafeStr::into_sql_str(AssertSqlSafe((*sql).to_owned()));
        Migration::new(version, "test".into(), MigrationType::Simple, sql, false)
    });
    PluginSchema {
        name: "abc",
        migrator: Box::leak(Box::new(Migrator::with_migrations(migrations.collect()))),
        tables,
    }
}

/// What `migrate` says, and what the start finds after it.
async fn applied(db: &TestDb, schema: PluginSchema) -> Result<(String, String), Box<dyn Error>> {
    let release: Release = env!("CARGO_PKG_VERSION")
        .rsplit_once('.')
        .ok_or("no patch number")?
        .0
        .parse()?;
    let done = migrate_with(&db.options(Role::Owner), release, release, &[schema]).await;
    let said = done.err().map(|e| e.to_string()).unwrap_or_default();
    Ok((said, at_start(db, schema).await?))
}

/// As the start of a serving process reads it.
async fn at_start(db: &TestDb, schema: PluginSchema) -> Result<String, Box<dyn Error>> {
    let mut tx = db.store.cross_organization().await?;
    Ok(database_faults(&mut tx, &[schema]).await?.join("; "))
}

#[tokio::test]
async fn a_table_that_does_not_keep_the_tenants_apart_is_refused_by_migrate_and_by_the_start()
-> TestResult {
    let organization = "SELECT tenancy_apply('ext_abc_a', 'organization');";
    let open = format!("{WORKSPACE} CREATE POLICY more ON ext_abc_a USING (true);");
    let unforced = format!("{WORKSPACE} ALTER TABLE ext_abc_a NO FORCE ROW LEVEL SECURITY;");
    let session = format!(
        "{WORKSPACE} ALTER TABLE ext_abc_a ADD COLUMN s uuid, ADD FOREIGN KEY (org_id, s) \
         REFERENCES principals (org_id, id);"
    );
    let second = format!("{WORKSPACE} CREATE TABLE ext_abc_b (id uuid);");
    for (then, tables, fault) in [
        (WORKSPACE, PURGED, ""),
        (WORKSPACE, KEPT, ""),
        (organization, PURGED, "lets the whole organization read"),
        (organization, KEPT, "lets the whole organization read"),
        ("", PURGED, "not under forced row security"),
        (open.as_str(), PURGED, "not under forced row security"),
        (unforced.as_str(), PURGED, "not under forced row security"),
        (session.as_str(), PURGED, "a foreign key to `principals`"),
        (second.as_str(), PURGED, "`ext_abc_b` is not declared"),
    ] {
        let db = TestDb::new().await?;
        let sql = format!("CREATE TABLE ext_abc_a ({COLUMNS}); {then}");
        let (said, start) = applied(&db, schema(&[&sql], tables)).await?;
        for found in [said, start] {
            assert!(
                found.contains(fault) && found.is_empty() == fault.is_empty(),
                "{then}: {found}"
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn an_organizations_table_may_name_a_workspace_in_some_rows() -> TestResult {
    let db = TestDb::new().await?;
    let sql = "CREATE TABLE ext_abc_a (org_id uuid NOT NULL, id uuid NOT NULL, workspace_id uuid, \
               PRIMARY KEY (org_id, id)); SELECT tenancy_apply('ext_abc_a', 'organization');";
    let found = applied(&db, schema(&[sql], KEPT)).await?;
    assert_eq!(found, (String::new(), String::new()));
    Ok(())
}

#[tokio::test]
async fn the_start_wants_every_migration_and_accepts_the_next_releases() -> TestResult {
    let db = TestDb::new().await?;
    let first = format!("CREATE TABLE ext_abc_a ({COLUMNS}); {WORKSPACE}");
    let column = "ALTER TABLE ext_abc_a ADD COLUMN text text;";
    let other = "CREATE TABLE ext_abc_b (LIKE ext_abc_a INCLUDING ALL); \
                 SELECT tenancy_apply('ext_abc_b', 'workspace');";
    const BOTH: &[PluginTable] = &[
        PURGED[0],
        PluginTable {
            rule: TableRule::new("ext_abc_b", Rule::Keep),
            purge: Purge::Rows,
        },
    ];
    let one = schema(&[&first], PURGED);
    let two = schema(&[&first, column], PURGED);
    let three = schema(&[&first, column, other], BOTH);

    assert!(
        at_start(&db, one)
            .await?
            .contains("the migration 1 is not applied")
    );
    assert_eq!(applied(&db, one).await?, (String::new(), String::new()));
    let found = at_start(&db, two).await?;
    assert!(found.contains("the migration 2 is not applied"), "{found}");
    assert_eq!(applied(&db, three).await?, (String::new(), String::new()));
    // The copies of the release before go on during the upgrade.
    assert_eq!(at_start(&db, one).await?, "");
    assert_eq!(at_start(&db, two).await?, "");
    Ok(())
}
