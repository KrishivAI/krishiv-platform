// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The temporary statement routes' metadata row (HQ1-1) against a migrated Postgres: the idempotency key's scope,
//! the transitions, the expiry, the housekeeping work and the start gate for a statement.

use std::error::Error;
use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_computes::admission::Admission;
use krishiv_platform_computes::claims::ComputeKey;
use krishiv_platform_computes::refusal::{GateRefusal, StartRefusal};
use krishiv_platform_computes::start::{AskError, Asked, Outside, ask_stop};
use krishiv_platform_computes::statements::{
    self, End, ErrorDetail, FOLLOW_BATCH, FOLLOW_EVERY, ForStatement, HOUSEKEEPING_PERIOD,
    HeldOperation, Inserted, KeptSession, KeptSessionSweep, MCP_LIFE, MEMBER_LOST, NOT_RUN,
    NewStatement, NoReattach, NotRun, OUTCOME_UNKNOWN, Origin, Owner, PENDING_BATCH,
    RESUBMIT_WINDOW, RESULT_LIFE, Reattach, Reattached, STATEMENT_TIME_LIMIT, Sqlstate, Statement,
    StatementError, StatementHousekeeping, StatementState, Submitting, TIME_LIMIT,
    TIME_LIMIT_MESSAGE, statements_work,
};
use krishiv_platform_engine_client::SessionMode;
use krishiv_platform_engine_client::load::LoadStep;
use krishiv_platform_store::StoreError;
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Housekeeping, Step, Work};
use krishiv_platform_store::records::counters::RecordsCounters;
use krishiv_platform_store::records::records_work;
use krishiv_platform_testkit::{ManualClock, TestDb};
use krishiv_platform_types::{PersonId, PlatformId as _};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const CLEAR: Outside = Outside {
    plan: false,
    spending_cap: false,
    quota: false,
    org_certificate_issued: true,
    in_operations_workspace: false,
};

/// An organization with one workspace and one stopped compute with its claim row.
async fn compute(db: &TestDb, label: &str) -> Result<ComputeKey, Box<dyn Error>> {
    let (org, ws, id) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(label)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'w', 'w', $3, 'local')",
    )
    .bind(org)
    .bind(ws)
    .bind(label)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut tx = db.store.workspace(org, ws).await?;
    sqlx::query(
        "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, backend, \
         spark_version, owner_principal, created_by) \
         VALUES ($1, $2, $3, 'etl', 'etl', 'abcdefghijklmnopqrstuvwxyz', 'shared', 'small', 'sql', 'local', '4.1', \
         $4, $4)",
    )
    .bind(org)
    .bind(ws)
    .bind(id)
    .bind(Uuid::new_v4())
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO compute_claims (org_id, workspace_id, compute_id) VALUES ($1, $2, $3)",
    )
    .bind(org)
    .bind(ws)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(ComputeKey {
        org_id: org,
        workspace_id: ws,
        compute_id: id,
    })
}

/// A member of the compute in `state`, taking sessions, at an address.
async fn member(db: &TestDb, k: &ComputeKey, state: &str) -> Result<Uuid, Box<dyn Error>> {
    let id = Uuid::now_v7();
    let mut tx = db.store.workspace(k.org_id, k.workspace_id).await?;
    sqlx::query(
        "INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, state, start_cause, accepts_new, \
                                      address) \
         VALUES ($1, $2, $3, $4, 'small', $5, 'start', true, '127.0.0.1:15003')",
    )
    .bind(k.org_id)
    .bind(k.workspace_id)
    .bind(id)
    .bind(k.compute_id)
    .bind(state)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

/// The member's catalog calls take a statement's signed assertion from now on (C-6).
async fn act_as_statement(db: &TestDb, k: &ComputeKey, id: Uuid) -> TestResult {
    let mut tx = db.store.workspace(k.org_id, k.workspace_id).await?;
    sqlx::query("UPDATE compute_members SET act_as_path = 'statement' WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

async fn set_member_state(db: &TestDb, k: &ComputeKey, id: Uuid, state: &str) -> TestResult {
    let mut tx = db.store.workspace(k.org_id, k.workspace_id).await?;
    sqlx::query("UPDATE compute_members SET state = $2 WHERE id = $1")
        .bind(id)
        .bind(state)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// A clock reading in whole microseconds (the store's unit), `by` seconds from now.
fn at(by: i64) -> Result<Timestamp, Box<dyn Error>> {
    let now = Timestamp::from_microsecond(Timestamp::now().as_microsecond())?;
    Ok(now.checked_add(SignedDuration::from_secs(by))?)
}

fn owner(k: &ComputeKey, principal: Uuid) -> Owner {
    Owner {
        org_id: k.org_id,
        workspace_id: k.workspace_id,
        principal,
    }
}

fn new_statement(k: &ComputeKey, key: &str, hash: u8, created_at: Timestamp) -> NewStatement {
    NewStatement {
        id: Uuid::now_v7(),
        origin: Origin::Console,
        compute_id: k.compute_id,
        session_id: Uuid::new_v4(),
        operation_id: Uuid::new_v4(),
        idempotency_key: key.to_owned(),
        request_hash: [hash; 32],
        query_tag: None,
        may_write: false,
        created_at,
    }
}

async fn read(db: &TestDb, o: &Owner, id: Uuid) -> Result<Statement, Box<dyn Error>> {
    Ok(statements::get(&db.store, o, id)
        .await?
        .ok_or("statement")?)
}

/// Runs the housekeeping work as the loop would, step by step until done.
async fn housekeeping(db: &TestDb, work: &impl Work, now: Timestamp) -> TestResult {
    for _ in 0..20 {
        let mut tx = db.store.cross_organization().await?;
        let step = work.run(&mut tx, now).await?;
        tx.commit().await?;
        if step == Step::Done {
            return Ok(());
        }
    }
    Err("the housekeeping never finished".into())
}

#[tokio::test]
async fn a_key_answers_its_row_to_its_owner_and_refuses_another_request() -> TestResult {
    let db = TestDb::new().await?;
    let k = compute(&db, "s1").await?;
    let (alice, bob) = (owner(&k, Uuid::new_v4()), owner(&k, Uuid::new_v4()));
    let now = at(0)?;
    let first = new_statement(&k, "key-1", 1, now);
    assert_eq!(
        statements::insert(&db.store, &alice, &first).await?,
        Inserted::New
    );

    // The same person, key and request: the stored row, with the ids the first call chose.
    let again = new_statement(&k, "key-1", 1, at(10)?);
    let Inserted::Repeat(stored) = statements::insert(&db.store, &alice, &again).await? else {
        return Err("a repeat answers the stored row".into());
    };
    assert_eq!(
        (stored.id, stored.session_id, stored.operation_id),
        (first.id, first.session_id, first.operation_id)
    );
    assert_eq!(
        (stored.state, stored.created_at, stored.member_id),
        (StatementState::Pending, now, None)
    );
    assert_eq!(stored.expires_at, now.checked_add(RESULT_LIFE)?);

    // The same key with another request.
    let other = new_statement(&k, "key-1", 2, now);
    assert!(matches!(
        statements::insert(&db.store, &alice, &other).await,
        Err(StatementError::KeyMismatch)
    ));

    // Another person's equal key is another statement, and neither reads the other's.
    let bobs = new_statement(&k, "key-1", 2, now);
    assert_eq!(
        statements::insert(&db.store, &bob, &bobs).await?,
        Inserted::New
    );
    assert_eq!(statements::get(&db.store, &bob, first.id).await?, None);
    assert_eq!(statements::get(&db.store, &alice, bobs.id).await?, None);

    // The MCP route's key is scoped to its token too.
    let mcp = |jti: &str| NewStatement {
        origin: Origin::Mcp {
            jti: jti.to_owned(),
        },
        ..new_statement(&k, "key-1", 3, now)
    };
    let (t1, t2) = (mcp("jti-1"), mcp("jti-2"));
    assert_eq!(
        statements::insert(&db.store, &alice, &t1).await?,
        Inserted::New
    );
    assert_eq!(
        statements::insert(&db.store, &alice, &t2).await?,
        Inserted::New
    );
    assert_eq!(read(&db, &alice, t1.id).await?.origin, t1.origin);
    Ok(())
}

#[tokio::test]
async fn a_statement_runs_ends_once_and_its_page_reads_move_its_expiry() -> TestResult {
    let db = TestDb::new().await?;
    let k = compute(&db, "s2").await?;
    let o = owner(&k, Uuid::new_v4());
    let m = member(&db, &k, "running").await?;
    let t0 = at(0)?;
    let s = new_statement(&k, "k", 1, t0);
    statements::insert(&db.store, &o, &s).await?;
    let stranger = owner(&k, Uuid::new_v4());
    assert!(!statements::submitted(&db.store, &stranger, s.id, m, Some("h"), t0).await?);

    let t1 = at(1)?;
    assert!(statements::submitted(&db.store, &o, s.id, m, Some("h"), t1).await?);
    assert!(
        !statements::submitted(&db.store, &o, s.id, m, Some("h2"), t1).await?,
        "a second submit's answer loses to the first"
    );
    let running = read(&db, &o, s.id).await?;
    assert_eq!(
        (
            running.state,
            running.member_id,
            running.engine_handle.as_deref()
        ),
        (StatementState::Running, Some(m), Some("h"))
    );
    assert_eq!(running.submitted_at, Some(t1));
    assert!(
        !running.may_submit(t1),
        "a running row is never submitted again"
    );

    let t2 = at(2)?;
    assert!(statements::finish(&db.store, &o, s.id, &End::Succeeded, t2).await?);
    assert!(
        !statements::finish(&db.store, &o, s.id, &End::Cancelled, t2).await?,
        "a final row stays as it ended"
    );
    let done = read(&db, &o, s.id).await?;
    assert_eq!(
        (done.state, done.finished_at, done.expires_at),
        (
            StatementState::Succeeded,
            Some(t2),
            t2.checked_add(RESULT_LIFE)?
        )
    );

    // A page read 30 min later keeps the result an hour past it; an earlier read moves nothing back. The first
    // page's types are kept; a later page without types keeps them.
    let t3 = at(1800)?;
    let types = serde_json::json!([{"t": "time", "precision": 3}]);
    assert!(statements::page_read(&db.store, &o, s.id, Some("c-2"), Some(&types), t3).await?);
    assert!(statements::page_read(&db.store, &o, s.id, None, None, t2).await?);
    let read_back = read(&db, &o, s.id).await?;
    assert_eq!(
        (
            read_back.page_cursor,
            read_back.expires_at,
            read_back.result_types
        ),
        (None, t3.checked_add(RESULT_LIFE)?, Some(types))
    );
    assert!(!statements::page_read(&db.store, &stranger, s.id, None, None, t3).await?);
    Ok(())
}

#[tokio::test]
async fn a_failed_end_keeps_its_class_and_not_started_is_the_mcp_routes_only() -> TestResult {
    let db = TestDb::new().await?;
    let k = compute(&db, "s3").await?;
    let o = owner(&k, Uuid::new_v4());
    let now = at(0)?;
    let console = new_statement(&k, "a", 1, now);
    statements::insert(&db.store, &o, &console).await?;
    assert!(
        statements::finish(&db.store, &o, console.id, &End::NotStarted, now)
            .await
            .is_err(),
        "the table refuses not_started on a console row"
    );
    let failed = End::Failed {
        class: "DIVIDE_BY_ZERO".to_owned(),
        error: Some(ErrorDetail::Engine {
            sqlstate: Sqlstate::new("22012"),
            start: None,
            stop: None,
        }),
    };
    assert!(statements::finish(&db.store, &o, console.id, &failed, now).await?);
    let row = read(&db, &o, console.id).await?;
    assert_eq!(
        (row.state, row.error_class.as_deref()),
        (StatementState::Failed, Some("DIVIDE_BY_ZERO"))
    );
    assert_eq!(row.error, Some(serde_json::json!({ "sqlstate": "22012" })));

    let mcp = NewStatement {
        origin: Origin::Mcp {
            jti: "j".to_owned(),
        },
        ..new_statement(&k, "b", 1, now)
    };
    statements::insert(&db.store, &o, &mcp).await?;
    assert!(statements::finish(&db.store, &o, mcp.id, &End::NotStarted, now).await?);
    assert_eq!(
        read(&db, &o, mcp.id).await?.state,
        StatementState::NotStarted
    );
    Ok(())
}

/// A reattach that finds every operation running on one member.
struct Finds(Uuid);

impl Reattach for Finds {
    fn reattach<'a>(&'a self, _statement: &'a HeldOperation) -> BoxFuture<'a, Reattached> {
        Box::pin(async move {
            Reattached::Running {
                member_id: self.0,
                engine_handle: Some("found".to_owned()),
            }
        })
    }

    fn follow<'a>(&'a self, _statement: &'a HeldOperation) -> BoxFuture<'a, Option<End>> {
        Box::pin(async { None })
    }

    fn release(&self, _removed: Vec<HeldOperation>) {}
}

#[tokio::test]
async fn housekeeping_ends_old_pending_and_lost_rows_and_removes_only_expired_final_ones()
-> TestResult {
    let db = TestDb::new().await?;
    let k = compute(&db, "s4").await?;
    let o = owner(&k, Uuid::new_v4());
    let live = member(&db, &k, "running").await?;
    let gone = member(&db, &k, "draining").await?;
    let t0 = at(0)?;

    // Pending inside and past the window; running on a live and on a gone member; final, expired and not.
    let fresh = new_statement(&k, "fresh", 1, t0);
    let old = new_statement(&k, "old", 1, t0.checked_sub(RESUBMIT_WINDOW)?);
    let never = new_statement(&k, "never", 1, t0.checked_sub(RESUBMIT_WINDOW)?);
    let on_live = new_statement(&k, "on-live", 1, t0);
    let on_gone = new_statement(&k, "on-gone", 1, t0);
    let expired = new_statement(
        &k,
        "expired",
        1,
        t0.checked_sub(SignedDuration::from_hours(3))?,
    );
    let kept = new_statement(&k, "kept", 1, t0);
    let long = new_statement(
        &k,
        "long",
        1,
        t0.checked_sub(SignedDuration::from_hours(3))?,
    );
    for s in [
        &fresh, &old, &never, &on_live, &on_gone, &expired, &kept, &long,
    ] {
        statements::insert(&db.store, &o, s).await?;
    }
    // `old` was about to be submitted (its answer lost); `never` waited and was never submitted.
    assert_eq!(
        statements::submitting(
            &db.store,
            &o,
            old.id,
            live,
            SessionMode::Read,
            old.created_at
        )
        .await?,
        Submitting::Recorded
    );
    assert!(
        statements::submitting(
            &db.store,
            &owner(&k, Uuid::new_v4()),
            never.id,
            live,
            SessionMode::Read,
            t0
        )
        .await?
            == Submitting::Closed,
        "another person's row takes no member"
    );
    statements::submitted(&db.store, &o, on_live.id, live, None, t0).await?;
    statements::submitted(&db.store, &o, on_gone.id, gone, None, t0).await?;
    statements::submitted(&db.store, &o, long.id, live, None, long.created_at).await?;
    statements::finish(
        &db.store,
        &o,
        expired.id,
        &End::Succeeded,
        expired.created_at,
    )
    .await?;
    statements::finish(&db.store, &o, kept.id, &End::Succeeded, t0).await?;

    // A draining member still serves its statements' results.
    let work = StatementHousekeeping::new(Arc::new(NoReattach));
    housekeeping(&db, &work, t0).await?;
    assert_eq!(
        read(&db, &o, on_gone.id).await?.state,
        StatementState::Running
    );

    set_member_state(&db, &k, gone, "stopped").await?;
    housekeeping(&db, &work, t0).await?;
    let lost = read(&db, &o, on_gone.id).await?;
    assert_eq!(
        (lost.state, lost.error_class.as_deref(), lost.finished_at),
        (StatementState::Failed, Some(MEMBER_LOST), Some(t0))
    );
    let unknown = read(&db, &o, old.id).await?;
    assert_eq!(
        (unknown.state, unknown.error_class.as_deref()),
        (StatementState::Failed, Some(OUTCOME_UNKNOWN))
    );
    let not_run = read(&db, &o, never.id).await?;
    assert_eq!(
        (not_run.state, not_run.error_class.as_deref()),
        (StatementState::Failed, Some(NOT_RUN))
    );
    assert_eq!(
        read(&db, &o, fresh.id).await?.state,
        StatementState::Pending
    );
    assert_eq!(
        read(&db, &o, on_live.id).await?.state,
        StatementState::Running
    );
    assert_eq!(
        read(&db, &o, long.id).await?.state,
        StatementState::Running,
        "a running row past its first expiry is never removed"
    );
    assert_eq!(statements::get(&db.store, &o, expired.id).await?, None);
    assert_eq!(
        read(&db, &o, kept.id).await?.state,
        StatementState::Succeeded
    );

    // Past the window, a reattach that finds the operation at the row's member follows it: running there.
    assert_eq!(
        statements::submitting(&db.store, &o, fresh.id, live, SessionMode::Read, t0).await?,
        Submitting::Recorded
    );
    let later = t0.checked_add(RESUBMIT_WINDOW)?;
    housekeeping(
        &db,
        &StatementHousekeeping::new(Arc::new(Finds(live))),
        later,
    )
    .await?;
    let found = read(&db, &o, fresh.id).await?;
    assert_eq!(
        (found.state, found.member_id, found.engine_handle.as_deref()),
        (StatementState::Running, Some(live), Some("found"))
    );
    assert_eq!(found.submitted_at, Some(later));
    Ok(())
}

#[tokio::test]
async fn a_statement_starts_a_stopped_compute_and_takes_a_serving_member_as_it_is() -> TestResult {
    let db = TestDb::new().await?;
    let k = compute(&db, "s5").await?;
    assert_eq!(
        statements::start_for_statement(&db.store, &k, &CLEAR, &Admission::default()).await?,
        ForStatement::Starting(Asked::Queued { displaced: false })
    );
    let mut tx = db.store.workspace(k.org_id, k.workspace_id).await?;
    let (desired, cause): (String, Option<String>) = sqlx::query_as(
        "SELECT c.desired_state, k.start_cause FROM computes c \
         JOIN compute_claims k ON (k.org_id, k.workspace_id, k.compute_id) = (c.org_id, c.workspace_id, c.id) \
         WHERE c.id = $1",
    )
    .bind(k.compute_id)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    assert_eq!(
        (desired.as_str(), cause.as_deref()),
        ("stopped", Some("statement"))
    );

    let m = running(&db, &k).await?;
    assert_eq!(
        statements::start_for_statement(&db.store, &k, &CLEAR, &Admission::default()).await?,
        ForStatement::Serving {
            member_id: m,
            address: "127.0.0.1:15003".to_owned(),
            act_as_statement: false,
        }
    );
    // A member started on the statement path says so: its calls carry the statement's assertion.
    act_as_statement(&db, &k, m).await?;
    assert_eq!(
        statements::start_for_statement(&db.store, &k, &CLEAR, &Admission::default()).await?,
        ForStatement::Serving {
            member_id: m,
            address: "127.0.0.1:15003".to_owned(),
            act_as_statement: true,
        }
    );
    Ok(())
}

/// The session's mode is written with the member and, like it, once: a repeat that asks for another gets the row's.
/// A statement of the MCP route never writes.
#[tokio::test]
async fn a_rows_mode_is_written_once_with_its_member() -> TestResult {
    let db = TestDb::new().await?;
    let k = compute(&db, "wr1a").await?;
    let o = owner(&k, Uuid::new_v4());
    let (a, b) = (
        member(&db, &k, "running").await?,
        member(&db, &k, "running").await?,
    );
    let t0 = at(0)?;
    let s = new_statement(&k, "k", 1, t0);
    statements::insert(&db.store, &o, &s).await?;
    assert_eq!(read(&db, &o, s.id).await?.mode, SessionMode::Read);
    let (read_only, writes) = (SessionMode::Read, SessionMode::Write);
    for (member, asked, got) in [
        (a, writes, Submitting::Recorded),
        (a, read_only, Submitting::Same(writes)),
        (b, read_only, Submitting::Other(a, writes)),
    ] {
        let found = statements::submitting(&db.store, &o, s.id, member, asked, t0).await?;
        assert_eq!(found, got);
    }
    assert_eq!(read(&db, &o, s.id).await?.mode, writes);

    let mcp = NewStatement {
        origin: Origin::Mcp {
            jti: "j".to_owned(),
        },
        ..new_statement(&k, "m", 1, t0)
    };
    statements::insert(&db.store, &o, &mcp).await?;
    assert!(
        statements::submitting(&db.store, &o, mcp.id, a, writes, t0)
            .await
            .is_err()
    );
    assert_eq!(
        statements::submitting(&db.store, &o, mcp.id, a, read_only, t0).await?,
        Submitting::Recorded
    );
    Ok(())
}

#[tokio::test]
async fn a_rows_member_is_written_once_and_only_inside_the_window() -> TestResult {
    let db = TestDb::new().await?;
    let k = compute(&db, "s13").await?;
    let o = owner(&k, Uuid::new_v4());
    let (a, b) = (
        member(&db, &k, "running").await?,
        member(&db, &k, "running").await?,
    );
    let t0 = at(0)?;
    let s = new_statement(&k, "k", 1, t0);
    statements::insert(&db.store, &o, &s).await?;
    assert_eq!(
        statements::submitting(&db.store, &o, s.id, a, SessionMode::Read, t0).await?,
        Submitting::Recorded
    );
    // A repeat after a switch to B never moves the row: the route reattaches at A instead of submitting.
    assert_eq!(
        statements::submitting(&db.store, &o, s.id, b, SessionMode::Read, at(1)?).await?,
        Submitting::Other(a, SessionMode::Read)
    );
    assert!(
        !statements::submitted(&db.store, &o, s.id, b, None, at(1)?).await?,
        "a submit's answer from another member is refused"
    );
    assert_eq!(
        statements::submitting(&db.store, &o, s.id, a, SessionMode::Read, at(1)?).await?,
        Submitting::Same(SessionMode::Read)
    );
    assert_eq!(read(&db, &o, s.id).await?.member_id, Some(a));

    // At the window's edge the store refuses, whatever the route's own reading of `may_submit`.
    let late = new_statement(&k, "late", 1, t0);
    statements::insert(&db.store, &o, &late).await?;
    assert_eq!(
        statements::submitting(
            &db.store,
            &o,
            late.id,
            a,
            SessionMode::Read,
            t0.checked_add(RESUBMIT_WINDOW)?
        )
        .await?,
        Submitting::Closed
    );
    // A load's session is no statement's: the row stays as it was.
    for step in [LoadStep::Preview, LoadStep::Append] {
        let load = SessionMode::Load(step);
        let answer = statements::submitting(&db.store, &o, late.id, a, load, t0).await;
        assert!(matches!(answer, Err(StoreError::Refused(_))), "{answer:?}");
    }
    assert_eq!(read(&db, &o, late.id).await?.member_id, None);
    // A final row takes no member and writes nothing.
    let done = new_statement(&k, "done", 1, t0);
    statements::insert(&db.store, &o, &done).await?;
    statements::finish(&db.store, &o, done.id, &End::Cancelled, t0).await?;
    assert_eq!(
        statements::submitting(&db.store, &o, done.id, a, SessionMode::Read, t0).await?,
        Submitting::Closed
    );
    let row = read(&db, &o, done.id).await?;
    assert_eq!(
        (row.state, row.member_id),
        (StatementState::Cancelled, None)
    );
    assert_eq!(read(&db, &o, late.id).await?.member_id, None);
    Ok(())
}

/// A reattach that, asked about any row, has a route record `member` on the row `racing` (a repeat on another
/// replica between the step's read and its write), then answers unknown.
struct RouteRaces {
    store: krishiv_platform_store::Store,
    owner: Owner,
    racing: Uuid,
    member: Uuid,
    at: Timestamp,
    raced: std::sync::atomic::AtomicBool,
}

impl Reattach for RouteRaces {
    fn reattach<'a>(&'a self, _statement: &'a HeldOperation) -> BoxFuture<'a, Reattached> {
        Box::pin(async move {
            if !self.raced.swap(true, std::sync::atomic::Ordering::SeqCst) {
                let got = statements::submitting(
                    &self.store,
                    &self.owner,
                    self.racing,
                    self.member,
                    SessionMode::Read,
                    self.at,
                )
                .await;
                assert!(matches!(got, Ok(Submitting::Recorded)), "{got:?}");
            }
            Reattached::Unknown
        })
    }

    fn follow<'a>(&'a self, _statement: &'a HeldOperation) -> BoxFuture<'a, Option<End>> {
        Box::pin(async { None })
    }

    fn release(&self, _removed: Vec<HeldOperation>) {}
}

#[tokio::test]
async fn a_member_recorded_during_a_step_keeps_the_row_from_not_run() -> TestResult {
    let db = TestDb::new().await?;
    let k = compute(&db, "s14").await?;
    let o = owner(&k, Uuid::new_v4());
    let m = member(&db, &k, "running").await?;
    let t0 = at(0)?;
    let old = t0.checked_sub(RESUBMIT_WINDOW)?;
    // `first` names a member, so the step asks about it; while it does, a route records `m` on `racing`, which
    // the step read with no member. The route's clock is just inside the window (another replica's).
    let first = new_statement(&k, "first", 1, old);
    let racing = new_statement(&k, "racing", 1, old);
    for s in [&first, &racing] {
        statements::insert(&db.store, &o, s).await?;
    }
    statements::submitting(&db.store, &o, first.id, m, SessionMode::Read, old).await?;
    let work = StatementHousekeeping::new(Arc::new(RouteRaces {
        store: db.store.clone(),
        owner: o,
        racing: racing.id,
        member: m,
        at: old,
        raced: false.into(),
    }));
    let mut tx = db.store.cross_organization().await?;
    work.run(&mut tx, t0).await?;
    tx.commit().await?;
    let row = read(&db, &o, racing.id).await?;
    assert_eq!(
        (row.state, row.member_id),
        (StatementState::Pending, Some(m)),
        "never told it did not run"
    );
    // The next step asks its member and, with no answer, ends it as one that may have run.
    housekeeping(&db, &work, t0).await?;
    let row = read(&db, &o, racing.id).await?;
    assert_eq!(
        (row.state, row.error_class.as_deref()),
        (StatementState::Failed, Some(OUTCOME_UNKNOWN))
    );
    Ok(())
}

/// A reattach that answers the same for every row.
struct Answers(Reattached);

impl Reattach for Answers {
    fn reattach<'a>(&'a self, _statement: &'a HeldOperation) -> BoxFuture<'a, Reattached> {
        Box::pin(async move { self.0.clone() })
    }

    fn follow<'a>(&'a self, _statement: &'a HeldOperation) -> BoxFuture<'a, Option<End>> {
        Box::pin(async { None })
    }

    fn release(&self, _removed: Vec<HeldOperation>) {}
}

#[tokio::test]
async fn housekeeping_moves_from_workspace_to_workspace_and_past_a_batch() -> TestResult {
    let db = TestDb::new().await?;
    let (a, b) = (compute(&db, "s6").await?, compute(&db, "s7").await?);
    let (oa, ob) = (owner(&a, Uuid::new_v4()), owner(&b, Uuid::new_v4()));
    let t0 = at(0)?;
    let old = t0.checked_sub(RESUBMIT_WINDOW)?;
    let many: Vec<NewStatement> = (0..=PENDING_BATCH)
        .map(|i| new_statement(&a, &format!("a-{i}"), 1, old))
        .collect();
    for s in &many {
        statements::insert(&db.store, &oa, s).await?;
    }
    let other = new_statement(&b, "b", 1, old);
    statements::insert(&db.store, &ob, &other).await?;

    housekeeping(&db, &StatementHousekeeping::new(Arc::new(NoReattach)), t0).await?;
    for s in &many {
        assert_eq!(
            read(&db, &oa, s.id).await?.error_class.as_deref(),
            Some(NOT_RUN)
        );
    }
    assert_eq!(
        read(&db, &ob, other.id).await?.error_class.as_deref(),
        Some(NOT_RUN),
        "the second workspace's turn comes too"
    );
    Ok(())
}

#[tokio::test]
async fn a_reattach_that_finds_an_end_ends_the_row_so_but_never_as_not_started() -> TestResult {
    let db = TestDb::new().await?;
    let k = compute(&db, "s8").await?;
    let o = owner(&k, Uuid::new_v4());
    let m = member(&db, &k, "running").await?;
    let t0 = at(0)?;
    let old = t0.checked_sub(RESUBMIT_WINDOW)?;
    let done = new_statement(&k, "done", 1, old);
    statements::insert(&db.store, &o, &done).await?;
    statements::submitting(&db.store, &o, done.id, m, SessionMode::Read, old).await?;
    housekeeping(
        &db,
        &StatementHousekeeping::new(Arc::new(Answers(Reattached::Ended(End::Succeeded)))),
        t0,
    )
    .await?;
    let row = read(&db, &o, done.id).await?;
    assert_eq!(
        (row.state, row.finished_at),
        (StatementState::Succeeded, Some(t0))
    );

    // `not_started` is the MCP route's: a console row answered so is taken as unknown (the table refuses it).
    let console = new_statement(&k, "console", 1, old);
    let mcp = NewStatement {
        origin: Origin::Mcp {
            jti: "j".to_owned(),
        },
        ..new_statement(&k, "mcp", 1, old)
    };
    for s in [&console, &mcp] {
        statements::insert(&db.store, &o, s).await?;
        statements::submitting(&db.store, &o, s.id, m, SessionMode::Read, old).await?;
    }
    housekeeping(
        &db,
        &StatementHousekeeping::new(Arc::new(Answers(Reattached::Ended(End::NotStarted)))),
        t0,
    )
    .await?;
    let console = read(&db, &o, console.id).await?;
    assert_eq!(
        (console.state, console.error_class.as_deref()),
        (StatementState::Failed, Some(OUTCOME_UNKNOWN))
    );
    Ok(())
}

/// Records which rows it was asked about and which it was told to stop.
#[derive(Default)]
struct Stops {
    asked: std::sync::Mutex<Vec<Uuid>>,
    stopped: std::sync::Mutex<Vec<HeldOperation>>,
}

impl Stops {
    fn ask(&self, id: Uuid) {
        self.asked
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(id);
    }
}

impl Reattach for Stops {
    fn reattach<'a>(&'a self, statement: &'a HeldOperation) -> BoxFuture<'a, Reattached> {
        self.ask(statement.id);
        Box::pin(async { Reattached::Unknown })
    }

    fn follow<'a>(&'a self, statement: &'a HeldOperation) -> BoxFuture<'a, Option<End>> {
        self.ask(statement.id);
        Box::pin(async { None })
    }

    fn release(&self, _removed: Vec<HeldOperation>) {}

    fn stop(&self, ended: Vec<HeldOperation>) {
        self.stopped
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend(ended);
    }
}

#[tokio::test]
async fn an_mcp_row_left_open_is_ended_and_stopped_after_its_life_and_never_followed() -> TestResult
{
    let origin = Origin::Mcp {
        jti: "j".to_owned(),
    };
    left_open_is_ended_after_its_life("mcplife", origin).await
}

#[tokio::test]
async fn a_lineage_row_left_open_is_ended_as_an_mcp_row_is() -> TestResult {
    left_open_is_ended_after_its_life("lineagelife", Origin::Lineage).await
}

async fn left_open_is_ended_after_its_life(label: &str, origin: Origin) -> TestResult {
    let db = TestDb::new().await?;
    let k = compute(&db, label).await?;
    let o = owner(&k, Uuid::new_v4());
    let m = member(&db, &k, "running").await?;
    let t0 = at(0)?;
    let mcp = |key: &str| NewStatement {
        origin: origin.clone(),
        ..new_statement(&k, key, 1, t0)
    };
    let (waiting, submitting, running, ended) = (
        mcp("waiting"),
        mcp("submitting"),
        mcp("running"),
        mcp("ended"),
    );
    for s in [&waiting, &submitting, &running, &ended] {
        statements::insert(&db.store, &o, s).await?;
    }
    statements::submitting(&db.store, &o, submitting.id, m, SessionMode::Read, t0).await?;
    for s in [&running, &ended] {
        statements::submitted(&db.store, &o, s.id, m, None, t0).await?;
    }
    statements::finish(&db.store, &o, ended.id, &End::Succeeded, t0).await?;

    let stops = Arc::new(Stops::default());
    let work = StatementHousekeeping::new(stops.clone());
    let life = t0.checked_add(MCP_LIFE)?;
    housekeeping(
        &db,
        &work,
        life.checked_sub(SignedDuration::from_micros(1))?,
    )
    .await?;
    assert_eq!(
        read(&db, &o, running.id).await?.state,
        StatementState::Running,
        "its route still answers"
    );

    housekeeping(&db, &work, life).await?;
    for (s, state) in [
        (&waiting, StatementState::NotStarted),
        (&submitting, StatementState::Cancelled),
        (&running, StatementState::Cancelled),
    ] {
        let row = read(&db, &o, s.id).await?;
        assert_eq!((row.state, row.finished_at), (state, Some(life)));
    }
    assert_eq!(
        read(&db, &o, ended.id).await?.state,
        StatementState::Succeeded
    );
    let mut stopped: Vec<Uuid> = stops
        .stopped
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .map(|s| s.id)
        .collect();
    stopped.sort_unstable();
    let mut on_a_member = vec![submitting.id, running.id];
    on_a_member.sort_unstable();
    assert_eq!(stopped, on_a_member);
    assert!(
        stops
            .asked
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
    );
    Ok(())
}

#[tokio::test]
async fn a_running_statement_on_a_failed_member_is_lost() -> TestResult {
    let db = TestDb::new().await?;
    let k = compute(&db, "s9").await?;
    let o = owner(&k, Uuid::new_v4());
    let m = member(&db, &k, "running").await?;
    let t0 = at(0)?;
    let s = new_statement(&k, "s", 1, t0);
    statements::insert(&db.store, &o, &s).await?;
    statements::submitted(&db.store, &o, s.id, m, None, t0).await?;
    set_member_state(&db, &k, m, "failed").await?;
    housekeeping(&db, &StatementHousekeeping::new(Arc::new(NoReattach)), t0).await?;
    assert_eq!(
        read(&db, &o, s.id).await?.error_class.as_deref(),
        Some(MEMBER_LOST)
    );
    Ok(())
}

/// Sets the compute running, with a member that takes sessions.
async fn running(db: &TestDb, k: &ComputeKey) -> Result<Uuid, Box<dyn Error>> {
    let mut tx = db.store.workspace(k.org_id, k.workspace_id).await?;
    sqlx::query("UPDATE computes SET desired_state = 'running' WHERE id = $1")
        .bind(k.compute_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    member(db, k, "running").await
}

#[tokio::test]
async fn a_stopped_or_deleted_compute_is_refused_while_its_member_still_serves() -> TestResult {
    let db = TestDb::new().await?;
    let stopped = compute(&db, "s10").await?;
    running(&db, &stopped).await?;
    assert_eq!(ask_stop(&db.store, &stopped, &CLEAR).await?, Asked::Changed);
    // The member is still `running` and takes sessions: the reconcile has not stopped it yet.
    assert!(matches!(
        statements::start_for_statement(&db.store, &stopped, &CLEAR, &Admission::default()).await,
        Err(AskError::Refused(GateRefusal::Stopped(
            StartRefusal::StoppedByUser
        )))
    ));

    let deleted = compute(&db, "s11").await?;
    running(&db, &deleted).await?;
    let mut tx = db
        .store
        .workspace(deleted.org_id, deleted.workspace_id)
        .await?;
    sqlx::query("UPDATE computes SET deleted_at = now(), desired_state = 'stopped', start_refusal = 'deleted' \
         WHERE id = $1")
        .bind(deleted.compute_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    assert!(matches!(
        statements::start_for_statement(&db.store, &deleted, &CLEAR, &Admission::default()).await,
        Err(AskError::Refused(GateRefusal::Stopped(
            StartRefusal::Deleted
        )))
    ));

    // An outside cause refuses a statement on a running compute too (the gate is asked on every call).
    let capped = compute(&db, "s12").await?;
    running(&db, &capped).await?;
    let quota = Outside {
        quota: true,
        ..CLEAR
    };
    assert!(matches!(
        statements::start_for_statement(&db.store, &capped, &quota, &Admission::default()).await,
        Err(AskError::Refused(GateRefusal::Stopped(_)))
    ));
    assert!(matches!(
        statements::start_for_statement(&db.store, &capped, &CLEAR, &Admission::default()).await?,
        ForStatement::Serving { .. }
    ));
    Ok(())
}

#[tokio::test]
async fn the_statements_work_runs_in_the_install_loop_beside_the_records_work() -> TestResult {
    let db = TestDb::new().await?;
    let clock = Arc::new(ManualClock::at(Timestamp::now()));
    let mut hk = Housekeeping::new(db.store.clone(), clock, Uuid::new_v4());
    for work in records_work(&db.store, &Arc::new(RecordsCounters::default()))
        .into_iter()
        .chain(statements_work(Arc::new(NoReattach)))
    {
        hk.register(work)?;
    }
    // Registered once per process: a second copy is refused by name.
    assert!(
        statements_work(Arc::new(NoReattach))
            .into_iter()
            .try_for_each(|w| hk.register(w))
            .is_err()
    );
    hk.start().await?;
    let report = hk.pass().await?;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert!(
        report.finished.contains(&"computes.statements"),
        "{:?}",
        report.finished
    );
    Ok(())
}

/// Answers [`Reattach::follow`] from a script by statement, and records what it was asked and told to release.
#[derive(Default)]
struct Follows {
    ends: std::collections::HashMap<Uuid, End>,
    asked: std::sync::Mutex<Vec<HeldOperation>>,
    released: std::sync::Mutex<Vec<HeldOperation>>,
    cancelled: std::sync::Mutex<Vec<HeldOperation>>,
    closed: std::sync::Mutex<Vec<KeptSession>>,
}

impl Reattach for Follows {
    fn reattach<'a>(&'a self, _statement: &'a HeldOperation) -> BoxFuture<'a, Reattached> {
        Box::pin(async { Reattached::Unknown })
    }

    fn follow<'a>(&'a self, statement: &'a HeldOperation) -> BoxFuture<'a, Option<End>> {
        if let Ok(mut asked) = self.asked.lock() {
            asked.push(statement.clone());
        }
        Box::pin(async move { self.ends.get(&statement.id).cloned() })
    }

    fn release(&self, removed: Vec<HeldOperation>) {
        if let Ok(mut released) = self.released.lock() {
            released.extend(removed);
        }
    }

    fn cancel(&self, timed_out: Vec<HeldOperation>) {
        if let Ok(mut cancelled) = self.cancelled.lock() {
            cancelled.extend(timed_out);
        }
    }

    fn close(&self, sessions: Vec<KeptSession>) {
        if let Ok(mut closed) = self.closed.lock() {
            closed.extend(sessions);
        }
    }
}

impl Follows {
    fn asked_ids(&self) -> Vec<Uuid> {
        let mut ids: Vec<Uuid> = self
            .asked
            .lock()
            .map(|mut a| a.drain(..).map(|s| s.id).collect())
            .unwrap_or_default();
        ids.sort_unstable();
        ids
    }
}

#[tokio::test]
async fn running_rows_are_followed_each_turn_and_end_as_the_engine_says() -> TestResult {
    let db = TestDb::new().await?;
    let k = compute(&db, "follow1").await?;
    let o = owner(&k, Uuid::new_v4());
    let m = member(&db, &k, "running").await?;
    let t0 = at(0)?;
    let runs = new_statement(&k, "runs", 1, t0);
    let ends = new_statement(&k, "ends", 1, t0);
    let done = new_statement(&k, "done", 1, t0);
    for s in [&runs, &ends, &done] {
        statements::insert(&db.store, &o, s).await?;
        statements::submitted(&db.store, &o, s.id, m, None, t0).await?;
    }
    statements::finish(&db.store, &o, done.id, &End::Succeeded, t0).await?;
    let failed = End::Failed {
        class: "DIVIDE_BY_ZERO".to_owned(),
        error: Some(ErrorDetail::Engine {
            sqlstate: Sqlstate::new("22012"),
            start: Some(7),
            stop: None,
        }),
    };
    let follows = Arc::new(Follows {
        ends: [(ends.id, failed)].into(),
        ..Follows::default()
    });
    let work = StatementHousekeeping::new(follows.clone());

    // Just submitted: not due.
    housekeeping(
        &db,
        &work,
        t0.checked_add(FOLLOW_EVERY)?
            .checked_sub(SignedDuration::from_secs(1))?,
    )
    .await?;
    assert_eq!(follows.asked_ids(), Vec::<Uuid>::new());

    let t1 = t0.checked_add(FOLLOW_EVERY)?;
    housekeeping(&db, &work, t1).await?;
    if let Ok(asked) = follows.asked.lock() {
        let first = asked.first().ok_or("nothing was asked")?;
        assert_eq!(
            (
                first.owner_principal,
                first.member_id,
                first.address.is_some(),
                first.act_as_statement,
                first.created_at,
            ),
            (o.principal, Some(m), true, false, t0),
            "the session's user, the member's address and path, the row's creation"
        );
    }
    let mut both = vec![runs.id, ends.id];
    both.push(done.id);
    both.sort_unstable();
    assert_eq!(
        follows.asked_ids(),
        both,
        "a result inside its hour is kept too"
    );
    assert_eq!(
        read(&db, &o, done.id).await?.state,
        StatementState::Succeeded
    );
    assert_eq!(read(&db, &o, runs.id).await?.state, StatementState::Running);
    let ended = read(&db, &o, ends.id).await?;
    assert_eq!(
        (
            ended.state,
            ended.error_class.as_deref(),
            ended.finished_at,
            ended.expires_at
        ),
        (
            StatementState::Failed,
            Some("DIVIDE_BY_ZERO"),
            Some(t1),
            t1.checked_add(RESULT_LIFE)?
        )
    );
    assert_eq!(
        ended.error,
        Some(serde_json::json!({ "sqlstate": "22012", "start": 7 })),
        "no message"
    );

    // Not due again until a turn later; then asked again.
    housekeeping(&db, &work, t1).await?;
    assert_eq!(follows.asked_ids(), Vec::<Uuid>::new());
    housekeeping(&db, &work, t1.checked_add(HOUSEKEEPING_PERIOD)?).await?;
    let mut live = vec![runs.id, done.id];
    live.sort_unstable();
    assert_eq!(follows.asked_ids(), live, "a failed row is left alone");

    // A member gone: never asked, ended lost.
    set_member_state(&db, &k, m, "failed").await?;
    let t2 = t1.checked_add(SignedDuration::from_mins(3))?;
    housekeeping(&db, &work, t2).await?;
    assert_eq!(follows.asked_ids(), Vec::<Uuid>::new());
    assert_eq!(
        read(&db, &o, runs.id).await?.error_class.as_deref(),
        Some(MEMBER_LOST)
    );
    Ok(())
}

/// A table load's row: its origin and mode are read back by the route and by the housekeeping, a statement's session is
/// never recorded on it, its key is its own beside a statement's, and its query is no client's.
#[tokio::test]
async fn a_loads_row_keeps_its_kind_and_takes_no_statements_session() -> TestResult {
    let db = TestDb::new().await?;
    let k = compute(&db, "load1").await?;
    let ada = person(&db, &k, "Ada").await?;
    let o = owner(&k, ada);
    let m = member(&db, &k, "running").await?;
    let t0 = at(0)?;
    statements::insert(&db.store, &o, &new_statement(&k, "k", 1, t0)).await?;
    for (step, key) in [(LoadStep::Preview, "k"), (LoadStep::Append, "append")] {
        let mode = SessionMode::Load(step);
        let load = NewStatement {
            origin: Origin::Load,
            ..new_statement(&k, key, 2, t0)
        };
        assert_eq!(
            statements::insert(&db.store, &o, &load).await?,
            statements::Inserted::New,
            "{step:?}"
        );
        for other in [SessionMode::Read, SessionMode::Write] {
            let answer = statements::submitting(&db.store, &o, load.id, m, other, t0).await;
            assert!(matches!(answer, Err(StoreError::Refused(_))), "{answer:?}");
        }
        assert_eq!(read(&db, &o, load.id).await?.member_id, None, "{step:?}");
        assert_eq!(
            statements::submitting(&db.store, &o, load.id, m, mode, t0).await?,
            Submitting::Recorded
        );
        assert_eq!(
            statements::submitting(&db.store, &o, load.id, m, mode, t0).await?,
            Submitting::Same(mode)
        );
        let row = read(&db, &o, load.id).await?;
        assert_eq!((row.origin, row.mode), (Origin::Load, mode));

        assert!(statements::submitted(&db.store, &o, load.id, m, None, t0).await?);
        let follows = Arc::new(Follows {
            ends: [(load.id, End::Succeeded)].into(),
            ..Follows::default()
        });
        let work = StatementHousekeeping::new(follows.clone());
        housekeeping(&db, &work, t0.checked_add(FOLLOW_EVERY)?).await?;
        let asked: Vec<SessionMode> = follows
            .asked
            .lock()
            .map(|a| {
                a.iter()
                    .filter(|s| s.id == load.id)
                    .map(|s| s.mode)
                    .collect()
            })
            .unwrap_or_default();
        assert_eq!(asked, [mode]);
        let (rows, _) = history_of(&db, &k, &load).await?;
        let sources: Vec<Option<&str>> = rows.iter().map(|r| r.source.as_deref()).collect();
        assert_eq!(sources, [Some("other")], "{step:?}");
    }
    Ok(())
}

#[tokio::test]
async fn more_running_rows_than_a_batch_are_all_asked_in_one_turn() -> TestResult {
    let db = TestDb::new().await?;
    let k = compute(&db, "follow2").await?;
    let o = owner(&k, Uuid::new_v4());
    let m = member(&db, &k, "running").await?;
    let t0 = at(0)?;
    let count = usize::try_from(FOLLOW_BATCH)? + 1;
    for n in 0..count {
        let s = new_statement(&k, &format!("k{n}"), 1, t0);
        statements::insert(&db.store, &o, &s).await?;
        statements::submitted(&db.store, &o, s.id, m, None, t0).await?;
    }
    let follows = Arc::new(Follows::default());
    let work = StatementHousekeeping::new(follows.clone());
    housekeeping(&db, &work, t0.checked_add(FOLLOW_EVERY)?).await?;
    assert_eq!(follows.asked_ids().len(), count);
    Ok(())
}

#[tokio::test]
async fn a_removed_rows_operation_is_released_on_a_live_member_only() -> TestResult {
    let db = TestDb::new().await?;
    let k = compute(&db, "follow3").await?;
    let o = owner(&k, Uuid::new_v4());
    let live = member(&db, &k, "running").await?;
    let gone = member(&db, &k, "stopped").await?;
    let t0 = at(0)?;
    let on_live = new_statement(&k, "live", 1, t0);
    let on_gone = new_statement(&k, "gone", 1, t0);
    for (s, m) in [(&on_live, live), (&on_gone, gone)] {
        statements::insert(&db.store, &o, s).await?;
        statements::submitted(&db.store, &o, s.id, m, None, t0).await?;
        statements::finish(&db.store, &o, s.id, &End::Succeeded, t0).await?;
    }
    let follows = Arc::new(Follows::default());
    let work = StatementHousekeeping::new(follows.clone());
    housekeeping(&db, &work, t0).await?;
    assert!(follows.released.lock().is_ok_and(|r| r.is_empty()));
    housekeeping(&db, &work, t0.checked_add(RESULT_LIFE)?).await?;
    assert_eq!(statements::get(&db.store, &o, on_live.id).await?, None);
    assert_eq!(statements::get(&db.store, &o, on_gone.id).await?, None);
    let released: Vec<Uuid> = follows
        .released
        .lock()
        .map(|r| r.iter().map(|s| s.session_id).collect())
        .unwrap_or_default();
    assert_eq!(released, vec![on_live.session_id]);
    Ok(())
}

/// A person principal of the compute's organization, named `name`.
async fn person(db: &TestDb, k: &ComputeKey, name: &str) -> Result<Uuid, Box<dyn Error>> {
    let id = Uuid::now_v7();
    let mut tx = db.store.organization(k.org_id).await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
         VALUES ($1, $2, 'person', $3, $3, $2::text || '@example.com', $2::text || '@example.com')",
    )
    .bind(k.org_id)
    .bind(id)
    .bind(name)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

/// One query's rows as the records hold them.
#[derive(Debug, PartialEq, Eq, sqlx::FromRow)]
struct History {
    state: String,
    error_class: Option<String>,
    ended_by: String,
    seq: Option<i64>,
    member_id: String,
    compute_name: Option<String>,
    principal_id: Option<String>,
    principal_name: Option<String>,
    principal_kind: Option<String>,
    source: Option<String>,
    query_tag: Option<String>,
    wall_ns: Option<i64>,
}

/// A query's `query_live` row: state, `ended_by`, seq.
type Live = Option<(String, Option<String>, i64)>;

/// The `query_history` rows of a statement's query key, and its `query_live` row.
async fn history_of(
    db: &TestDb,
    k: &ComputeKey,
    s: &NewStatement,
) -> Result<(Vec<History>, Live), Box<dyn Error>> {
    let mut admin = db.connect_admin().await?;
    let rows: Vec<History> = sqlx::query_as(
        "SELECT state, error_class, ended_by, seq, member_id, compute_name, principal_id, principal_name, \
                principal_kind, tags->>'source' AS source, tags->>'query_tag' AS query_tag, wall_ns \
         FROM query_history WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND session_id = $4 \
           AND query_id = $5",
    )
    .bind(k.org_id)
    .bind(k.workspace_id)
    .bind(k.compute_id.to_string())
    .bind(s.session_id.to_string())
    .bind(s.operation_id.to_string())
    .fetch_all(&mut admin)
    .await?;
    let live: Live = sqlx::query_as(
        "SELECT state, ended_by, seq FROM query_live WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 \
           AND session_id = $4 AND query_id = $5",
    )
    .bind(k.org_id)
    .bind(k.workspace_id)
    .bind(k.compute_id.to_string())
    .bind(s.session_id.to_string())
    .bind(s.operation_id.to_string())
    .fetch_optional(&mut admin)
    .await?;
    Ok((rows, live))
}

/// The `query_diagnoses_due` rows of a statement's query key (OP-1 piece 6): each one's `ended_at` is the history
/// row's.
async fn due_of(db: &TestDb, k: &ComputeKey, s: &NewStatement) -> Result<i64, Box<dyn Error>> {
    let mut admin = db.connect_admin().await?;
    let due: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM query_diagnoses_due d WHERE d.org_id = $1 AND d.workspace_id = $2            AND d.compute_id = $3 AND d.session_id = $4 AND d.query_id = $5            AND d.due_at >= d.ended_at + interval '2 minutes'            AND EXISTS (SELECT 1 FROM query_history h WHERE h.org_id = d.org_id                        AND h.workspace_id = d.workspace_id AND h.compute_id = d.compute_id                        AND h.session_id = d.session_id AND h.query_id = d.query_id AND h.ended_at = d.ended_at)",
    )
    .bind(k.org_id)
    .bind(k.workspace_id)
    .bind(k.compute_id.to_string())
    .bind(s.session_id.to_string())
    .bind(s.operation_id.to_string())
    .fetch_one(&mut admin)
    .await?;
    Ok(due)
}

/// J6-D: a statement's end writes its query's platform end (audit section 4): one `query_history` row with
/// `ended_by = platform` and no `seq`, and the `query_live` row `ended` at `seq` 0, keyed by the ids `platformd`
/// sent the engine; once, whatever else ends the row.
#[tokio::test]
async fn a_statement_end_writes_the_platform_end_of_its_query_once() -> TestResult {
    let db = TestDb::new().await?;
    let k = compute(&db, "h1").await?;
    let ada = person(&db, &k, "Ada").await?;
    let o = owner(&k, ada);
    let m = member(&db, &k, "running").await?;
    let t0 = at(0)?;
    let s = NewStatement {
        query_tag: Some("nightly".to_owned()),
        ..new_statement(&k, "h", 1, t0)
    };
    statements::insert(&db.store, &o, &s).await?;
    assert!(statements::submitted(&db.store, &o, s.id, m, None, t0).await?);
    let t1 = t0.checked_add(SignedDuration::from_millis(1500))?;
    assert!(statements::finish(&db.store, &o, s.id, &End::Succeeded, t1).await?);
    let (rows, live) = history_of(&db, &k, &s).await?;
    assert_eq!(
        rows,
        [History {
            state: "finished".to_owned(),
            error_class: None,
            ended_by: "platform".to_owned(),
            seq: None,
            member_id: m.to_string(),
            compute_name: Some("etl".to_owned()),
            principal_id: Some(PersonId::from_uuid(ada).to_string()),
            principal_name: Some("Ada".to_owned()),
            principal_kind: Some("person".to_owned()),
            source: Some("sql_editor".to_owned()),
            query_tag: Some("nightly".to_owned()),
            wall_ns: Some(1_500_000_000),
        }]
    );
    assert_eq!(
        live,
        Some(("ended".to_owned(), Some("platform".to_owned()), 0))
    );
    // A second end changes nothing; the console's read failing later is not the query's end.
    assert!(!statements::finish(&db.store, &o, s.id, &End::Cancelled, t1).await?);
    assert!(statements::row_too_large(&db.store, &o, s.id, t1).await?);
    housekeeping(&db, &StatementHousekeeping::new(Arc::new(NoReattach)), t1).await?;
    let (again, _) = history_of(&db, &k, &s).await?;
    assert_eq!(again, rows);
    assert_eq!(
        due_of(&db, &k, &s).await?,
        0,
        "a finished end queues no diagnosis"
    );
    Ok(())
}

/// The look at a view is the platform's own query: its failure is nobody's history and is not diagnosed.
#[tokio::test]
async fn the_end_of_the_platforms_own_look_at_a_view_writes_no_history_and_no_diagnosis()
-> TestResult {
    let db = TestDb::new().await?;
    let k = compute(&db, "h2").await?;
    let o = owner(&k, Uuid::new_v4());
    let m = member(&db, &k, "running").await?;
    let t0 = at(0)?;
    let look = NewStatement {
        origin: Origin::Lineage,
        ..new_statement(&k, "f", 1, t0)
    };
    statements::insert(&db.store, &o, &look).await?;
    statements::submitted(&db.store, &o, look.id, m, None, t0).await?;
    let end = End::Failed {
        class: "DIVIDE_BY_ZERO".to_owned(),
        error: None,
    };
    assert!(statements::finish(&db.store, &o, look.id, &end, t0).await?);
    let (rows, live) = history_of(&db, &k, &look).await?;
    assert!(rows.is_empty() && live.is_none());
    assert_eq!(due_of(&db, &k, &look).await?, 0);
    Ok(())
}

/// A failed or cancelled end keeps its class; an MCP statement is an agent's source; a row that never named a member
/// (never submitted, so no engine query) writes nothing.
#[tokio::test]
async fn each_end_writes_its_state_and_an_unsubmitted_row_writes_none() -> TestResult {
    let db = TestDb::new().await?;
    let k = compute(&db, "h2").await?;
    let o = owner(&k, Uuid::new_v4());
    let m = member(&db, &k, "running").await?;
    let t0 = at(0)?;
    let failed = new_statement(&k, "f", 1, t0);
    statements::insert(&db.store, &o, &failed).await?;
    statements::submitted(&db.store, &o, failed.id, m, None, t0).await?;
    let end = End::Failed {
        class: "DIVIDE_BY_ZERO".to_owned(),
        error: None,
    };
    assert!(statements::finish(&db.store, &o, failed.id, &end, t0).await?);
    let (rows, _) = history_of(&db, &k, &failed).await?;
    assert_eq!(
        rows.iter()
            .map(|r| (
                r.state.as_str(),
                r.error_class.as_deref(),
                r.principal_id.as_deref()
            ))
            .collect::<Vec<_>>(),
        [("failed", Some("DIVIDE_BY_ZERO"), None)],
        "a principal that is not in the directory has no id"
    );
    assert_eq!(
        due_of(&db, &k, &failed).await?,
        1,
        "a failed end from a route queues its diagnosis"
    );

    let mcp = NewStatement {
        origin: Origin::Mcp {
            jti: "j".to_owned(),
        },
        ..new_statement(&k, "c", 1, t0)
    };
    statements::insert(&db.store, &o, &mcp).await?;
    statements::submitted(&db.store, &o, mcp.id, m, None, t0).await?;
    assert!(statements::finish(&db.store, &o, mcp.id, &End::Cancelled, t0).await?);
    let (rows, _) = history_of(&db, &k, &mcp).await?;
    assert_eq!(
        rows.iter()
            .map(|r| (
                r.state.as_str(),
                r.source.as_deref(),
                r.query_tag.as_deref()
            ))
            .collect::<Vec<_>>(),
        [("cancelled", Some("agent"), None)]
    );

    // An answer to the submit ends a pending row that named its member: that query reached the engine.
    let refused = new_statement(&k, "r", 1, t0);
    statements::insert(&db.store, &o, &refused).await?;
    assert_eq!(
        statements::submitting(&db.store, &o, refused.id, m, SessionMode::Read, t0).await?,
        Submitting::Recorded
    );
    assert!(
        statements::end_pending(
            &db.store,
            &o,
            refused.id,
            &end,
            t0,
            statements::Unsubmitted::Any
        )
        .await?
    );
    assert_eq!(history_of(&db, &k, &refused).await?.0.len(), 1);

    let never = new_statement(&k, "n", 1, t0);
    statements::insert(&db.store, &o, &never).await?;
    assert!(statements::not_run(&db.store, &o, never.id, NotRun::NoMember, t0).await?);
    assert_eq!(history_of(&db, &k, &never).await?, (Vec::new(), None));
    Ok(())
}

/// A query the engine's events reached first (its `query_live` row exists) is the ingest loop's to end: the
/// statement's end writes no history row and leaves the live row as it was.
#[tokio::test]
async fn a_query_the_collector_holds_is_left_to_the_ingest_loop() -> TestResult {
    let db = TestDb::new().await?;
    let k = compute(&db, "h3").await?;
    let o = owner(&k, Uuid::new_v4());
    let m = member(&db, &k, "running").await?;
    let t0 = at(0)?;
    let s = new_statement(&k, "e", 1, t0);
    statements::insert(&db.store, &o, &s).await?;
    statements::submitted(&db.store, &o, s.id, m, None, t0).await?;
    let mut admin = db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO query_live (org_id, workspace_id, compute_id, session_id, query_id, member_id, state, seq) \
         VALUES ($1, $2, $3, $4, $5, $6, 'running', 3)",
    )
    .bind(k.org_id)
    .bind(k.workspace_id)
    .bind(k.compute_id.to_string())
    .bind(s.session_id.to_string())
    .bind(s.operation_id.to_string())
    .bind(m.to_string())
    .execute(&mut admin)
    .await?;
    assert!(statements::finish(&db.store, &o, s.id, &End::Succeeded, t0).await?);
    assert_eq!(
        history_of(&db, &k, &s).await?,
        (Vec::new(), Some(("running".to_owned(), None, 3)))
    );
    Ok(())
}

/// The housekeeping's ends (as the cross-organization role under the row's holder) write the platform end too:
/// a statement on a failed member is lost, and its query failed with the same class.
#[tokio::test]
async fn a_lost_statements_query_is_ended_by_the_housekeeping() -> TestResult {
    let db = TestDb::new().await?;
    let k = compute(&db, "h4").await?;
    let o = owner(&k, person(&db, &k, "Bo").await?);
    let m = member(&db, &k, "running").await?;
    let t0 = at(0)?;
    let s = new_statement(&k, "l", 1, t0);
    statements::insert(&db.store, &o, &s).await?;
    statements::submitted(&db.store, &o, s.id, m, None, t0).await?;
    set_member_state(&db, &k, m, "failed").await?;
    let work = StatementHousekeeping::new(Arc::new(NoReattach));
    housekeeping(&db, &work, t0).await?;
    let (rows, live) = history_of(&db, &k, &s).await?;
    assert_eq!(
        rows.iter()
            .map(|r| (
                r.state.as_str(),
                r.error_class.as_deref(),
                r.ended_by.as_str(),
                r.principal_name.as_deref()
            ))
            .collect::<Vec<_>>(),
        [("failed", Some(MEMBER_LOST), "platform", Some("Bo"))]
    );
    assert_eq!(
        live,
        Some(("ended".to_owned(), Some("platform".to_owned()), 0))
    );
    assert_eq!(
        due_of(&db, &k, &s).await?,
        1,
        "the housekeeping's end queues its diagnosis"
    );
    housekeeping(&db, &work, t0).await?;
    assert_eq!(history_of(&db, &k, &s).await?.0.len(), 1);
    assert_eq!(due_of(&db, &k, &s).await?, 1, "a repeat queues nothing");
    Ok(())
}

/// The end of a statement that was sent hours ago may come after an hour of it was final, so a trigger on
/// `query_history` leaves it for `records.usage_late` (CO-1). Both roles that end statements can write it: the
/// application role in a route and the cross-organization role in the housekeeping.
#[tokio::test]
async fn an_end_hours_after_the_submit_is_left_for_the_late_usage() -> TestResult {
    let db = TestDb::new().await?;
    let k = compute(&db, "h5").await?;
    let o = owner(&k, person(&db, &k, "Cy").await?);
    let m = member(&db, &k, "running").await?;
    let now = at(0)?;
    let sent = now.checked_sub(SignedDuration::from_hours(3))?;
    let by_route = new_statement(&k, "r", 1, sent);
    let by_housekeeping = new_statement(&k, "k", 2, sent);
    for s in [&by_route, &by_housekeeping] {
        statements::insert(&db.store, &o, s).await?;
        assert!(statements::submitted(&db.store, &o, s.id, m, None, sent).await?);
    }
    assert!(statements::finish(&db.store, &o, by_route.id, &End::Succeeded, now).await?);
    set_member_state(&db, &k, m, "failed").await?;
    housekeeping(&db, &StatementHousekeeping::new(Arc::new(NoReattach)), now).await?;
    let mut admin = db.connect_admin().await?;
    for s in [&by_route, &by_housekeeping] {
        assert_eq!(history_of(&db, &k, s).await?.0.len(), 1);
        let late: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM usage_late_records JOIN query_history \
                 USING (org_id, workspace_id, compute_id, session_id, query_id, ended_at) \
             WHERE org_id = $1 AND workspace_id = $2 AND query_id = $3",
        )
        .bind(k.org_id)
        .bind(k.workspace_id)
        .bind(s.operation_id.to_string())
        .fetch_one(&mut admin)
        .await?;
        assert_eq!(late, 1);
    }
    Ok(())
}

#[tokio::test]
async fn open_rows_end_at_the_time_limit_from_submission_and_are_cancelled() -> TestResult {
    let db = TestDb::new().await?;
    let k = compute(&db, "limit1").await?;
    let o = owner(&k, Uuid::new_v4());
    let m = member(&db, &k, "running").await?;
    act_as_statement(&db, &k, m).await?;
    let t0 = at(0)?;
    let hour = SignedDuration::from_hours(1);
    // Created an hour before its submission: the limit counts from the submission.
    let old = new_statement(&k, "old", 1, t0.checked_sub(hour)?);
    let young = new_statement(&k, "young", 1, t0.checked_add(hour)?);
    statements::insert(&db.store, &o, &old).await?;
    statements::submitted(&db.store, &o, old.id, m, Some("h"), t0).await?;
    statements::insert(&db.store, &o, &young).await?;
    statements::submitted(&db.store, &o, young.id, m, None, t0.checked_add(hour)?).await?;
    let follows = Arc::new(Follows::default());
    let work = StatementHousekeeping::new(follows.clone());
    let limit = t0.checked_add(STATEMENT_TIME_LIMIT)?;

    // A second before the limit: both run on.
    housekeeping(&db, &work, limit.checked_sub(SignedDuration::from_secs(1))?).await?;
    assert_eq!(read(&db, &o, old.id).await?.state, StatementState::Running);
    assert!(follows.cancelled.lock().map_err(|_| "lock")?.is_empty());

    // Never submitted, created at the same time: queue time counts, and the limit ends it before its reattach
    // answer (which would end it `NOT_RUN`).
    let queued = new_statement(&k, "queued", 1, t0);
    statements::insert(&db.store, &o, &queued).await?;

    housekeeping(&db, &work, limit).await?;
    for id in [old.id, queued.id] {
        let ended = read(&db, &o, id).await?;
        assert_eq!(
            (
                ended.state,
                ended.error_class.as_deref(),
                ended.finished_at,
                ended.expires_at
            ),
            (
                StatementState::Failed,
                Some(TIME_LIMIT),
                Some(limit),
                limit.checked_add(RESULT_LIFE)?
            )
        );
        assert_eq!(
            ended.error,
            Some(serde_json::json!({ "message": TIME_LIMIT_MESSAGE }))
        );
    }
    assert_eq!(
        read(&db, &o, young.id).await?.state,
        StatementState::Running
    );
    // Only the row that names a reachable member is cancelled in the engine, under its ids.
    let cancelled = std::mem::take(&mut *follows.cancelled.lock().map_err(|_| "lock")?);
    assert_eq!(
        cancelled
            .iter()
            .map(|s| (
                s.id,
                s.member_id,
                s.engine_handle.as_deref(),
                s.address.is_some(),
                s.act_as_statement,
                s.created_at,
            ))
            .collect::<Vec<_>>(),
        vec![(
            old.id,
            Some(m),
            Some("h"),
            true,
            true,
            t0.checked_sub(hour)?
        )],
        "the member's path and the row's creation: the cancel acts for the statement"
    );

    // Ended once: the next turn cancels nothing again (the young row's limit is half an hour on).
    housekeeping(
        &db,
        &work,
        limit.checked_add(SignedDuration::from_mins(30))?,
    )
    .await?;
    assert!(follows.cancelled.lock().map_err(|_| "lock")?.is_empty());
    assert_eq!(
        read(&db, &o, young.id).await?.state,
        StatementState::Running
    );

    // A process with no engine client still ends the row at its limit; it has nothing to cancel.
    let no_engine = StatementHousekeeping::new(Arc::new(NoReattach));
    let young_limit = limit.checked_add(hour)?;
    housekeeping(&db, &no_engine, young_limit).await?;
    let ended = read(&db, &o, young.id).await?;
    assert_eq!(
        (ended.state, ended.error_class.as_deref()),
        (StatementState::Failed, Some(TIME_LIMIT))
    );
    Ok(())
}

/// A notebook session on the compute, ended or not, with an engine session on `member`; the engine session's id.
async fn kept_session(
    db: &TestDb,
    k: &ComputeKey,
    member: Uuid,
    (ended, let_go, moved): (bool, bool, bool),
) -> Result<Uuid, Box<dyn Error>> {
    let (notebook, person, id) = (Uuid::now_v7(), Uuid::new_v4(), Uuid::new_v4());
    let mut tx = db.store.workspace(k.org_id, k.workspace_id).await?;
    sqlx::query(
        "INSERT INTO notebook_sessions (org_id, workspace_id, id, person_id, file_id, compute_id, ended_at) \
         VALUES ($1, $2, $3, $4, gen_random_uuid(), CASE WHEN $6 THEN gen_random_uuid() ELSE $5 END, \
                 CASE WHEN $7 THEN now() END)",
    )
    .bind(k.org_id)
    .bind(k.workspace_id)
    .bind(notebook)
    .bind(person)
    .bind(k.compute_id)
    .bind(moved)
    .bind(ended)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO notebook_engine_sessions (org_id, workspace_id, id, notebook_session_id, person_id, compute_id, \
                                               member_id, server_id, mode, let_go_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, 'server-1', 'write', CASE WHEN $8 THEN now() END)",
    )
    .bind(k.org_id)
    .bind(k.workspace_id)
    .bind(id)
    .bind(notebook)
    .bind(person)
    .bind(k.compute_id)
    .bind(member)
    .bind(let_go)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

/// The engine sessions the workspace still has, sorted.
async fn kept_ids(db: &TestDb, k: &ComputeKey) -> Result<Vec<Uuid>, Box<dyn Error>> {
    let mut tx = db.store.workspace(k.org_id, k.workspace_id).await?;
    let ids = sqlx::query_scalar("SELECT id FROM notebook_engine_sessions ORDER BY id")
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(ids)
}

#[tokio::test]
async fn the_sweep_ends_the_engine_sessions_of_notebooks_that_are_over() -> TestResult {
    let db = TestDb::new().await?;
    let (one, two) = (
        compute(&db, "nbsweep1").await?,
        compute(&db, "nbsweep2").await?,
    );
    let live = member(&db, &one, "running").await?;
    let gone = member(&db, &one, "stopped").await?;
    let other = member(&db, &two, "running").await?;
    let mut stay = vec![
        kept_session(&db, &one, live, (false, false, false)).await?,
        // Its member is gone, but its notebook lives: the next cell must learn that the state is lost.
        kept_session(&db, &one, gone, (false, false, false)).await?,
    ];
    stay.sort_unstable();
    let mut closed = vec![
        kept_session(&db, &one, live, (true, false, false)).await?,
        kept_session(&db, &one, live, (false, true, false)).await?,
        kept_session(&db, &one, live, (false, false, true)).await?,
        kept_session(&db, &two, other, (true, false, false)).await?,
    ];
    closed.sort_unstable();
    // Deleted, with no engine left to tell.
    kept_session(&db, &one, gone, (true, false, false)).await?;

    let follows = Arc::new(Follows::default());
    let sweep = KeptSessionSweep::new(follows.clone());
    housekeeping(&db, &sweep, at(0)?).await?;
    assert_eq!(kept_ids(&db, &one).await?, stay);
    assert!(kept_ids(&db, &two).await?.is_empty());
    let told = follows
        .closed
        .lock()
        .map(|mut c| std::mem::take(&mut *c))
        .unwrap_or_default();
    assert!(told.iter().all(|s| s.address == "127.0.0.1:15003"));
    assert!(told.iter().all(|s| s.mode == SessionMode::Write));
    let mut ids: Vec<Uuid> = told.iter().map(|s| s.session_id).collect();
    ids.sort_unstable();
    assert_eq!(ids, closed);
    Ok(())
}

#[tokio::test]
async fn the_sweep_waits_for_the_statements_of_a_session() -> TestResult {
    let db = TestDb::new().await?;
    let k = compute(&db, "nbsweep3").await?;
    let live = member(&db, &k, "running").await?;
    let id = kept_session(&db, &k, live, (true, true, false)).await?;
    let o = owner(&k, Uuid::new_v4());
    let t0 = at(0)?;
    let mut s = new_statement(&k, "cell", 1, t0);
    s.session_id = id;
    statements::insert(&db.store, &o, &s).await?;
    statements::submitted(&db.store, &o, s.id, live, None, t0).await?;

    let follows = Arc::new(Follows::default());
    let sweep = KeptSessionSweep::new(follows.clone());
    housekeeping(&db, &sweep, t0).await?;
    assert_eq!(kept_ids(&db, &k).await?, vec![id]);

    statements::finish(&db.store, &o, s.id, &End::Succeeded, t0).await?;
    let rows = StatementHousekeeping::new(follows.clone());
    housekeeping(&db, &rows, t0.checked_add(RESULT_LIFE)?).await?;
    housekeeping(&db, &sweep, t0).await?;
    assert!(kept_ids(&db, &k).await?.is_empty());
    assert!(follows.closed.lock().is_ok_and(|c| c.len() == 1));
    Ok(())
}
