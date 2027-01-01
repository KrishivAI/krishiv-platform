// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The life of a replication slot that the platform makes, on a real store: a crash after each step, a source that
//! does not answer, a slot that is not ours, a lost one, and two pipelines on one source.

use std::error::Error;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use jiff::Timestamp;
use krishiv_platform_api::Caller;
use krishiv_platform_catalog::connections::{
    ConnectionRights, Connections, RightsFuture, RightsView,
};
use krishiv_platform_catalog::context::store::{Author, Tenant};
use krishiv_platform_catalog::slots::life::{
    self, DropEnd, Dropping, NewSlot, Permission, SLOT_LOST, SLOT_ORPHANED, SOURCE_ALREADY_READ,
};
use krishiv_platform_catalog::slots::monitor::{self, ReadEnd};
use krishiv_platform_catalog::slots::tasks::{DropTask, ReadTask, SetupTask, SourceTasks};
use krishiv_platform_catalog::slots::{Reading, WalStatus};
use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{ApiError, ErrorCode};
use sqlx::PgConnection;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const SERVER: &str = "7412345678901234567";

/// Nobody has a right here: these tests call no route.
struct Nobody;

impl ConnectionRights for Nobody {
    fn hold<'a>(&'a self, _: &'a mut TenantTx, _: &'a Caller, _: Uuid) -> RightsFuture<'a, ()> {
        Box::pin(async { Err(StoreError::Refused("no rights here".into())) })
    }

    fn view<'a>(
        &'a self,
        _: &'a mut TenantTx,
        _: &'a Caller,
        _: Uuid,
    ) -> RightsFuture<'a, Box<dyn RightsView>> {
        Box::pin(async { Err(StoreError::Refused("no rights here".into())) })
    }

    fn purge<'a>(
        &'a self,
        _: &'a mut PgConnection,
        _: Uuid,
        _: Uuid,
        _: Uuid,
    ) -> RightsFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}

/// Keeps what was asked. With `broken`, asking fails as it does when the store is gone.
#[derive(Default)]
struct Asked {
    drops: Mutex<Vec<DropTask>>,
    reads: Mutex<Vec<ReadTask>>,
    broken: AtomicBool,
}

impl Asked {
    fn drops(&self) -> Vec<DropTask> {
        self.drops.lock().map(|d| d.clone()).unwrap_or_default()
    }

    fn reads(&self) -> Vec<ReadTask> {
        self.reads.lock().map(|r| r.clone()).unwrap_or_default()
    }

    fn break_it(&self, broken: bool) {
        self.broken.store(broken, Ordering::SeqCst);
    }
}

impl SourceTasks for Asked {
    fn ready(&self) -> bool {
        true
    }

    fn drop_slot<'a>(
        &'a self,
        _: &'a mut TenantTx,
        _: Tenant,
        task: &'a DropTask,
    ) -> RightsFuture<'a, ()> {
        Box::pin(async move {
            if self.broken.load(Ordering::SeqCst) {
                return Err(StoreError::Refused("broken".into()));
            }
            if let Ok(mut drops) = self.drops.lock() {
                drops.push(task.clone());
            }
            Ok(())
        })
    }

    fn check_setup<'a>(
        &'a self,
        _: &'a mut TenantTx,
        _: Tenant,
        _: &'a SetupTask<'a>,
    ) -> RightsFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn read_slot<'a>(
        &'a self,
        _: &'a mut TenantTx,
        _: Tenant,
        task: &'a ReadTask,
    ) -> RightsFuture<'a, ()> {
        Box::pin(async move {
            if let Ok(mut reads) = self.reads.lock() {
                reads.push(task.clone());
            }
            Ok(())
        })
    }
}

/// A workspace with a connection to a source.
struct World {
    db: TestDb,
    at: Tenant,
    who: Uuid,
    connection: Uuid,
    pipeline: Uuid,
    asked: Arc<Asked>,
}

/// What a test looks at in a slot's row.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
struct Seen {
    state: String,
    orphan_cause: Option<String>,
    orphan_field: Option<String>,
    drop_task_id: Option<Uuid>,
    drop_attempts: i32,
    again: bool,
}

impl World {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let [org_id, workspace_id, who, connection, pipeline] =
            std::array::from_fn(|_| Uuid::new_v4());
        let mut tx = db.store.organization(org_id).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
            .bind(org_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1::uuid::text)")
            .bind(workspace_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, 'w', 'w', $2::text, 'local')",
        )
        .bind(org_id)
        .bind(workspace_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             VALUES ($1, $2, 'person', 'p', 'p', 'p@example.com', 'p@example.com')",
        )
        .bind(org_id)
        .bind(who)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let world = Self {
            db,
            at: Tenant {
                org_id,
                workspace_id,
            },
            who,
            connection,
            pipeline,
            asked: Arc::default(),
        };
        let mut tx = world.tx().await?;
        sqlx::query(
            "INSERT INTO connections (org_id, workspace_id, id, name, name_key, kind, options, owner_id, \
             database_identity, created_by) VALUES ($1, $2, $3, 'shop', 'shop', 'postgres', \
             '{\"host\": \"db.example.com\", \"port\": 5432, \"database\": \"shop\", \"user\": \"reader\"}', $4, \
             'db.example.com:5432/shop', $4)",
        )
        .bind(org_id)
        .bind(workspace_id)
        .bind(connection)
        .bind(who)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(world)
    }

    async fn tx(&self) -> Result<TenantTx, Box<dyn Error>> {
        Ok(self
            .db
            .store
            .workspace(self.at.org_id, self.at.workspace_id)
            .await?)
    }

    fn by(&self) -> Author {
        Author {
            org_id: self.at.org_id,
            workspace_id: self.at.workspace_id,
            principal_id: self.who,
        }
    }

    fn sweeper(&self) -> Connections {
        Connections::new(self.db.store.clone(), Arc::new(Nobody))
            .with_source_tasks(self.asked.clone())
    }

    fn slot_of(&self, pipeline: Uuid) -> NewSlot {
        NewSlot {
            connection_id: self.connection,
            pipeline_id: pipeline,
            slot_name: format!("krishiv_{}", pipeline.simple()),
            publication: format!("krishiv_{}", pipeline.simple()),
            managed_publication: true,
            server: "db.example.com:5432".into(),
            database: "shop".into(),
            tables: vec!["public.orders".into()],
            wal_limit_bytes: None,
            system_identifier: None,
        }
    }

    async fn reserve(&self, new: &NewSlot) -> Result<Result<Uuid, ApiError>, Box<dyn Error>> {
        let mut tx = self.tx().await?;
        let made = life::reserve(&mut tx, self.by(), new).await;
        if made.is_ok() {
            tx.commit().await?;
        } else {
            tx.rollback().await?;
        }
        Ok(made)
    }

    /// A slot that an update has made.
    async fn made(&self) -> Result<Uuid, Box<dyn Error>> {
        let id = self.reserve(&self.slot_of(self.pipeline)).await??;
        assert_eq!(self.start(id).await??, Permission::CreateConfirmed);
        self.report_made(id, false).await?;
        Ok(id)
    }

    async fn start(&self, id: Uuid) -> Result<Result<Permission, ApiError>, Box<dyn Error>> {
        let mut tx = self.tx().await?;
        let permission = life::starting(&mut tx, self.at, id).await;
        tx.commit().await?;
        Ok(permission)
    }

    async fn report_made(&self, id: Uuid, resumed: bool) -> TestResult {
        let mut tx = self.tx().await?;
        life::made(&mut tx, self.at, id, self.who, SERVER, resumed).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn refuse(&self, id: Uuid) -> TestResult {
        let mut tx = self.tx().await?;
        life::creation_refused(&mut tx, self.at, id).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn begin_drop(&self, id: Uuid) -> Result<Dropping, Box<dyn Error>> {
        let mut tx = self.tx().await?;
        let dropping = life::begin_drop(&mut tx, self.at, id, self.who).await?;
        tx.commit().await?;
        Ok(dropping)
    }

    /// One pass of the loop, and the drop it asked for, if any.
    async fn sweep(&self) -> Result<Option<DropTask>, Box<dyn Error>> {
        let before = self.asked.drops().len();
        let swept = self.sweeper().sweep_drops().await?;
        assert!(swept.failed.is_empty(), "{:?}", swept.failed);
        let asked = self.asked.drops();
        assert!(asked.len() <= before + 1, "one drop at a time");
        Ok(asked.get(before).cloned())
    }

    /// A worker takes the drop.
    async fn take(&self, task: &DropTask) -> Result<bool, Box<dyn Error>> {
        let mut tx = self.tx().await?;
        let runs = life::hand_out_drop(&mut tx, self.at, task.slot_id, task.task_id).await?;
        tx.commit().await?;
        Ok(runs.is_some())
    }

    async fn end(&self, task: &DropTask, end: &DropEnd) -> Result<bool, Box<dyn Error>> {
        let mut tx = self.tx().await?;
        let held = life::end_drop(&mut tx, self.at, task.slot_id, task.task_id, end).await?;
        tx.commit().await?;
        Ok(held)
    }

    async fn seen(&self, id: Uuid) -> Result<Option<Seen>, Box<dyn Error>> {
        let mut tx = self.tx().await?;
        let seen = sqlx::query_as(
            "SELECT state, orphan_cause, orphan_field, drop_task_id, drop_attempts, \
             next_drop_at IS NOT NULL AS again FROM cdc_slots WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(seen)
    }

    async fn state(&self, id: Uuid) -> Result<String, Box<dyn Error>> {
        Ok(self.seen(id).await?.ok_or("the slot has no row")?.state)
    }

    /// Runs `sql`, a change with `$1` = the slot, to let time pass for it.
    async fn change(&self, sql: &'static str, id: Uuid) -> TestResult {
        let mut tx = self.tx().await?;
        sqlx::query(sql).bind(id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn due_now(&self, id: Uuid) -> TestResult {
        self.change(
            "UPDATE cdc_slots SET next_drop_at = now() WHERE id = $1 AND next_drop_at IS NOT NULL",
            id,
        )
        .await
    }

    /// The states of the operations of the drops, oldest first.
    async fn operations(&self) -> Result<Vec<String>, Box<dyn Error>> {
        let mut tx = self.tx().await?;
        let rows = sqlx::query_scalar(
            "SELECT state FROM operations WHERE kind = 'cdc_slot.drop' ORDER BY created_at, id",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(rows)
    }

    async fn count(&self, sql: &'static str, text: &str) -> Result<i64, Box<dyn Error>> {
        let mut tx = self.tx().await?;
        let count = sqlx::query_scalar(sql)
            .bind(text)
            .fetch_one(&mut *tx)
            .await?;
        tx.rollback().await?;
        Ok(count)
    }

    async fn audited(&self, action: &str) -> Result<i64, Box<dyn Error>> {
        self.count(
            "SELECT count(*) FROM audit_records WHERE action = $1",
            action,
        )
        .await
    }

    async fn told(&self, kind: &str) -> Result<i64, Box<dyn Error>> {
        self.count("SELECT count(*) FROM outbox WHERE type = $1", kind)
            .await
    }

    async fn read(&self, id: Uuid, end: &ReadEnd, now: Timestamp) -> TestResult {
        let mut tx = self.tx().await?;
        monitor::record(&mut tx, self.at, id, end, now).await?;
        tx.commit().await?;
        Ok(())
    }
}

fn reading(wal_status: WalStatus) -> ReadEnd {
    ReadEnd::Read {
        reading: Reading {
            active: true,
            wal_status: Some(wal_status),
            invalidated: false,
            safe_wal_size: (wal_status != WalStatus::Lost).then_some(900 << 20),
            bound: Some(1 << 30),
            retained: 1 << 20,
            written: 5 << 30,
        },
        confirmed_lsn: Some("0/16B3748".into()),
    }
}

fn class(error: &ApiError) -> Option<&str> {
    error.class()
}

#[tokio::test]
async fn a_slot_is_made_once_and_dropped_when_its_drop_is_confirmed() -> TestResult {
    let w = World::new().await?;
    let id = w.made().await?;
    assert_eq!(w.state(id).await?, "created");
    // The report comes again: nothing is recorded twice.
    w.report_made(id, false).await?;
    assert_eq!(w.audited("cdc_slot.create").await?, 1);
    assert_eq!(w.start(id).await??, Permission::Existing);

    assert_eq!(w.begin_drop(id).await?, Dropping::Due);
    let task = w.sweep().await?.ok_or("no drop was asked")?;
    assert_eq!(task.system_identifier, SERVER);
    assert_eq!(task.database, "shop");
    assert!(task.publication);
    assert_eq!(task.by, w.who);
    assert!(
        w.sweep().await?.is_none(),
        "a drop that runs is not asked again"
    );
    let done = DropEnd::Done {
        confirmed_lsn: Some("0/1".into()),
    };
    assert!(w.end(&task, &done).await?);
    assert_eq!(w.seen(id).await?, None);
    assert_eq!(w.operations().await?, ["succeeded"]);
    // The report comes again after the row is gone.
    assert!(!w.end(&task, &done).await?);
    Ok(())
}

#[tokio::test]
async fn a_creation_that_did_not_report_goes_on_and_is_recorded_as_resumed() -> TestResult {
    let w = World::new().await?;
    let id = w.reserve(&w.slot_of(w.pipeline)).await??;
    // A crash before the permission is kept: the next start is a first one.
    let mut tx = w.tx().await?;
    assert_eq!(
        life::starting(&mut tx, w.at, id).await?,
        Permission::CreateConfirmed
    );
    tx.rollback().await?;
    assert_eq!(w.start(id).await??, Permission::CreateConfirmed);
    // A crash after it: the objects may be there.
    assert_eq!(w.start(id).await??, Permission::ResumeCreation);
    w.report_made(id, true).await?;
    w.report_made(id, true).await?;
    assert_eq!(w.audited("cdc_slot.create").await?, 1);
    let resumed = w
        .count(
            "SELECT count(*) FROM audit_records WHERE action = 'cdc_slot.create' \
             AND details ->> 'resumed' = $1",
            "true",
        )
        .await?;
    assert_eq!(resumed, 1);
    Ok(())
}

#[tokio::test]
async fn what_had_the_name_before_is_never_dropped() -> TestResult {
    let w = World::new().await?;
    let id = w.reserve(&w.slot_of(w.pipeline)).await??;
    w.start(id).await??;
    w.refuse(id).await?;
    // Nothing of ours is on the source, so the record goes and no drop is asked.
    assert_eq!(w.begin_drop(id).await?, Dropping::Forgotten);
    assert_eq!(w.seen(id).await?, None);
    assert!(w.sweep().await?.is_none());

    // After a refusal another update had the permission and did not report: either may have made what is there.
    let id = w.reserve(&w.slot_of(w.pipeline)).await??;
    w.start(id).await??;
    w.refuse(id).await?;
    assert_eq!(w.start(id).await??, Permission::CreateConfirmed);
    assert_eq!(w.begin_drop(id).await?, Dropping::Orphaned);
    let seen = w.seen(id).await?.ok_or("no row")?;
    assert_eq!(seen.orphan_cause.as_deref(), Some("not_ours"));
    assert!(!seen.again);
    assert!(w.sweep().await?.is_none());
    // Asking once more does not change that.
    assert_eq!(w.begin_drop(id).await?, Dropping::Orphaned);
    assert!(w.sweep().await?.is_none());
    Ok(())
}

#[tokio::test]
async fn a_slot_that_no_update_was_allowed_to_make_is_forgotten() -> TestResult {
    let w = World::new().await?;
    let id = w.reserve(&w.slot_of(w.pipeline)).await??;
    assert_eq!(w.begin_drop(id).await?, Dropping::Forgotten);
    assert_eq!(w.seen(id).await?, None);
    Ok(())
}

#[tokio::test]
async fn a_slot_on_an_unknown_server_waits_for_a_person() -> TestResult {
    let w = World::new().await?;
    let id = w.reserve(&w.slot_of(w.pipeline)).await??;
    w.start(id).await??;
    assert_eq!(w.begin_drop(id).await?, Dropping::Due);
    assert!(w.sweep().await?.is_none());
    let seen = w.seen(id).await?.ok_or("no row")?;
    assert_eq!(seen.state, "orphaned");
    assert_eq!(seen.orphan_cause.as_deref(), Some("check_refused"));
    assert_eq!(seen.orphan_field.as_deref(), Some("system_identifier"));
    assert!(!seen.again);
    Ok(())
}

#[tokio::test]
async fn a_drop_survives_a_crash_between_each_two_steps() -> TestResult {
    let w = World::new().await?;
    let id = w.made().await?;
    // Before the confirmation is kept: nothing is due.
    let mut tx = w.tx().await?;
    life::begin_drop(&mut tx, w.at, id, w.who).await?;
    tx.rollback().await?;
    assert!(w.sweep().await?.is_none());
    assert_eq!(w.state(id).await?, "created");

    // After it, while the drop is asked: neither the task's hold nor its operation is kept.
    w.begin_drop(id).await?;
    w.asked.break_it(true);
    let swept = w.sweeper().sweep_drops().await?;
    assert_eq!((swept.done, swept.failed.len()), (0, 1));
    assert_eq!(w.seen(id).await?.ok_or("no row")?.drop_task_id, None);
    assert!(w.operations().await?.is_empty());
    w.asked.break_it(false);

    // After it was asked, and the worker is gone: it is asked again, and the first one has no hold any more.
    let first = w.sweep().await?.ok_or("no drop was asked")?;
    w.change(
        "UPDATE cdc_slots SET drop_started_at = now() - interval '301 seconds' WHERE id = $1",
        id,
    )
    .await?;
    let second = w
        .sweep()
        .await?
        .ok_or("the lost drop was not asked again")?;
    assert_ne!(first.task_id, second.task_id);
    let done = DropEnd::Done {
        confirmed_lsn: None,
    };
    assert!(!w.end(&first, &done).await?);
    assert_eq!(w.state(id).await?, "dropping");

    // After the slot is dropped, before the report is kept: the next try finds nothing, and that is the end.
    let mut tx = w.tx().await?;
    assert!(life::end_drop(&mut tx, w.at, id, second.task_id, &done).await?);
    tx.rollback().await?;
    assert_eq!(w.state(id).await?, "dropping");
    assert!(w.end(&second, &done).await?);
    assert_eq!(w.seen(id).await?, None);
    assert_eq!(w.operations().await?, ["failed", "succeeded"]);
    Ok(())
}

#[tokio::test]
async fn a_slot_that_an_unreported_update_may_have_made_is_never_forgotten() -> TestResult {
    let w = World::new().await?;
    // The second update got the permission as the first one did not report, and the third one as the second did not.
    let id = w.reserve(&w.slot_of(w.pipeline)).await??;
    assert_eq!(w.start(id).await??, Permission::CreateConfirmed);
    assert_eq!(w.start(id).await??, Permission::ResumeCreation);
    // What is there does not agree with the record, yet one of them may have made it.
    w.refuse(id).await?;
    assert_eq!(w.begin_drop(id).await?, Dropping::Orphaned);
    let seen = w.seen(id).await?.ok_or("no row")?;
    assert_eq!(seen.orphan_cause.as_deref(), Some("not_ours"));
    w.change("DELETE FROM cdc_slots WHERE id = $1", id).await?;

    // Refused, allowed again without a report, allowed once more, and refused again.
    let id = w.reserve(&w.slot_of(w.pipeline)).await??;
    w.start(id).await??;
    w.refuse(id).await?;
    w.start(id).await??;
    w.start(id).await??;
    w.refuse(id).await?;
    assert_eq!(w.begin_drop(id).await?, Dropping::Orphaned);
    assert!(w.seen(id).await?.is_some());
    Ok(())
}

#[tokio::test]
async fn a_late_report_names_the_server_of_a_slot_on_its_way_out() -> TestResult {
    let w = World::new().await?;
    let id = w.reserve(&w.slot_of(w.pipeline)).await??;
    w.start(id).await??;
    w.begin_drop(id).await?;
    assert!(w.sweep().await?.is_none(), "the server is not known");
    assert_eq!(w.state(id).await?, "orphaned");
    w.report_made(id, false).await?;
    w.report_made(id, false).await?;
    assert_eq!(w.audited("cdc_slot.create").await?, 1);
    let task = w.sweep().await?.ok_or("the drop is due again")?;
    assert_eq!(task.system_identifier, SERVER);
    Ok(())
}

#[tokio::test]
async fn a_drop_that_waited_for_a_worker_has_its_whole_time_from_then() -> TestResult {
    let w = World::new().await?;
    let id = w.made().await?;
    w.begin_drop(id).await?;
    let first = w.sweep().await?.ok_or("no drop")?;
    let waited =
        "UPDATE cdc_slots SET drop_started_at = now() - interval '299 seconds' WHERE id = $1";
    w.change(waited, id).await?;
    assert!(w.take(&first).await?);
    // Two seconds later it would be lost if the time counted from the question.
    let later = "UPDATE cdc_slots SET drop_started_at = drop_started_at - interval '2 seconds' WHERE id = $1";
    w.change(later, id).await?;
    assert!(w.sweep().await?.is_none());
    let lost =
        "UPDATE cdc_slots SET drop_started_at = now() - interval '301 seconds' WHERE id = $1";
    w.change(lost, id).await?;
    let second = w
        .sweep()
        .await?
        .ok_or("the lost drop was not asked again")?;
    assert!(!w.take(&first).await?, "the lost one never starts");
    assert!(w.take(&second).await?);
    assert!(!w.take(&second).await?, "handed out once");
    let done = DropEnd::Done {
        confirmed_lsn: None,
    };
    assert!(w.end(&second, &done).await?);
    assert!(!w.take(&second).await?);
    Ok(())
}

#[tokio::test]
async fn an_orphan_that_nothing_tries_again_is_told_again() -> TestResult {
    let w = World::new().await?;
    let id = w.made().await?;
    w.begin_drop(id).await?;
    let task = w.sweep().await?.ok_or("no drop")?;
    let end = DropEnd::Differs("plugin".into());
    assert!(w.end(&task, &end).await?);
    assert_eq!(w.told("cdc_slot.orphaned").await?, 1);
    w.sweep().await?;
    assert_eq!(w.told("cdc_slot.orphaned").await?, 1);
    let long_ago = "UPDATE cdc_slots SET orphan_told_at = now() - interval '7 hours' WHERE id = $1";
    w.change(long_ago, id).await?;
    assert!(w.sweep().await?.is_none(), "nothing is dropped for it");
    w.sweep().await?;
    assert_eq!(w.told("cdc_slot.orphaned").await?, 2);
    let seen = w.seen(id).await?.ok_or("no row")?;
    assert_eq!(seen.orphan_cause.as_deref(), Some("check_refused"));
    assert!(!seen.again);
    Ok(())
}

#[tokio::test]
async fn a_record_that_nothing_used_takes_what_the_next_deploy_asks_for() -> TestResult {
    let w = World::new().await?;
    let first = w.reserve(&w.slot_of(w.pipeline)).await??;
    let mut other = w.slot_of(w.pipeline);
    other.publication = "orders_changes".into();
    other.managed_publication = false;
    let second = w.reserve(&other).await??;
    assert_ne!(second, first);
    assert!(w.seen(first).await?.is_none());
    let publication = "SELECT count(*) FROM cdc_slots WHERE publication = $1";
    assert_eq!(w.count(publication, "orders_changes").await?, 1);

    // An update may have made this one, so the record stays what it was made with.
    w.start(second).await??;
    assert_eq!(w.reserve(&w.slot_of(w.pipeline)).await??, second);
    assert_eq!(w.count(publication, "orders_changes").await?, 1);
    Ok(())
}

#[tokio::test]
async fn a_slot_is_not_recorded_for_a_server_or_database_that_the_connection_left() -> TestResult {
    let w = World::new().await?;
    let new = w.slot_of(w.pipeline);
    let database = NewSlot {
        database: "another".into(),
        ..new.clone()
    };
    let host = NewSlot {
        server: "db2.example.com:5432".into(),
        ..new.clone()
    };
    let port = NewSlot {
        server: "db.example.com:5433".into(),
        ..new.clone()
    };
    for left in [database, host, port] {
        let refused = w.reserve(&left).await?;
        assert_eq!(
            refused.err().map(|error| error.code()),
            Some(ErrorCode::Conflict),
            "{left:?}"
        );
    }
    w.reserve(&new).await??;
    Ok(())
}

#[tokio::test]
async fn a_source_that_does_not_answer_is_tried_again_and_told_once_in_six_hours() -> TestResult {
    let w = World::new().await?;
    let id = w.made().await?;
    w.begin_drop(id).await?;
    let task = w.sweep().await?.ok_or("no drop")?;
    assert!(w.end(&task, &DropEnd::Unreachable).await?);
    let seen = w.seen(id).await?.ok_or("no row")?;
    assert_eq!(seen.state, "orphaned");
    assert_eq!(seen.orphan_cause.as_deref(), Some("unreachable"));
    assert!(seen.again);
    assert!(w.sweep().await?.is_none(), "not before its time");
    assert_eq!(w.told("cdc_slot.orphaned").await?, 1);

    w.due_now(id).await?;
    let task = w.sweep().await?.ok_or("no second try")?;
    assert!(w.end(&task, &DropEnd::Unreachable).await?);
    assert_eq!(w.told("cdc_slot.orphaned").await?, 1);
    w.change(
        "UPDATE cdc_slots SET orphan_told_at = now() - interval '7 hours', next_drop_at = now() WHERE id = $1",
        id,
    )
    .await?;
    let task = w.sweep().await?.ok_or("no third try")?;
    assert!(w.end(&task, &DropEnd::Unreachable).await?);
    assert_eq!(w.told("cdc_slot.orphaned").await?, 2);

    // A deploy or a start meanwhile is refused by name.
    let refused = w.reserve(&w.slot_of(w.pipeline)).await?;
    assert_eq!(refused.as_ref().err().and_then(class), Some(SLOT_ORPHANED));
    assert_eq!(
        w.start(id).await?.as_ref().err().and_then(class),
        Some(SLOT_ORPHANED)
    );

    // The source is back.
    w.due_now(id).await?;
    let task = w.sweep().await?.ok_or("no fourth try")?;
    let done = DropEnd::Done {
        confirmed_lsn: None,
    };
    assert!(w.end(&task, &done).await?);
    assert_eq!(w.seen(id).await?, None);
    w.reserve(&w.slot_of(w.pipeline)).await??;
    Ok(())
}

#[tokio::test]
async fn an_install_that_reaches_no_source_keeps_the_orphan() -> TestResult {
    let w = World::new().await?;
    let id = w.made().await?;
    w.begin_drop(id).await?;
    let alone = Connections::new(w.db.store.clone(), Arc::new(Nobody));
    let swept = alone.sweep_drops().await?;
    assert_eq!((swept.done, swept.failed.len()), (1, 0));
    let seen = w.seen(id).await?.ok_or("no row")?;
    assert_eq!(seen.orphan_cause.as_deref(), Some("unreachable"));
    assert!(seen.again);
    assert!(w.operations().await?.is_empty());
    assert_eq!(alone.sweep_checks().await?.done, 0);
    Ok(())
}

#[tokio::test]
async fn a_slot_that_differs_is_left_alone_until_a_person_asks() -> TestResult {
    let w = World::new().await?;
    let id = w.made().await?;
    w.begin_drop(id).await?;
    let task = w.sweep().await?.ok_or("no drop")?;
    let end = DropEnd::Differs("system_identifier".into());
    assert!(w.end(&task, &end).await?);
    let seen = w.seen(id).await?.ok_or("no row")?;
    assert_eq!(seen.orphan_cause.as_deref(), Some("check_refused"));
    assert_eq!(seen.orphan_field.as_deref(), Some("system_identifier"));
    assert!(!seen.again);
    assert!(w.sweep().await?.is_none());
    assert_eq!(w.operations().await?, ["failed"]);
    Ok(())
}

#[tokio::test]
async fn a_reader_is_waited_for_ten_times_before_a_person_is_told() -> TestResult {
    let w = World::new().await?;
    let id = w.made().await?;
    w.begin_drop(id).await?;
    for failed in 1..=10 {
        w.due_now(id).await?;
        let task = w.sweep().await?.ok_or("no drop")?;
        assert!(w.end(&task, &DropEnd::InUse).await?);
        let seen = w.seen(id).await?.ok_or("no row")?;
        assert_eq!(
            (seen.state.as_str(), seen.drop_attempts),
            ("dropping", failed)
        );
        assert_eq!(w.told("cdc_slot.orphaned").await?, 0);
    }
    w.due_now(id).await?;
    let task = w.sweep().await?.ok_or("no drop")?;
    assert!(w.end(&task, &DropEnd::InUse).await?);
    let seen = w.seen(id).await?.ok_or("no row")?;
    assert_eq!(seen.orphan_cause.as_deref(), Some("in_use"));
    assert!(seen.again);
    assert_eq!(w.told("cdc_slot.orphaned").await?, 1);
    Ok(())
}

#[tokio::test]
async fn one_pipeline_reads_a_source() -> TestResult {
    let w = World::new().await?;
    let id = w.made().await?;
    let other = w.slot_of(Uuid::new_v4());
    let refused = w.reserve(&other).await?.err().ok_or("two readers")?;
    assert_eq!(class(&refused), Some(SOURCE_ALREADY_READ));
    let mut tx = w.tx().await?;
    let facts = life::source_facts(&mut tx, w.at, w.connection, other.pipeline_id).await?;
    assert_eq!(facts.read_by, Some(w.pipeline));
    assert_eq!(facts.server, "db.example.com:5432");
    let server = life::server_of(&mut tx, w.at, w.connection).await?;
    assert_eq!(server, Some(facts.server));
    let own = life::source_facts(&mut tx, w.at, w.connection, w.pipeline).await?;
    assert_eq!(own.read_by, None);
    tx.rollback().await?;
    // The next deploy of the same pipeline keeps the slot.
    assert_eq!(w.reserve(&w.slot_of(w.pipeline)).await??, id);
    // A slot on its way out reads nothing.
    w.begin_drop(id).await?;
    w.reserve(&other).await??;
    Ok(())
}

#[tokio::test]
async fn two_deploys_at_once_make_one_reader() -> TestResult {
    let w = World::new().await?;
    let (one, two) = (w.slot_of(Uuid::new_v4()), w.slot_of(Uuid::new_v4()));
    let (a, b) = tokio::join!(w.reserve(&one), w.reserve(&two));
    let (a, b) = (a?, b?);
    assert!(a.is_ok() != b.is_ok(), "{a:?} {b:?}");
    let refused = a.err().or(b.err()).ok_or("none was refused")?;
    assert_eq!(class(&refused), Some(SOURCE_ALREADY_READ));
    Ok(())
}

#[tokio::test]
async fn a_lost_slot_stays_lost_and_stops_the_pipeline() -> TestResult {
    let w = World::new().await?;
    let id = w.made().await?;
    let mut tx = w.tx().await?;
    life::reading(&mut tx, w.at, id, true).await?;
    tx.commit().await?;
    assert_eq!(w.state(id).await?, "active");
    let start = Timestamp::now();
    w.read(id, &reading(WalStatus::Reserved), start).await?;
    assert_eq!(w.state(id).await?, "active");
    let later = start + std::time::Duration::from_mins(1);
    w.read(id, &reading(WalStatus::Lost), later).await?;
    assert_eq!(w.state(id).await?, "lost");
    assert_eq!(w.told("cdc_slot.wal_over").await?, 1);
    assert_eq!(
        w.start(id).await?.as_ref().err().and_then(class),
        Some(SLOT_LOST)
    );
    // Another slot with the name does not bring the missing changes back, and nobody is told again.
    let later = later + std::time::Duration::from_mins(1);
    w.read(id, &reading(WalStatus::Reserved), later).await?;
    let later = later + std::time::Duration::from_mins(1);
    w.read(id, &ReadEnd::Gone, later).await?;
    assert_eq!(w.state(id).await?, "lost");
    let mut tx = w.tx().await?;
    life::reading(&mut tx, w.at, id, true).await?;
    tx.commit().await?;
    assert_eq!(w.state(id).await?, "lost");
    // It is still dropped.
    assert_eq!(w.begin_drop(id).await?, Dropping::Due);
    assert!(w.sweep().await?.is_some());
    Ok(())
}

#[tokio::test]
async fn a_reading_keeps_what_was_last_seen_when_the_source_does_not_answer() -> TestResult {
    let w = World::new().await?;
    let id = w.made().await?;
    let start = Timestamp::now();
    w.read(id, &reading(WalStatus::Reserved), start).await?;
    let later = start + std::time::Duration::from_mins(1);
    w.read(id, &ReadEnd::Unread("unreachable".into()), later)
        .await?;
    // A late answer does not go before a newer one.
    w.read(id, &reading(WalStatus::Lost), start).await?;
    let mut tx = w.tx().await?;
    let row: (String, Option<i64>, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT state, retained_wal_bytes, confirmed_lsn, last_check_error FROM cdc_slots WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;
    let wanted = (
        "created".to_owned(),
        Some(1 << 20),
        Some("0/16B3748".to_owned()),
        Some("unreachable".to_owned()),
    );
    assert_eq!(row, wanted);
    Ok(())
}

#[tokio::test]
async fn a_slot_is_read_once_a_minute_and_not_while_it_is_dropped() -> TestResult {
    let w = World::new().await?;
    let id = w.reserve(&w.slot_of(w.pipeline)).await??;
    assert_eq!(w.sweeper().sweep_checks().await?.done, 0, "it is not made");
    w.start(id).await??;
    w.report_made(id, false).await?;
    let (one, two) = (w.sweeper(), w.sweeper());
    let (a, b) = tokio::join!(one.sweep_checks(), two.sweep_checks());
    a?;
    b?;
    assert_eq!(w.asked.reads().len(), 1, "two passes ask once");
    w.change(
        "UPDATE cdc_slots SET check_asked_at = now() - interval '61 seconds' WHERE id = $1",
        id,
    )
    .await?;
    assert_eq!(w.sweeper().sweep_checks().await?.done, 1);
    assert_eq!(w.asked.reads().len(), 2);
    w.change(
        "UPDATE cdc_slots SET check_asked_at = NULL WHERE id = $1",
        id,
    )
    .await?;
    w.begin_drop(id).await?;
    assert_eq!(w.sweeper().sweep_checks().await?.done, 0);
    // An answer to what was asked before the drop changes nothing.
    w.read(id, &reading(WalStatus::Lost), Timestamp::now())
        .await?;
    assert_eq!(w.state(id).await?, "dropping");
    Ok(())
}

#[tokio::test]
async fn another_workspace_reaches_no_slot() -> TestResult {
    let w = World::new().await?;
    let id = w.made().await?;
    let mut tx = w.db.store.workspace(w.at.org_id, Uuid::new_v4()).await?;
    // The transaction's workspace decides, also when the caller names the slot's own.
    assert_eq!(
        life::begin_drop(&mut tx, w.at, id, w.who).await?,
        Dropping::Forgotten
    );
    assert!(
        life::of_pipeline(&mut tx, w.at, w.pipeline)
            .await?
            .is_empty()
    );
    let done = DropEnd::Done {
        confirmed_lsn: None,
    };
    assert!(!life::end_drop(&mut tx, w.at, id, Uuid::new_v4(), &done).await?);
    tx.commit().await?;
    assert_eq!(w.state(id).await?, "created");
    Ok(())
}
