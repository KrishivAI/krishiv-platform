// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The purge of a deleted workspace on a real Postgres, and that it covers every workspace table.

use std::collections::BTreeSet;
use std::error::Error;
use std::sync::{Arc, Mutex, PoisonError};

use jiff::Timestamp;
use krishiv_platform_catalog::trash::{HARD_KINDS, ROWS_ONLY_KINDS};
use krishiv_platform_store::StoreError;
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_tenancy::purge::{
    Emptied, KEPT, Kinds, WorkspaceFolders, WorkspacePurge, statements,
};
use krishiv_platform_testkit::TestDb;
use sqlx::{AssertSqlSafe, PgConnection};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

#[tokio::test]
async fn every_workspace_table_is_purged_or_kept_in_an_order_the_keys_allow() -> TestResult {
    let db = TestDb::new().await?;
    let mut tx = db.store.cross_organization().await?;
    let tables: BTreeSet<String> = sqlx::query_scalar(
        "SELECT DISTINCT c.relname::text FROM pg_policy p JOIN pg_class c ON c.oid = p.polrelid \
         WHERE p.polname = 'tenancy' AND NOT c.relispartition \
           AND pg_get_expr(p.polqual, p.polrelid) LIKE '%krishiv.workspace_id%'",
    )
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .collect();
    let purged: Vec<&str> = statements().map(|(table, _)| table).collect();
    let listed: BTreeSet<String> = purged
        .iter()
        .chain(&KEPT)
        // The organization's consents and notices for one workspace.
        .filter(|t| !matches!(**t, "oauth_consents" | "notices"))
        .map(|t| (*t).to_owned())
        .collect();
    assert_eq!(
        tables.difference(&listed).collect::<Vec<_>>(),
        Vec::<&String>::new(),
        "workspace tables the purge neither empties nor keeps"
    );
    assert_eq!(
        listed.difference(&tables).collect::<Vec<_>>(),
        Vec::<&String>::new(),
        "listed tables that are no workspace tables"
    );
    let mut refused = Vec::new();
    for (table, sql) in statements() {
        // A batch names its rows by system columns, which only a read of the whole table allows.
        let read = if sql.contains("ctid") {
            "has_table_privilege(current_user, $1, 'SELECT')"
        } else {
            "has_column_privilege(current_user, $1, 'org_id', 'SELECT') \
             AND has_column_privilege(current_user, $1, 'workspace_id', 'SELECT')"
        };
        let may: bool = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT {read} AND has_table_privilege(current_user, $1, 'DELETE')"
        )))
        .bind(table)
        .fetch_one(&mut *tx)
        .await?;
        if !may {
            refused.push(table);
        }
    }
    assert_eq!(refused, Vec::<&str>::new(), "deletes the role cannot run");
    let keys: Vec<(String, String)> = sqlx::query_as(
        "SELECT c.relname::text, r.relname::text FROM pg_constraint k \
         JOIN pg_class c ON c.oid = k.conrelid JOIN pg_class r ON r.oid = k.confrelid \
         WHERE k.contype = 'f' AND k.confdeltype IN ('a', 'r') AND NOT k.condeferrable \
           AND NOT c.relispartition AND c.oid <> r.oid",
    )
    .fetch_all(&mut *tx)
    .await?;
    let at = |table: &str| purged.iter().position(|t| *t == table);
    let wrong: Vec<_> = keys
        .iter()
        .filter(|(child, parent)| matches!((at(child), at(parent)), (Some(c), Some(p)) if c > p))
        .collect();
    assert_eq!(wrong, Vec::<&(String, String)>::new(), "child after parent");
    Ok(())
}

struct Fixture {
    db: TestDb,
    org: Uuid,
    person: Uuid,
}

impl Fixture {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let (org, person) = (Uuid::new_v4(), Uuid::new_v4());
        let mut tx = db.store.organization(org).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             VALUES ($1, $2, 'person', 'a', 'a', 'a@x', 'a@x')",
        )
        .bind(org)
        .bind(person)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Self { db, org, person })
    }

    /// A workspace whose grace period ends `due` from now.
    async fn workspace(&self, name: &str, due: &str) -> Result<Uuid, Box<dyn Error>> {
        let ws = Uuid::now_v7();
        let mut tx = self.db.store.workspace(self.org, ws).await?;
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
            .bind(name)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region, state, deleted_at, \
             purge_after) VALUES ($1, $2, $3, $3, $3, 'local', 'deleting', now() - interval '8 days', \
             now() + $4::interval)",
        )
        .bind(self.org)
        .bind(ws)
        .bind(name)
        .bind(due)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(ws)
    }

    async fn run(&self, job: &WorkspacePurge) -> TestResult {
        for _ in 0..200 {
            let mut tx = self.db.store.cross_organization().await?;
            let step = job.run(&mut tx, Timestamp::now()).await?;
            tx.commit().await?;
            if step == Step::Done {
                return Ok(());
            }
        }
        Err("the purge did not finish".into())
    }

    async fn count(&self, ws: Uuid, table: &str) -> Result<i64, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, ws).await?;
        Ok(
            sqlx::query_scalar(AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
                .fetch_one(&mut *tx)
                .await?,
        )
    }
}

/// A catalog and a schema of `ws` with a view, two saved queries, a tag with a policy and an open access request on the
/// catalog, a certification, a notice to the person, the workspace's cleanup settings, and a table when `table` is true.
async fn fill(f: &Fixture, ws: Uuid, table: bool) -> TestResult {
    let mut tx = f.db.store.workspace(f.org, ws).await?;
    let catalog: Uuid = sqlx::query_scalar(
        "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
         VALUES ($1, $2, gen_random_uuid(), 'lab', 'lab', 'managed', $3, $3) RETURNING id",
    )
    .bind(f.org)
    .bind(ws)
    .bind(f.person)
    .fetch_one(&mut *tx)
    .await?;
    let schema: Uuid = sqlx::query_scalar(
        "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
         VALUES ($1, $2, gen_random_uuid(), $3, 's', 's', $4, $4) RETURNING id",
    )
    .bind(f.org)
    .bind(ws)
    .bind(catalog)
    .bind(f.person)
    .fetch_one(&mut *tx)
    .await?;
    let kinds: &[(&str, &str)] = if table {
        &[("view", "v"), ("table", "t")]
    } else {
        &[("view", "v")]
    };
    for (kind, name) in kinds {
        sqlx::query(
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
             created_by) VALUES ($1, $2, gen_random_uuid(), $3, $4, 'relation', $5, $5, $6, $6)",
        )
        .bind(f.org)
        .bind(ws)
        .bind(schema)
        .bind(kind)
        .bind(name)
        .bind(f.person)
        .execute(&mut *tx)
        .await?;
    }
    for name in ["a", "b"] {
        sqlx::query(
            "INSERT INTO saved_queries (org_id, workspace_id, id, name, document, created_by) \
             VALUES ($1, $2, gen_random_uuid(), $3, '{}', $4)",
        )
        .bind(f.org)
        .bind(ws)
        .bind(name)
        .bind(f.person)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(
        "WITH t AS (INSERT INTO tags (org_id, workspace_id, id, key, key_norm, owner_id, created_by) \
         VALUES ($1, $2, gen_random_uuid(), 'k', 'k', $3, $3) RETURNING id) \
         INSERT INTO tag_assignments (org_id, workspace_id, id, tag_id, object_type, object_id, assigned_by) \
         SELECT $1, $2, gen_random_uuid(), t.id, 'catalog', $4, $3 FROM t",
    )
    .bind(f.org)
    .bind(ws)
    .bind(f.person)
    .bind(catalog.to_string())
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO maintenance_policies (org_id, workspace_id, id, expiry_keep_days) \
         VALUES ($1, $2, gen_random_uuid(), 30)",
    )
    .bind(f.org)
    .bind(ws)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO tag_policies (org_id, workspace_id, id, tag_id, kind, expression, created_by) \
         SELECT $1, $2, gen_random_uuid(), id, 'mask', 'NULL', $3 FROM tags WHERE workspace_id = $2",
    )
    .bind(f.org)
    .bind(ws)
    .bind(f.person)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO certifications (org_id, workspace_id, object_type, object_id, status, note, certified_by) \
         VALUES ($1, $2, 'view', gen_random_uuid()::text, 'certified', 'checked', $3)",
    )
    .bind(f.org)
    .bind(ws)
    .bind(f.person)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO access_requests (org_id, workspace_id, id, requester_id, object_type, object_id, verbs) \
         VALUES ($1, $2, gen_random_uuid(), $3, 'catalog', $4, ARRAY['SELECT'])",
    )
    .bind(f.org)
    .bind(ws)
    .bind(f.person)
    .bind(catalog.to_string())
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO notices (org_id, workspace_id, id, principal_id, kind, subject_kind, subject_id) \
         VALUES ($1, $2, gen_random_uuid(), $3, 'share.received', 'catalog', $4)",
    )
    .bind(f.org)
    .bind(ws)
    .bind(f.person)
    .bind(catalog.to_string())
    .execute(&mut *tx)
    .await?;
    let (pipeline, version) = (Uuid::now_v7(), Uuid::now_v7());
    sqlx::query(
        "INSERT INTO pipelines (org_id, workspace_id, id, name, name_key, owner_principal, storage_uri, \
         current_version_id, created_by) VALUES ($1, $2, $3, 'p', 'p', $4, $5, $6, $4)",
    )
    .bind(f.org)
    .bind(ws)
    .bind(pipeline)
    .bind(f.person)
    .bind(format!("s3://b/{ws}/{pipeline}"))
    .bind(version)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO pipeline_versions (org_id, workspace_id, id, pipeline_id, number, files, source, created_by) \
         VALUES ($1, $2, $3, $4, 1, '[]', 'api', $5)",
    )
    .bind(f.org)
    .bind(ws)
    .bind(version)
    .bind(pipeline)
    .bind(f.person)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO pipeline_files (org_id, workspace_id, hash, bytes, size) \
         VALUES ($1, $2, sha256('x'), 'x', 1)",
    )
    .bind(f.org)
    .bind(ws)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO dataset_sources (org_id, workspace_id, id, pipeline_id, dataset_id, dataset_name, source_name, \
         version) VALUES ($1, $2, gen_random_uuid(), $3, gen_random_uuid(), 'd', 's', 1)",
    )
    .bind(f.org)
    .bind(ws)
    .bind(pipeline)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "WITH u AS (INSERT INTO updates (org_id, workspace_id, id, pipeline_id, job_run_id, trigger_kind, requested_by, \
         request_id) VALUES ($1, $2, $3, $3, gen_random_uuid(), 'manual', $4, gen_random_uuid())), \
         a AS (INSERT INTO update_asks (org_id, workspace_id, pipeline_id, update_id, request_id, token, compute_id, \
         compute_generation) VALUES ($1, $2, $3, $3, gen_random_uuid(), 1, gen_random_uuid(), 1)), \
         pll AS (INSERT INTO pipeline_leases (org_id, workspace_id, pipeline_id) VALUES ($1, $2, $3)), \
         t AS (INSERT INTO table_refreshes (org_id, workspace_id, update_id, dataset_name, state) \
         VALUES ($1, $2, $3, 'd', 'queued')), \
         chk AS (INSERT INTO pipeline_checks (org_id, workspace_id, id, member_id, principal, expires_at) \
         VALUES ($1, $2, gen_random_uuid(), gen_random_uuid(), $4, now())), \
         ct AS (INSERT INTO connection_tasks (org_id, workspace_id, id, connection_id, kind, options, slot, \
         secret_id, secret_version, connection_version, deadline, created_by) VALUES ($1, $2, gen_random_uuid(), \
         gen_random_uuid(), 'test', '{}', 'password', gen_random_uuid(), 1, 1, now(), $4)), \
         c AS (INSERT INTO check_results (org_id, workspace_id, update_id, dataset_name, check_name, action, \
         scope, reason) VALUES ($1, $2, $3, 'd', 'c', 'warn', 'table', 'r')), \
         d AS (INSERT INTO pipeline_datasets (org_id, workspace_id, id, pipeline_id, name, kind) \
         VALUES ($1, $2, $3, $3, 'd', 'materialized_view')), \
         h AS (INSERT INTO dataset_holds (org_id, workspace_id, dataset_id, update_id) VALUES ($1, $2, $3, $3)), \
         y AS (INSERT INTO dataset_usage_daily (org_id, workspace_id, dataset_id, day) \
         VALUES ($1, $2, $3, current_date)) \
         INSERT INTO pipeline_events (org_id, workspace_id, update_id, seq, kind, source) \
         VALUES ($1, $2, $3, 1, 'update.state', 'platform')",
    )
    .bind(f.org)
    .bind(ws)
    .bind(pipeline)
    .bind(f.person)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut tx = f.db.store.organization(f.org).await?;
    sqlx::query(
        "INSERT INTO pipeline_storage_claims (org_id, storage_uri, pipeline_workspace_id, pipeline_id) \
         VALUES ($1, $2, $3, $4)",
    )
    .bind(f.org)
    .bind(format!("s3://b/{ws}/{pipeline}"))
    .bind(ws)
    .bind(pipeline)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// What the job has reported.
fn said(held: &Mutex<Vec<String>>) -> Vec<String> {
    held.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// A job that keeps what it reports.
fn job() -> (WorkspacePurge, Arc<Mutex<Vec<String>>>) {
    let held = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&held);
    let job = WorkspacePurge::new(
        Kinds {
            rows_only: &ROWS_ONLY_KINDS,
            hard: &HARD_KINDS,
        },
        // Nine days, as `krishiv_platform_records::hours::KEPT`.
        216 * 3_600_000_000,
        Arc::new(move |why: &str| {
            kept.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(why.to_owned());
        }),
    )
    .with_batch(1);
    (job, held)
}

#[tokio::test]
async fn a_due_workspace_loses_its_rows_and_one_in_grace_does_not() -> TestResult {
    let f = Fixture::new().await?;
    let due = f.workspace("due", "-1 day").await?;
    let young = f.workspace("young", "1 day").await?;
    fill(&f, due, false).await?;
    fill(&f, young, false).await?;
    let mut tx = f.db.store.organization(f.org).await?;
    sqlx::query(
        "INSERT INTO notices (org_id, id, principal_id, kind, subject_kind, subject_id) \
         VALUES ($1, gen_random_uuid(), $2, 'credential.enrolled', 'credential', $3)",
    )
    .bind(f.org)
    .bind(f.person)
    .bind(f.person.to_string())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let (job, held) = job();
    f.run(&job).await?;
    for table in [
        "access_requests",
        "saved_queries",
        "maintenance_policies",
        "certifications",
        "tag_assignments",
        "tag_policies",
        "tags",
        "objects",
        "schemas",
        "catalogs",
        "pipelines",
        "pipeline_versions",
        "pipeline_checks",
        "connection_tasks",
        "pipeline_files",
        "dataset_sources",
        "updates",
        "update_asks",
        "pipeline_leases",
        "table_refreshes",
        "check_results",
        "pipeline_events",
        "pipeline_datasets",
        "dataset_holds",
        "dataset_usage_daily",
    ] {
        assert_eq!(f.count(due, table).await?, 0, "{table}");
        assert!(f.count(young, table).await? > 0, "{table}");
    }
    // Notices are read per organization: the ones about the young workspace and the person's account stay.
    let mut tx = f.db.store.organization(f.org).await?;
    let left: Vec<Option<Uuid>> =
        sqlx::query_scalar("SELECT workspace_id FROM notices ORDER BY workspace_id NULLS LAST")
            .fetch_all(&mut *tx)
            .await?;
    drop(tx);
    assert_eq!(left, [Some(young), None]);
    // Of the organization's two claims, the purged workspace's is gone.
    assert_eq!(f.count(young, "pipeline_storage_claims").await?, 1);
    // The registry is read per organization: both entries stay.
    assert_eq!(f.count(due, "workspaces").await?, 2);
    assert!(said(&held).is_empty());
    Ok(())
}

/// The objects with files of `ws`, as the trash purge does when it has deleted their folders.
async fn files_deleted(f: &Fixture, ws: Uuid) -> TestResult {
    let mut tx = f.db.store.workspace(f.org, ws).await?;
    sqlx::query("DELETE FROM objects WHERE deleted_at IS NOT NULL AND purge_after <= now()")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// Live, dropped with weeks left and dropped with a purge requested: all three are due now, and only now, so an earlier
/// release of the safety stop does not cover them. Objects of the workspace in its grace period are not touched.
#[tokio::test]
async fn objects_with_files_go_to_the_trash_purge_and_keep_their_rows() -> TestResult {
    let f = Fixture::new().await?;
    let due = f.workspace("files", "-1 day").await?;
    let young = f.workspace("young", "1 day").await?;
    for ws in [due, young] {
        fill(&f, ws, true).await?;
        let mut tx = f.db.store.workspace(f.org, ws).await?;
        sqlx::query(
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
             created_by, deleted_at, purge_after, purge_requested_at) \
             SELECT org_id, workspace_id, gen_random_uuid(), schema_id, 'volume', 'volume', n, n, owner_id, \
                    created_by, now() - interval '3 days', now() + after, asked \
             FROM objects, (VALUES ('later', interval '20 days', NULL), \
                                   ('asked', interval '-2 days', now() - interval '2 days')) v (n, after, asked) \
             WHERE kind = 'table'",
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
    }
    let before = Timestamp::now();
    let (job, held) = job();
    f.run(&job).await?;
    assert_eq!(f.count(due, "saved_queries").await?, 0);
    for (table, left) in [("objects", 3), ("schemas", 1), ("catalogs", 1)] {
        assert_eq!(f.count(due, table).await?, left, "{table}");
    }
    let mut tx = f.db.store.workspace(f.org, due).await?;
    let stamped: bool = sqlx::query_scalar(
        "SELECT bool_and(deleted_at IS NOT NULL AND purge_requested_at IS NULL AND purge_after <= now() \
                         AND purge_after >= timestamptz 'epoch' + $1::bigint * interval '1 microsecond') FROM objects",
    )
    .bind(before.as_microsecond())
    .fetch_one(&mut *tx)
    .await?;
    drop(tx);
    assert!(stamped);
    assert_eq!(
        said(&held),
        [format!(
            "workspace {due} of {} waits for the trash purge to delete the files of 3 objects",
            f.org
        )]
    );
    let mut tx = f.db.store.workspace(f.org, young).await?;
    let untouched: bool = sqlx::query_scalar(
        "SELECT bool_or(deleted_at IS NULL AND kind = 'table') \
                AND bool_or(purge_after > now() + interval '19 days') AND bool_or(purge_requested_at IS NOT NULL) \
         FROM objects",
    )
    .fetch_one(&mut *tx)
    .await?;
    drop(tx);
    assert!(untouched);

    // A second run does not move the times, or the trash purge would never see them due.
    let times = "SELECT array_agg(purge_after::text ORDER BY id) FROM objects";
    let mut tx = f.db.store.workspace(f.org, due).await?;
    let first: Vec<String> = sqlx::query_scalar(times).fetch_one(&mut *tx).await?;
    drop(tx);
    f.run(&job).await?;
    let mut tx = f.db.store.workspace(f.org, due).await?;
    let second: Vec<String> = sqlx::query_scalar(times).fetch_one(&mut *tx).await?;
    drop(tx);
    assert_eq!(first, second);

    files_deleted(&f, due).await?;
    f.run(&job).await?;
    for table in ["objects", "schemas", "catalogs"] {
        assert_eq!(f.count(due, table).await?, 0, "{table}");
    }
    Ok(())
}

/// Answers with the next of its answers and then with its last one, and keeps the workspaces it was asked for.
struct Folders(Mutex<Vec<Emptied>>, Mutex<Vec<Uuid>>);

impl WorkspaceFolders for Folders {
    fn empty<'a>(
        &'a self,
        _: &'a mut PgConnection,
        _: Uuid,
        workspace_id: Uuid,
    ) -> BoxFuture<'a, Result<Emptied, StoreError>> {
        self.1
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(workspace_id);
        let mut answers = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let next = if answers.len() > 1 {
            answers.pop()
        } else {
            answers.first().copied()
        };
        drop(answers);
        Box::pin(async move { Ok(next.unwrap_or(Emptied::Held)) })
    }
}

/// The folders go after the last object with files and before the rows, and nobody asks for them once the rows are gone.
#[tokio::test]
async fn the_workspaces_own_folders_go_just_before_its_last_rows() -> TestResult {
    let f = Fixture::new().await?;
    let ws = f.workspace("folders", "-1 day").await?;
    let young = f.workspace("young", "1 day").await?;
    fill(&f, ws, true).await?;
    fill(&f, young, false).await?;
    // From the last to the first.
    let folders = Arc::new(Folders(
        Mutex::new(vec![Emptied::Done, Emptied::More, Emptied::Held]),
        Mutex::default(),
    ));
    let asked = || {
        folders
            .1
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    };
    let (job, _) = job();
    let job = job.with_folders(Some(Arc::clone(&folders) as _));
    f.run(&job).await?;
    assert_eq!(asked(), Vec::<Uuid>::new(), "its table has files");

    files_deleted(&f, ws).await?;
    f.run(&job).await?;
    assert_eq!(asked(), [ws]);
    assert_eq!(f.count(ws, "catalogs").await?, 1, "held");

    f.run(&job).await?;
    assert_eq!(f.count(ws, "catalogs").await?, 0);
    let all = asked();
    assert!(all.len() >= 3 && !all.contains(&young), "{all:?}");
    f.run(&job).await?;
    assert_eq!(asked(), all);
    Ok(())
}

#[tokio::test]
async fn a_legal_hold_holds_the_whole_workspace_until_it_is_lifted() -> TestResult {
    let f = Fixture::new().await?;
    let ws = f.workspace("held", "-1 day").await?;
    fill(&f, ws, false).await?;
    let mut tx = f.db.store.organization(f.org).await?;
    sqlx::query(
        "INSERT INTO legal_holds (org_id, id, reason, set_by) VALUES ($1, gen_random_uuid(), 'case', 'op')",
    )
    .bind(f.org)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let (job, held) = job();
    f.run(&job).await?;
    assert_eq!(f.count(ws, "saved_queries").await?, 2);
    assert!(said(&held)[0].contains("legal hold"));
    let mut tx = f.db.store.organization(f.org).await?;
    sqlx::query("UPDATE legal_holds SET lifted_at = now()")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    f.run(&job).await?;
    assert_eq!(f.count(ws, "saved_queries").await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_notebook_snapshot_stays_as_long_as_a_file_it_may_name() -> TestResult {
    let f = Fixture::new().await?;
    let ws = f.workspace("snapshot", "-1 day").await?;
    fill(&f, ws, true).await?;
    let mut tx = f.db.store.workspace(f.org, ws).await?;
    sqlx::query(
        "INSERT INTO notebook_snapshots (org_id, workspace_id, file_id, object, file_version, written_by) \
         VALUES ($1, $2, gen_random_uuid(), 'o', gen_random_uuid(), $3)",
    )
    .bind(f.org)
    .bind(ws)
    .bind(f.person)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let (job, _) = job();
    f.run(&job).await?;
    assert_eq!(f.count(ws, "saved_queries").await?, 0);
    assert_eq!(f.count(ws, "notebook_snapshots").await?, 1);
    files_deleted(&f, ws).await?;
    f.run(&job).await?;
    assert_eq!(f.count(ws, "notebook_snapshots").await?, 0);
    Ok(())
}

#[tokio::test]
async fn usage_hours_that_are_not_final_hold_the_workspace() -> TestResult {
    let f = Fixture::new().await?;
    let ws = f.workspace("usage", "-1 day").await?;
    fill(&f, ws, false).await?;
    let (compute, member) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = f.db.store.workspace(f.org, ws).await?;
    // Ran for one whole hour, and stopped just before this one.
    sqlx::query(
        "INSERT INTO compute_intervals (org_id, workspace_id, id, compute_id, compute_name, member_id, size, \
         started_at, stopped_at, billable, bill_reason) VALUES ($1, $2, gen_random_uuid(), $3, 'c', $4, 's', \
         date_trunc('hour', now(), 'UTC') - interval '1 hour', date_trunc('hour', now(), 'UTC'), true, 'normal')",
    )
    .bind(f.org)
    .bind(ws)
    .bind(compute)
    .bind(member)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let (job, held) = job();
    f.run(&job).await?;
    assert_eq!(f.count(ws, "compute_intervals").await?, 1);
    assert_eq!(f.count(ws, "saved_queries").await?, 2);
    assert!(said(&held)[0].contains("not final"));
    let mut tx = f.db.store.workspace(f.org, ws).await?;
    sqlx::query(
        "INSERT INTO usage_hour_state (org_id, workspace_id, compute_id, member_id, hour_start, state, \
         declared_keys, input) VALUES ($1, $2, $3, $4, date_trunc('hour', now(), 'UTC') - interval '1 hour', \
         'final', '{}', '{}')",
    )
    .bind(f.org)
    .bind(ws)
    .bind(compute.to_string())
    .bind(member.to_string())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    f.run(&job).await?;
    assert_eq!(f.count(ws, "compute_intervals").await?, 0);
    assert_eq!(f.count(ws, "saved_queries").await?, 0);
    Ok(())
}
