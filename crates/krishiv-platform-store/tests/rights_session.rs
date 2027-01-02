// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The mark in a session's id ([`rights_session`]) follows its principal's rights in the workspace: the same while
//! they do not change, another one after each change that can take a right away.

use std::error::Error;

use krishiv_platform_store::rights_session;
use krishiv_platform_testkit::TestDb;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// A workspace with one principal, in one team.
struct World {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    principal: Uuid,
    team: Uuid,
}

impl World {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let [org, ws, principal, team] = [(); 4].map(|()| Uuid::new_v4());
        let label = format!("l{}", org.simple());
        let mut tx = db.store.organization(org).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
            .bind(&label)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, 'a', 'a', $3, 'local')",
        )
        .bind(org)
        .bind(ws)
        .bind(&label)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES \
             ($1, $2, 'service', 's', 's'), ($1, $3, 'team', 't', 't')",
        )
        .bind(org)
        .bind(principal)
        .bind(team)
        .execute(&mut *tx)
        .await?;
        sqlx::query("INSERT INTO team_members (org_id, team_id, principal_id) VALUES ($1, $2, $3)")
            .bind(org)
            .bind(team)
            .bind(principal)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(Self {
            db,
            org,
            ws,
            principal,
            team,
        })
    }

    async fn mark(&self) -> Result<String, Box<dyn Error>> {
        let id = rights_session::new(&self.db.store, self.org, self.ws, self.principal).await?;
        Ok(rights_session::mark(id).ok_or("an id without a mark")?)
    }

    /// Runs `sql` with the organization as `$1` and `id` as `$2`.
    async fn change(&self, sql: &'static str, id: Uuid) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let done = sqlx::query(sql)
            .bind(self.org)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        assert_eq!(done.rows_affected(), 1, "{sql}");
        tx.commit().await?;
        Ok(())
    }

    /// A grant to `grantee` that ends in `seconds`.
    async fn ending_grant(&self, grantee: Uuid, seconds: f64) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, granted_by, \
             expires_at) VALUES ($1, $2, $3, 'table', $3::text, 'READ', '', $4, $4, now() + $5 * interval '1 second')",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(Uuid::new_v4())
        .bind(grantee)
        .bind(seconds)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

#[tokio::test]
async fn the_mark_stays_until_the_rights_change() -> TestResult {
    let w = World::new().await?;
    let mut seen = vec![w.mark().await?];
    assert_eq!(w.mark().await?, seen[0], "nothing changed");

    let changes = [
        (
            "INSERT INTO workspace_permission_versions (org_id, workspace_id, version) VALUES ($1, $2, 1)",
            w.ws,
        ),
        (
            "UPDATE workspace_permission_versions SET version = version + 1 WHERE org_id = $1 AND workspace_id = $2",
            w.ws,
        ),
        (
            "UPDATE principals SET event_seq = event_seq + 1 WHERE org_id = $1 AND id = $2",
            w.principal,
        ),
        (
            "UPDATE principals SET version = version + 1 WHERE org_id = $1 AND id = $2",
            w.principal,
        ),
    ];
    for (sql, id) in changes {
        w.change(sql, id).await?;
        let mark = w.mark().await?;
        assert!(!seen.contains(&mark), "{sql}");
        assert_eq!(w.mark().await?, mark);
        seen.push(mark);
    }
    // Another principal's change is not this one's.
    w.change(
        "UPDATE principals SET version = version + 1 WHERE org_id = $1 AND id = $2",
        w.team,
    )
    .await?;
    assert_eq!(Some(&w.mark().await?), seen.last());
    Ok(())
}

/// The end of a grant raises no version until a loop removes the row, and the mark does not wait for that.
#[tokio::test]
async fn a_grant_that_ends_changes_the_mark_at_its_end() -> TestResult {
    let w = World::new().await?;
    for grantee in [w.principal, w.team] {
        w.ending_grant(grantee, 3600.0).await?;
        let none_ended = w.mark().await?;
        w.ending_grant(grantee, 3.0).await?;
        let both = w.mark().await?;
        assert_ne!(both, none_ended);
        tokio::time::sleep(std::time::Duration::from_millis(3200)).await;
        assert_eq!(w.mark().await?, none_ended, "one of the two is left");
    }
    Ok(())
}

/// A loop's transaction reads the rows of every organization; the mark is the workspace's own all the same.
#[tokio::test]
async fn a_loops_transaction_makes_the_same_mark() -> TestResult {
    let w = World::new().await?;
    w.ending_grant(w.principal, 3600.0).await?;
    let mut tx = w.db.store.cross_organization().await?;
    let id = rights_session::new_in(&mut tx, w.org, w.ws, w.principal).await?;
    tx.rollback().await?;
    assert_eq!(rights_session::mark(id), Some(w.mark().await?));
    Ok(())
}
