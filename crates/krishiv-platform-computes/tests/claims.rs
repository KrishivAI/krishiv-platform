// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The reconcile loop's store (CM-T4) against a migrated Postgres: one holder per compute, the fence refuses a
//! stale holder, every write runs under the compute's own settings.

use std::error::Error;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_computes::backend::{BackendRef, ClientEndpoints};
use krishiv_platform_computes::claims::{
    self, ComputeClaim, ComputeKey, FirstInterval, LEASE, NewMember, OpenInterval, StartCause,
    Switch,
};
use krishiv_platform_computes::compute_state::{DesiredState, StopReason};
use krishiv_platform_computes::member::MemberState;
use krishiv_platform_computes::reconcile::{self, Action, Policy};
use krishiv_platform_computes::refusal::StartRefusal;
use krishiv_platform_store::StoreError;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::AdminTrust;
use serde_json::{Map, Value};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// An organization with one workspace and one compute with its claim row, due now.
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
         spark_version, owner_principal, created_by, idle_timeout) \
         VALUES ($1, $2, $3, 'etl', 'etl', 'abcdefghijklmnopqrstuvwxyz', 'shared', 'small', 'sql', 'local', '4.1', \
         $4, $4, 600)",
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

/// `by` seconds from now, in whole microseconds (the store's unit).
fn later(by: i64) -> Result<Timestamp, Box<dyn Error>> {
    let now = Timestamp::from_microsecond(Timestamp::now().as_microsecond())?;
    Ok(now.checked_add(SignedDuration::from_secs(by))?)
}

async fn claimed(
    db: &TestDb,
    holder: Uuid,
    now: Timestamp,
) -> Result<Option<ComputeClaim>, Box<dyn Error>> {
    Ok(claims::claim(&db.store, holder, now, LEASE).await?)
}

/// The compute's router rows in version order: version, state, refusal, number of targets.
async fn router_rows(
    db: &TestDb,
    key: ComputeKey,
) -> Result<Vec<(i64, String, Option<String>, i32)>, Box<dyn Error>> {
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    let rows = sqlx::query_as(
        "SELECT version, content->>'state', content->>'start_refusal', jsonb_array_length(content->'targets') \
         FROM router_rows WHERE compute_id = $1 ORDER BY version",
    )
    .bind(key.compute_id)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(rows)
}

#[tokio::test]
async fn one_holder_at_a_time_and_a_lapsed_lease_moves_with_a_new_epoch() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "c1").await?;
    let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
    let now = later(1)?;

    let first = claimed(&db, a, now)
        .await?
        .ok_or("a claims the due compute")?;
    assert_eq!((first.key, first.holder, first.epoch), (key, a, 1));
    assert_eq!(claimed(&db, b, now).await?, None, "held: b gets nothing");

    // a stalls past its lease: b takes the claim over with the next epoch.
    let past = later(1 + 31)?;
    let second = claimed(&db, b, past)
        .await?
        .ok_or("b claims the lapsed lease")?;
    assert_eq!((second.holder, second.epoch), (b, 2));

    // a resumes: its fence is refused, so it writes nothing; b's holds.
    assert!(
        claims::fence(&db.store, &first, past, LEASE)
            .await?
            .is_none()
    );
    let fenced = claims::fence(&db.store, &second, past, LEASE)
        .await?
        .ok_or("b's fence holds")?;
    fenced.commit().await?;
    Ok(())
}

#[tokio::test]
async fn claims_cross_organizations_and_skip_what_is_not_due() -> TestResult {
    let db = TestDb::new().await?;
    let one = compute(&db, "c2").await?;
    let two = compute(&db, "c3").await?;
    let holder = Uuid::new_v4();
    // One base for every instant: a slow runner must not move "99" past "100".
    let base = later(0)?;
    let at = |by: i64| base.checked_add(SignedDuration::from_secs(by));
    let now = at(1)?;
    let mut got = vec![
        claimed(&db, holder, now).await?.ok_or("first")?.key,
        claimed(&db, holder, now).await?.ok_or("second")?.key,
    ];
    got.sort_by_key(|k| k.compute_id);
    let mut want = vec![one, two];
    want.sort_by_key(|k| k.compute_id);
    assert_eq!(got, want, "one claim per compute, across two organizations");
    assert_eq!(claimed(&db, holder, now).await?, None);

    // Released with a due time ahead: not due before it, due at it.
    let c = claims::claim(&db.store, holder, at(40)?, LEASE)
        .await?
        .ok_or("lapsed")?;
    let f = claims::fence(&db.store, &c, at(40)?, LEASE)
        .await?
        .ok_or("held")?;
    f.finish(at(100)?).await?;
    let others = claimed(&db, holder, at(41)?)
        .await?
        .ok_or("the other one is lapsed too")?;
    assert_ne!(others.key, c.key);
    claims::fence(&db.store, &others, at(41)?, LEASE)
        .await?
        .ok_or("held")?
        .finish(at(200)?)
        .await?;
    assert_eq!(
        claimed(&db, holder, at(99)?).await?,
        None,
        "the finished one is not due yet"
    );
    let again = claimed(&db, holder, at(101)?).await?.ok_or("due again")?;
    assert_eq!((again.key, again.epoch), (c.key, c.epoch + 1));
    Ok(())
}

#[tokio::test]
async fn a_pass_writes_its_member_interval_events_and_stop_under_the_fence() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "c4").await?;
    let now = later(1)?;
    let c = claimed(&db, Uuid::new_v4(), now).await?.ok_or("claim")?;
    // A start path asks (the application role, with `desired_state = running` in production).
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    sqlx::query("UPDATE compute_claims SET start_cause = 'statement' WHERE compute_id = $1")
        .bind(key.compute_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    let mut f = claims::fence(&db.store, &c, now, LEASE)
        .await?
        .ok_or("fence")?;
    let snap = f.snapshot(now).await?.ok_or("compute")?;
    assert_eq!(snap.asked, Some(StartCause::Statement));
    assert_eq!(snap.compute.name, "etl");
    assert_eq!(snap.compute.desired, DesiredState::Stopped);
    assert_eq!(
        snap.compute.idle_timeout,
        Some(SignedDuration::from_secs(600))
    );
    assert!(snap.members.is_empty());
    let member = Uuid::now_v7();
    f.insert_member(
        &NewMember {
            id: member,
            size: "small".to_owned(),
            start_cause: StartCause::Start,
            accepts_new: true,
            admin_trust: None,
            created_at: Timestamp::now(),
        },
        snap.asked,
    )
    .await?;
    f.commit().await?;

    let mut f = claims::fence(&db.store, &c, now, LEASE)
        .await?
        .ok_or("fence")?;
    let mut snap = f.snapshot(now).await?.ok_or("compute")?;
    assert_eq!(snap.asked, None, "the inserted member took the asked cause");
    let mut m = snap.members.pop().ok_or("member")?;
    assert_eq!(
        (m.id, m.state, m.start_cause, m.accepts_new),
        (member, MemberState::Pending, StartCause::Start, true)
    );
    assert_eq!(
        m.updated_at, m.created_at,
        "a new member's updated_at is the pass's clock of its insert, not the database's now()"
    );
    let mut r = Map::new();
    r.insert("pid".to_owned(), Value::from(42));
    m.state = MemberState::Running;
    m.backend_ref = Some(BackendRef::from_object(r));
    m.address = Some("127.0.0.1:15003".to_owned());
    m.client_endpoints = ClientEndpoints {
        spark_connect: Some("127.0.0.1:15002".to_owned()),
        flight_sql: None,
    };
    m.started_at = Some(now);
    m.ready_at = Some(now);
    m.last_seen_at = Some(now);
    assert!(f.update_member(&m, Timestamp::now()).await?);
    f.open_interval(&OpenInterval {
        member: &m,
        compute_name: "etl",
        started_at: now,
        billable: true,
        bill_reason: "normal",
        first: Some(FirstInterval {
            start_kind: "person",
            start_path: "cold",
        }),
    })
    .await?;
    f.event("etl", Some(member), "Started", "member started", now)
        .await?;
    f.event("etl", Some(member), "Ready", "member ready", now)
        .await?;
    f.commit().await?;
    let before = router_rows(&db, key).await?;
    assert_eq!(
        before,
        [
            (4, "running".to_owned(), None, 1),
            (5, "running".to_owned(), None, 1),
            (6, "running".to_owned(), None, 1)
        ],
        "the commit published all three names, one version each, after the pending member's three"
    );

    let stop = later(5)?;
    let mut f = claims::fence(&db.store, &c, stop, LEASE)
        .await?
        .ok_or("fence")?;
    let mut stopping = f.snapshot(stop).await?.ok_or("compute")?;
    let seen = stopping.members.pop().ok_or("member")?;
    m.updated_at = seen.updated_at;
    assert_eq!(seen, m, "every loop column read back as written");
    assert!(f.close_interval(member, stop, "IdleStop").await?);
    assert!(
        !f.close_interval(member, stop, "IdleStop").await?,
        "one open interval, closed once"
    );
    assert!(
        f.stop_compute(
            stopping.compute.generation,
            StopReason::CrashLoop,
            Some(StartRefusal::CrashLoop)
        )
        .await?
    );
    f.finish(later(15)?).await?;
    let after = router_rows(&db, key).await?;
    assert_eq!(
        after,
        [
            (7, "running".to_owned(), Some("crash_loop".to_owned()), 1),
            (8, "running".to_owned(), Some("crash_loop".to_owned()), 1),
            (9, "running".to_owned(), Some("crash_loop".to_owned()), 1)
        ],
        "the member still serves; the refusal moved all three rows"
    );

    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    let (state, reason, refusal, generation): (String, Option<String>, Option<String>, i64) = sqlx::query_as(
        "SELECT desired_state, stop_reason, start_refusal, generation FROM computes WHERE id = $1",
    )
    .bind(key.compute_id)
    .fetch_one(&mut *tx)
    .await?;
    assert_eq!(
        (
            state.as_str(),
            reason.as_deref(),
            refusal.as_deref(),
            generation
        ),
        ("stopped", Some("CrashLoop"), Some("crash_loop"), 2)
    );
    let seqs: Vec<i64> =
        sqlx::query_scalar("SELECT seq FROM compute_events WHERE compute_id = $1 ORDER BY seq")
            .bind(key.compute_id)
            .fetch_all(&mut *tx)
            .await?;
    assert_eq!(seqs, [1, 2]);
    let interval: (bool, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT stopped_at IS NOT NULL, stop_reason, start_kind FROM compute_intervals WHERE member_id = $1",
    )
    .bind(member)
    .fetch_one(&mut *tx)
    .await?;
    assert_eq!(
        interval,
        (true, Some("IdleStop".to_owned()), Some("person".to_owned()))
    );
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn a_members_trust_is_written_with_its_row_and_never_changes() -> TestResult {
    let db = TestDb::new().await?;
    let _key = compute(&db, "c5t").await?;
    let now = later(1)?;
    let c = claimed(&db, Uuid::new_v4(), now).await?.ok_or("claim")?;
    let mut f = claims::fence(&db.store, &c, now, LEASE)
        .await?
        .ok_or("fence")?;
    let mut wrote = Vec::new();
    for admin_trust in [None, Some(AdminTrust::Both), Some(AdminTrust::Manager)] {
        let id = Uuid::now_v7();
        f.insert_member(
            &NewMember {
                id,
                size: "small".to_owned(),
                start_cause: StartCause::Start,
                accepts_new: false,
                admin_trust,
                created_at: Timestamp::now(),
            },
            None,
        )
        .await?;
        wrote.push((id, admin_trust));
    }
    let mut members = f.snapshot(now).await?.ok_or("compute")?.members;
    members.sort_by_key(|m| m.id);
    wrote.sort_by_key(|(id, _)| *id);
    let read: Vec<_> = members.iter().map(|m| (m.id, m.admin_trust)).collect();
    assert_eq!(read, wrote);
    f.commit().await?;

    // The role the loop writes with may not change it, and the column takes the two words only.
    let mut tx = db.store.cross_organization().await?;
    let denied = sqlx::query("UPDATE compute_members SET admin_trust = 'both'")
        .execute(&mut *tx)
        .await
        .err()
        .ok_or("the loop's role changed a member's trust")?;
    assert_eq!(sql_state(&denied).as_deref(), Some("42501"), "{denied}");
    drop(tx);
    let mut tx = db.store.cross_organization().await?;
    // The member's own tenant, so that the row is refused for its word and not by the tenant policy.
    sqlx::query(
        "SELECT set_config('krishiv.org_id', org_id::text, true), \
                set_config('krishiv.workspace_id', workspace_id::text, true) FROM compute_members LIMIT 1",
    )
    .execute(&mut *tx)
    .await?;
    let refused = sqlx::query(
        "INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, state, start_cause, accepts_new, \
                                      created_at, updated_at, admin_trust) \
         SELECT org_id, workspace_id, gen_random_uuid(), compute_id, size, 'pending', start_cause, false, created_at, \
                updated_at, 'statements' FROM compute_members LIMIT 1",
    )
    .execute(&mut *tx)
    .await
    .err()
    .ok_or("an unknown word was stored")?;
    assert_eq!(sql_state(&refused).as_deref(), Some("23514"), "{refused}");
    Ok(())
}

/// The SQLSTATE of a refused statement.
fn sql_state(e: &sqlx::Error) -> Option<String> {
    e.as_database_error()?.code().map(|c| c.into_owned())
}

#[tokio::test]
async fn the_snapshot_keeps_ended_members_for_the_crash_window_only() -> TestResult {
    let db = TestDb::new().await?;
    let _key = compute(&db, "c5").await?;
    let now = later(1)?;
    let c = claimed(&db, Uuid::new_v4(), now).await?.ok_or("claim")?;
    let mut f = claims::fence(&db.store, &c, now, LEASE)
        .await?
        .ok_or("fence")?;
    for state in [MemberState::Failed, MemberState::Starting] {
        let id = Uuid::now_v7();
        f.insert_member(
            &NewMember {
                id,
                size: "small".to_owned(),
                start_cause: StartCause::CrashRestart,
                accepts_new: true,
                admin_trust: None,
                created_at: Timestamp::now(),
            },
            None,
        )
        .await?;
        let mut m = f
            .snapshot(now)
            .await?
            .ok_or("compute")?
            .members
            .into_iter()
            .find(|m| m.id == id)
            .ok_or("m")?;
        m.state = state;
        assert!(f.update_member(&m, Timestamp::now()).await?);
    }
    assert_eq!(f.snapshot(now).await?.ok_or("compute")?.members.len(), 2);
    let eleven = now.checked_add(SignedDuration::from_mins(11))?;
    let left = f.snapshot(eleven).await?.ok_or("compute")?.members;
    assert_eq!(
        left.iter().map(|m| m.state).collect::<Vec<_>>(),
        [MemberState::Starting]
    );
    f.commit().await?;
    Ok(())
}

#[tokio::test]
async fn the_loops_stop_never_overwrites_a_newer_start() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "c6").await?;
    let now = later(1)?;
    let c = claimed(&db, Uuid::new_v4(), now).await?.ok_or("claim")?;
    let mut f = claims::fence(&db.store, &c, now, LEASE)
        .await?
        .ok_or("fence")?;
    let snap = f.snapshot(now).await?.ok_or("compute")?;
    // A change of the compute commits after the snapshot. A real `:start` takes the claim row first (the lock
    // order), so it would wait for this fenced transaction and land between two of a pass's: the check under
    // test, the generation, is the same. Here the compute alone is updated.
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    sqlx::query(
        "UPDATE computes SET desired_state = 'running', generation = generation + 1 WHERE id = $1",
    )
    .bind(key.compute_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    assert!(
        !f.stop_compute(
            snap.compute.generation,
            StopReason::CrashLoop,
            Some(StartRefusal::CrashLoop)
        )
        .await?,
        "a stop decided from an older generation writes nothing"
    );
    f.finish(later(10)?).await?;
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    let row: (String, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT desired_state, stop_reason, start_refusal FROM computes WHERE id = $1",
    )
    .bind(key.compute_id)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    assert_eq!(row, ("running".to_owned(), None, None));
    Ok(())
}

/// Kept with its slot, the ask would read as the asked start of a stopped compute, and the compute would run again.
#[tokio::test]
async fn the_loops_stop_withdraws_its_own_replacement_and_keeps_a_persons_restart() -> TestResult {
    let db = TestDb::new().await?;
    for (label, cause, kept) in [
        ("c8", StartCause::PlatformReplace, None),
        ("c9", StartCause::Restart, Some(StartCause::Restart)),
    ] {
        let key = compute(&db, label).await?;
        let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
        sqlx::query("UPDATE computes SET desired_state = 'running' WHERE id = $1")
            .bind(key.compute_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE compute_claims SET start_cause = $2 WHERE compute_id = $1")
            .bind(key.compute_id)
            .bind(cause.as_str())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        let now = later(1)?;
        let c = claimed(&db, Uuid::new_v4(), now).await?.ok_or("claim")?;
        assert_eq!(c.key, key);
        let mut f = claims::fence(&db.store, &c, now, LEASE)
            .await?
            .ok_or("fence")?;
        assert!(f.take_slot(cause, now).await?);
        let generation = f.snapshot(now).await?.ok_or("compute")?.compute.generation;
        assert!(
            f.stop_compute(generation, StopReason::IdleStop, None)
                .await?
        );
        let snap = f.snapshot(now).await?.ok_or("compute")?;
        assert_eq!(snap.asked, kept);
        assert_eq!(snap.waits(), kept.is_some());
        f.finish(later(600)?).await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_start_asked_during_a_pass_keeps_its_wake_and_its_cause() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "c7").await?;
    let now = later(1)?;
    let c = claimed(&db, Uuid::new_v4(), now).await?.ok_or("claim")?;
    let mut f = claims::fence(&db.store, &c, now, LEASE)
        .await?
        .ok_or("fence")?;
    let snap = f.snapshot(now).await?.ok_or("compute")?;
    assert_eq!(snap.asked, None);
    f.commit().await?;

    // Between the pass's fenced writes (a backend call), a person's `:start` asks a cause and a wake.
    let woken = later(2)?;
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    sqlx::query(
        "UPDATE compute_claims SET start_cause = 'start', due_at = to_timestamp($2::bigint / 1000000.0) \
         WHERE compute_id = $1",
    )
    .bind(key.compute_id)
    .bind(woken.as_microsecond())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    // The pass goes on with what it read: a crash restart, taking no cause, then its timer 10 s ahead.
    let mut f = claims::fence(&db.store, &c, now, LEASE)
        .await?
        .ok_or("fence")?;
    f.insert_member(
        &NewMember {
            id: Uuid::now_v7(),
            size: "small".to_owned(),
            start_cause: StartCause::CrashRestart,
            accepts_new: true,
            admin_trust: None,
            created_at: Timestamp::now(),
        },
        snap.asked,
    )
    .await?;
    f.finish(later(10)?).await?;

    let again = claimed(&db, Uuid::new_v4(), woken)
        .await?
        .ok_or("due at the start path's wake, not the timer")?;
    // The store writes times through `to_timestamp` (a float): within a microsecond.
    assert!((again.due_at.as_microsecond() - woken.as_microsecond()).abs() <= 1);
    let mut f = claims::fence(&db.store, &again, woken, LEASE)
        .await?
        .ok_or("fence")?;
    let snap = f.snapshot(woken).await?.ok_or("compute")?;
    assert_eq!(
        snap.asked,
        Some(StartCause::Start),
        "the person's cause is kept for the next pass"
    );
    // That pass finds the crash restart already taking sessions: it clears the cause, inserts nothing.
    let mut snap = snap;
    snap.compute.desired = DesiredState::Running;
    let p = reconcile::plan(&snap, woken, &Policy::default());
    assert!(
        p.actions.contains(&Action::ClearAsked(StartCause::Start)),
        "{p:?}"
    );
    assert!(
        !p.actions.iter().any(|a| matches!(a, Action::Insert { .. })),
        "{p:?}"
    );
    assert!(f.clear_asked(StartCause::Start).await?);
    assert!(!f.clear_asked(StartCause::Start).await?, "cleared once");

    // Later the member fails: it is restarted as a crash restart under the backoff, not as a person's start.
    let mut m = snap.members.pop().ok_or("member")?;
    m.state = MemberState::Failed;
    assert!(f.update_member(&m, Timestamp::now()).await?);
    let mut after = f.snapshot(woken).await?.ok_or("compute")?;
    assert_eq!(after.asked, None);
    after.compute.desired = DesiredState::Running;
    let ended = after.members.last().ok_or("member")?.updated_at;
    let early = reconcile::plan(&after, ended, &Policy::default());
    assert!(early.actions.is_empty(), "{early:?}");
    let backoff = ended.checked_add(SignedDuration::from_secs(10))?;
    assert_eq!(early.next_due, backoff);
    assert_eq!(
        reconcile::plan(&after, backoff, &Policy::default()).actions,
        [Action::Insert {
            cause: StartCause::CrashRestart
        }]
    );
    // With no wake during the pass, the timer is written as planned.
    let timer = later(30)?;
    f.finish(timer).await?;
    let before = timer.checked_sub(SignedDuration::from_secs(1))?;
    assert_eq!(claimed(&db, Uuid::new_v4(), before).await?, None);
    Ok(())
}

#[tokio::test]
async fn a_final_member_with_an_object_stays_until_it_is_forgotten() -> TestResult {
    let db = TestDb::new().await?;
    let _key = compute(&db, "c9").await?;
    let now = later(1)?;
    let c = claimed(&db, Uuid::new_v4(), now).await?.ok_or("claim")?;
    let mut f = claims::fence(&db.store, &c, now, LEASE)
        .await?
        .ok_or("fence")?;
    let mut ids = Vec::new();
    for state in [MemberState::Failed, MemberState::Running] {
        let id = Uuid::now_v7();
        f.insert_member(
            &NewMember {
                id,
                size: "small".to_owned(),
                start_cause: StartCause::Start,
                accepts_new: true,
                admin_trust: None,
                created_at: Timestamp::now(),
            },
            None,
        )
        .await?;
        let mut m = f
            .snapshot(now)
            .await?
            .ok_or("compute")?
            .members
            .into_iter()
            .find(|m| m.id == id)
            .ok_or("m")?;
        m.state = state;
        let mut object = Map::new();
        object.insert("pid".to_owned(), Value::from(41));
        m.backend_ref = Some(BackendRef::from_object(object));
        assert!(f.update_member(&m, Timestamp::now()).await?);
        ids.push(id);
    }
    let (failed, running) = (ids[0], ids[1]);
    // A later transaction: its `now()` differs, so a write of `updated_at` would show.
    f.commit().await?;
    let mut f = claims::fence(&db.store, &c, now, LEASE)
        .await?
        .ok_or("fence")?;
    let eleven = now.checked_add(SignedDuration::from_mins(11))?;
    let members = f.snapshot(eleven).await?.ok_or("compute")?.members;
    assert_eq!(
        members.len(),
        2,
        "the failed member's object is still to remove"
    );
    let ended = members
        .iter()
        .find(|m| m.id == failed)
        .ok_or("failed")?
        .updated_at;

    assert!(
        !f.forget_object(running).await?,
        "a live member keeps its object"
    );
    assert!(f.forget_object(failed).await?);
    assert!(!f.forget_object(failed).await?, "nothing left to forget");
    let now_members = f.snapshot(now).await?.ok_or("compute")?.members;
    let forgotten = now_members
        .iter()
        .find(|m| m.id == failed)
        .ok_or("failed")?;
    assert_eq!(forgotten.backend_ref, None);
    assert_eq!(
        forgotten.updated_at, ended,
        "the end time the backoff reads is kept"
    );
    let left = f.snapshot(eleven).await?.ok_or("compute")?.members;
    assert_eq!(left.iter().map(|m| m.id).collect::<Vec<_>>(), [running]);
    f.commit().await?;
    Ok(())
}

#[tokio::test]
async fn locate_finds_a_compute_in_any_organization_and_none_for_an_unknown_id() -> TestResult {
    let db = TestDb::new().await?;
    let one = compute(&db, "c4").await?;
    let two = compute(&db, "c5").await?;
    assert_eq!(claims::locate(&db.store, one.compute_id).await?, Some(one));
    assert_eq!(claims::locate(&db.store, two.compute_id).await?, Some(two));
    assert_eq!(claims::locate(&db.store, Uuid::new_v4()).await?, None);
    Ok(())
}

#[tokio::test]
async fn a_lease_from_a_clock_that_was_ahead_counts_as_lapsed() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "c9").await?;
    let base = later(0)?;
    let at = |by: i64| base.checked_add(SignedDuration::from_secs(by));
    let now = at(1)?;
    // A lease a right clock could have written, its own clock a little ahead, is left alone.
    let near = claimed(&db, Uuid::new_v4(), at(200)?)
        .await?
        .ok_or("first")?;
    assert_eq!(claimed(&db, Uuid::new_v4(), now).await?, None);
    // One from a clock an hour ahead is taken over, under a new epoch.
    let far = claimed(&db, Uuid::new_v4(), at(3600)?)
        .await?
        .ok_or("lapsed by then")?;
    let taken = claimed(&db, Uuid::new_v4(), now)
        .await?
        .ok_or("too far ahead")?;
    assert_eq!((taken.key, taken.epoch), (key, far.epoch + 1));
    assert!(far.epoch > near.epoch);
    assert!(
        claims::fence(&db.store, &far, now, LEASE).await?.is_none(),
        "the old holder writes nothing"
    );
    Ok(())
}

#[tokio::test]
async fn a_switch_swaps_who_takes_sessions_and_cuts_the_bill_in_one_commit() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "kb1g").await?;
    let now = later(1)?;
    let c = claimed(&db, Uuid::new_v4(), now).await?.ok_or("claim")?;
    let (old_id, new_id) = (Uuid::now_v7(), Uuid::now_v7());
    let mut f = claims::fence(&db.store, &c, now, LEASE)
        .await?
        .ok_or("fence")?;
    for (id, accepts_new) in [(old_id, true), (new_id, false)] {
        f.insert_member(
            &NewMember {
                id,
                size: "small".to_owned(),
                start_cause: StartCause::Start,
                accepts_new,
                admin_trust: None,
                created_at: now,
            },
            None,
        )
        .await?;
    }
    f.commit().await?;
    let mut f = claims::fence(&db.store, &c, now, LEASE)
        .await?
        .ok_or("fence")?;
    let snap = f.snapshot(now).await?.ok_or("snapshot")?;
    let mut rows = Vec::new();
    for mut m in snap.members {
        m.state = MemberState::Running;
        m.address = Some("127.0.0.1:15003".to_owned());
        m.started_at = Some(now);
        m.ready_at = Some(now);
        assert!(f.update_member(&m, now).await?);
        let (billable, reason) = if m.accepts_new {
            (true, "normal")
        } else {
            (false, "replace_overlap")
        };
        f.open_interval(&OpenInterval {
            member: &m,
            compute_name: "etl",
            started_at: now,
            billable,
            bill_reason: reason,
            first: Some(FirstInterval {
                start_kind: "person",
                start_path: "cold",
            }),
        })
        .await?;
        rows.push(m);
    }
    f.commit().await?;
    let old = rows.iter().find(|m| m.id == old_id).ok_or("old")?;
    let new = rows.iter().find(|m| m.id == new_id).ok_or("new")?;

    let at = later(30)?;
    let mut f = claims::fence(&db.store, &c, at, LEASE)
        .await?
        .ok_or("fence")?;
    let switch = Switch {
        new,
        old,
        compute_name: "etl",
        at,
    };
    assert!(f.switch(&switch).await?);
    f.commit().await?;

    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    let members: Vec<(Uuid, String, bool)> = sqlx::query_as(
        "SELECT id, state, accepts_new FROM compute_members WHERE compute_id = $1 ORDER BY id",
    )
    .bind(key.compute_id)
    .fetch_all(&mut *tx)
    .await?;
    assert_eq!(
        members,
        [
            (old_id, "draining".to_owned(), false),
            (new_id, "running".to_owned(), true)
        ]
    );
    let intervals: Vec<(Uuid, bool, String, bool, Option<String>)> = sqlx::query_as(
        "SELECT member_id, billable, bill_reason, stopped_at IS NULL, stop_reason \
         FROM compute_intervals WHERE compute_id = $1 ORDER BY started_at, stopped_at NULLS LAST, member_id",
    )
    .bind(key.compute_id)
    .fetch_all(&mut *tx)
    .await?;
    let mut open: Vec<_> = intervals
        .iter()
        .filter(|i| i.3)
        .map(|i| (i.0, i.1, i.2.as_str()))
        .collect();
    open.sort();
    let mut want = [(new_id, true, "normal"), (old_id, false, "replace_overlap")];
    want.sort();
    assert_eq!(
        open, want,
        "after the switch: new billed, old's drain an overlap"
    );
    let mut closed: Vec<_> = intervals
        .iter()
        .filter(|i| !i.3)
        .map(|i| (i.0, i.1, i.2.as_str(), i.4.as_deref()))
        .collect();
    closed.sort();
    let mut want = [
        (new_id, false, "replace_overlap", Some("Switched")),
        (old_id, true, "normal", Some("Replaced")),
    ];
    want.sort();
    assert_eq!(closed, want);
    tx.commit().await?;

    // The same switch again finds nothing as the decision saw it and writes nothing.
    let mut f = claims::fence(&db.store, &c, at, LEASE)
        .await?
        .ok_or("fence")?;
    assert!(!f.switch(&switch).await?);
    Ok(())
}

#[tokio::test]
async fn a_switch_whose_old_member_no_longer_serves_is_refused_and_leaves_the_new_one_as_it_was()
-> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "kb1g-refuse").await?;
    let now = later(1)?;
    let c = claimed(&db, Uuid::new_v4(), now).await?.ok_or("claim")?;
    let (old_id, new_id) = (Uuid::now_v7(), Uuid::now_v7());
    let mut f = claims::fence(&db.store, &c, now, LEASE)
        .await?
        .ok_or("fence")?;
    // Neither member takes sessions: the old one has already stopped serving.
    for id in [old_id, new_id] {
        f.insert_member(
            &NewMember {
                id,
                size: "small".to_owned(),
                start_cause: StartCause::Start,
                accepts_new: false,
                admin_trust: None,
                created_at: now,
            },
            None,
        )
        .await?;
    }
    f.commit().await?;
    let mut f = claims::fence(&db.store, &c, now, LEASE)
        .await?
        .ok_or("fence")?;
    let snap = f.snapshot(now).await?.ok_or("snapshot")?;
    let mut rows = Vec::new();
    for mut m in snap.members {
        m.state = MemberState::Running;
        m.address = Some("127.0.0.1:15003".to_owned());
        m.started_at = Some(now);
        m.ready_at = Some(now);
        assert!(f.update_member(&m, now).await?);
        rows.push(m);
    }
    f.commit().await?;
    let old = rows.iter().find(|m| m.id == old_id).ok_or("old")?;
    let new = rows.iter().find(|m| m.id == new_id).ok_or("new")?;

    let at = later(30)?;
    let mut f = claims::fence(&db.store, &c, at, LEASE)
        .await?
        .ok_or("fence")?;
    let refused = f
        .switch(&Switch {
            new,
            old,
            compute_name: "etl",
            at,
        })
        .await;
    assert!(
        matches!(refused, Err(StoreError::Refused(_))),
        "{refused:?}"
    );
    // The caller drops the fence: the first update rolls back with the transaction.
    drop(f);
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    let new_takes: bool = sqlx::query_scalar(
        "SELECT accepts_new FROM compute_members WHERE compute_id = $1 AND id = $2",
    )
    .bind(key.compute_id)
    .bind(new_id)
    .fetch_one(&mut *tx)
    .await?;
    assert!(!new_takes, "the new member was left as it was");
    Ok(())
}

/// `computes.md` section 10: a member that stops or fails ends its open sessions, each said once.
#[tokio::test]
async fn a_member_that_is_gone_ends_its_open_sessions() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "c1").await?;
    let now = later(1)?;
    let c = claimed(&db, Uuid::new_v4(), now).await?.ok_or("claim")?;
    let mut f = claims::fence(&db.store, &c, now, LEASE)
        .await?
        .ok_or("fence")?;
    let mut ids = [Uuid::now_v7(), Uuid::now_v7()];
    ids.sort_unstable();
    for id in ids {
        let member = NewMember {
            id,
            size: "small".to_owned(),
            start_cause: StartCause::Start,
            accepts_new: true,
            admin_trust: None,
            created_at: Timestamp::now(),
        };
        f.insert_member(&member, None).await?;
    }
    f.commit().await?;
    let person = Uuid::new_v4();
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    for (member, session, closed) in [
        (ids[0], "an-open-session-of-the-first", false),
        (ids[0], "a-closed-session-of-the-first", true),
        (ids[1], "an-open-session-of-the-second", false),
    ] {
        sqlx::query(
            "INSERT INTO session_grants (org_id, workspace_id, member_id, session_id, id_sha256, principal_id, \
             closed_at) VALUES ($1, $2, $3, $4, decode(repeat('00', 32), 'hex'), $5, CASE WHEN $6 THEN now() END)",
        )
        .bind(key.org_id)
        .bind(key.workspace_id)
        .bind(member)
        .bind(session)
        .bind(person)
        .bind(closed)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;

    for state in [
        MemberState::Running,
        MemberState::Failed,
        MemberState::Failed,
    ] {
        let mut f = claims::fence(&db.store, &c, now, LEASE)
            .await?
            .ok_or("fence")?;
        let members = f.snapshot(now).await?.ok_or("compute")?.members;
        let mut m = members.into_iter().find(|m| m.id == ids[0]).ok_or("m")?;
        m.state = state;
        assert!(f.update_member(&m, Timestamp::now()).await?);
        f.commit().await?;
    }
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    let open: Vec<String> =
        sqlx::query_scalar("SELECT session_id FROM session_grants WHERE closed_at IS NULL")
            .fetch_all(&mut *tx)
            .await?;
    assert_eq!(open, ["an-open-session-of-the-second"]);
    tx.commit().await?;
    let mut admin = db.connect_admin().await?;
    let said: Vec<(i64, String, String, String, String)> = sqlx::query_as(
        "SELECT seq, data->>'session_id', data->>'state', data->>'reason', data->>'person_id' FROM outbox \
         WHERE workspace_id = $1 AND type = 'session.changed'",
    )
    .bind(key.workspace_id)
    .fetch_all(&mut admin)
    .await?;
    let word = str::to_owned;
    assert_eq!(
        said,
        [(
            2,
            word("an-open-session-of-the-first"),
            word("closed"),
            word("member_gone"),
            person.to_string()
        )]
    );
    Ok(())
}
