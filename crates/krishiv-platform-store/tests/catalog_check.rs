// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The catalog check on the migrated database (TN0-2; `tenancy.md` section 9 row 1): the migrations pass it, and
//! each fixture below, applied as the migration owner in a transaction that is rolled back, fails it with its own
//! line. A test asserts the violation, never that "a policy exists".

use std::error::Error;

use sqlx::{Connection, Executor};

use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::{TestDb, catalog};

#[tokio::test]
async fn the_migrated_database_passes() -> Result<(), Box<dyn Error>> {
    let db = TestDb::new().await?;
    let mut owner = db.connect(Role::Owner).await?;
    let found = catalog::check(&mut owner).await?;
    assert!(
        found.is_empty(),
        "the migrations fail the catalog check: {found:#?}"
    );
    owner.close().await?;
    Ok(())
}

/// Who applies a fixture: the migration owner, or the superuser for what only a superuser can make.
#[derive(Clone, Copy)]
enum By {
    Owner,
    Admin,
}

const SKP: &str =
    "signing_key_put(text,text,bytea,text,timestamp with time zone,timestamp with time zone)";

const DAYS: &str = "CREATE TABLE days (org_id uuid NOT NULL, id uuid NOT NULL, day date NOT NULL, \
     PRIMARY KEY (org_id, id, day)) PARTITION BY RANGE (day); \
     SELECT tenancy_apply('days', 'organization'); \
     INSERT INTO records_partitioned_tables VALUES ('days', 'history', 'organization', 'day', 'none'); \
     CREATE TABLE days_1 PARTITION OF days FOR VALUES FROM ('2026-01-01') TO ('2026-01-02');";

// Fixture tables are `fx_*`, so they never collide with a migration's real table (the jobs module has `jobs`, `runs`).
const JOBS: &str = "CREATE TABLE fx_jobs (org_id uuid NOT NULL, workspace_id uuid NOT NULL, id uuid NOT NULL, \
     name text, PRIMARY KEY (org_id, workspace_id, id)); SELECT tenancy_apply('fx_jobs', 'workspace');";

const NOTES: &str = "CREATE TABLE notes (org_id uuid NOT NULL, id uuid NOT NULL, ws uuid, \
     PRIMARY KEY (org_id, id)); SELECT tenancy_apply('notes', 'organization');";

/// The helper as XO1-2's migration writes it, with `from` replaced by `to` (exactly once), remade in place.
fn helper_with(from: &str, to: &str) -> String {
    let migration = include_str!("../migrations/20261129140000_xorg_two_modes.sql");
    let start = migration
        .find("CREATE FUNCTION tenancy_apply(")
        .unwrap_or(migration.len());
    let end = migration[start..]
        .find("$fn$;")
        .map_or(migration.len(), |e| start + e + "$fn$;".len());
    let helper = &migration[start..end];
    assert_eq!(
        helper.matches(from).count(),
        1,
        "`{from}` is not once in the helper"
    );
    helper
        .replacen("CREATE FUNCTION", "CREATE OR REPLACE FUNCTION", 1)
        .replacen(from, to, 1)
}

/// `(who, statements, the start of the line it must fail with)`.
fn fixtures() -> Vec<(By, String, String)> {
    let owner = |sql: &str, line: &str| (By::Owner, sql.to_owned(), line.to_owned());
    let admin = |sql: &str, line: &str| (By::Admin, sql.to_owned(), line.to_owned());
    vec![
        // Tables outside the helper, and its policies and grants.
        owner(
            "CREATE TABLE loose (org_id uuid NOT NULL, id uuid NOT NULL, PRIMARY KEY (org_id, id))",
            "loose: not under enabled and forced row security",
        ),
        owner(
            "CREATE TABLE typed (org_id uuid NOT NULL, id uuid NOT NULL, PRIMARY KEY (org_id, id)); \
             ALTER TABLE typed ENABLE ROW LEVEL SECURITY; ALTER TABLE typed FORCE ROW LEVEL SECURITY; \
             CREATE POLICY tenancy ON typed TO krishiv_platform_app USING (true)",
            "typed: policies",
        ),
        owner(
            "GRANT TRUNCATE ON workspaces TO krishiv_platform_app",
            "workspaces: grants",
        ),
        owner(
            "GRANT SELECT ON organizations TO PUBLIC",
            "organizations: grants",
        ),
        owner(
            "GRANT SELECT ON setup_links TO krishiv_platform_app",
            "setup_links: grants",
        ),
        // The position role's pair (API1-2): only on a table of the positioned list, and exactly the helper's.
        owner(
            "CREATE POLICY peek ON workspaces FOR SELECT TO krishiv_platform_position USING (true)",
            "workspaces.peek: a policy for a role other than",
        ),
        owner("DROP POLICY position_stamp ON outbox", "outbox: policies"),
        owner(
            "GRANT SELECT (data) ON outbox TO krishiv_platform_position",
            "outbox: grants",
        ),
        owner(
            "GRANT INSERT ON outbox_floor TO krishiv_platform_app",
            "outbox_floor: grants",
        ),
        // install_audit_records (AU-T4): exactly its five policies, a positioned table's grants, and the migration
        // owner's insert-only policy is the one owner policy the list allows.
        owner(
            "CREATE POLICY app_read ON install_audit_records FOR SELECT TO krishiv_platform_app USING (true)",
            "install_audit_records: policies",
        ),
        owner(
            "DROP POLICY owner_insert ON install_audit_records",
            "install_audit_records: policies",
        ),
        owner(
            "ALTER POLICY cross_org_read ON install_audit_records USING (at > now())",
            "install_audit_records: policies",
        ),
        owner(
            "GRANT UPDATE (object_name) ON install_audit_records TO krishiv_platform_app",
            "install_audit_records: grants",
        ),
        // The owner's select-only read (AU-T8): only on a table of OWNER_READ, and exactly that policy.
        owner(
            "CREATE POLICY owner_read ON workspaces FOR SELECT TO krishiv_platform_owner USING (true)",
            "workspaces.owner_read: a policy for a role other than",
        ),
        owner(
            "DROP POLICY owner_read ON legal_holds",
            "legal_holds: on OWNER_READ and without",
        ),
        owner(
            "DROP POLICY owner_read ON system_exports; \
             CREATE POLICY owner_read ON system_exports TO krishiv_platform_owner USING (true)",
            "system_exports: on OWNER_READ and without",
        ),
        owner(
            "GRANT INSERT ON install_denial_counts TO krishiv_platform_app",
            "install_denial_counts: grants",
        ),
        owner(
            "GRANT UPDATE ON audit_records TO krishiv_platform_app",
            "audit_records: grants",
        ),
        // The cross-organization role's two modes (XO1-2; the design note's mutants).
        owner(
            "DROP POLICY cross_org ON workspaces; \
             CREATE POLICY cross_org ON workspaces TO krishiv_platform_xorg USING (true) WITH CHECK (true)",
            "workspaces: policies",
        ),
        owner(
            "DROP POLICY cross_org ON workspaces; \
             CREATE POLICY cross_org ON workspaces FOR SELECT TO krishiv_platform_xorg USING (true)",
            "workspaces: policies",
        ),
        owner(
            "ALTER POLICY tenancy ON workspaces TO krishiv_platform_app",
            "workspaces: policies",
        ),
        owner(
            "GRANT INSERT ON workspaces TO krishiv_platform_xorg",
            "workspaces: grants",
        ),
        owner(
            "GRANT UPDATE (name) ON workspaces TO krishiv_platform_xorg",
            "workspaces: grants",
        ),
        owner(
            "REVOKE DELETE ON workspaces FROM krishiv_platform_xorg",
            "workspaces: grants",
        ),
        // The position role's column grant of the relay's stamping (POSITION_SELECT).
        owner(
            "REVOKE SELECT (ended_at) ON query_history FROM krishiv_platform_position",
            "query_history: grants",
        ),
        owner(
            &format!("{JOBS} REVOKE DELETE ON fx_jobs FROM krishiv_platform_xorg"),
            "fx_jobs: grants",
        ),
        owner(
            &format!("{NOTES} GRANT DELETE ON notes TO krishiv_platform_xorg"),
            "notes: grants",
        ),
        // A workspace table made with the organization kind: its policy and grants are the organization helper's,
        // so only its `NOT NULL` `workspace_id` gives it away (`tenancy.md` section 4 rule 1).
        owner(
            "CREATE TABLE fx_jobs (org_id uuid NOT NULL, workspace_id uuid NOT NULL, id uuid NOT NULL, \
             PRIMARY KEY (org_id, workspace_id, id)); SELECT tenancy_apply('fx_jobs', 'organization');",
            "fx_jobs: a NOT NULL workspace_id under a tenancy policy that does not read krishiv.workspace_id",
        ),
        // The helper's three pins, one fixture each: the table checks compare tables with the helper, so a helper
        // changed in the same migration that remakes every table would pass them all.
        owner(
            &helper_with(
                "writes := coalesce(xorg_writes, ARRAY[]::text[]);",
                "writes := coalesce(xorg_writes, ARRAY['UPDATE']);",
            ),
            "tenancy_apply: the organization grants",
        ),
        owner(
            &helper_with(
                "'CREATE POLICY tenancy ON %s TO krishiv_platform_app, krishiv_platform_xorg '",
                "'CREATE POLICY tenancy ON %s TO krishiv_platform_app '",
            ),
            "tenancy_apply: the organization tenancy policy",
        ),
        owner(
            &helper_with(
                "cond := format('%I = %s AND workspace_id = %s', org_col, org_expr, ws_expr);",
                "cond := format('%I = %s', org_col, org_expr);",
            ),
            "tenancy_apply: the workspace tenancy policy",
        ),
        owner(
            "CREATE FUNCTION tenancy_apply(tbl regclass, kind text, org_col name DEFAULT 'org_id') \
             RETURNS void LANGUAGE sql SET search_path = pg_catalog, public, pg_temp AS 'SELECT'; \
             REVOKE EXECUTE ON FUNCTION tenancy_apply(regclass, text, name) FROM PUBLIC",
            "tenancy_apply: the functions",
        ),
        owner(
            r#"CREATE OR REPLACE FUNCTION tenancy_apply(tbl regclass, kind text, org_col name DEFAULT 'org_id',
                   xorg_select text[] DEFAULT ARRAY['table'], xorg_writes text[] DEFAULT NULL)
               RETURNS void LANGUAGE plpgsql SET search_path = pg_catalog, public, pg_temp AS $f$ BEGIN
               EXECUTE format('ALTER TABLE %s ENABLE ROW LEVEL SECURITY', tbl);
               EXECUTE format('ALTER TABLE %s FORCE ROW LEVEL SECURITY', tbl);
               EXECUTE format('CREATE POLICY tenancy ON %s TO krishiv_platform_app, krishiv_platform_xorg '
                   'USING (%I = nullif(current_setting(''krishiv.org_id'', true), '''')::uuid)', tbl, org_col);
               EXECUTE format('CREATE POLICY cross_org ON %s TO krishiv_platform_xorg USING (true)', tbl);
               EXECUTE format('GRANT SELECT, INSERT, UPDATE, DELETE ON %s TO krishiv_platform_app, '
                   'krishiv_platform_xorg', tbl); END $f$"#,
            "tenancy_apply: the organization policies",
        ),
        // The key shape.1.
        owner(
            "CREATE TABLE badkey (org_id uuid, id uuid PRIMARY KEY); \
             SELECT tenancy_apply('badkey', 'organization')",
            "badkey.org_id: a tenancy column that is nullable",
        ),
        owner(
            "CREATE TABLE badkey (org_id uuid NOT NULL, id uuid PRIMARY KEY); \
             SELECT tenancy_apply('badkey', 'organization')",
            "badkey: the primary key [\"id\"] does not lead with",
        ),
        // Unique indexes.
        owner(
            "CREATE UNIQUE INDEX by_name ON workspaces (name_key)",
            "workspaces.by_name: a unique index without org_id",
        ),
        owner(
            &format!("{JOBS} CREATE UNIQUE INDEX fx_jobs_name ON fx_jobs (org_id, name)"),
            "fx_jobs.fx_jobs_name: a unique index without workspace_id",
        ),
        owner(
            "DROP INDEX workspaces_region_endpoint_label",
            "workspaces.workspaces_region_endpoint_label: a listed index is missing",
        ),
        owner(
            "DROP INDEX organizations_cell_host_label; \
             CREATE UNIQUE INDEX organizations_cell_host_label ON organizations (host_label)",
            "organizations.organizations_cell_host_label: columns [\"host_label\"]",
        ),
        owner(
            "ALTER TABLE workspaces ALTER COLUMN region DROP NOT NULL",
            "workspaces.workspaces_region_endpoint_label: nullable columns [\"region\"]",
        ),
        // Foreign keys.
        owner(
            &format!(
                "{NOTES} CREATE UNIQUE INDEX ws_id ON workspaces (id); \
                 ALTER TABLE notes ADD FOREIGN KEY (ws) REFERENCES workspaces (id)"
            ),
            "notes: a foreign key to workspaces without org_id",
        ),
        owner(
            &format!(
                "{JOBS} CREATE TABLE steps (org_id uuid NOT NULL, workspace_id uuid NOT NULL, id uuid NOT NULL, \
                 job uuid, PRIMARY KEY (org_id, workspace_id, id)); SELECT tenancy_apply('steps', 'workspace'); \
                 CREATE UNIQUE INDEX fx_jobs_org_id ON fx_jobs (org_id, id); \
                 ALTER TABLE steps ADD FOREIGN KEY (org_id, job) REFERENCES fx_jobs (org_id, id)"
            ),
            "steps: a foreign key to fx_jobs without workspace_id",
        ),
        owner(
            &format!(
                "{NOTES} CREATE TABLE tomb (org_id uuid PRIMARY KEY); \
                 ALTER TABLE notes ADD FOREIGN KEY (org_id) REFERENCES tomb (org_id)"
            ),
            "notes: a foreign key [\"org_id\"] to the install-wide tomb",
        ),
        owner(
            "ALTER TABLE workspaces ADD FOREIGN KEY (name_key, endpoint_label) \
             REFERENCES endpoint_labels (region, label)",
            "workspaces: a foreign key [\"name_key\", \"endpoint_label\"] to the install-wide endpoint_labels",
        ),
        owner(
            "ALTER TABLE workspaces DROP CONSTRAINT workspaces_region_endpoint_label_fkey",
            "workspaces: the listed foreign key",
        ),
        // The list of day-partitioned record tables.
        owner(
            "CREATE TABLE loose (org_id uuid NOT NULL, day date NOT NULL, PRIMARY KEY (org_id, day)) \
             PARTITION BY RANGE (day); SELECT tenancy_apply('loose', 'organization');",
            "loose: partitioned by range and not in records_partitioned_tables",
        ),
        owner(
            &format!(
                "{DAYS} UPDATE records_partitioned_tables SET partition_column = 'id' WHERE tbl = 'days';"
            ),
            "days: listed in records_partitioned_tables but not partitioned by range",
        ),
        owner(
            &format!(
                "{DAYS} UPDATE records_partitioned_tables SET export_cursor = 'organization' WHERE tbl = 'days';"
            ),
            "days: an export cursor and no position column",
        ),
        // The retention defaults: one row per class for every plan the constraint allows.
        owner(
            "ALTER TABLE organizations DROP CONSTRAINT organizations_plan_check; \
             ALTER TABLE organizations ADD CONSTRAINT organizations_plan_check \
                 CHECK (plan IN ('open', 'trial', 'pro', 'ultra', 'enterprise', 'gold'));",
            "records_retention_defaults: no row for plan gold, class audit",
        ),
        owner(
            "DELETE FROM records_retention_defaults WHERE plan = 'install';",
            "records_retention_defaults: no row for plan install, class audit",
        ),
        // Partitions.
        owner(DAYS, "days_1: a partition not enabled and forced"),
        owner(
            &format!("{DAYS} ALTER TABLE days_1 FORCE ROW LEVEL SECURITY"),
            "days_1: a partition not enabled and forced",
        ),
        owner(
            &format!(
                "{DAYS} ALTER TABLE days_1 ENABLE ROW LEVEL SECURITY; \
                 ALTER TABLE days_1 FORCE ROW LEVEL SECURITY; GRANT SELECT ON days_1 TO krishiv_platform_app"
            ),
            "days_1: a partition not enabled and forced, or with a policy or a grant",
        ),
        // Schemas, views, materialized views, foreign tables.
        owner(
            "CREATE SCHEMA audit; CREATE TABLE audit.x (id int); \
             GRANT USAGE ON SCHEMA audit TO krishiv_platform_app; GRANT SELECT ON audit.x TO krishiv_platform_app",
            "audit: a schema other than public",
        ),
        owner(
            "CREATE SCHEMA audit; CREATE TABLE audit.x (id int)",
            "audit.x: outside schema public",
        ),
        owner(
            "CREATE VIEW names AS SELECT name FROM organizations",
            "names: a view without security_invoker",
        ),
        owner(
            "CREATE MATERIALIZED VIEW names_mv AS SELECT name FROM organizations",
            "names_mv: a materialized view or foreign table not on the list",
        ),
        admin(
            "CREATE FOREIGN DATA WRAPPER krishiv_check_fdw; \
             CREATE SERVER krishiv_check_srv FOREIGN DATA WRAPPER krishiv_check_fdw; \
             CREATE FOREIGN TABLE remote (id int) SERVER krishiv_check_srv",
            "remote: a materialized view or foreign table not on the list",
        ),
        // Functions.
        owner(
            "CREATE FUNCTION sneaky() RETURNS int LANGUAGE sql SECURITY DEFINER \
             SET search_path = pg_catalog, public, pg_temp AS 'SELECT 1'; \
             REVOKE EXECUTE ON FUNCTION sneaky() FROM PUBLIC",
            "sneaky(): SECURITY DEFINER and not on the list",
        ),
        owner(
            "CREATE FUNCTION setup_link_redeem(text) RETURNS text LANGUAGE sql SECURITY DEFINER \
             SET search_path = pg_catalog, public, pg_temp AS 'SELECT 1::text'; \
             REVOKE EXECUTE ON FUNCTION setup_link_redeem(text) FROM PUBLIC; \
             GRANT EXECUTE ON FUNCTION setup_link_redeem(text) TO krishiv_platform_app",
            "setup_link_redeem(text): SECURITY DEFINER and not on the list",
        ),
        owner(
            "CREATE FUNCTION open_to_all() RETURNS int LANGUAGE sql \
             SET search_path = pg_catalog, public, pg_temp AS 'SELECT 1'",
            "open_to_all(): EXECUTE held by [\"PUBLIC\"]",
        ),
        owner(
            "ALTER FUNCTION setup_link_redeem(bytea) RESET search_path",
            "setup_link_redeem(bytea): search_path None",
        ),
        owner(
            &format!("ALTER FUNCTION {SKP} SET search_path = pg_catalog, public"),
            &format!("{SKP}: search_path Some(\"pg_catalog, public\")"),
        ),
        owner(
            &format!("GRANT EXECUTE ON FUNCTION {SKP} TO krishiv_platform_app"),
            &format!("{SKP}: definer true"),
        ),
        admin(
            "ALTER FUNCTION setup_link_redeem(bytea) OWNER TO CURRENT_USER",
            "setup_link_redeem(bytea): owned by",
        ),
        owner(
            "ALTER FUNCTION setup_link_redeem(bytea) SET search_path = pg_temp",
            "setup_link_redeem(bytea): search_path Some(\"pg_temp\")",
        ),
        // Key columns, not `INCLUDE` columns, are what a unique index enforces.
        owner(
            &format!("{NOTES} CREATE UNIQUE INDEX notes_ws ON notes (ws) INCLUDE (org_id)"),
            "notes.notes_ws: a unique index without org_id",
        ),
        owner(
            &format!(
                "{NOTES} ALTER TABLE notes DROP CONSTRAINT notes_pkey; \
                 ALTER TABLE notes ADD PRIMARY KEY (id) INCLUDE (org_id)"
            ),
            "notes: the primary key",
        ),
        owner(
            "DROP INDEX workspaces_region_endpoint_label; \
             CREATE UNIQUE INDEX workspaces_region_endpoint_label ON workspaces (region, endpoint_label) \
             WHERE deleted_at IS NULL",
            "workspaces.workspaces_region_endpoint_label: predicate Some(",
        ),
        owner(
            "DROP INDEX organizations_cell_host_label; \
             CREATE UNIQUE INDEX organizations_cell_host_label ON organizations (cell) INCLUDE (host_label)",
            "organizations.organizations_cell_host_label: columns [\"cell\"]",
        ),
        owner(
            "GRANT INSERT ON endpoint_labels TO krishiv_platform_app WITH GRANT OPTION",
            "endpoint_labels: grants",
        ),
        owner(
            "ALTER FUNCTION usage_late_record() SECURITY INVOKER",
            "usage_late_record(): definer false",
        ),
        owner(
            "GRANT EXECUTE ON FUNCTION usage_late_record() TO krishiv_platform_app",
            "usage_late_record(): definer true",
        ),
        owner(
            "ALTER FUNCTION lineage_mark_views(uuid,uuid,uuid[],text) SECURITY DEFINER",
            "lineage_mark_views(uuid,uuid,uuid[],text): definer true",
        ),
        owner(
            "GRANT EXECUTE ON FUNCTION lineage_mark_views(uuid,uuid,uuid[],text) TO krishiv_platform_xorg",
            "lineage_mark_views(uuid,uuid,uuid[],text): definer false",
        ),
        owner(
            "DROP FUNCTION setup_link_redeem(bytea)",
            "setup_link_redeem(bytea): a listed function is missing",
        ),
        // A key that carries the tenancy columns but pairs them with the target's other columns.
        owner(
            &format!(
                "{JOBS} CREATE TABLE fx_runs (org_id uuid NOT NULL, workspace_id uuid NOT NULL, id uuid NOT NULL, \
                 job_org uuid, PRIMARY KEY (org_id, workspace_id, id)); SELECT tenancy_apply('fx_runs', 'workspace'); \
                 ALTER TABLE fx_runs ADD FOREIGN KEY (job_org, org_id, workspace_id) \
                 REFERENCES fx_jobs (org_id, id, workspace_id)"
            ),
            "fx_runs: a foreign key pairs org_id with fx_jobs.id, not fx_jobs.org_id",
        ),
        owner(
            &format!(
                "{JOBS} CREATE TABLE fx_runs (org_id uuid NOT NULL, workspace_id uuid NOT NULL, id uuid NOT NULL, \
                 PRIMARY KEY (org_id, workspace_id, id)); SELECT tenancy_apply('fx_runs', 'workspace'); \
                 ALTER TABLE fx_runs ADD FOREIGN KEY (org_id, workspace_id, id) \
                 REFERENCES fx_jobs (org_id, id, workspace_id)"
            ),
            "fx_runs: a foreign key pairs workspace_id with fx_jobs.id, not fx_jobs.workspace_id",
        ),
        // The ordinary `workspace_id` of a listed table may be paired; another of its columns may not.
        owner(
            "CREATE TABLE fx_runs (org_id uuid NOT NULL, workspace_id uuid NOT NULL, id uuid NOT NULL, \
             PRIMARY KEY (org_id, workspace_id, id)); SELECT tenancy_apply('fx_runs', 'workspace'); \
             ALTER TABLE fx_runs ADD FOREIGN KEY (org_id, workspace_id) REFERENCES oauth_consents (org_id, id)",
            "fx_runs: a foreign key pairs workspace_id with oauth_consents.id, not a workspace column",
        ),
        owner(
            &format!(
                "{JOBS} ALTER TABLE fx_jobs ADD FOREIGN KEY (org_id, id) REFERENCES workspaces (org_id, id); \
                 ALTER TABLE fx_jobs ADD FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (id, org_id)"
            ),
            "fx_jobs: a foreign key pairs org_id with workspaces.id, not workspaces.org_id",
        ),
        // The helper's policies remade as restrictive: same names, commands, roles and expressions.
        owner(
            "DROP POLICY tenancy ON workspaces; \
             CREATE POLICY tenancy ON workspaces AS RESTRICTIVE TO krishiv_platform_app, krishiv_platform_xorg \
             USING (org_id = nullif(current_setting('krishiv.org_id', true), '')::uuid) \
             WITH CHECK (org_id = nullif(current_setting('krishiv.org_id', true), '')::uuid)",
            "workspaces: policies",
        ),
        // Policies for other roles.
        owner(
            "CREATE POLICY peek ON organizations TO krishiv_platform_position USING (true)",
            "organizations.peek: a policy for a role other than",
        ),
        owner(
            "CREATE POLICY own ON organizations TO krishiv_platform_owner USING (true)",
            "organizations.own: a policy for a role other than",
        ),
    ]
}

/// The fixtures run in this many tests, so nextest runs them side by side: one after the other, 48 catalog checks
/// took close to the `ci` profile's 60-second limit on a loaded machine.
const SHARDS: usize = 4;

/// Applies every `SHARDS`-th fixture from `shard` in a transaction of its own, rolled back, and checks it fails
/// with its own line.
async fn fixtures_fail_with_their_own_line(shard: usize) -> Result<(), Box<dyn Error>> {
    let db = TestDb::new().await?;
    let mut owner = db.connect(Role::Owner).await?;
    let mut admin = db.connect_admin().await?;
    for (by, statements, expected) in fixtures().into_iter().skip(shard).step_by(SHARDS) {
        let conn = match by {
            By::Owner => &mut owner,
            By::Admin => &mut admin,
        };
        let mut tx = conn.begin().await?;
        tx.execute(sqlx::AssertSqlSafe(statements.clone())).await?;
        let found = catalog::check(&mut tx).await?;
        tx.rollback().await?;
        assert!(
            found.iter().any(|line| line.starts_with(&expected)),
            "fixture `{statements}` did not fail with `{expected}`: {found:#?}"
        );
    }
    owner.close().await?;
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn each_fixture_fails_the_check_with_its_own_line_shard_0() -> Result<(), Box<dyn Error>> {
    fixtures_fail_with_their_own_line(0).await
}

#[tokio::test]
async fn each_fixture_fails_the_check_with_its_own_line_shard_1() -> Result<(), Box<dyn Error>> {
    fixtures_fail_with_their_own_line(1).await
}

#[tokio::test]
async fn each_fixture_fails_the_check_with_its_own_line_shard_2() -> Result<(), Box<dyn Error>> {
    fixtures_fail_with_their_own_line(2).await
}

#[tokio::test]
async fn each_fixture_fails_the_check_with_its_own_line_shard_3() -> Result<(), Box<dyn Error>> {
    fixtures_fail_with_their_own_line(3).await
}

#[tokio::test]
async fn a_partition_enabled_and_forced_with_no_grant_passes() -> Result<(), Box<dyn Error>> {
    let db = TestDb::new().await?;
    let mut owner = db.connect(Role::Owner).await?;
    let mut tx = owner.begin().await?;
    tx.execute(sqlx::AssertSqlSafe(format!(
        "{DAYS} ALTER TABLE days_1 ENABLE ROW LEVEL SECURITY; ALTER TABLE days_1 FORCE ROW LEVEL SECURITY"
    )))
    .await?;
    let found = catalog::check(&mut tx).await?;
    tx.rollback().await?;
    owner.close().await?;
    assert!(found.is_empty(), "a well-made partition failed: {found:#?}");
    Ok(())
}

#[tokio::test]
async fn an_organization_table_with_a_nullable_workspace_id_passes() -> Result<(), Box<dyn Error>> {
    // The outbox shape: an organization table whose rows may name a workspace.
    let db = TestDb::new().await?;
    let mut owner = db.connect(Role::Owner).await?;
    let mut tx = owner.begin().await?;
    tx.execute(
        "CREATE TABLE notes (org_id uuid NOT NULL, id uuid NOT NULL, workspace_id uuid, \
         PRIMARY KEY (org_id, id)); SELECT tenancy_apply('notes', 'organization');",
    )
    .await?;
    let found = catalog::check(&mut tx).await?;
    tx.rollback().await?;
    owner.close().await?;
    assert!(
        found.is_empty(),
        "an organization table with a nullable workspace_id failed: {found:#?}"
    );
    Ok(())
}

#[tokio::test]
async fn well_paired_keys_and_tenant_unique_indexes_pass() -> Result<(), Box<dyn Error>> {
    let db = TestDb::new().await?;
    let mut owner = db.connect(Role::Owner).await?;
    let mut tx = owner.begin().await?;
    tx.execute(sqlx::AssertSqlSafe(format!(
        "{JOBS} CREATE UNIQUE INDEX fx_jobs_name ON fx_jobs (org_id, workspace_id, name) INCLUDE (id); \
         ALTER TABLE fx_jobs ADD FOREIGN KEY (org_id, workspace_id) REFERENCES workspaces (org_id, id); \
         CREATE TABLE fx_runs (org_id uuid NOT NULL, workspace_id uuid NOT NULL, id uuid NOT NULL, job uuid, \
         PRIMARY KEY (org_id, workspace_id, id)); SELECT tenancy_apply('fx_runs', 'workspace'); \
         ALTER TABLE fx_runs ADD FOREIGN KEY (workspace_id, org_id, job) REFERENCES fx_jobs (workspace_id, org_id, id)"
    )))
    .await?;
    let found = catalog::check(&mut tx).await?;
    tx.rollback().await?;
    owner.close().await?;
    assert!(found.is_empty(), "well-made keys failed: {found:#?}");
    Ok(())
}

#[tokio::test]
async fn the_helper_policy_remade_permissive_passes() -> Result<(), Box<dyn Error>> {
    // The restrictive fixture above differs from this one in `AS RESTRICTIVE` only.
    let db = TestDb::new().await?;
    let mut owner = db.connect(Role::Owner).await?;
    let mut tx = owner.begin().await?;
    tx.execute(
        "DROP POLICY tenancy ON workspaces; \
         CREATE POLICY tenancy ON workspaces AS PERMISSIVE TO krishiv_platform_app, krishiv_platform_xorg \
         USING (org_id = nullif(current_setting('krishiv.org_id', true), '')::uuid) \
         WITH CHECK (org_id = nullif(current_setting('krishiv.org_id', true), '')::uuid)",
    )
    .await?;
    let found = catalog::check(&mut tx).await?;
    tx.rollback().await?;
    owner.close().await?;
    assert!(
        found.is_empty(),
        "the helper's policy remade failed: {found:#?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_leakproof_function_fails_the_check() -> Result<(), Box<dyn Error>> {
    let db = TestDb::new().await?;
    // Only a superuser can mark a function leakproof, so the fixture is made on the admin connection.
    let mut admin = db.connect_admin().await?;
    let mut tx = admin.begin().await?;
    tx.execute("CREATE FUNCTION sieve(int) RETURNS bool LANGUAGE sql LEAKPROOF AS 'SELECT true'")
        .await?;
    let found = catalog::check(&mut tx).await?;
    tx.rollback().await?;
    admin.close().await?;
    assert!(
        found.iter().any(|line| line == "sieve(integer): leakproof"),
        "a leakproof function passed: {found:#?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_membership_of_one_of_the_five_fails_the_check() -> Result<(), Box<dyn Error>> {
    let db = TestDb::new().await?;
    // NOINHERIT does not stop SET ROLE to a granted role, so a grant between the five is the hole.
    let mut admin = db.connect_admin().await?;
    let mut tx = admin.begin().await?;
    tx.execute("GRANT krishiv_platform_xorg TO krishiv_platform_app")
        .await?;
    let found = catalog::check(&mut tx).await?;
    tx.rollback().await?;
    admin.close().await?;
    assert!(
        found
            .iter()
            .any(|line| line == "krishiv_platform_app in krishiv_platform_xorg: a role membership of one of the five"),
        "a membership between the roles passed: {found:#?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_role_that_bypasses_row_security_fails_the_check() -> Result<(), Box<dyn Error>> {
    // Fable review da670b741 finding 1. Inside a transaction that is rolled back, so no other session sees it; but
    // the row lock on the role would fail another test's bootstrap (`tuple concurrently updated`), so no other
    // database test runs meanwhile.
    let db = TestDb::altering_roles().await?;
    let mut admin = db.connect_admin().await?;
    let mut tx = admin.begin().await?;
    tx.execute("ALTER ROLE krishiv_platform_position BYPASSRLS CREATEDB")
        .await?;
    let found = catalog::check(&mut tx).await?;
    tx.rollback().await?;
    admin.close().await?;
    for line in [
        "krishiv_platform_position: bypasses row security",
        "krishiv_platform_position: may create databases",
    ] {
        assert!(found.iter().any(|l| l == line), "{line} passed: {found:#?}");
    }
    Ok(())
}

#[tokio::test]
async fn create_on_schema_public_fails_the_check() -> Result<(), Box<dyn Error>> {
    // Fable review da670b741 finding 2: a database upgraded from Postgres 14 keeps `CREATE` for `PUBLIC`.
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    let mut tx = admin.begin().await?;
    tx.execute("GRANT CREATE ON SCHEMA public TO PUBLIC")
        .await?;
    let found = catalog::check(&mut tx).await?;
    tx.rollback().await?;
    admin.close().await?;
    assert!(
        found
            .iter()
            .any(|l| l == "krishiv_platform_app: may create in schema public"),
        "CREATE on public passed: {found:#?}"
    );
    Ok(())
}
