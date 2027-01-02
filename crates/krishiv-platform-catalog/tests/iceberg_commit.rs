// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Steps 7 and 8 of the commit path on a real Postgres: the swap transaction, what it writes, and the
//! record of a refusal.

use std::error::Error;
use std::time::{Duration, Instant};

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_catalog::api::wire::SecurableKind;
use krishiv_platform_catalog::branches::store::{
    AddError, BranchKey, NewBranch, add, cut, discard, find, page, pins,
};
use krishiv_platform_catalog::branches::{
    Branch, BranchBase, BranchName, BranchScope, BranchState, MAX_LIVE_PER_WORKSPACE, ends_at,
};
use krishiv_platform_catalog::iceberg::cap::Sent;
use krishiv_platform_catalog::iceberg::commit::admission::{AdmissionFlags, AdmissionRefusal};
use krishiv_platform_catalog::iceberg::commit::hooks::{HookRefusal, RemovedSnapshots};
use krishiv_platform_catalog::iceberg::commit::metadata::TableMetadata;
use krishiv_platform_catalog::iceberg::commit::swap::{
    self, Commit, Committer, Recheck, Refused, TableSwap, TxFuture,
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
    /// Tables that a policy on a source blocks.
    blocked: Vec<Uuid>,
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

    fn blocked<'a>(
        &'a self,
        _: &'a mut PgConnection,
        tables: &'a [Uuid],
    ) -> TxFuture<'a, Option<Uuid>> {
        Box::pin(async move { Ok(tables.iter().copied().find(|t| self.blocked.contains(t))) })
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
            removed: RemovedSnapshots::default(),
            stats: None,
            reshaped: false,
        }
    }

    fn commit(&self, tables: Vec<TableSwap>) -> Commit {
        Commit {
            org_id: self.org,
            workspace_id: self.ws,
            by: Committer::Caller {
                principal: self.ws,
                token: None,
            },
            sent: Sent::default(),
            branch_id: None,
            compute_member: None,
            support_id: "sup".to_owned(),
            write_started: Instant::now(),
            tables,
            unchanged: Vec::new(),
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
async fn a_blocked_table_takes_no_commit_and_holds_back_the_others_of_it() -> TestResult {
    let w = Ws::new().await?;
    let (free, blocked) = (w.table("free", false).await?, w.table("v", false).await?);
    let answers = Answers {
        blocked: vec![blocked],
        ..Answers::default()
    };
    for commit in [
        w.commit(vec![w.swap(blocked, "m1")]),
        w.commit(vec![w.swap(free, "m1"), w.swap(blocked, "m1")]),
    ] {
        let e = w
            .refuses(&answers, &commit, "KRISHIV_DATASET_BLOCKED")
            .await?;
        assert_eq!(e.status(), 403);
        for t in [free, blocked] {
            assert_eq!(w.pointer(t).await?.0.as_deref(), Some("m0"));
        }
    }
    // The block of one table is not another commit's business.
    w.run(&answers, &w.commit(vec![w.swap(free, "m1")]))
        .await
        .map_err(|r| r.error.to_string())?;
    assert_eq!(w.pointer(free).await?.0.as_deref(), Some("m1"));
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

/// A metadata file that holds the snapshots `ids`, the last one current.
fn metadata(ids: &[i64]) -> Result<TableMetadata, Box<dyn Error>> {
    let list: Vec<serde_json::Value> = ids
        .iter()
        .map(|id| serde_json::json!({"snapshot-id": id, "timestamp-ms": id}))
        .collect();
    let file = serde_json::json!({"snapshots": list, "current-snapshot-id": ids.last()});
    Ok(TableMetadata::from_value(file).ok_or("no metadata")?)
}

impl Ws {
    /// A workspace branch named `name`, in one transaction: its row, then the cut.
    async fn branch(&self, name: &str) -> Result<Uuid, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let id = self.branch_row(&mut tx, name).await?;
        cut(&mut tx, id, None).await?;
        tx.commit().await?;
        Ok(id)
    }

    async fn branch_row(&self, conn: &mut PgConnection, name: &str) -> Result<Uuid, sqlx::Error> {
        sqlx::query_scalar(
            "INSERT INTO branches (org_id, workspace_id, id, name, name_key, scope, created_by, expires_at) \
             VALUES ($1, $2, gen_random_uuid(), $3, $3, 'workspace', $2, now() + interval '1 day') RETURNING id",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(name)
        .fetch_one(conn)
        .await
    }

    /// Branch `id`'s base on `table`: its metadata file and snapshot.
    async fn base(&self, id: Uuid, table: Uuid) -> Result<(String, BranchBase), Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let file: String = sqlx::query_scalar(
            "SELECT base_metadata_location FROM branch_tables WHERE branch_id = $1 AND table_id = $2",
        )
        .bind(id)
        .bind(table)
        .fetch_one(&mut *tx)
        .await?;
        let pin = pins(&mut tx, table)
            .await?
            .into_iter()
            .find(|p| p.branch_id == id)
            .ok_or("no pin")?;
        Ok((file, pin.base))
    }

    /// The swap of `table` from the file `from` to `to`, which holds only snapshot `new` where `from` held `old`.
    fn expiring(
        &self,
        table: Uuid,
        (from, old): (&str, i64),
        (to, new): (&str, i64),
    ) -> Result<TableSwap, Box<dyn Error>> {
        let mut swap = self.swap(table, to);
        swap.base = Some(from.to_owned());
        swap.snapshot_id = Some(new);
        swap.removed = RemovedSnapshots::new(&metadata(&[old])?, &metadata(&[new])?);
        Ok(swap)
    }
}

#[tokio::test]
async fn a_cut_holds_the_live_tables_at_their_file_and_its_snapshot() -> TestResult {
    let w = Ws::new().await?;
    let (logged, unlogged, dropped) = (
        w.table("a", false).await?,
        w.table("b", false).await?,
        w.table("c", false).await?,
    );
    let staged = w.table("d", true).await?;
    w.run(&Answers::default(), &w.commit(vec![w.swap(logged, "m1")]))
        .await
        .map_err(|r| r.error)?;
    w.exec(
        "UPDATE objects SET deleted_at = now(), purge_after = now() + interval '1 day' WHERE id = $1",
        dropped,
    )
    .await?;
    let dev = w.branch("dev").await?;
    assert_eq!(
        w.base(dev, logged).await?,
        ("m1".to_owned(), BranchBase::At(7))
    );
    assert_eq!(
        w.base(dev, unlogged).await?,
        ("m0".to_owned(), BranchBase::Unresolved)
    );
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    for table in [dropped, staged] {
        assert!(pins(&mut tx, table).await?.is_empty());
    }
    // One table's branch.
    let one = w.branch_row(&mut tx, "one").await?;
    assert_eq!(cut(&mut tx, one, Some(logged)).await?, 1);
    assert_eq!(pins(&mut tx, logged).await?.len(), 2);
    // A branch that is being discarded pins nothing here: its refs do.
    sqlx::query("UPDATE branches SET state = 'discarding', discarded_at = now() WHERE id = $1")
        .bind(dev)
        .execute(&mut *tx)
        .await?;
    assert_eq!(pins(&mut tx, logged).await?.len(), 1);
    assert!(pins(&mut tx, unlogged).await?.is_empty());
    Ok(())
}

/// A commit passed hook (g) when the table had no branch; one is cut before its swap.
#[tokio::test]
async fn a_branch_cut_before_the_swap_refuses_the_commit_that_removes_its_base() -> TestResult {
    let w = Ws::new().await?;
    let t = w.table("t", false).await?;
    let answers = Answers::default();
    w.run(&answers, &w.commit(vec![w.swap(t, "m1")]))
        .await
        .map_err(|r| r.error)?;
    let commit = w.commit(vec![w.expiring(t, ("m1", 7), ("m2", 8))?]);
    w.branch("dev").await?;
    let error = w
        .refuses(&answers, &commit, "KRISHIV_SNAPSHOT_PINNED_BY_BRANCH")
        .await;
    let error = error?;
    assert_eq!(error.status(), 400);
    assert!(
        matches!(&error, IcebergError::Hook(HookRefusal::SnapshotPinnedByBranch { snapshot_id: 7, branch }) if branch == "dev"),
        "{error:?}"
    );
    assert_eq!(w.pointer(t).await?.0.as_deref(), Some("m1"));
    // A commit that removes nothing passes.
    let mut append = w.swap(t, "m3");
    append.base = Some("m1".to_owned());
    w.run(&answers, &w.commit(vec![append]))
        .await
        .map_err(|r| r.error)?;
    Ok(())
}

/// The other order: the swap holds the table's row when the create comes, so the create waits and cuts the new file.
#[tokio::test]
async fn a_cut_waits_for_a_swap_in_flight_and_takes_its_file() -> TestResult {
    let w = Ws::new().await?;
    let t = w.table("t", false).await?;
    let mut swap = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query("UPDATE tables SET metadata_location = 'm1' WHERE object_id = $1")
        .bind(t)
        .execute(&mut *swap)
        .await?;
    sqlx::query(
        "INSERT INTO commit_log (org_id, workspace_id, table_id, seq, metadata_location, snapshot_id, committed_by) \
         VALUES ($1, $2, $3, 2, 'm1', 8, $2)",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(t)
    .execute(&mut *swap)
    .await?;
    let create = w.branch("dev");
    tokio::pin!(create);
    let early = tokio::time::timeout(Duration::from_millis(500), &mut create).await;
    assert!(early.is_err(), "the create did not wait for the swap");
    swap.commit().await?;
    let dev = create.await?;
    assert_eq!(w.base(dev, t).await?, ("m1".to_owned(), BranchBase::At(8)));
    Ok(())
}

/// 100 runs of a create beside a commit that removes the current snapshot: the base of every branch is in the metadata
/// its table ends with, whichever of the two came first.
#[tokio::test]
async fn a_create_racing_a_commit_that_removes_the_snapshot_keeps_its_base() -> TestResult {
    let w = Ws::new().await?;
    let t = w.table("t", false).await?;
    let answers = Answers::default();
    w.run(&answers, &w.commit(vec![w.swap(t, "m1")]))
        .await
        .map_err(|r| r.error)?;
    let (mut file, mut current) = ("m1".to_owned(), 7_i64);
    let (mut committed, mut refused) = (0, 0);
    for run in 0..100_i64 {
        let (to, new) = (format!("r{run}"), 100 + run);
        let commit = w.commit(vec![w.expiring(t, (&file, current), (&to, new))?]);
        let name = format!("b{run}");
        // Each side starts a little later than the other in turn, so that both orders happen.
        let late = Duration::from_micros(u64::try_from(run % 10)? * 400);
        let (first, second) = if run % 2 == 0 {
            (Duration::ZERO, late)
        } else {
            (late, Duration::ZERO)
        };
        let (swapped, branch) = tokio::join!(
            async {
                tokio::time::sleep(first).await;
                w.run(&answers, &commit).await
            },
            async {
                tokio::time::sleep(second).await;
                w.branch(&name).await
            }
        );
        let branch = branch?;
        match swapped {
            Ok(()) => {
                committed += 1;
                (file, current) = (to, new);
            }
            Err(r) => {
                refused += 1;
                assert!(
                    matches!(
                        r.error,
                        IcebergError::Hook(HookRefusal::SnapshotPinnedByBranch { .. })
                    ),
                    "{:?}",
                    r.error
                );
            }
        }
        assert_eq!(w.pointer(t).await?.0.as_deref(), Some(file.as_str()));
        assert_eq!(
            w.base(branch, t).await?,
            (file.clone(), BranchBase::At(current)),
            "run {run}"
        );
        // The next run starts with no branch.
        w.exec("DELETE FROM branches WHERE id = $1", branch).await?;
    }
    // Whether both orders happened is the machine's choice, so it is shown, not required: the two tests above pin
    // each order by itself.
    assert_eq!(
        committed + refused,
        100,
        "{committed} committed, {refused} refused"
    );
    Ok(())
}

/// A branch to make, with the default life.
fn new_branch(name: &str, scope: BranchScope) -> Result<NewBranch, Box<dyn Error>> {
    let now = Timestamp::from_microsecond(1_797_192_000_123_456)?;
    Ok(NewBranch {
        id: Uuid::now_v7(),
        name: BranchName::new(name)?,
        scope,
        created_by: Uuid::new_v4(),
        now,
        expires_at: ends_at(now, None)?,
    })
}

impl Ws {
    /// The whole create of `new`, as the route makes it.
    async fn make(&self, new: &NewBranch) -> Result<u64, AddError> {
        let mut tx = self
            .db
            .store
            .workspace(self.org, self.ws)
            .await
            .map_err(|e| sqlx::Error::Decode(e.to_string().into()))?;
        add(&mut tx, self.org, self.ws, new).await?;
        let table = match new.scope {
            BranchScope::Workspace => None,
            BranchScope::Table { table_id } => Some(table_id),
        };
        let made = cut(&mut tx, new.id, table).await?;
        tx.commit()
            .await
            .map_err(|e| sqlx::Error::Decode(e.to_string().into()))?;
        Ok(made)
    }
}

fn ids(branches: &[Branch]) -> Vec<Uuid> {
    branches.iter().map(|b| b.id).collect()
}

#[tokio::test]
async fn a_branch_is_found_by_id_and_name_and_listed_by_table() -> TestResult {
    let w = Ws::new().await?;
    let (a, b) = (w.table("a", false).await?, w.table("b", false).await?);
    let one = new_branch("Fix-42", BranchScope::Table { table_id: a })?;
    let all = new_branch("dev", BranchScope::Workspace)?;
    assert_eq!(w.make(&one).await?, 1);
    assert_eq!(w.make(&all).await?, 2);
    let late = w.table("late", false).await?;

    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let found = find(&mut tx, &BranchKey::Name(BranchName::new("fIX-42")?))
        .await?
        .ok_or("no Fix-42")?;
    let table = found.table.clone().ok_or("no table")?;
    assert_eq!(table.names, ["w", "s", "a"]);
    assert!(table.live);
    assert_eq!(
        table.path.iter().map(|s| s.kind).collect::<Vec<_>>(),
        [
            SecurableKind::Catalog,
            SecurableKind::Schema,
            SecurableKind::Table
        ]
    );
    assert_eq!(table.path[2].id, a);
    assert_eq!(
        found,
        Branch {
            id: one.id,
            workspace_id: w.ws,
            name: one.name.clone(),
            scope: one.scope,
            state: BranchState::Live,
            created_by: one.created_by,
            created_at: one.now,
            expires_at: one.now + SignedDuration::from_hours(14 * 24),
            table: Some(table),
        }
    );
    let dev = find(&mut tx, &BranchKey::Id(all.id))
        .await?
        .ok_or("no dev")?;
    assert_eq!((dev.scope, dev.table), (BranchScope::Workspace, None));
    assert_eq!(find(&mut tx, &BranchKey::Id(a)).await?, None);

    // By table: its own branches and the workspace branches that hold it.
    let (one, all) = (one.id, all.id);
    assert_eq!(ids(&page(&mut tx, None, None, 10).await?), [one, all]);
    assert_eq!(ids(&page(&mut tx, Some(a), None, 10).await?), [one, all]);
    assert_eq!(ids(&page(&mut tx, Some(b), None, 10).await?), [all]);
    assert!(page(&mut tx, Some(late), None, 10).await?.is_empty());
    // One at a time.
    assert_eq!(ids(&page(&mut tx, None, None, 1).await?), [one]);
    assert_eq!(ids(&page(&mut tx, None, Some(one), 1).await?), [all]);
    assert!(page(&mut tx, None, Some(all), 1).await?.is_empty());

    // A discarding branch still holds its tables, and a table in the trash is still the branch's.
    assert!(
        discard(
            &mut tx,
            one,
            Timestamp::from_microsecond(1_797_192_000_123_457)?
        )
        .await?
    );
    tx.commit().await?;
    w.exec(
        "UPDATE objects SET deleted_at = now(), purge_after = now() + interval '1 day' WHERE id = $1",
        a,
    )
    .await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let held = page(&mut tx, Some(a), None, 10).await?;
    assert_eq!(ids(&held), [one, all]);
    assert_eq!(held[0].state, BranchState::Discarding);
    assert_eq!(held[0].table.as_ref().map(|t| t.live), Some(false));
    Ok(())
}

/// A word a later release reserves names a live branch: the list and a find by id or name still answer it.
#[tokio::test]
async fn a_branch_keeps_a_name_that_is_reserved_since() -> TestResult {
    let w = Ws::new().await?;
    w.table("a", false).await?;
    let dev = new_branch("dev", BranchScope::Workspace)?;
    w.make(&dev).await?;
    w.exec(
        "UPDATE branches SET name = 'admin', name_key = 'admin' WHERE id = $1",
        dev.id,
    )
    .await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    assert_eq!(ids(&page(&mut tx, None, None, 10).await?), [dev.id]);
    for key in [
        BranchKey::Id(dev.id),
        BranchKey::Name(BranchName::stored("admin")?),
    ] {
        let found = find(&mut tx, &key).await?.ok_or("not found")?;
        assert_eq!(found.name.as_str(), "admin");
    }
    Ok(())
}

#[tokio::test]
async fn a_discarded_branch_keeps_its_row_and_gives_its_name_back() -> TestResult {
    let w = Ws::new().await?;
    w.table("a", false).await?;
    let first = new_branch("dev", BranchScope::Workspace)?;
    w.make(&first).await?;
    let again = new_branch("DEV", BranchScope::Workspace)?;
    assert!(matches!(w.make(&again).await, Err(AddError::Exists)));

    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    assert!(discard(&mut tx, first.id, first.now).await?);
    assert!(!discard(&mut tx, first.id, first.now).await?);
    assert!(!discard(&mut tx, again.id, first.now).await?);
    tx.commit().await?;

    w.make(&again).await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let old = find(&mut tx, &BranchKey::Id(first.id))
        .await?
        .ok_or("gone")?;
    assert_eq!(old.state, BranchState::Discarding);
    let named = find(&mut tx, &BranchKey::Name(first.name.clone())).await?;
    assert_eq!(named.map(|b| b.id), Some(again.id));
    assert_eq!(page(&mut tx, None, None, 10).await?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn a_table_branch_needs_a_live_managed_iceberg_table() -> TestResult {
    let w = Ws::new().await?;
    let (dropped, delta) = (w.table("a", false).await?, w.table("b", false).await?);
    let external = w.table("d", false).await?;
    let staged = w.table("c", true).await?;
    w.exec(
        "UPDATE objects SET deleted_at = now(), purge_after = now() + interval '1 day' WHERE id = $1",
        dropped,
    )
    .await?;
    w.exec(
        "UPDATE tables SET format = 'delta', managed = false WHERE object_id = $1",
        delta,
    )
    .await?;
    w.exec(
        "UPDATE tables SET managed = false WHERE object_id = $1",
        external,
    )
    .await?;
    for table_id in [dropped, delta, external, staged, Uuid::new_v4()] {
        let new = new_branch("dev", BranchScope::Table { table_id })?;
        assert!(matches!(w.make(&new).await, Err(AddError::NoSuchTable)));
    }
    Ok(())
}

/// A table whose schema or catalog is in the trash is not live: no branch cuts it, and after an undrop it was never in one.
#[tokio::test]
async fn a_table_under_a_dropped_schema_or_catalog_is_not_cut() -> TestResult {
    let w = Ws::new().await?;
    let table = w.table("a", false).await?;
    let drops = [
        (
            "UPDATE schemas SET deleted_at = now(), purge_after = now() + interval '1 day' WHERE id = $1",
            "UPDATE schemas SET deleted_at = NULL, purge_after = NULL WHERE id = $1",
            w.schema,
        ),
        (
            "UPDATE catalogs SET deleted_at = now(), purge_after = now() + interval '1 day' WHERE workspace_id = $1",
            "UPDATE catalogs SET deleted_at = NULL, purge_after = NULL WHERE workspace_id = $1",
            w.ws,
        ),
    ];
    for (n, (drop, undrop, id)) in drops.into_iter().enumerate() {
        w.exec(drop, id).await?;
        let all = new_branch(&format!("all{n}"), BranchScope::Workspace)?;
        assert_eq!(w.make(&all).await?, 0);
        let one = new_branch(&format!("one{n}"), BranchScope::Table { table_id: table })?;
        assert!(matches!(w.make(&one).await, Err(AddError::NoSuchTable)));
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        let held = pins(&mut tx, table).await?;
        assert!(held.iter().all(|p| p.name != format!("all{n}")));
        tx.rollback().await?;
        w.exec(undrop, id).await?;
        let back = new_branch(&format!("back{n}"), BranchScope::Workspace)?;
        assert_eq!(w.make(&back).await?, 1);
    }
    Ok(())
}

/// Two creates at once, with one place left: one is made, the other refused.
#[tokio::test]
async fn the_number_of_live_branches_is_exact_under_a_race() -> TestResult {
    let w = Ws::new().await?;
    for n in 1..MAX_LIVE_PER_WORKSPACE {
        w.make(&new_branch(&format!("b{n}"), BranchScope::Workspace)?)
            .await?;
    }
    let (x, y) = (
        new_branch("x", BranchScope::Workspace)?,
        new_branch("y", BranchScope::Workspace)?,
    );
    let (x_made, y_made) = tokio::join!(w.make(&x), w.make(&y));
    let refused = match (x_made, y_made) {
        (Ok(_), Err(e)) | (Err(e), Ok(_)) => e,
        other => return Err(format!("{other:?}").into()),
    };
    assert!(matches!(refused, AddError::TooMany), "{refused:?}");
    // A repeated name is told of the name, at the limit too.
    let repeated = w.make(&new_branch("b1", BranchScope::Workspace)?).await;
    assert!(matches!(repeated, Err(AddError::Exists)));
    // A discard makes a place.
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let b1 = find(&mut tx, &BranchKey::Name(BranchName::new("b1")?))
        .await?
        .ok_or("no b1")?;
    discard(&mut tx, b1.id, x.now).await?;
    tx.commit().await?;
    w.make(&new_branch("z", BranchScope::Workspace)?).await?;
    Ok(())
}
