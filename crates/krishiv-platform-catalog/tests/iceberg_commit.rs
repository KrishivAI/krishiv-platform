// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Steps 7 and 8 of the commit path on a real Postgres: the swap transaction, what it writes, and the
//! record of a refusal.

use std::error::Error;
use std::time::{Duration, Instant};

use krishiv_platform_catalog::iceberg::cap::Sent;
use krishiv_platform_catalog::iceberg::commit::admission::{AdmissionFlags, AdmissionRefusal};
use krishiv_platform_catalog::iceberg::commit::hooks::HookRefusal;
use krishiv_platform_catalog::iceberg::commit::swap::{
    self, Commit, Recheck, Refused, TableSwap, TxFuture,
};
use krishiv_platform_catalog::iceberg::error::IcebergError;
use krishiv_platform_testkit::TestDb;
use sqlx::PgConnection;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// What identity and tracking answer inside the transaction.
#[derive(Default)]
struct Answers {
    flags: AdmissionFlags,
    /// Frozen personal schemas: `schema_frozen` when the swap asks about one of them.
    frozen: Vec<Uuid>,
    lease: Option<i64>,
    /// Keep the transaction busy (no statement, and no gap between two, near its own timeout) for this many sleeps
    /// of 1.9 s.
    sleeps: usize,
}

impl Recheck for Answers {
    fn flags<'a>(
        &'a self,
        conn: &'a mut PgConnection,
        schemas: &'a [Uuid],
    ) -> TxFuture<'a, AdmissionFlags> {
        Box::pin(async move {
            for _ in 0..self.sleeps {
                sqlx::query("SELECT pg_sleep(1.9)")
                    .execute(&mut *conn)
                    .await?;
            }
            let mut flags = self.flags;
            flags.schema_frozen |= schemas.iter().any(|s| self.frozen.contains(s));
            Ok(flags)
        })
    }

    fn tracking_lease<'a>(&'a self, _: &'a mut PgConnection, epoch: i64) -> TxFuture<'a, bool> {
        Box::pin(async move { Ok(self.lease == Some(epoch)) })
    }
}

/// One workspace with one schema.
struct Ws {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    schema: Uuid,
}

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
             VALUES ($1, $2, 'w', 'w', $3, 'local', 'active')",
        )
        .bind(org)
        .bind(ws)
        .bind(ws.to_string())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut tx = db.store.workspace(org, ws).await?;
        let schema: Uuid = sqlx::query_scalar(
            "WITH c AS (INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, role, owner_id, \
             created_by) VALUES ($1, $2, gen_random_uuid(), 'w', 'w', 'managed', 'workspace', $2, $2) RETURNING id) \
             SELECT id FROM c",
        )
        .bind(org)
        .bind(ws)
        .fetch_one(&mut *tx)
        .await?;
        let schema: Uuid = sqlx::query_scalar(
            "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
             VALUES ($1, $2, gen_random_uuid(), $3, 's', 's', $2, $2) RETURNING id",
        )
        .bind(org)
        .bind(ws)
        .bind(schema)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Self {
            db,
            org,
            ws,
            schema,
        })
    }

    /// A table at metadata file `m0` (version 1), or a staged one with no file.
    async fn table(&self, name: &str, staged: bool) -> Result<Uuid, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
             created_by, state, expires_at) VALUES ($1, $2, gen_random_uuid(), $3, 'table', 'relation', $4, $4, \
             $2, $2, CASE WHEN $5 THEN 'staged' ELSE 'live' END, \
             CASE WHEN $5 THEN now() + interval '1 day' END) RETURNING id",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(self.schema)
        .bind(name)
        .bind(staged)
        .fetch_one(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO tables (org_id, workspace_id, object_id, format, location, metadata_location, \
             metadata_version, managed, created_by) VALUES ($1, $2, $3, 'iceberg', 's3://b/t', \
             CASE WHEN NOT $4 THEN 'm0' END, CASE WHEN NOT $4 THEN 1 END, true, $2)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(id)
        .bind(staged)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    fn swap(&self, table: Uuid, to: &str) -> TableSwap {
        TableSwap {
            table_id: table,
            schema_id: self.schema,
            full_name: "c.s.t".to_owned(),
            staged: false,
            base: Some("m0".to_owned()),
            metadata_location: to.to_owned(),
            snapshot_id: Some(7),
            added_bytes: 100,
            write_id: None,
            last: false,
            tracking_epoch: None,
            stats: None,
        }
    }

    fn commit(&self, tables: Vec<TableSwap>) -> Commit {
        Commit {
            org_id: self.org,
            workspace_id: self.ws,
            principal: self.ws,
            token: None,
            sent: Sent::default(),
            actor: r#"{"type":"test"}"#.to_owned(),
            compute_member: None,
            support_id: "sup".to_owned(),
            write_started: Instant::now(),
            tables,
        }
    }

    async fn run(&self, recheck: &Answers, commit: &Commit) -> Result<(), Refused> {
        swap::swap(&self.db.store, recheck, commit).await
    }

    async fn exec(&self, sql: &'static str, id: Uuid) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(sql).bind(id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    /// The table's metadata file and version.
    async fn pointer(&self, table: Uuid) -> Result<(Option<String>, Option<i64>), Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        Ok(sqlx::query_as(
            "SELECT metadata_location, metadata_version FROM tables WHERE object_id = $1",
        )
        .bind(table)
        .fetch_one(&mut *tx)
        .await?)
    }

    /// `(commit_log rows, outbox events, schema_bytes, delta bytes)`.
    async fn written(&self) -> Result<(i64, i64, i64, i64), Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        Ok(sqlx::query_as(
            "SELECT (SELECT count(*) FROM commit_log), \
                    (SELECT count(*) FROM outbox WHERE type = 'table.committed' AND subject_type = 'table'), \
                    (SELECT schema_bytes FROM schemas WHERE id = $1), \
                    (SELECT coalesce(sum(bytes), 0)::bigint FROM schema_byte_deltas WHERE schema_id = $1)",
        )
        .bind(self.schema)
        .fetch_one(&mut *tx)
        .await?)
    }

    /// The refused metadata files with their reasons, in file order.
    async fn refused(&self) -> Result<Vec<(String, String)>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        Ok(sqlx::query_as(
            "SELECT metadata_location, reason FROM refused_commits ORDER BY metadata_location",
        )
        .fetch_all(&mut *tx)
        .await?)
    }

    /// Refuses the commit `m1` of a fresh table and checks nothing but the refusal was written.
    async fn refuses(
        &self,
        recheck: &Answers,
        commit: &Commit,
        reason: &str,
    ) -> Result<IcebergError, Box<dyn Error>> {
        let before = self.written().await?;
        let refused = self
            .run(recheck, commit)
            .await
            .err()
            .ok_or("the commit was accepted")?;
        assert!(refused.unrecorded.is_none());
        assert_eq!(self.written().await?, before);
        let rows = self.refused().await?;
        assert!(
            rows.contains(&(
                commit
                    .tables
                    .first()
                    .ok_or("no table")?
                    .metadata_location
                    .clone(),
                reason.to_owned()
            )),
            "{rows:?}"
        );
        Ok(refused.error)
    }
}

#[tokio::test]
async fn a_commit_swaps_the_pointer_and_writes_its_log_event_and_bytes() -> TestResult {
    let w = Ws::new().await?;
    let t = w.table("t", false).await?;
    let write = Uuid::new_v4();
    let mut s = w.swap(t, "m1");
    s.write_id = Some(write);
    s.last = true;
    w.run(&Answers::default(), &w.commit(vec![s]))
        .await
        .map_err(|r| r.error)?;
    assert_eq!(w.pointer(t).await?, (Some("m1".to_owned()), Some(2)));
    assert_eq!(w.written().await?, (1, 1, 100, 100));
    assert!(w.refused().await?.is_empty());
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let row: (i64, Option<Uuid>, bool, String, Option<i64>, Option<String>) = sqlx::query_as(
        "SELECT seq, write_id, final, metadata_location, snapshot_id, support_id FROM commit_log WHERE table_id = $1",
    )
    .bind(t)
    .fetch_one(&mut *tx)
    .await?;
    assert_eq!(
        row,
        (
            2,
            Some(write),
            true,
            "m1".to_owned(),
            Some(7),
            Some("sup".to_owned())
        )
    );
    let event: (i64, String) =
        sqlx::query_as("SELECT seq, data ->> 'snapshot_id' FROM outbox WHERE subject_id = $1")
            .bind(t)
            .fetch_one(&mut *tx)
            .await?;
    assert_eq!(event, (2, "7".to_owned()));
    let record: (String, String, String, String) = sqlx::query_as(
        "SELECT action, object_name, details ->> 'snapshot_id', support_id FROM audit_records WHERE object_id = $1",
    )
    .bind(t.to_string())
    .fetch_one(&mut *tx)
    .await?;
    assert_eq!(
        record,
        (
            "table.commit".into(),
            "c.s.t".into(),
            "7".into(),
            "sup".into()
        )
    );
    let stored: i64 = sqlx::query_scalar("SELECT stored_bytes FROM tables WHERE object_id = $1")
        .bind(t)
        .fetch_one(&mut *tx)
        .await?;
    assert_eq!(stored, 100);
    Ok(())
}

#[tokio::test]
async fn two_commits_to_one_table_give_one_success_and_one_conflict() -> TestResult {
    let w = Ws::new().await?;
    let t = w.table("t", false).await?;
    let answers = Answers::default();
    let (a, b) = (
        w.commit(vec![w.swap(t, "ma")]),
        w.commit(vec![w.swap(t, "mb")]),
    );
    let (a, b) = tokio::join!(w.run(&answers, &a), w.run(&answers, &b));
    let (won, lost) = match (a, b) {
        (Ok(()), Err(lost)) => ("ma", lost),
        (Err(lost), Ok(())) => ("mb", lost),
        other => return Err(format!("{other:?}").into()),
    };
    assert_eq!(lost.error.status(), 409);
    assert_eq!(lost.error.kind(), "CommitFailedException");
    assert_eq!(w.pointer(t).await?, (Some(won.to_owned()), Some(2)));
    assert_eq!(w.written().await?, (1, 1, 100, 100));
    let loser = if won == "ma" { "mb" } else { "ma" };
    assert_eq!(
        w.refused().await?,
        [(loser.to_owned(), "CommitFailedException".to_owned())]
    );
    Ok(())
}

#[tokio::test]
async fn commits_to_tables_of_one_schema_never_deadlock() -> TestResult {
    let w = Ws::new().await?;
    let (t, u) = (w.table("t", false).await?, w.table("u", false).await?);
    let answers = Answers::default();
    for round in 0..8 {
        let (base, to) = (format!("m{round}"), format!("m{}", round + 1));
        let one = |t: Uuid| {
            let mut s = w.swap(t, &to);
            s.base = Some(base.clone());
            w.commit(vec![s])
        };
        let (a, b) = (one(t), one(u));
        let (a, b) = tokio::join!(w.run(&answers, &a), w.run(&answers, &b));
        a.map_err(|r| r.error)?;
        b.map_err(|r| r.error)?;
    }
    assert_eq!(w.written().await?, (16, 16, 1600, 1600));
    Ok(())
}

#[tokio::test]
async fn a_commit_of_several_tables_is_all_or_nothing() -> TestResult {
    let w = Ws::new().await?;
    let (t, u) = (w.table("t", false).await?, w.table("u", false).await?);
    let answers = Answers::default();
    let mut stale = w.swap(u, "m1u");
    stale.base = Some("other".to_owned());
    let commit = w.commit(vec![stale, w.swap(t, "m1t")]);
    w.refuses(&answers, &commit, "CommitFailedException")
        .await?;
    assert_eq!(w.pointer(t).await?.1, Some(1));
    assert_eq!(w.refused().await?.len(), 2, "both files are orphans");

    let commit = w.commit(vec![w.swap(u, "m2u"), w.swap(t, "m2t")]);
    w.run(&answers, &commit).await.map_err(|r| r.error)?;
    assert_eq!(w.written().await?, (2, 2, 200, 200));

    let twice = w.commit(vec![w.swap(t, "m3"), w.swap(t, "m3")]);
    let e = w.refuses(&answers, &twice, "BadRequestException").await?;
    assert_eq!(e.status(), 400);
    Ok(())
}

#[tokio::test]
async fn a_staged_table_goes_live_with_its_first_commit_once() -> TestResult {
    let w = Ws::new().await?;
    let t = w.table("t", true).await?;
    let mut s = w.swap(t, "m1");
    s.staged = true;
    s.base = None;
    let commit = w.commit(vec![s.clone()]);
    w.run(&Answers::default(), &commit)
        .await
        .map_err(|r| r.error)?;
    assert_eq!(w.pointer(t).await?, (Some("m1".to_owned()), Some(1)));
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let state: (String, bool) =
        sqlx::query_as("SELECT state, expires_at IS NULL FROM objects WHERE id = $1")
            .bind(t)
            .fetch_one(&mut *tx)
            .await?;
    assert_eq!(state, ("live".to_owned(), true));
    tx.rollback().await?;
    s.metadata_location = "m2".to_owned();
    let e = w
        .refuses(
            &Answers::default(),
            &w.commit(vec![s]),
            "CommitFailedException",
        )
        .await?;
    assert_eq!(e.status(), 409);
    Ok(())
}

#[tokio::test]
async fn a_flag_set_since_the_admission_gate_refuses() -> TestResult {
    let w = Ws::new().await?;
    let t = w.table("t", false).await?;
    let suspended = Answers {
        flags: AdmissionFlags {
            caller_suspended: true,
            ..AdmissionFlags::default()
        },
        ..Answers::default()
    };
    let e = w
        .refuses(
            &suspended,
            &w.commit(vec![w.swap(t, "m1")]),
            "KRISHIV_PRINCIPAL_SUSPENDED",
        )
        .await?;
    assert_eq!(e.status(), 403);

    w.exec(
        "UPDATE tables SET reconciling = true WHERE object_id = $1",
        t,
    )
    .await?;
    let e = w
        .refuses(
            &Answers::default(),
            &w.commit(vec![w.swap(t, "m2")]),
            "KRISHIV_TABLE_RECONCILING",
        )
        .await?;
    assert!(matches!(
        e,
        IcebergError::Admission(AdmissionRefusal::TableReconciling)
    ));
    Ok(())
}

#[tokio::test]
async fn the_tables_frozen_schema_is_seen_whoever_commits() -> TestResult {
    let w = Ws::new().await?;
    let t = w.table("t", false).await?;
    // Another schema frozen: not this commit's business.
    let elsewhere = Answers {
        frozen: vec![Uuid::new_v4()],
        ..Answers::default()
    };
    w.run(&elsewhere, &w.commit(vec![w.swap(t, "m1")]))
        .await
        .map_err(|r| r.error.to_string())?;
    // The table's own schema, frozen since step 2: the caller's flags are clean, the schema's are not.
    let frozen = Answers {
        frozen: vec![w.schema],
        ..Answers::default()
    };
    let mut s = w.swap(t, "m2");
    s.base = Some("m1".to_owned());
    let e = w
        .refuses(&frozen, &w.commit(vec![s]), "KRISHIV_SCHEMA_FROZEN")
        .await?;
    assert_eq!(e.status(), 403);
    assert_eq!(w.pointer(t).await?.0.as_deref(), Some("m1"));
    Ok(())
}

#[tokio::test]
async fn a_tracking_commit_needs_the_lease_of_its_epoch() -> TestResult {
    let w = Ws::new().await?;
    let t = w.table("t", false).await?;
    let answers = Answers {
        lease: Some(4),
        ..Answers::default()
    };
    let mut s = w.swap(t, "m1");
    s.tracking_epoch = Some(3);
    let e = w
        .refuses(
            &answers,
            &w.commit(vec![s.clone()]),
            "KRISHIV_TRACKING_LEASE_LOST",
        )
        .await?;
    assert!(matches!(
        e,
        IcebergError::Hook(HookRefusal::TrackingLeaseLost)
    ));
    s.tracking_epoch = Some(4);
    s.metadata_location = "m2".to_owned();
    w.run(&answers, &w.commit(vec![s]))
        .await
        .map_err(|r| r.error)?;
    Ok(())
}

#[tokio::test]
async fn a_table_schema_or_workspace_gone_meanwhile_refuses() -> TestResult {
    let w = Ws::new().await?;
    let t = w.table("t", false).await?;
    let answers = Answers::default();
    // Another schema than the table's: it was moved since step 1.
    let mut moved = w.swap(t, "m1");
    w.exec(
        "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
         SELECT org_id, workspace_id, gen_random_uuid(), catalog_id, 'z', 'z', owner_id, created_by FROM schemas \
         WHERE id = $1",
        w.schema,
    )
    .await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    moved.schema_id = sqlx::query_scalar("SELECT id FROM schemas WHERE name = 'z'")
        .fetch_one(&mut *tx)
        .await?;
    tx.rollback().await?;
    let e = w
        .refuses(&answers, &w.commit(vec![moved]), "CommitFailedException")
        .await?;
    assert_eq!(e.status(), 409);

    w.exec(
        "UPDATE objects SET deleted_at = now(), purge_after = now() WHERE id = $1",
        t,
    )
    .await?;
    let e = w
        .refuses(
            &answers,
            &w.commit(vec![w.swap(t, "m2")]),
            "NoSuchTableException",
        )
        .await?;
    assert_eq!(e.status(), 404);

    w.exec(
        "UPDATE schemas SET deleted_at = now(), purge_after = now() WHERE id = $1",
        w.schema,
    )
    .await?;
    w.refuses(
        &answers,
        &w.commit(vec![w.swap(t, "m3")]),
        "NoSuchTableException",
    )
    .await?;
    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query("UPDATE workspaces SET state = 'deleting' WHERE id = $1")
        .bind(w.ws)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    w.refuses(
        &answers,
        &w.commit(vec![w.swap(t, "m4")]),
        "NoSuchTableException",
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn a_passed_deadline_or_a_lock_wait_refuses_and_is_recorded() -> TestResult {
    let w = Ws::new().await?;
    let t = w.table("t", false).await?;
    let answers = Answers::default();
    let mut late = w.commit(vec![w.swap(t, "m1")]);
    late.write_started = Instant::now()
        .checked_sub(Duration::from_secs(31))
        .ok_or("no such instant")?;
    let e = w
        .refuses(&answers, &late, "KRISHIV_COMMIT_DEADLINE")
        .await?;
    assert_eq!((e.status(), e.kind()), (409, "CommitFailedException"));

    // A drop that has not committed holds the object's row: the commit waits its second and gives up.
    let mut drop = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query("UPDATE objects SET deleted_at = now(), purge_after = now() WHERE id = $1")
        .bind(t)
        .execute(&mut *drop)
        .await?;
    let e = w
        .refuses(
            &answers,
            &w.commit(vec![w.swap(t, "m2")]),
            "KRISHIV_COMMIT_DEADLINE",
        )
        .await?;
    assert!(matches!(e, IcebergError::CommitDeadline));
    drop.rollback().await?;
    w.run(&answers, &w.commit(vec![w.swap(t, "m3")]))
        .await
        .map_err(|r| r.error)?;
    Ok(())
}

#[tokio::test]
async fn a_commit_past_its_35_seconds_rolls_back_before_commit() -> TestResult {
    let w = Ws::new().await?;
    let t = w.table("t", false).await?;
    let mut slow = w.commit(vec![w.swap(t, "m1")]);
    slow.write_started = Instant::now()
        .checked_sub(Duration::from_secs(29))
        .ok_or("no such instant")?;
    // Postgres 17's `transaction_timeout` (5 s) ends it first, with the same answer.
    let answers = Answers {
        sleeps: 4,
        ..Answers::default()
    };
    let e = w
        .refuses(&answers, &slow, "KRISHIV_COMMIT_DEADLINE")
        .await?;
    assert!(matches!(e, IcebergError::CommitDeadline));
    assert_eq!(w.pointer(t).await?.1, Some(1));
    Ok(())
}
