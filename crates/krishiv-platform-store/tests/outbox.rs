// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The outbox and the relay (API1-2; `api.md` section 6 row 6 at the store's level): two overlapping transactions
//! committed in the opposite order of their inserts lose nothing for a reader that read in between; two relays,
//! the older one paused inside its stamping transaction, never stamp at once; a reader sees its own scope only,
//! the position role reads no content, and a reader behind the removed rows is told to reload while a row younger
//! than an hour is never removed.

use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::clock::Clock;
use krishiv_platform_store::outbox::relay::{self, Lock, Pass, Relay, STAMP_IDLE_LIMIT};
use krishiv_platform_store::outbox::{
    self, APPENDED, Event, Hold, NewEvent, OutboxRemoval, Read, STAMPED, Scope,
};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Housekeeping, Work};
use krishiv_platform_store::roles::Role;
use krishiv_platform_store::webhooks::{
    self, Attempt, DeliveriesRemoval, EndpointHold, Halt, KEEP_DELIVERIES, Outcome,
};
use krishiv_platform_store::{CrossOrgTx, StoreError};
use krishiv_platform_testkit::{ManualClock, TestDb};
use sqlx::postgres::PgListener;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const LEASE: SignedDuration = SignedDuration::from_secs(2);

fn sqlstate<T>(result: Result<T, sqlx::Error>) -> Option<String> {
    match result {
        Err(sqlx::Error::Database(e)) => e.code().map(|c| c.into_owned()),
        _ => None,
    }
}

fn store_sqlstate<T>(result: Result<T, StoreError>) -> Option<String> {
    match result {
        Err(StoreError::Database(e)) => sqlstate::<()>(Err(e)),
        _ => None,
    }
}

struct Setup {
    db: TestDb,
    clock: Arc<ManualClock>,
    /// Organization A, its workspaces 1 and 2; organization B and its workspace.
    a: Uuid,
    a1: Uuid,
    a2: Uuid,
    b: Uuid,
    b1: Uuid,
}

async fn setup() -> Result<Setup, Box<dyn Error>> {
    let db = TestDb::new().await?;
    // Rows are stamped with the database's time, so the clock of decisions starts at the real time.
    let clock = Arc::new(ManualClock::at(Timestamp::now()));
    let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
    let (a1, a2, b1) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    // Each organization is written by the application role inside its own settings: the cross-organization role
    // inserts nothing.
    for (org, name) in [(a, "a"), (b, "b")] {
        let mut tx = db.store.organization(org).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, $2, $2)")
            .bind(org)
            .bind(name)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
    }
    for (org, ws, label) in [(a, a1, "a1"), (a, a2, "a2"), (b, b1, "b1")] {
        let mut tx = db.store.organization(org).await?;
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
    Ok(Setup {
        db,
        clock,
        a,
        a1,
        a2,
        b,
        b1,
    })
}

fn event(workspace_id: Option<Uuid>, subject_id: Uuid, seq: i64) -> NewEvent {
    NewEvent {
        id: Uuid::new_v4(),
        kind: "run.finished".into(),
        workspace_id,
        subject_type: "run".into(),
        subject_id,
        seq,
        actor: r#"{"kind": "person"}"#.into(),
        data: r#"{"state": "succeeded"}"#.into(),
        schema: 1,
    }
}

fn relay_of(s: &Setup, batch: i64) -> Relay {
    Relay::new(s.db.store.clone(), s.clock.clone(), Uuid::new_v4()).with_timing(
        LEASE,
        batch,
        Duration::from_secs(3600),
    )
}

/// Appends one event in a transaction of its own (a workspace's when `ws` is set) and commits it.
async fn append(s: &Setup, org: Uuid, ws: Option<Uuid>, e: &NewEvent) -> TestResult {
    let mut tx = match ws {
        Some(ws) => s.db.store.workspace(org, ws).await?,
        None => s.db.store.organization(org).await?,
    };
    outbox::append(&mut tx, e).await?;
    tx.commit().await?;
    Ok(())
}

async fn read(s: &Setup, org: Uuid, after: i64, scope: Scope) -> Result<Read, Box<dyn Error>> {
    let mut tx = s.db.store.organization(org).await?;
    let r = outbox::read_after(&mut tx, after, scope, 1000).await?;
    tx.commit().await?;
    Ok(r)
}

fn events(r: Read) -> Result<Vec<Event>, Box<dyn Error>> {
    match r {
        Read::Events(e) => Ok(e),
        Read::Reload => Err("reload where events were expected".into()),
    }
}

async fn start(s: &Setup, org: Uuid) -> Result<i64, Box<dyn Error>> {
    let mut tx = s.db.store.organization(org).await?;
    let p = outbox::start_position(&mut tx).await?;
    tx.commit().await?;
    Ok(p)
}

/// Every row's position, by event id.
async fn positions(s: &Setup) -> Result<Vec<(Uuid, Option<i64>)>, Box<dyn Error>> {
    let mut admin = s.db.connect_admin().await?;
    Ok(
        sqlx::query_as("SELECT id, position FROM outbox ORDER BY insert_order")
            .fetch_all(&mut admin)
            .await?,
    )
}

#[tokio::test]
async fn two_transactions_committed_in_the_opposite_order_lose_nothing_for_a_reader_in_between()
-> TestResult {
    let s = setup().await?;
    let mut relay = relay_of(&s, 1000);
    let from = start(&s, s.a).await?;

    // T1 inserts first and stays open; T2 inserts later and commits first.
    let (e1, e2) = (
        event(Some(s.a1), Uuid::new_v4(), 1),
        event(Some(s.a1), Uuid::new_v4(), 1),
    );
    let mut t1 = s.db.store.workspace(s.a, s.a1).await?;
    outbox::append(&mut t1, &e1).await?;
    append(&s, s.a, Some(s.a1), &e2).await?;

    // T1's row is not committed, so the relay cannot see it: it stamps T2's alone.
    let pass = relay.pass().await?;
    assert_eq!(
        pass,
        Pass::Stamped {
            rows: 1,
            last: positions(&s).await?[0].1,
            more: false,
        }
    );
    // The reader polls between the two commits: it sees T2's event only.
    let seen = events(read(&s, s.a, from, Scope::Workspace(s.a1)).await?)?;
    assert_eq!(seen.iter().map(|e| e.id).collect::<Vec<_>>(), [e2.id]);
    let last = seen[0].position;

    t1.commit().await?;
    relay.pass().await?;
    // After its last position the reader gets T1's event, which committed later and was stamped after it.
    let seen = events(read(&s, s.a, last, Scope::Workspace(s.a1)).await?)?;
    assert_eq!(seen.iter().map(|e| e.id).collect::<Vec<_>>(), [e1.id]);
    assert!(seen[0].position > last);
    let got = &seen[0];
    assert_eq!(
        (
            got.kind.as_str(),
            got.org_id,
            got.workspace_id,
            got.subject_type.as_str(),
            got.seq,
            got.schema
        ),
        ("run.finished", s.a, Some(s.a1), "run", 1, 1)
    );
    assert_eq!(got.data, r#"{"state": "succeeded"}"#);
    assert!(Timestamp::now().duration_since(got.time).abs() < SignedDuration::from_mins(1));
    Ok(())
}

#[tokio::test]
async fn a_relay_paused_inside_its_stamping_transaction_never_stamps_beside_the_next_one()
-> TestResult {
    let s = setup().await?;
    for n in 1..=3 {
        append(&s, s.a, None, &event(None, Uuid::new_v4(), n)).await?;
    }

    // Relay A takes the lease, opens its stamping transaction, stamps and pauses before the commit.
    let a = Uuid::new_v4();
    let mut tx = s.db.store.cross_organization().await?;
    let epoch = relay::take(&mut tx, a, None, s.clock.now(), LEASE)
        .await?
        .ok_or("A did not get the free lease")?;
    tx.commit().await?;
    let idle = SignedDuration::from_secs(1);
    let mut a_tx = s.db.store.position().await?;
    let Lock::Held(mut locked) = relay::lock(&mut a_tx, a, epoch, s.clock.now(), idle).await?
    else {
        return Err("A's fresh lease was not held".into());
    };
    assert_eq!(
        relay::stamp(&mut locked, relay::Table::Outbox, relay::Days::ALL, 1000)
            .await?
            .rows,
        3
    );

    // A's lease runs out while it sleeps. Relay B waits on the lease row until the server ends A's transaction,
    // then takes the lease over with the next epoch and stamps the rows itself.
    s.clock.advance(LEASE + SignedDuration::from_secs(1));
    let mut b = relay_of(&s, 1000);
    let pass = b.pass().await?;
    assert!(matches!(pass, Pass::Stamped { rows: 3, .. }), "{pass:?}");
    assert_eq!(b.epoch(), Some(epoch + 1));
    // A wakes: its commit fails, so none of its positions exist.
    assert!(a_tx.commit().await.is_err(), "A's paused stamp committed");
    let rows = positions(&s).await?;
    assert!(rows.iter().all(|(_, p)| p.is_some()));
    let Pass::Stamped {
        last: Some(last), ..
    } = pass
    else {
        return Err("B gave no position".into());
    };
    assert_eq!(rows.last().and_then(|r| r.1), Some(last));

    // A, paused instead between taking the lease and stamping, finds the epoch moved and writes nothing.
    append(&s, s.a, None, &event(None, Uuid::new_v4(), 1)).await?;
    let mut late = s.db.store.position().await?;
    assert!(
        !relay::lock(&mut late, a, epoch, s.clock.now(), STAMP_IDLE_LIMIT)
            .await?
            .is_held()
    );
    late.rollback().await?;
    // So does a relay whose own lease lapsed, even when nobody took it yet.
    s.clock.advance(LEASE + SignedDuration::from_secs(1));
    let mut lapsed = s.db.store.position().await?;
    let b_id = b_holder(&s).await?;
    assert!(
        !relay::lock(
            &mut lapsed,
            b_id,
            epoch + 1,
            s.clock.now(),
            STAMP_IDLE_LIMIT
        )
        .await?
        .is_held()
    );
    lapsed.rollback().await?;
    // B renews on its next pass with the same epoch, as nobody took the lease.
    assert!(matches!(b.pass().await?, Pass::Stamped { rows: 1, .. }));
    assert_eq!(b.epoch(), Some(epoch + 1));
    // While B holds a live lease, a third relay stands by.
    let mut c = relay_of(&s, 1000);
    assert_eq!(c.pass().await?, Pass::Standby);
    assert_eq!(c.epoch(), None);
    Ok(())
}

async fn b_holder(s: &Setup) -> Result<Uuid, Box<dyn Error>> {
    let mut admin = s.db.connect_admin().await?;
    let holder: String = sqlx::query_scalar("SELECT holder FROM relay_lease")
        .fetch_one(&mut admin)
        .await?;
    Ok(holder.parse()?)
}

#[tokio::test]
async fn a_relay_that_lost_its_lease_mid_pass_reports_lost_and_stamps_in_batches() -> TestResult {
    let s = setup().await?;
    for n in 1..=5 {
        append(&s, s.a, None, &event(None, Uuid::new_v4(), n)).await?;
    }
    let mut r = relay_of(&s, 2);
    // Batches of two: a full batch asks for another, the short one ends the pass.
    assert!(matches!(r.pass().await?, Pass::Stamped { rows: 5, .. }));
    let p: Vec<i64> = positions(&s).await?.iter().filter_map(|r| r.1).collect();
    assert!(p.windows(2).all(|w| w[0] < w[1]), "{p:?}");

    // Another holder takes the lapsed lease; the first relay's next pass stands by.
    s.clock.advance(LEASE + SignedDuration::from_secs(1));
    let mut other = relay_of(&s, 2);
    assert!(matches!(other.pass().await?, Pass::Stamped { rows: 0, .. }));
    assert_eq!(r.pass().await?, Pass::Standby);
    assert_eq!(r.epoch(), None);
    Ok(())
}

#[tokio::test]
async fn many_events_are_appended_in_one_statement_or_none_of_them() -> TestResult {
    let s = setup().await?;
    let mut other_schema = event(None, Uuid::new_v4(), 7);
    other_schema.schema = 3;
    let sent = [event(Some(s.a1), Uuid::new_v4(), 1), other_schema];
    let mut tx = s.db.store.workspace(s.a, s.a1).await?;
    outbox::append_all(&mut tx, &[]).await?;
    outbox::append_all(&mut tx, &sent).await?;
    tx.commit().await?;

    // One of them names another workspace than the transaction's: none is written.
    let mut tx = s.db.store.workspace(s.a, s.a1).await?;
    let refused = [
        event(Some(s.a1), Uuid::new_v4(), 1),
        event(Some(s.a2), Uuid::new_v4(), 1),
    ];
    assert!(matches!(
        outbox::append_all(&mut tx, &refused).await,
        Err(StoreError::Refused(_))
    ));
    drop(tx);

    relay_of(&s, 1000).pass().await?;
    let mut got = events(read(&s, s.a, 0, Scope::Workspace(s.a1)).await?)?;
    got.sort_by_key(|e| e.seq);
    let got: Vec<_> = got
        .iter()
        .map(|e| (e.id, e.subject_id, e.seq, e.schema))
        .collect();
    let wanted: Vec<_> = sent
        .iter()
        .map(|e| (e.id, e.subject_id, e.seq, e.schema))
        .collect();
    assert_eq!(got, wanted);
    Ok(())
}

/// A notice's event is its person's: neither the workspace's readers nor the organization's get it.
#[tokio::test]
async fn a_notices_event_is_left_out_of_what_a_reader_gets() -> TestResult {
    let s = setup().await?;
    let of_a_notice = |ws| NewEvent {
        subject_type: "notice".into(),
        ..event(ws, Uuid::new_v4(), 1)
    };
    let plain = event(Some(s.a1), Uuid::new_v4(), 1);
    append(&s, s.a, Some(s.a1), &of_a_notice(Some(s.a1))).await?;
    append(&s, s.a, None, &of_a_notice(None)).await?;
    append(&s, s.a, Some(s.a1), &plain).await?;
    relay_of(&s, 1000).pass().await?;
    for (scope, wanted) in [
        (Scope::Workspace(s.a1), vec![plain.id]),
        (Scope::Organization, vec![]),
    ] {
        let got = events(read(&s, s.a, 0, scope).await?)?;
        assert_eq!(got.iter().map(|e| e.id).collect::<Vec<_>>(), wanted);
    }
    Ok(())
}

#[tokio::test]
async fn a_reader_sees_its_own_scope_and_an_append_names_only_its_own_workspace() -> TestResult {
    let s = setup().await?;
    let subject = Uuid::new_v4();
    let (in_a1, in_a2, org_a, in_b1) = (
        event(Some(s.a1), subject, 1),
        event(Some(s.a2), Uuid::new_v4(), 1),
        event(None, Uuid::new_v4(), 1),
        event(Some(s.b1), Uuid::new_v4(), 1),
    );
    append(&s, s.a, Some(s.a1), &in_a1).await?;
    // A workspace's transaction may leave the workspace out: it is the transaction's.
    append(
        &s,
        s.a,
        Some(s.a2),
        &NewEvent {
            workspace_id: None,
            ..in_a2.clone()
        },
    )
    .await?;
    append(&s, s.a, None, &org_a).await?;
    append(&s, s.b, Some(s.b1), &in_b1).await?;
    relay_of(&s, 1000).pass().await?;

    let ids = |r: Vec<Event>| r.into_iter().map(|e| e.id).collect::<Vec<_>>();
    assert_eq!(
        ids(events(read(&s, s.a, 0, Scope::Workspace(s.a1)).await?)?),
        [in_a1.id]
    );
    assert_eq!(
        ids(events(read(&s, s.a, 0, Scope::Workspace(s.a2)).await?)?),
        [in_a2.id]
    );
    assert_eq!(
        ids(events(read(&s, s.a, 0, Scope::Organization).await?)?),
        [org_a.id]
    );
    // B's workspace, read from A's transaction, shows nothing of B.
    assert!(events(read(&s, s.a, 0, Scope::Workspace(s.b1)).await?)?.is_empty());
    assert_eq!(
        ids(events(read(&s, s.b, 0, Scope::Workspace(s.b1)).await?)?),
        [in_b1.id]
    );
    // A new stream of B starts after B's newest event, not A's.
    assert_eq!(
        start(&s, s.b).await?,
        events(read(&s, s.b, 0, Scope::Workspace(s.b1)).await?)?[0].position
    );

    // A workspace's transaction refuses an event of another workspace.
    let mut tx = s.db.store.workspace(s.a, s.a1).await?;
    let other = outbox::append(&mut tx, &event(Some(s.a2), Uuid::new_v4(), 1)).await;
    assert!(matches!(other, Err(StoreError::Refused(_))), "{other:?}");
    tx.rollback().await?;
    // A repeated sequence number of one subject is refused, and so are a bad type and bad JSON.
    for (bad, code) in [
        (event(Some(s.a1), subject, 1), "23505"),
        (
            NewEvent {
                kind: "Run.Finished".into(),
                ..event(Some(s.a1), Uuid::new_v4(), 1)
            },
            "23514",
        ),
        (
            NewEvent {
                data: "{".into(),
                ..event(Some(s.a1), Uuid::new_v4(), 1)
            },
            "22P02",
        ),
    ] {
        let mut tx = s.db.store.workspace(s.a, s.a1).await?;
        let got = outbox::append(&mut tx, &bad).await;
        assert_eq!(store_sqlstate(got).as_deref(), Some(code), "{bad:?}");
        tx.rollback().await?;
    }
    let mut tx = s.db.store.organization(s.a).await?;
    for limit in [0, 1001] {
        let got = outbox::read_after(&mut tx, 0, Scope::Organization, limit).await;
        assert!(matches!(got, Err(StoreError::Refused(_))), "{limit}");
    }
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn the_position_role_sets_a_position_once_and_reads_no_content() -> TestResult {
    let s = setup().await?;
    append(&s, s.a, None, &event(None, Uuid::new_v4(), 1)).await?;
    relay_of(&s, 1000).pass().await?;
    let mut pos = s.db.connect(Role::Position).await?;
    for sql in [
        "SELECT data FROM outbox",
        "SELECT actor FROM outbox",
        "UPDATE outbox SET data = '{}'",
        "DELETE FROM outbox",
        "INSERT INTO outbox_floor DEFAULT VALUES",
        "UPDATE relay_lease SET epoch = epoch + 1",
    ] {
        let got = sqlx::query(sql).execute(&mut pos).await;
        assert_eq!(sqlstate(got).as_deref(), Some("42501"), "{sql}");
    }
    // A stamped row is outside the update policy: nothing changes.
    let moved = sqlx::query("UPDATE outbox SET position = position + 100")
        .execute(&mut pos)
        .await?
        .rows_affected();
    assert_eq!(moved, 0);
    // An unstamped row cannot be given a null position (the policy's check).
    append(&s, s.a, None, &event(None, Uuid::new_v4(), 2)).await?;
    let unset = sqlx::query("UPDATE outbox SET position = NULL WHERE position IS NULL")
        .execute(&mut pos)
        .await;
    assert_eq!(sqlstate(unset).as_deref(), Some("42501"));
    // Only the relay gives a position: the application role, even in its own organization, inserts the content
    // columns only and changes nothing; the cross-organization role reads and deletes but never writes.
    for sql in [
        "UPDATE outbox SET position = 1",
        "UPDATE outbox SET data = '{}'",
        "DELETE FROM outbox",
        "INSERT INTO outbox (org_id, id, type, subject_type, subject_id, seq, actor, data, schema, position) \
         SELECT org_id, gen_random_uuid(), type, subject_type, gen_random_uuid(), 1, actor, data, schema, 7 \
         FROM outbox LIMIT 1",
        "INSERT INTO outbox OVERRIDING SYSTEM VALUE \
         SELECT org_id, gen_random_uuid(), workspace_id, type, subject_type, gen_random_uuid(), 1, actor, data, \
                schema, created_at, 999999 FROM outbox LIMIT 1",
    ] {
        let mut sp = s.db.store.organization(s.a).await?;
        let got = sqlx::query(sql).execute(&mut *sp).await;
        assert_eq!(sqlstate(got).as_deref(), Some("42501"), "app: {sql}");
        sp.rollback().await?;
    }
    for sql in [
        "UPDATE outbox SET position = position + 1",
        "INSERT INTO outbox_floor DEFAULT VALUES",
    ] {
        let mut x = s.db.connect(Role::CrossOrg).await?;
        let got = sqlx::query(sql).execute(&mut x).await;
        assert_eq!(sqlstate(got).as_deref(), Some("42501"), "xorg: {sql}");
    }

    // The application role with no organization set sees no row at all (the tenancy policy).
    let mut app = s.db.connect(Role::App).await?;
    let none: i64 = sqlx::query_scalar("SELECT count(*) FROM outbox")
        .fetch_one(&mut app)
        .await?;
    assert_eq!(
        none, 0,
        "the application role without a setting saw outbox rows"
    );
    Ok(())
}

/// A webhook endpoint "of phase 2" that still needs every row from a position.
#[derive(Debug)]
struct Behind(i64);

impl Hold for Behind {
    fn oldest_needed<'a>(
        &'a self,
        _tx: &'a mut CrossOrgTx,
        _now: Timestamp,
    ) -> BoxFuture<'a, Result<Option<i64>, StoreError>> {
        Box::pin(async move { Ok(Some(self.0)) })
    }
}

/// Moves the rows' write and stamp times back by `by` (the database stamps both with its own time).
async fn age(s: &Setup, ids: &[Uuid], by: SignedDuration) -> TestResult {
    let mut admin = s.db.connect_admin().await?;
    sqlx::query(
        "UPDATE outbox SET created_at = created_at - make_interval(secs => $2::double precision), \
             positioned_at = positioned_at - make_interval(secs => $2::double precision) \
         WHERE id = ANY ($1)",
    )
    .bind(ids)
    .bind(by.as_secs_f64())
    .execute(&mut admin)
    .await?;
    Ok(())
}

async fn remove(s: &Setup, work: OutboxRemoval) -> TestResult {
    let mut hk = Housekeeping::new(s.db.store.clone(), s.clock.clone(), Uuid::new_v4());
    hk.register(Arc::new(work))?;
    hk.start().await?;
    let report = hk.pass().await?;
    assert!(
        report.failed.is_empty() && report.lost.is_empty(),
        "{report:?}"
    );
    // Due again only a period later: move the clock for the next call.
    s.clock.advance(SignedDuration::from_mins(11));
    Ok(())
}

#[tokio::test]
async fn old_rows_of_every_organization_go_and_no_holder_deletes_nothing() -> TestResult {
    let s = setup().await?;
    let mut relay = relay_of(&s, 1000);
    // Interleaved positions: one batch holds rows of both organizations, and of a workspace and the root.
    let mut ids = Vec::new();
    for (n, (org, ws)) in [
        (s.a, None),
        (s.b, Some(s.b1)),
        (s.a, Some(s.a1)),
        (s.b, None),
    ]
    .into_iter()
    .enumerate()
    {
        let e = event(ws, Uuid::new_v4(), i64::try_from(n)? + 1);
        ids.push(e.id);
        append(&s, org, ws, &e).await?;
    }
    relay.pass().await?;
    age(&s, &ids, SignedDuration::from_hours(2)).await?;

    // With no holder set the cross-organization role reads every row and deletes none.
    let mut tx = s.db.store.cross_organization().await?;
    let gone = sqlx::query("DELETE FROM outbox").execute(&mut *tx).await?;
    tx.commit().await?;
    assert_eq!(gone.rows_affected(), 0);
    assert_eq!(positions(&s).await?.len(), 4);

    // The removal deletes each organization's rows under its own settings, in one batch.
    remove(&s, OutboxRemoval::default()).await?;
    assert!(positions(&s).await?.is_empty());
    assert_eq!(read(&s, s.a, 0, Scope::Organization).await?, Read::Reload);
    assert_eq!(read(&s, s.b, 0, Scope::Organization).await?, Read::Reload);
    Ok(())
}

#[tokio::test]
async fn with_one_organizations_delete_refused_the_floor_does_not_move() -> TestResult {
    let s = setup().await?;
    let mut relay = relay_of(&s, 1000);
    let mut ids = Vec::new();
    for (n, org) in [s.a, s.b].into_iter().enumerate() {
        let e = event(None, Uuid::new_v4(), i64::try_from(n)? + 1);
        ids.push(e.id);
        append(&s, org, None, &e).await?;
    }
    relay.pass().await?;
    age(&s, &ids, SignedDuration::from_hours(2)).await?;
    // Organization b's delete removes nothing and raises nothing: a restrictive policy on this test's own
    // database (a per-test copy of the template; no role changes, so not in the role-altering group).
    let mut admin = s.db.connect_admin().await?;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE POLICY keep_b ON outbox AS RESTRICTIVE FOR DELETE TO krishiv_platform_xorg \
         USING (org_id <> '{}')",
        s.b
    )))
    .execute(&mut admin)
    .await?;

    let mut hk = Housekeeping::new(s.db.store.clone(), s.clock.clone(), Uuid::new_v4());
    hk.register(Arc::new(OutboxRemoval::default()))?;
    hk.start().await?;
    let report = hk.pass().await?;
    assert_eq!(report.failed.len(), 1, "{report:?}");
    let floor: i64 = sqlx::query_scalar("SELECT removed_through FROM outbox_floor")
        .fetch_one(&mut admin)
        .await?;
    assert_eq!(floor, 0);
    // Both organizations' rows are still there: the run rolled back, a's delete with it.
    assert_eq!(positions(&s).await?.len(), 2);

    sqlx::query("DROP POLICY keep_b ON outbox")
        .execute(&mut admin)
        .await?;
    s.clock.advance(SignedDuration::from_mins(11));
    remove(&s, OutboxRemoval::default()).await?;
    assert!(positions(&s).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn old_rows_go_as_a_prefix_and_a_reader_behind_them_is_told_to_reload() -> TestResult {
    let s = setup().await?;
    let mut relay = relay_of(&s, 1000);
    let mut ids = Vec::new();
    for n in 1..=6 {
        let e = event(None, Uuid::new_v4(), n);
        ids.push(e.id);
        append(&s, s.a, None, &e).await?;
    }
    relay.pass().await?;
    let p: Vec<i64> = positions(&s).await?.iter().filter_map(|r| r.1).collect();
    // Rows 1, 2 and 4 are two hours old, row 3 is young, rows 5 and 6 are young: only 1 and 2 may go (4 is
    // behind the young row 3 in position order, so it stays and the removed set stays a prefix).
    age(&s, &[ids[0], ids[1], ids[3]], SignedDuration::from_hours(2)).await?;
    // An unstamped old row is never removed.
    let unstamped = event(None, Uuid::new_v4(), 7);
    append(&s, s.a, None, &unstamped).await?;
    age(&s, &[unstamped.id], SignedDuration::from_hours(30)).await?;

    let before = events(read(&s, s.a, 0, Scope::Organization).await?)?;
    assert_eq!(before.len(), 6);
    // Batches of one: the work asks for another step and the loop runs it in the same pass.
    remove(&s, OutboxRemoval::default().batch(1)).await?;
    let left: Vec<Uuid> = positions(&s).await?.iter().map(|r| r.0).collect();
    assert_eq!(left, [&ids[2..], &[unstamped.id]].concat());
    // A reader still at 0, or at row 1, missed rows: reload. One at row 2 continues with row 3.
    assert_eq!(read(&s, s.a, 0, Scope::Organization).await?, Read::Reload);
    assert_eq!(
        read(&s, s.a, p[0], Scope::Organization).await?,
        Read::Reload
    );
    let next = events(read(&s, s.a, p[1], Scope::Organization).await?)?;
    assert_eq!(next.first().map(|e| e.id), Some(ids[2]));
    // A new stream starts past the removed prefix, and B (with no row) starts at the floor.
    assert_eq!(start(&s, s.b).await?, p[1]);
    assert!(start(&s, s.a).await? >= p[5]);

    // Once row 3 is old too, rows 3 and 4 go; 5 and 6 stay.
    age(&s, &[ids[2]], SignedDuration::from_hours(2)).await?;
    remove(&s, OutboxRemoval::default()).await?;
    let left: Vec<Uuid> = positions(&s).await?.iter().map(|r| r.0).collect();
    assert_eq!(left, [ids[4], ids[5], unstamped.id]);

    // The row written thirty hours ago is stamped only now: its age counts from the stamp, so it stays for the
    // stream's hour even though rows 5 and 6 go once they are old.
    relay.pass().await?;
    age(&s, &[ids[4], ids[5]], SignedDuration::from_hours(2)).await?;
    remove(&s, OutboxRemoval::default()).await?;
    let left: Vec<Uuid> = positions(&s).await?.iter().map(|r| r.0).collect();
    assert_eq!(left, [unstamped.id]);
    Ok(())
}

#[tokio::test]
async fn only_an_active_endpoint_holds_what_it_has_not_been_sent() -> TestResult {
    let s = setup().await?;
    let mut relay = relay_of(&s, 1000);
    let mut ids = Vec::new();
    for n in 1..=3 {
        let e = event(Some(s.a1), Uuid::new_v4(), n);
        ids.push(e.id);
        append(&s, s.a, Some(s.a1), &e).await?;
    }
    relay.pass().await?;
    let p: Vec<i64> = positions(&s).await?.iter().filter_map(|r| r.1).collect();
    age(&s, &ids, SignedDuration::from_hours(3)).await?;
    // One endpoint was sent the first event; the paused and failing ones are further behind.
    for (name, state, position) in [
        ("sent", "active", p[0]),
        ("off", "paused", 0),
        ("bad", "failing", 0),
    ] {
        let mut tx = s.db.store.workspace(s.a, s.a1).await?;
        sqlx::query(
            "INSERT INTO webhook_endpoints (org_id, workspace_id, id, name, name_key, url, event_types, \
             secret_ref, state, position, owner_id) \
             VALUES ($1, $2, $3, $4, $4, 'https://example.com/hook', '{run.finished}', 'env:X', $5, $6, $3)",
        )
        .bind(s.a)
        .bind(s.a1)
        .bind(Uuid::new_v4())
        .bind(name)
        .bind(state)
        .bind(position)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
    }
    remove(&s, OutboxRemoval::default().holding(Arc::new(EndpointHold))).await?;
    let left: Vec<Uuid> = positions(&s).await?.iter().map(|r| r.0).collect();
    assert_eq!(left, &ids[1..]);
    Ok(())
}

#[tokio::test]
async fn an_endpoint_behind_holds_rows_back_up_to_a_day() -> TestResult {
    let s = setup().await?;
    let mut relay = relay_of(&s, 1000);
    let mut ids = Vec::new();
    for n in 1..=4 {
        let e = event(Some(s.a1), Uuid::new_v4(), n);
        ids.push(e.id);
        append(&s, s.a, Some(s.a1), &e).await?;
    }
    relay.pass().await?;
    let p: Vec<i64> = positions(&s).await?.iter().filter_map(|r| r.1).collect();
    // Rows 1 and 2 are thirty hours old, rows 3 and 4 three hours: all past the hour.
    age(&s, &ids[..2], SignedDuration::from_hours(30)).await?;
    age(&s, &ids[2..], SignedDuration::from_hours(3)).await?;
    // An endpoint still needs row 2 onward: row 1 goes (old and not needed), row 2 goes too (past the day),
    // rows 3 and 4 stay for the endpoint.
    remove(&s, OutboxRemoval::default().holding(Arc::new(Behind(p[1])))).await?;
    let left: Vec<Uuid> = positions(&s).await?.iter().map(|r| r.0).collect();
    assert_eq!(left, &ids[2..]);
    // Without the endpoint, the rest goes.
    remove(&s, OutboxRemoval::default()).await?;
    assert!(positions(&s).await?.is_empty());
    let floor = start(&s, s.a).await?;
    assert_eq!(floor, p[3]);
    // A position given after the removal is above the floor.
    append(&s, s.a, Some(s.a1), &event(Some(s.a1), Uuid::new_v4(), 5)).await?;
    relay.pass().await?;
    let after = events(read(&s, s.a, floor, Scope::Workspace(s.a1)).await?)?;
    assert_eq!(after.len(), 1);
    assert!(after[0].position > floor);
    Ok(())
}

#[tokio::test]
async fn an_append_wakes_the_running_relay_and_a_stamp_notifies_streams() -> TestResult {
    let s = setup().await?;
    let mut stamped =
        PgListener::connect_with(&sqlx::PgPool::connect_lazy_with(s.db.options(Role::App))).await?;
    stamped.listen(STAMPED).await?;
    let relay = relay_of(&s, 1000);
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let passes = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = passes.clone();
    let task = tokio::spawn(relay.run(
        async {
            let _ = stopped.await;
        },
        move |table, p| {
            if let (relay::Table::Outbox, Ok(mut v)) = (table, seen.lock()) {
                v.push(p.map_err(|e| e.to_string()));
            }
        },
    ));
    // The first pass at start stamps nothing; the tick is an hour, so only the append's notification can wake
    // the relay for the second. Wait for that first pass to be reported (a fixed sleep raced it on a loaded
    // runner: the start pass then stamped the append itself, and only one pass was seen).
    tokio::time::timeout(Duration::from_secs(10), async {
        while passes.lock().map_or(true, |v| v.is_empty()) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await?;
    append(&s, s.a, None, &event(None, Uuid::new_v4(), 1)).await?;
    let note = tokio::time::timeout(Duration::from_secs(10), stamped.recv()).await??;
    let p = positions(&s).await?;
    assert_eq!(note.payload(), p[0].1.ok_or("no position")?.to_string());
    let _ = stop.send(());
    task.await?;
    let passes = passes.lock().map_err(|_| "poisoned")?.clone();
    assert!(passes.iter().all(Result::is_ok), "{passes:?}");
    assert!(passes.len() >= 2, "{passes:?}");
    assert_eq!(APPENDED, "krishiv_outbox_appended");
    Ok(())
}

#[test]
fn the_outbox_removal_is_store_work() {
    let names: Vec<&str> = krishiv_platform_store::queue::housekeeping::store_work()
        .iter()
        .map(|w| w.name())
        .collect();
    assert_eq!(
        names,
        [
            "store.setup_links_expired",
            "store.sign_in_expired",
            "store.session_grants_expired",
            "store.outbox_aged",
            "store.webhook_deliveries_aged",
            "store.table_commit_stats_aged",
            "store.table_scan_stats_aged"
        ]
    );
}

async fn lease_end(s: &Setup) -> Result<i64, Box<dyn Error>> {
    let mut admin = s.db.connect_admin().await?;
    Ok(sqlx::query_scalar(
        "SELECT (extract(epoch FROM expires_at) * 1000000)::bigint FROM relay_lease",
    )
    .fetch_one(&mut admin)
    .await?)
}

#[tokio::test]
async fn the_lease_is_renewed_only_past_half_its_length_and_between_batches() -> TestResult {
    let s = setup().await?;
    let mut r = relay_of(&s, 2);
    r.pass().await?;
    let first = lease_end(&s).await?;
    // Passes within the first half of the lease reuse it: the lease row is not written.
    s.clock.advance(LEASE / 4);
    r.pass().await?;
    assert_eq!(lease_end(&s).await?, first);
    // Past half the lease the next pass renews it, keeping the epoch.
    s.clock.advance(LEASE / 2);
    r.pass().await?;
    assert!(lease_end(&s).await? > first);
    assert_eq!(r.epoch(), Some(1));

    // A pass over a backlog of full batches renews between them: a clock past half the lease at every lock
    // still ends in `Stamped`, never in a self-made `Lost`.
    for n in 1..=6 {
        append(&s, s.a, None, &event(None, Uuid::new_v4(), n)).await?;
    }
    let ticking = Arc::new(Ticking {
        clock: s.clock.clone(),
        step: LEASE * 3 / 4,
    });
    let mut slow = Relay::new(s.db.store.clone(), ticking, Uuid::new_v4()).with_timing(
        LEASE,
        2,
        Duration::from_secs(3600),
    );
    s.clock.advance(LEASE * 2);
    assert!(matches!(slow.pass().await?, Pass::Stamped { rows: 6, .. }));
    Ok(())
}

/// A clock that moves `step` forward each time it is read (a relay slower than half its lease per batch).
#[derive(Debug)]
struct Ticking {
    clock: Arc<ManualClock>,
    step: SignedDuration,
}

impl Clock for Ticking {
    fn now(&self) -> Timestamp {
        self.clock.advance(self.step);
        self.clock.now()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_burst_of_appends_is_stamped_in_one_pass_not_one_per_append() -> TestResult {
    let s = setup().await?;
    let relay = relay_of(&s, 1000);
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let (go, gate) = std::sync::mpsc::channel::<()>();
    let passes = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = passes.clone();
    let task = tokio::spawn(relay.run(
        async {
            let _ = stopped.await;
        },
        move |table, p| {
            if table != relay::Table::Outbox {
                return;
            }
            let first = seen.lock().map(|mut v| {
                v.push(p.map_err(|e| e.to_string()));
                v.len() == 1
            });
            // The relay is held after its first pass until the burst is in, so the burst's notifications are
            // all buffered when it looks again.
            // `block_in_place` hands this worker's other tasks to the runtime while it waits.
            if first.unwrap_or(false) {
                tokio::task::block_in_place(|| {
                    let _ = gate.recv();
                });
            }
        },
    ));
    tokio::time::sleep(Duration::from_millis(300)).await;
    for n in 1..=200 {
        append(&s, s.a, None, &event(None, Uuid::new_v4(), n)).await?;
    }
    let _ = go.send(());
    for _ in 0..100 {
        if positions(&s).await?.iter().all(|r| r.1.is_some()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let _ = stop.send(());
    task.await?;
    assert!(positions(&s).await?.iter().all(|r| r.1.is_some()));
    let passes = passes.lock().map_err(|_| "poisoned")?.clone();
    assert!(passes.iter().all(Result::is_ok), "{passes:?}");
    // The first pass, the one that stamps the burst, and at most one for a notification that came in while the
    // drain ran: not 200.
    assert!(passes.len() <= 3, "{} passes for one burst", passes.len());
    Ok(())
}

/// Runs a relay of one row a batch over `rows` waiting rows until `enough` rows are stamped or `stop_first`, and
/// answers the outbox passes' rows and whether each left more. The tick is an hour and nothing is appended while it
/// runs, so only a pass that left rows can start the next.
async fn drain(s: &Setup, stop_first: bool) -> Result<Vec<(u64, bool)>, Box<dyn Error>> {
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let mut stop = Some(stop);
    if stop_first && let Some(stop) = stop.take() {
        let _ = stop.send(());
    }
    let passes = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = passes.clone();
    let run = relay_of(s, 1).run(
        async {
            let _ = stopped.await;
        },
        move |table, pass| {
            let Ok(Pass::Stamped { rows, more, .. }) = pass else {
                return;
            };
            if table != relay::Table::Outbox {
                return;
            }
            if let Ok(mut v) = seen.lock() {
                v.push((rows, more));
            }
            if !more && let Some(stop) = stop.take() {
                let _ = stop.send(());
            }
        },
    );
    tokio::time::timeout(Duration::from_secs(60), run).await?;
    let passes = passes.lock().map_err(|_| "poisoned")?.clone();
    Ok(passes)
}

#[tokio::test]
async fn a_backlog_is_stamped_in_bounded_passes_that_follow_at_once_and_a_stop_comes_between()
-> TestResult {
    let s = setup().await?;
    let limit = relay::OUTBOX_BATCHES;
    for n in 0..2 * limit + 3 {
        append(
            &s,
            s.a,
            None,
            &event(None, Uuid::new_v4(), i64::try_from(n)? + 1),
        )
        .await?;
    }
    // Told to stop: the pass it is in ends at its limit, and the rest of the backlog is left.
    assert_eq!(drain(&s, true).await?, [(limit, true)]);
    // Another process's relay takes over after the lease, and goes on to the end without a tick.
    s.clock.advance(LEASE * 2);
    assert_eq!(drain(&s, false).await?, [(limit, true), (3, false)]);
    assert!(positions(&s).await?.iter().all(|r| r.1.is_some()));
    Ok(())
}

#[tokio::test]
async fn a_read_outside_its_workspace_or_past_the_newest_event_is_refused_or_reloads() -> TestResult
{
    let s = setup().await?;
    append(&s, s.a, Some(s.a1), &event(Some(s.a1), Uuid::new_v4(), 1)).await?;
    relay_of(&s, 1000).pass().await?;
    let mut tx = s.db.store.workspace(s.a, s.a1).await?;
    for scope in [Scope::Workspace(s.a2), Scope::Organization] {
        let got = outbox::read_after(&mut tx, 0, scope, 10).await;
        assert!(matches!(got, Err(StoreError::Refused(_))), "{scope:?}");
    }
    let own = outbox::read_after(&mut tx, 0, Scope::Workspace(s.a1), 10).await?;
    let newest = events(own)?[0].position;
    // A `Last-Event-ID` beyond every event of the organization is a visible reload, not silence.
    assert_eq!(
        outbox::read_after(&mut tx, newest + 1000, Scope::Workspace(s.a1), 10).await?,
        Read::Reload
    );
    assert_eq!(
        outbox::read_after(&mut tx, newest, Scope::Workspace(s.a1), 10).await?,
        Read::Events(vec![])
    );
    tx.rollback().await?;
    // An event naming a workspace the organization does not have is refused by the key.
    let mut tx = s.db.store.organization(s.a).await?;
    let got = outbox::append(&mut tx, &event(Some(s.b1), Uuid::new_v4(), 1)).await;
    assert_eq!(store_sqlstate(got).as_deref(), Some("23503"));
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn the_organizations_newest_position_is_one_index_probe() -> TestResult {
    // `read_after` asks for the organization's newest position on every empty read (an idle stream's poll), and
    // `start_position` once per stream. Under its row security that is `max(position) WHERE org_id = <org>`: an
    // index on `(org_id, position)` answers it with one probe; without one the planner scans other
    // organizations' newer rows or all of the organization's (review 76650ce, finding 1). Sequential scans are
    // off so the plan does not depend on this small table's statistics.
    let s = setup().await?;
    let mut tx = s.db.store.organization(s.a).await?;
    sqlx::query("SET LOCAL enable_seqscan = off")
        .execute(&mut *tx)
        .await?;
    // The text of `read_after`'s and `start_position`'s subquery.
    let plan: Vec<String> = sqlx::query_scalar(
        "EXPLAIN SELECT max(position) FROM outbox \
         WHERE org_id = nullif(current_setting('krishiv.org_id', true), '')::uuid AND position IS NOT NULL",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    let plan = plan.join("\n");
    assert!(
        plan.contains("outbox_org_position"),
        "the newest position is not read through outbox_org_position:\n{plan}"
    );
    Ok(())
}

/// An `active` endpoint of workspace `a1` asking for `run.finished`, at the newest position.
async fn endpoint(s: &Setup) -> Result<Uuid, Box<dyn Error>> {
    let id = Uuid::new_v4();
    endpoint_of(s, s.a, s.a1, id).await?;
    Ok(id)
}

/// The same with this id, in this workspace.
async fn endpoint_of(s: &Setup, org: Uuid, ws: Uuid, id: Uuid) -> TestResult {
    let mut tx = s.db.store.workspace(org, ws).await?;
    sqlx::query(
        "INSERT INTO webhook_endpoints (org_id, workspace_id, id, name, name_key, url, event_types, secret_ref, \
             position, owner_id) \
         VALUES ($1, $2, $3, 'h', 'h', 'https://hooks.example.com/k', '{run.finished}', 'env:HOOK', 0, $3)",
    )
    .bind(org)
    .bind(ws)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn endpoints_of_two_workspaces_with_one_id_are_each_sent_their_own() -> TestResult {
    let s = setup().await?;
    let id = endpoint(&s).await?;
    endpoint_of(&s, s.a, s.a2, id).await?;
    endpoint_of(&s, s.b, s.b1, id).await?;
    let mut own = Vec::new();
    for (org, ws) in [(s.a, s.a1), (s.a, s.a2), (s.b, s.b1)] {
        let e = event(Some(ws), Uuid::new_v4(), 1);
        append(&s, org, Some(ws), &e).await?;
        own.push((ws, vec![e.id]));
    }
    relay_of(&s, 100).pass().await?;

    let mut tx = s.db.store.cross_organization().await?;
    let mut sent = Vec::new();
    for endpoint in webhooks::active_endpoints(&mut tx).await? {
        let pending = webhooks::pending(&mut tx, &endpoint, 10).await?;
        let ids: Vec<Uuid> = pending.events.iter().map(|e| e.id).collect();
        sent.push((endpoint.workspace_id, ids));
        // `true`: one row moved, its own.
        assert!(webhooks::advance(&mut tx, &endpoint, pending.through).await?);
    }
    tx.rollback().await?;
    own.sort();
    sent.sort();
    assert_eq!(sent, own);
    Ok(())
}

#[tokio::test]
async fn a_change_begun_before_the_endpoint_is_not_sent_to_it() -> TestResult {
    let s = setup().await?;
    let before = event(Some(s.a1), Uuid::new_v4(), 1);
    let mut open = s.db.store.workspace(s.a, s.a1).await?;
    outbox::append(&mut open, &before).await?;
    endpoint(&s).await?;
    open.commit().await?;
    let after = event(Some(s.a1), Uuid::new_v4(), 1);
    append(&s, s.a, Some(s.a1), &after).await?;
    relay_of(&s, 100).pass().await?;

    let mut tx = s.db.store.cross_organization().await?;
    let found = webhooks::active_endpoints(&mut tx).await?;
    let endpoint = found.first().ok_or("one endpoint")?;
    let pending = webhooks::pending(&mut tx, endpoint, 10).await?;
    let ids: Vec<Uuid> = pending.events.iter().map(|e| e.id).collect();
    assert_eq!(ids, [after.id]);
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn an_endpoint_is_sent_its_own_workspaces_asked_types_only_and_records_what_it_did()
-> TestResult {
    let s = setup().await?;
    let id = endpoint(&s).await?;
    let mine = event(Some(s.a1), Uuid::new_v4(), 1);
    let mine_too = event(Some(s.a1), Uuid::new_v4(), 1);
    let other_type = NewEvent {
        kind: "run.started".into(),
        ..event(Some(s.a1), Uuid::new_v4(), 1)
    };
    append(&s, s.a, Some(s.a1), &mine).await?;
    append(&s, s.a, Some(s.a1), &other_type).await?;
    append(&s, s.a, Some(s.a2), &event(Some(s.a2), Uuid::new_v4(), 1)).await?;
    append(&s, s.a, None, &event(None, Uuid::new_v4(), 1)).await?;
    append(&s, s.b, Some(s.b1), &event(Some(s.b1), Uuid::new_v4(), 1)).await?;
    // A person's notice, of a type the endpoint asks for: it is that person's only.
    let notice = NewEvent {
        subject_type: "notice".into(),
        ..event(Some(s.a1), Uuid::new_v4(), 1)
    };
    append(&s, s.a, Some(s.a1), &notice).await?;
    append(&s, s.a, Some(s.a1), &mine_too).await?;
    relay_of(&s, 100).pass().await?;

    let mut tx = s.db.store.cross_organization().await?;
    let found = webhooks::active_endpoints(&mut tx).await?;
    let [endpoint] = found.as_slice() else {
        return Err("one endpoint".into());
    };
    assert_eq!((endpoint.id, endpoint.position), (id, 0));
    let all = webhooks::pending(&mut tx, endpoint, 10).await?;
    let ids: Vec<Uuid> = all.events.iter().map(|e| e.id).collect();
    assert_eq!(ids, [mine.id, mine_too.id]);
    assert_eq!(all.through, all.events[1].position, "the newest position");
    assert!(!all.skipped);
    let one = webhooks::pending(&mut tx, endpoint, 1).await?;
    assert_eq!(one.events.len(), 1);
    assert_eq!(one.through, one.events[0].position);

    assert_eq!(webhooks::progress(&mut tx, endpoint, mine.id).await?, None);
    let mine_at = all.events[0].position;
    for (number, status) in [(1, None), (2, Some(500))] {
        let attempt = Attempt {
            event_id: mine.id,
            position: mine_at,
            status,
            duration_ms: 12,
        };
        let recorded = webhooks::record(&mut tx, endpoint, &attempt).await?;
        assert_eq!(
            (recorded.number, recorded.outcome),
            (number, Outcome::Waiting)
        );
    }
    let progress = webhooks::progress(&mut tx, endpoint, mine.id)
        .await?
        .ok_or("attempts were recorded")?;
    assert_eq!(progress.failures, 2);
    let current = webhooks::current(&mut tx, endpoint)
        .await?
        .ok_or("active")?;
    assert!(
        current
            .failing_for
            .is_some_and(|f| f >= progress.since_last)
    );

    let changed = webhooks::Endpoint {
        version: endpoint.version + 1,
        ..endpoint.clone()
    };
    assert!(!webhooks::advance(&mut tx, &changed, all.through).await?);
    // A delivery to the endpoint as it was before a change says nothing about it as it is now.
    let attempt = |status| Attempt {
        event_id: mine.id,
        position: mine_at,
        status,
        duration_ms: 12,
    };
    let recorded = webhooks::record(&mut tx, &changed, &attempt(Some(200))).await?;
    assert_eq!((recorded.number, recorded.outcome), (3, Outcome::Unchanged));
    // It ends the retry window all the same, and the event is due at once.
    let now = webhooks::current(&mut tx, endpoint)
        .await?
        .ok_or("active")?;
    assert_eq!(
        (now.endpoint.position, now.failing_for),
        (endpoint.position, None)
    );
    assert_eq!(webhooks::progress(&mut tx, endpoint, mine.id).await?, None);
    let recorded = webhooks::record(&mut tx, &changed, &attempt(Some(500))).await?;
    assert_eq!((recorded.number, recorded.outcome), (4, Outcome::Unchanged));
    let now = webhooks::current(&mut tx, endpoint)
        .await?
        .ok_or("active")?;
    assert_eq!(now.failing_for, None);
    let recorded = webhooks::record(&mut tx, endpoint, &attempt(Some(500))).await?;
    assert_eq!((recorded.number, recorded.outcome), (5, Outcome::Waiting));
    // Its retry window has only begun, whatever the sender read before.
    assert!(!webhooks::halt(&mut tx, endpoint, Halt::Failing, DAY).await?);
    // One sender fails, another delivers, and then the first wants to stop the endpoint.
    let recorded = webhooks::record(&mut tx, endpoint, &attempt(Some(200))).await?;
    assert_eq!((recorded.number, recorded.outcome), (6, Outcome::Moved));
    assert!(!webhooks::halt(&mut tx, endpoint, Halt::Failing, DAY).await?);
    let recorded = webhooks::record(&mut tx, endpoint, &attempt(None)).await?;
    assert_eq!((recorded.number, recorded.outcome), (7, Outcome::Unchanged));
    let now = webhooks::current(&mut tx, endpoint)
        .await?
        .ok_or("active")?;
    assert_eq!((now.endpoint.position, now.failing_for), (mine_at, None));

    assert!(webhooks::advance(&mut tx, endpoint, all.through).await?);
    assert!(!webhooks::advance(&mut tx, endpoint, all.through).await?);
    let now = webhooks::current(&mut tx, endpoint)
        .await?
        .ok_or("active")?;
    let newer = webhooks::Endpoint {
        version: endpoint.version + 1,
        ..now.endpoint.clone()
    };
    assert!(!webhooks::halt(&mut tx, &newer, Halt::OwnerGone, DAY).await?);
    assert!(webhooks::halt(&mut tx, &now.endpoint, Halt::OwnerGone, DAY).await?);
    assert!(!webhooks::halt(&mut tx, &now.endpoint, Halt::Failing, DAY).await?);
    // The holder is cleared after each write, so the role still writes nothing on its own.
    let stray = sqlx::query("UPDATE webhook_endpoints SET position = position + 1")
        .execute(&mut *tx)
        .await?;
    assert_eq!(stray.rows_affected(), 0);
    assert!(webhooks::active_endpoints(&mut tx).await?.is_empty());
    tx.commit().await?;

    // Records go after 7 days.
    let later = s.clock.now() + KEEP_DELIVERIES + SignedDuration::from_hours(1);
    let mut tx = s.db.store.cross_organization().await?;
    DeliveriesRemoval.run(&mut tx, later).await?;
    tx.commit().await?;
    let mut admin = s.db.connect_admin().await?;
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM webhook_deliveries")
        .fetch_one(&mut admin)
        .await?;
    assert_eq!(left, 0);
    Ok(())
}
