// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a person does about an orphaned replication slot, and the check of a source before a change stream: who may,
//! what is refused before anything is asked for, and what is asked of the program that reaches the source.

use std::error::Error;
use std::sync::{Arc, Mutex};

use axum::body::{Body, to_bytes};
use axum::http::Request;
use krishiv_platform_catalog::connections::RightsFuture;
use krishiv_platform_catalog::context::store::Tenant;
use krishiv_platform_catalog::slots::life;
use krishiv_platform_catalog::slots::tasks::{DropTask, ReadTask, SetupTask, SourceTasks};
use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_types::{CdcSlotId, PlatformId as _, WorkspaceId};
use serde_json::{Value, json};
use tower::ServiceExt as _;
use uuid::Uuid;

use super::{Answer, TestResult, World, code, path_of, uuid_of, world};

const SLOT: &str = "krishiv_0123456789";
const SERVER: &str = "7300000000000000001";

/// Takes every task, and keeps what was asked for.
#[derive(Debug, Default)]
struct Asked {
    drops: Mutex<Vec<DropTask>>,
    checks: Mutex<Vec<(Uuid, Uuid, Vec<String>)>>,
}

fn poisoned<T>(error: std::sync::PoisonError<T>) -> StoreError {
    StoreError::Refused(error.to_string())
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
            self.drops.lock().map_err(poisoned)?.push(task.clone());
            Ok(())
        })
    }

    fn check_setup<'a>(
        &'a self,
        _: &'a mut TenantTx,
        _: Tenant,
        task: &'a SetupTask<'a>,
    ) -> RightsFuture<'a, ()> {
        Box::pin(async move {
            let tables = task.request.tables.iter();
            let tables = tables
                .map(|t| format!("{}.{}", t.schema, t.table))
                .collect();
            self.checks
                .lock()
                .map_err(poisoned)?
                .push((task.task_id, task.connection_id, tables));
            Ok(())
        })
    }

    fn read_slot<'a>(
        &'a self,
        _: &'a mut TenantTx,
        _: Tenant,
        _: &'a ReadTask,
    ) -> RightsFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}

impl Asked {
    fn drops(&self) -> Result<Vec<DropTask>, Box<dyn Error>> {
        Ok(self.drops.lock().map_err(poisoned)?.clone())
    }

    fn checks(&self) -> Result<Vec<(Uuid, Uuid, Vec<String>)>, Box<dyn Error>> {
        Ok(self.checks.lock().map_err(poisoned)?.clone())
    }
}

/// A world with a connection of `maker` that has a role for changes, and a program that takes the tasks.
struct Cdc {
    w: World,
    asked: Arc<Asked>,
    path: String,
    connection: Uuid,
}

impl Cdc {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let mut w = world().await?;
        let asked = Arc::new(Asked::default());
        w.tasks = asked.clone();
        w.let_create().await?;
        let answer = w
            .send(
                w.maker,
                "POST",
                "connections",
                None,
                Some(json!({
                    "name": "shop", "kind": "postgres",
                    "options": {"host": "db.example.com", "database": "shop", "user": "reader",
                                "replication_user": "krishiv_cdc"},
                    "secret_refs": {"password": "main.sales.pg", "replication_password": "main.sales.pg"},
                })),
            )
            .await?;
        assert_eq!(answer.status, 201, "{}", answer.body);
        let path = path_of(&answer.body)?;
        let connection = uuid_of(&path)?;
        Ok(Self {
            w,
            asked,
            path,
            connection,
        })
    }

    /// A slot of a pipeline that could not be dropped for the reason `cause`, on `server` if that is known.
    async fn orphan(&self, cause: &str, server: Option<&str>) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::new_v4();
        let mut tx = self.w.db.store.workspace(self.w.org, self.w.ws).await?;
        sqlx::query(
            "INSERT INTO cdc_slots (org_id, workspace_id, id, connection_id, slot_name, origin, publication, \
                                    publication_mode, pipeline_id, state, system_identifier, database_name, tables, \
                                    orphaned_at, orphan_cause, drop_confirmed_by, created_by) \
             VALUES ($1, $2, $3, $4, $5, 'managed', $5, 'managed', $3, 'orphaned', $6, 'shop', \
                     '[\"public.orders\"]', now(), $7, $8, $8)",
        )
        .bind(self.w.org)
        .bind(self.w.ws)
        .bind(id)
        .bind(self.connection)
        .bind(SLOT)
        .bind(server)
        .bind(cause)
        .bind(self.w.maker)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    async fn act(
        &self,
        who: Uuid,
        slot: Uuid,
        verb: &str,
        name: &str,
    ) -> Result<Answer, Box<dyn Error>> {
        let path = format!("cdc/slots/{}:{verb}", CdcSlotId::from_uuid(slot));
        let body = json!({"slot_name": name});
        self.w.send(who, "POST", &path, None, Some(body)).await
    }

    async fn check(&self, who: Uuid, body: Value) -> Result<Answer, Box<dyn Error>> {
        let path = format!("{}:cdc-check", self.path);
        self.w.send(who, "POST", &path, None, Some(body)).await
    }

    async fn slots(&self) -> Result<i64, Box<dyn Error>> {
        self.w
            .count("SELECT count(*) FROM cdc_slots WHERE slot_name = $1", SLOT)
            .await
    }

    async fn operations(&self, kind: &str) -> Result<i64, Box<dyn Error>> {
        self.w
            .count("SELECT count(*) FROM operations WHERE kind = $1", kind)
            .await
    }

    async fn let_use(&self, who: Uuid) -> TestResult {
        self.w
            .grant(who, "USE", "", "connection", self.connection)
            .await
    }
}

fn class(answer: &Answer) -> &str {
    answer.body["error"]["class"].as_str().unwrap_or_default()
}

fn orders() -> Value {
    json!({
        "publication_name": "krishiv_orders",
        "tables": [{"schema": "public", "table": "orders"}],
    })
}

#[tokio::test]
async fn an_orphaned_slot_is_dropped_again_as_it_was_recorded() -> TestResult {
    let c = Cdc::new().await?;
    let id = c.orphan("unreachable", Some(SERVER)).await?;
    let answer = c.act(c.w.maker, id, "drop", SLOT).await?;
    assert_eq!(answer.status, 202, "{}", answer.body);
    assert_eq!(answer.body["kind"], "cdc_slot.drop");
    let asked = c.asked.drops()?;
    let [task] = asked.as_slice() else {
        return Err(format!("one drop, not {asked:?}").into());
    };
    assert_eq!((task.slot_id, task.connection_id), (id, c.connection));
    assert_eq!(
        (
            task.slot_name.as_str(),
            task.system_identifier.as_str(),
            task.database.as_str()
        ),
        (SLOT, SERVER, "shop")
    );
    assert!(task.publication);
    assert_eq!(task.by, c.w.maker);

    // It runs now, so nothing is asked twice.
    let again = c.act(c.w.maker, id, "drop", SLOT).await?;
    assert_eq!(code(&again), (409, "conflict"), "{}", again.body);
    assert_eq!(c.asked.drops()?.len(), 1);
    assert_eq!(c.slots().await?, 1);

    // A person who dropped it by hand does not wait for it: the record goes, and the operation ends.
    let handled = c.act(c.w.maker, id, "mark-handled", SLOT).await?;
    assert_eq!(handled.status, 204, "{}", handled.body);
    assert_eq!(c.slots().await?, 0);
    let open =
        "SELECT count(*) FROM operations WHERE kind = $1 AND state IN ('pending', 'running')";
    assert_eq!(c.w.count(open, "cdc_slot.drop").await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_drop_that_a_worker_has_taken_ends_before_the_record_goes() -> TestResult {
    let c = Cdc::new().await?;
    let id = c.orphan("unreachable", Some(SERVER)).await?;
    let asked = c.act(c.w.maker, id, "drop", SLOT).await?;
    assert_eq!(asked.status, 202, "{}", asked.body);
    let task = c.asked.drops()?.pop().ok_or("no drop")?;
    let at = Tenant {
        org_id: c.w.org,
        workspace_id: c.w.ws,
    };
    let mut tx = c.w.db.store.workspace(c.w.org, c.w.ws).await?;
    let taken = life::hand_out_drop(&mut tx, at, id, task.task_id).await?;
    tx.commit().await?;
    assert!(taken.is_some());
    let early = c.act(c.w.maker, id, "mark-handled", SLOT).await?;
    assert_eq!(code(&early), (409, "conflict"), "{}", early.body);
    assert_eq!(c.slots().await?, 1);
    Ok(())
}

#[tokio::test]
async fn a_connection_with_slots_keeps_its_address() -> TestResult {
    let c = Cdc::new().await?;
    c.orphan("unreachable", Some(SERVER)).await?;
    for options in [
        json!({"host": "db2.example.com"}),
        json!({"database": "crm"}),
    ] {
        let body = json!({ "options": options });
        let moved = c.w.patch(c.w.maker, &c.path, body).await?;
        assert_eq!(code(&moved), (409, "conflict"), "{}", moved.body);
    }
    let name = json!({"name": "store"});
    let renamed = c.w.patch(c.w.maker, &c.path, name).await?;
    assert_eq!(renamed.status, 200, "{}", renamed.body);
    Ok(())
}

#[tokio::test]
async fn a_repeated_request_with_the_same_key_asks_for_one_drop() -> TestResult {
    let c = Cdc::new().await?;
    let id = c.orphan("unreachable", Some(SERVER)).await?;
    let ws = WorkspaceId::from_uuid(c.w.ws);
    let uri = format!("/api/v1/w/{ws}/cdc/slots/{}:drop", CdcSlotId::from_uuid(id));
    let mut answers = Vec::new();
    for _ in 0..2 {
        let request = Request::post(&uri)
            .header("content-type", "application/json")
            .header("idempotency-key", "drop-1")
            .body(Body::from(json!({"slot_name": SLOT}).to_string()))?;
        let response = c.w.app(c.w.maker)?.oneshot(request).await?;
        let status = response.status().as_u16();
        let bytes = to_bytes(response.into_body(), 1 << 20).await?;
        answers.push((status, serde_json::from_slice::<Value>(&bytes)?));
    }
    assert_eq!(answers[0].0, 202, "{}", answers[0].1);
    assert_eq!(answers[0], answers[1]);
    assert_eq!(c.asked.drops()?.len(), 1);
    assert_eq!(c.operations("cdc_slot.drop").await?, 1);
    Ok(())
}

#[tokio::test]
async fn only_who_manages_the_connection_acts_on_its_orphan() -> TestResult {
    let c = Cdc::new().await?;
    let id = c.orphan("unreachable", Some(SERVER)).await?;
    for verb in ["drop", "mark-handled"] {
        // Who does not see the connection does not learn that the slot is there.
        let hidden = c.act(c.w.other, id, verb, SLOT).await?;
        let absent = c.act(c.w.other, Uuid::new_v4(), verb, SLOT).await?;
        assert_eq!(code(&hidden), (404, "not_found"), "{}", hidden.body);
        assert_eq!(code(&absent), (404, "not_found"), "{}", absent.body);
        assert_eq!(
            hidden.body["error"]["message"],
            absent.body["error"]["message"]
        );
    }
    c.let_use(c.w.other).await?;
    for verb in ["drop", "mark-handled"] {
        let denied = c.act(c.w.other, id, verb, SLOT).await?;
        assert_eq!(code(&denied), (403, "permission_denied"), "{}", denied.body);
        // A wrong name does not tell them more than that.
        let denied = c.act(c.w.other, id, verb, "x").await?;
        assert_eq!(code(&denied), (403, "permission_denied"), "{}", denied.body);
    }
    assert_eq!(c.asked.drops()?, []);
    assert_eq!(c.slots().await?, 1);
    Ok(())
}

#[tokio::test]
async fn the_name_must_be_typed_as_it_is() -> TestResult {
    let c = Cdc::new().await?;
    let id = c.orphan("unreachable", Some(SERVER)).await?;
    for verb in ["drop", "mark-handled"] {
        for name in ["", "krishiv_other", "KRISHIV_0123456789"] {
            let refused = c.act(c.w.maker, id, verb, name).await?;
            assert_eq!(code(&refused).1, "invalid_request", "{}", refused.body);
        }
    }
    assert_eq!(c.asked.drops()?, []);
    assert_eq!(c.slots().await?, 1);
    Ok(())
}

#[tokio::test]
async fn what_may_be_someone_elses_is_never_dropped_from_here() -> TestResult {
    for (cause, server) in [("not_ours", Some(SERVER)), ("check_refused", None)] {
        let c = Cdc::new().await?;
        let id = c.orphan(cause, server).await?;
        let refused = c.act(c.w.maker, id, "drop", SLOT).await?;
        assert_eq!(code(&refused), (409, "conflict"), "{}", refused.body);
        assert_eq!(class(&refused), "KRISHIV_CDC_SLOT_ORPHANED", "{cause}");
        assert_eq!(c.asked.drops()?, [], "{cause}");
        assert_eq!(c.operations("cdc_slot.drop").await?, 0, "{cause}");
        // A person who looked may say that it is handled, and then the record goes.
        let handled = c.act(c.w.maker, id, "mark-handled", SLOT).await?;
        assert_eq!((handled.status, handled.body), (204, Value::Null));
        assert_eq!(c.slots().await?, 0);
        assert_eq!(c.w.outcomes("cdc_slot.mark_handled").await?, ["allowed"]);
        let gone = c.act(c.w.maker, id, "mark-handled", SLOT).await?;
        assert_eq!(code(&gone), (404, "not_found"), "{}", gone.body);
    }
    Ok(())
}

#[tokio::test]
async fn a_slot_in_use_by_its_pipeline_is_not_dropped_by_these_routes() -> TestResult {
    let c = Cdc::new().await?;
    let id = c.orphan("unreachable", Some(SERVER)).await?;
    let mut tx = c.w.db.store.workspace(c.w.org, c.w.ws).await?;
    sqlx::query("UPDATE cdc_slots SET state = 'active' WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    for verb in ["drop", "mark-handled"] {
        let refused = c.act(c.w.maker, id, verb, SLOT).await?;
        assert_eq!(code(&refused), (409, "conflict"), "{}", refused.body);
    }
    assert_eq!(c.asked.drops()?, []);
    assert_eq!(c.slots().await?, 1);
    Ok(())
}

#[tokio::test]
async fn nothing_is_asked_where_nothing_reaches_a_source() -> TestResult {
    let mut c = Cdc::new().await?;
    c.w.tasks = Arc::new(krishiv_platform_catalog::slots::tasks::NoWorker);
    let id = c.orphan("unreachable", Some(SERVER)).await?;
    for refused in [
        c.act(c.w.maker, id, "drop", SLOT).await?,
        c.check(c.w.maker, orders()).await?,
    ] {
        assert_eq!(code(&refused), (409, "not_ready"), "{}", refused.body);
        assert_eq!(class(&refused), "KRISHIV_CONNECTION_NO_WORKER");
    }
    for kind in ["cdc_slot.drop", "connection.cdc_check"] {
        assert_eq!(c.operations(kind).await?, 0, "{kind}");
    }
    Ok(())
}

#[tokio::test]
async fn the_role_that_queries_neither_drops_nor_checks() -> TestResult {
    let c = Cdc::new().await?;
    let id = c.orphan("unreachable", Some(SERVER)).await?;
    let mut tx = c.w.db.store.workspace(c.w.org, c.w.ws).await?;
    sqlx::query(
        "UPDATE connections SET secret_refs = secret_refs - 'replication_password' WHERE id = $1",
    )
    .bind(c.connection)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    for refused in [
        c.act(c.w.maker, id, "drop", SLOT).await?,
        c.check(c.w.maker, orders()).await?,
    ] {
        assert_eq!(code(&refused), (409, "not_ready"), "{}", refused.body);
        assert_eq!(class(&refused), "KRISHIV_CDC_NO_REPLICATION_ROLE");
    }
    assert_eq!(c.asked.drops()?, []);
    assert_eq!(c.asked.checks()?, []);
    Ok(())
}

#[tokio::test]
async fn the_check_of_a_source_is_an_operation() -> TestResult {
    let c = Cdc::new().await?;
    let answer = c.check(c.w.maker, orders()).await?;
    assert_eq!(answer.status, 202, "{}", answer.body);
    assert_eq!(answer.body["kind"], "connection.cdc_check");
    let asked = c.asked.checks()?;
    let [(_, connection, tables)] = asked.as_slice() else {
        return Err(format!("one check, not {asked:?}").into());
    };
    assert_eq!(*connection, c.connection);
    assert_eq!(*tables, ["public.orders"]);
    assert_eq!(c.operations("connection.cdc_check").await?, 1);
    Ok(())
}

#[tokio::test]
async fn the_check_of_a_source_needs_manage_and_names_that_can_be() -> TestResult {
    let c = Cdc::new().await?;
    let hidden = c.check(c.w.other, orders()).await?;
    assert_eq!(code(&hidden), (404, "not_found"), "{}", hidden.body);
    c.let_use(c.w.other).await?;
    let denied = c.check(c.w.other, orders()).await?;
    assert_eq!(code(&denied), (403, "permission_denied"), "{}", denied.body);

    let mut none = orders();
    none["tables"] = json!([]);
    let mut long = orders();
    long["publication_name"] = json!("p".repeat(64));
    let mut extra = orders();
    extra["role"] = json!("postgres");
    for body in [none, long, extra] {
        let refused = c.check(c.w.maker, body).await?;
        assert_eq!(code(&refused).1, "invalid_request", "{}", refused.body);
    }
    assert_eq!(c.asked.checks()?, []);
    Ok(())
}
