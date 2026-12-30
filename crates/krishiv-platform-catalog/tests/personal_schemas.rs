// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Personal schemas on a real Postgres (`catalog.md` section 4.2): the member step and the backfill.

use std::error::Error;
use std::time::Duration;

use krishiv_platform_api::member_step::MemberStep;
use krishiv_platform_catalog::personal::{Backfill, PersonalSchemas};
use krishiv_platform_testkit::TestDb;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// A workspace with no member yet; its `users` catalog is made by [`Ws::users_catalog`].
struct Ws {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
}

/// A schema of the `users` catalog with its owner, its person and the live `files` volumes in it.
type Schema = (String, Uuid, Option<Uuid>, i64);

impl Ws {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let (org, ws) = (Uuid::new_v4(), Uuid::new_v4());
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
        Ok(Self { db, org, ws })
    }

    async fn users_catalog(&self) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, role, owner_id, created_by) \
             VALUES ($1, $2, gen_random_uuid(), 'users', 'users', 'managed', 'users', $1, $1)",
        )
        .bind(self.org)
        .bind(self.ws)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn principal(&self, kind: &str, name: &str, email: &str) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::new_v4();
        let email = (!email.is_empty()).then_some(email);
        let mut tx = self.db.store.organization(self.org).await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key, state) \
             VALUES ($1, $2, $3, $4, $2::text, $5, lower($5), 'active')",
        )
        .bind(self.org)
        .bind(id)
        .bind(kind)
        .bind(name)
        .bind(email)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    async fn member(&self, principal: Uuid) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $3)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(principal)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn joined(&self, principal: Uuid) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        PersonalSchemas
            .joined(&mut tx, self.org, self.ws, principal)
            .await
            .map_err(|e| format!("{e:?}"))?;
        tx.commit().await?;
        Ok(())
    }

    /// Returns once a session waits on a lock that the session `holder` has.
    async fn blocked_by(&self, holder: i32) -> TestResult {
        let mut admin = self.db.connect_admin().await?;
        for _ in 0..400 {
            let waiting: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE $1 = ANY (pg_blocking_pids(pid)))",
            )
            .bind(holder)
            .fetch_one(&mut admin)
            .await?;
            if waiting {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        Err("nothing waited on the holder's lock".into())
    }

    async fn run(&self, sql: &'static str, id: Uuid) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(sql).bind(id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    /// The live schemas by name.
    async fn schemas(&self) -> Result<Vec<Schema>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let found = sqlx::query_as(
            "SELECT s.name, s.owner_id, s.personal_of, (SELECT count(*) FROM objects o \
                 JOIN volumes v ON v.object_id = o.id AND v.versions \
                 WHERE o.schema_id = s.id AND o.name_key = 'files' AND o.deleted_at IS NULL) \
             FROM schemas s WHERE s.deleted_at IS NULL ORDER BY s.name",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(found)
    }

    async fn backfill(&self) -> Result<usize, Box<dyn Error>> {
        let filled = Backfill::new(self.db.store.clone()).pass().await?;
        assert!(filled.failed.is_empty(), "{:?}", filled.failed);
        Ok(filled.made)
    }
}

fn schema(name: &str, person: Uuid) -> Schema {
    (name.to_owned(), person, Some(person), 1)
}

#[tokio::test]
async fn a_person_added_gets_their_schema_with_files_once() -> TestResult {
    let w = Ws::new().await?;
    w.users_catalog().await?;
    let asha = w
        .principal("person", "Asha", "Asha.Rao@example.com")
        .await?;
    w.member(asha).await?;
    w.joined(asha).await?;
    w.joined(asha).await?;
    assert_eq!(w.schemas().await?, vec![schema("asha_rao", asha)]);
    assert_eq!(w.backfill().await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_taken_name_takes_the_next_suffix() -> TestResult {
    let w = Ws::new().await?;
    w.users_catalog().await?;
    let first = w.principal("person", "A", "asha@one.example").await?;
    let second = w.principal("person", "A", "asha@two.example").await?;
    let third = w.principal("person", "A", "asha@three.example").await?;
    let me = w.principal("person", "A", "me@example.com").await?;
    w.joined(first).await?;
    w.joined(second).await?;
    // A trashed schema still holds its name.
    w.run(
        "UPDATE schemas SET deleted_at = now(), purge_after = now() WHERE personal_of = $1",
        second,
    )
    .await?;
    w.joined(third).await?;
    w.joined(me).await?;
    assert_eq!(
        w.schemas().await?,
        vec![
            schema("asha", first),
            schema("asha_3", third),
            schema("me_2", me)
        ]
    );
    Ok(())
}

#[tokio::test]
async fn only_an_active_or_pending_person_gets_one() -> TestResult {
    let w = Ws::new().await?;
    w.users_catalog().await?;
    let service = w.principal("service", "loader", "").await?;
    let team = w.principal("team", "analysts", "").await?;
    let gone = w.principal("person", "Gone", "gone@example.com").await?;
    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query("UPDATE principals SET state = 'deactivated' WHERE id = $1")
        .bind(gone)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    for principal in [service, team, gone, Uuid::new_v4()] {
        w.joined(principal).await?;
    }
    assert_eq!(w.schemas().await?, Vec::<Schema>::new());
    Ok(())
}

#[tokio::test]
async fn a_deactivation_under_way_is_waited_for() -> TestResult {
    let w = Ws::new().await?;
    w.users_catalog().await?;
    let asha = w.principal("person", "Asha", "asha@example.com").await?;
    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query("UPDATE principals SET state = 'deactivated' WHERE id = $1")
        .bind(asha)
        .execute(&mut *tx)
        .await?;
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *tx)
        .await?;
    let joining = w.joined(asha);
    tokio::pin!(joining);
    tokio::select! {
        _ = &mut joining => return Err("the member step did not wait for the deactivation".into()),
        blocked = w.blocked_by(holder) => blocked?,
    }
    tx.commit().await?;
    joining.await?;
    assert_eq!(w.schemas().await?, Vec::<Schema>::new());
    Ok(())
}

#[tokio::test]
async fn the_backfill_makes_what_is_missing_once_the_users_catalog_exists() -> TestResult {
    let w = Ws::new().await?;
    let asha = w.principal("person", "Asha", "asha@example.com").await?;
    let ravi = w
        .principal("person", "Ravi", "ravi.kumar@example.com")
        .await?;
    let team = w.principal("team", "analysts", "").await?;
    w.member(asha).await?;
    w.member(team).await?;
    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query("INSERT INTO team_members (org_id, team_id, principal_id) VALUES ($1, $2, $3)")
        .bind(w.org)
        .bind(team)
        .bind(ravi)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    // No `users` catalog yet: nothing, from the step or the pass.
    w.joined(asha).await?;
    assert_eq!(w.backfill().await?, 0);
    w.users_catalog().await?;
    assert_eq!(w.backfill().await?, 2);
    assert_eq!(
        w.schemas().await?,
        vec![schema("asha", asha), schema("ravi_kumar", ravi)]
    );
    assert_eq!(w.backfill().await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_dropped_schema_or_volume_is_not_made_again() -> TestResult {
    let w = Ws::new().await?;
    w.users_catalog().await?;
    let asha = w.principal("person", "Asha", "asha@example.com").await?;
    let ravi = w.principal("person", "Ravi", "ravi@example.com").await?;
    w.member(asha).await?;
    w.member(ravi).await?;
    assert_eq!(w.backfill().await?, 2);
    w.run(
        "UPDATE schemas SET deleted_at = now(), purge_after = now() WHERE personal_of = $1",
        asha,
    )
    .await?;
    w.run(
        "UPDATE objects SET deleted_at = now(), purge_after = now() WHERE owner_id = $1",
        ravi,
    )
    .await?;
    assert_eq!(w.backfill().await?, 0);
    assert_eq!(
        w.schemas().await?,
        vec![("ravi".to_owned(), ravi, Some(ravi), 0)]
    );
    Ok(())
}

#[tokio::test]
async fn a_member_removed_while_the_backfill_runs_gets_nothing() -> TestResult {
    let w = Ws::new().await?;
    w.users_catalog().await?;
    let asha = w.principal("person", "Asha", "asha@example.com").await?;
    w.member(asha).await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query("DELETE FROM workspace_members WHERE principal_id = $1")
        .bind(asha)
        .execute(&mut *tx)
        .await?;
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *tx)
        .await?;
    // The pass still lists them, and waits for the removal before it keeps what it made.
    let filling = w.backfill();
    tokio::pin!(filling);
    tokio::select! {
        _ = &mut filling => return Err("the backfill did not wait for the removal".into()),
        blocked = w.blocked_by(holder) => blocked?,
    }
    tx.commit().await?;
    assert_eq!(filling.await?, 0);
    assert_eq!(w.schemas().await?, Vec::<Schema>::new());
    Ok(())
}
