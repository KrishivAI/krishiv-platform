// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The cross-organization role's two modes (XO1-2, Amendment A1). With no holder set it reads every
//! organization and writes nothing; with a holder set it reads and writes only that holder; its writes are
//! the named grants only.

use std::error::Error;

use sqlx::{Connection, Executor};
use uuid::Uuid;

use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;

type TestResult = Result<(), Box<dyn Error>>;

fn sqlstate<T>(r: Result<T, sqlx::Error>) -> Option<String> {
    match r {
        Err(sqlx::Error::Database(e)) => e.code().map(|c| c.into_owned()),
        _ => None,
    }
}

/// Two organizations with one workspace each, written by the application role inside each one's settings.
async fn two_orgs() -> Result<(TestDb, (Uuid, Uuid), (Uuid, Uuid)), Box<dyn Error>> {
    let db = TestDb::new().await?;
    let a = (Uuid::new_v4(), Uuid::new_v4());
    let b = (Uuid::new_v4(), Uuid::new_v4());
    for ((org, ws), label) in [(a, "xa"), (b, "xb")] {
        let mut tx = db.store.organization(org).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, $2, $2)")
            .bind(org)
            .bind(label)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
            .bind(label)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, $3, $3, $3, 'local')",
        )
        .bind(org)
        .bind(ws)
        .bind(label)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
    }
    Ok((db, a, b))
}

async fn count(tx: &mut sqlx::PgConnection, sql: &'static str) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(sql).fetch_one(tx).await
}

async fn hold(tx: &mut sqlx::PgConnection, org: Option<Uuid>, ws: Option<Uuid>) -> TestResult {
    sqlx::query(
        "SELECT set_config('krishiv.org_id', $1, true), set_config('krishiv.workspace_id', $2, true)",
    )
    .bind(org.map(|o| o.to_string()).unwrap_or_default())
    .bind(ws.map(|w| w.to_string()).unwrap_or_default())
    .execute(tx)
    .await?;
    Ok(())
}

#[tokio::test]
async fn with_no_holder_the_role_reads_every_organization_and_writes_nothing() -> TestResult {
    let (db, a, _) = two_orgs().await?;
    let mut tx = db.store.cross_organization().await?;
    assert_eq!(
        count(&mut tx, "SELECT count(*) FROM organizations").await?,
        2
    );
    assert_eq!(count(&mut tx, "SELECT count(*) FROM workspaces").await?, 2);
    // Its grants allow these; the `tenancy` policy has no holder to match, so they change no row.
    let updated = sqlx::query("UPDATE workspaces SET state = 'active'")
        .execute(&mut *tx)
        .await?;
    assert_eq!(
        updated.rows_affected(),
        0,
        "an update with no holder changed rows"
    );
    let deleted = sqlx::query("DELETE FROM workspaces")
        .execute(&mut *tx)
        .await?;
    assert_eq!(
        deleted.rows_affected(),
        0,
        "a delete with no holder removed rows"
    );
    // `FOR UPDATE` applies the update policies' `USING`: with no holder it locks nothing.
    let locked = count(
        &mut tx,
        "SELECT count(*) FROM (SELECT id FROM workspaces FOR UPDATE SKIP LOCKED) l",
    )
    .await?;
    assert_eq!(locked, 0, "FOR UPDATE with no holder took rows");
    tx.rollback().await?;
    // Inserts are refused by the grant (no `INSERT` at all) or the policy (none with a holder missing).
    for sql in [
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, gen_random_uuid(), 'n', 'n', 'xa', 'local')",
        "INSERT INTO organizations (id, name, name_key) VALUES ($1, 'n', 'n')",
    ] {
        let mut tx = db.store.cross_organization().await?;
        let refused = sqlx::query(sql).bind(a.0).execute(&mut *tx).await;
        assert_eq!(
            sqlstate(refused).as_deref(),
            Some("42501"),
            "{sql} was accepted"
        );
        tx.rollback().await?;
    }
    // No grant on `organizations`' columns but `SELECT`.
    let mut tx = db.store.cross_organization().await?;
    let refused = sqlx::query("UPDATE organizations SET name = 'x'")
        .execute(&mut *tx)
        .await;
    assert_eq!(sqlstate(refused).as_deref(), Some("42501"));
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn with_a_holder_set_the_role_reads_and_writes_only_that_holder() -> TestResult {
    let (db, a, b) = two_orgs().await?;
    let mut tx = db.store.cross_organization().await?;
    hold(&mut tx, Some(a.0), None).await?;
    assert_eq!(count(&mut tx, "SELECT count(*) FROM workspaces").await?, 1);
    assert_eq!(
        count(&mut tx, "SELECT count(*) FROM organizations").await?,
        1
    );
    let locked = count(
        &mut tx,
        "SELECT count(*) FROM (SELECT id FROM workspaces FOR UPDATE SKIP LOCKED) l",
    )
    .await?;
    assert_eq!(locked, 1);
    // A statement with no `WHERE` touches the holder's rows only.
    let updated = sqlx::query("UPDATE workspaces SET state = 'active'")
        .execute(&mut *tx)
        .await?;
    assert_eq!(updated.rows_affected(), 1);
    let deleted = sqlx::query("DELETE FROM workspaces")
        .execute(&mut *tx)
        .await?;
    assert_eq!(deleted.rows_affected(), 1);
    // Cleared in the same transaction, the read is across organizations again: B's workspace is still there.
    hold(&mut tx, None, None).await?;
    let left: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM workspaces")
        .fetch_all(&mut *tx)
        .await?;
    assert_eq!(left, [b.1]);
    tx.rollback().await?;
    // Under a holder its column grants still bound it: `org_id` is not one of them.
    let mut tx = db.store.cross_organization().await?;
    hold(&mut tx, Some(a.0), None).await?;
    let refused = sqlx::query("UPDATE workspaces SET org_id = $1")
        .bind(b.0)
        .execute(&mut *tx)
        .await;
    assert_eq!(
        sqlstate(refused).as_deref(),
        Some("42501"),
        "the role moved a row to another organization"
    );
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn a_workspace_table_gets_delete_by_default_and_the_helper_arguments_narrow_it() -> TestResult
{
    let (db, a, b) = two_orgs().await?;
    let mut owner = db.connect(Role::Owner).await?;
    owner
        .execute(
            "CREATE TABLE notes (org_id uuid NOT NULL, workspace_id uuid NOT NULL, id uuid NOT NULL, body text, \
             PRIMARY KEY (org_id, workspace_id, id)); SELECT tenancy_apply('notes', 'workspace'); \
             CREATE TABLE marks (org_id uuid NOT NULL, workspace_id uuid NOT NULL, id uuid NOT NULL, \
             day date NOT NULL, body text, PRIMARY KEY (org_id, workspace_id, id)); \
             SELECT tenancy_apply('marks', 'workspace', xorg_select => ARRAY['org_id', 'workspace_id', 'day'], \
                                  xorg_writes => ARRAY[]::text[]); \
             CREATE TABLE recs (org_id uuid NOT NULL, workspace_id uuid NOT NULL, id uuid NOT NULL, \
             day date NOT NULL, body text, PRIMARY KEY (org_id, workspace_id, id)); \
             SELECT tenancy_apply('recs', 'workspace', xorg_select => ARRAY['org_id', 'workspace_id', 'day']);",
        )
        .await?;
    for (bad, why) in [
        ("ARRAY['TRUNCATE']", "a command off the list"),
        ("ARRAY['DELETE', 'DELETE']", "a command twice"),
    ] {
        let mut tx = owner.begin().await?;
        let sql = format!(
            "CREATE TABLE bad (org_id uuid NOT NULL, id uuid NOT NULL, PRIMARY KEY (org_id, id)); \
             SELECT tenancy_apply('bad', 'organization', xorg_writes => {bad})"
        );
        let refused = tx.execute(sqlx::AssertSqlSafe(sql)).await;
        assert!(refused.is_err(), "tenancy_apply took {why}");
        tx.rollback().await?;
    }
    owner.close().await?;
    for ((org, ws), body) in [(a, "a"), (b, "b")] {
        let mut tx = db.store.workspace(org, ws).await?;
        for sql in [
            "INSERT INTO marks (org_id, workspace_id, id, day, body) \
             VALUES ($1, $2, gen_random_uuid(), current_date, $3)",
            "INSERT INTO recs (org_id, workspace_id, id, day, body) \
             VALUES ($1, $2, gen_random_uuid(), current_date - 10, $3), \
                    ($1, $2, gen_random_uuid(), current_date, $3)",
        ] {
            sqlx::query(sql)
                .bind(org)
                .bind(ws)
                .bind(body)
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query("INSERT INTO notes (org_id, workspace_id, id, body) VALUES ($1, $2, gen_random_uuid(), $3)")
            .bind(org)
            .bind(ws)
            .bind(body)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
    }
    // The purge's delete: a workspace table's default grant, bounded by the holder.
    let mut tx = db.store.cross_organization().await?;
    hold(&mut tx, Some(a.0), Some(a.1)).await?;
    let deleted = sqlx::query("DELETE FROM notes").execute(&mut *tx).await?;
    assert_eq!(deleted.rows_affected(), 1);
    hold(&mut tx, None, None).await?;
    assert_eq!(count(&mut tx, "SELECT count(*) FROM notes").await?, 1);
    tx.rollback().await?;
    // `xorg_writes => {}` gives no delete; `xorg_select` columns only.
    let mut tx = db.store.cross_organization().await?;
    hold(&mut tx, Some(a.0), Some(a.1)).await?;
    let refused = sqlx::query("DELETE FROM marks").execute(&mut *tx).await;
    assert_eq!(sqlstate(refused).as_deref(), Some("42501"));
    tx.rollback().await?;
    let mut tx = db.store.cross_organization().await?;
    assert_eq!(
        count(
            &mut tx,
            "SELECT count(*) FROM (SELECT org_id, workspace_id, day FROM marks) m"
        )
        .await?,
        2
    );
    let refused = sqlx::query("SELECT body FROM marks")
        .execute(&mut *tx)
        .await;
    assert_eq!(
        sqlstate(refused).as_deref(),
        Some("42501"),
        "the role read a column off its list"
    );
    tx.rollback().await?;
    // The records shape (`tenancy.md` section 5 "Who deletes rows" (a)): listed columns plus the default
    // `DELETE`, with a `WHERE` on a listed column, removes the holder's old rows only.
    let mut tx = db.store.cross_organization().await?;
    hold(&mut tx, Some(a.0), Some(a.1)).await?;
    let deleted = sqlx::query("DELETE FROM recs WHERE day < current_date - 1")
        .execute(&mut *tx)
        .await?;
    assert_eq!(deleted.rows_affected(), 1);
    hold(&mut tx, None, None).await?;
    assert_eq!(
        count(&mut tx, "SELECT count(*) FROM (SELECT day FROM recs) r").await?,
        3
    );
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn with_every_write_granted_the_policy_still_bounds_the_role_to_its_holder() -> TestResult {
    // The grants allow all three writes here, so each refusal below is the `tenancy` policy's `WITH CHECK`
    // (`tenancy.md` section 6: an insert with the setting missing is `42501`, an error, not zero rows).
    let (db, a, b) = two_orgs().await?;
    let mut owner = db.connect(Role::Owner).await?;
    owner
        .execute(
            "CREATE TABLE ledger (org_id uuid NOT NULL, id uuid NOT NULL, body text, PRIMARY KEY (org_id, id)); \
             SELECT tenancy_apply('ledger', 'organization', xorg_writes => ARRAY['INSERT', 'UPDATE', 'DELETE']);",
        )
        .await?;
    owner.close().await?;
    let insert = "INSERT INTO ledger (org_id, id, body) VALUES ($1, gen_random_uuid(), 'x')";
    for (holder, row, why) in [
        (None, a.0, "an insert with no holder"),
        (Some(a.0), b.0, "an insert of B's row under A"),
    ] {
        let mut tx = db.store.cross_organization().await?;
        hold(&mut tx, holder, None).await?;
        let refused = sqlx::query(insert).bind(row).execute(&mut *tx).await;
        assert_eq!(
            sqlstate(refused).as_deref(),
            Some("42501"),
            "{why} was accepted"
        );
        tx.rollback().await?;
    }
    let mut tx = db.store.cross_organization().await?;
    hold(&mut tx, Some(a.0), None).await?;
    sqlx::query(insert).bind(a.0).execute(&mut *tx).await?;
    let refused = sqlx::query("UPDATE ledger SET org_id = $1")
        .bind(b.0)
        .execute(&mut *tx)
        .await;
    assert_eq!(
        sqlstate(refused).as_deref(),
        Some("42501"),
        "the role moved its holder's row to another organization"
    );
    tx.rollback().await?;
    Ok(())
}
