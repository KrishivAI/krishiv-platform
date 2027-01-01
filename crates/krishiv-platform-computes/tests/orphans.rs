// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The orphan sweep (`computes.md` 6.7) against a real database and a scripted backend.

use std::error::Error;
use std::sync::Mutex;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_computes::backend::{
    BackendCaps, BackendError, BackendRef, ComputeBackend, InstallId, MemberId, MemberSpec,
    MemberToken, Observed, TrustMaterial,
};
use krishiv_platform_computes::claims::ComputeKey;
use krishiv_platform_computes::orphans::{GRACE, REMOVED, SweepError, Sweeper, Swept};
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_testkit::TestDb;
use serde_json::{Map, Value};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// What the scripted backend holds and was asked.
#[derive(Default)]
struct State {
    objects: Vec<Uuid>,
    list_fails: bool,
    /// The member whose deletes fail.
    stuck: Option<Uuid>,
    /// The member whose deletes never answer.
    hangs: Option<Uuid>,
    /// Whether the list never answers.
    list_hangs: bool,
    /// The members `delete_member` was asked for.
    member_deletes: Vec<Uuid>,
}

/// A `local` backend whose objects the test sets.
#[derive(Default)]
struct Fake(Mutex<State>);

fn down() -> BackendError {
    BackendError::Unavailable {
        reason: "api down".into(),
    }
}

impl Fake {
    fn holding(objects: &[Uuid]) -> Self {
        Self(Mutex::new(State {
            objects: objects.to_vec(),
            ..State::default()
        }))
    }

    fn state<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        f(&mut self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    fn objects(&self) -> Vec<Uuid> {
        self.state(|s| s.objects.clone())
    }

    fn remove(&self, id: Uuid) -> Result<(), BackendError> {
        self.state(|s| {
            if s.stuck == Some(id) {
                return Err(down());
            }
            s.objects.retain(|o| *o != id);
            Ok(())
        })
    }
}

impl ComputeBackend for Fake {
    fn kind(&self) -> &'static str {
        "local"
    }

    fn capabilities(&self) -> BackendCaps {
        BackendCaps::default()
    }

    async fn validate(&self, _spec: &MemberSpec) -> Result<(), BackendError> {
        Ok(())
    }

    async fn create(&self, _spec: &MemberSpec) -> Result<BackendRef, BackendError> {
        Err(down())
    }

    async fn start(&self, _r: &BackendRef) -> Result<(), BackendError> {
        Err(down())
    }

    async fn signal_stop(&self, _r: &BackendRef) -> Result<(), BackendError> {
        Err(down())
    }

    async fn stop(&self, _r: &BackendRef, _grace: Duration) -> Result<(), BackendError> {
        Ok(())
    }

    async fn delete(&self, r: &BackendRef) -> Result<(), BackendError> {
        let id = r
            .get("member")
            .and_then(Value::as_str)
            .and_then(|s| Uuid::parse_str(s).ok())
            .ok_or_else(|| BackendError::ForeignRef {
                reason: "no member".into(),
            })?;
        if self.state(|s| s.hangs == Some(id)) {
            std::future::pending::<()>().await;
        }
        self.remove(id)
    }

    async fn delete_member(&self, m: &MemberId) -> Result<(), BackendError> {
        self.state(|s| s.member_deletes.push(m.0));
        self.remove(m.0)
    }

    async fn observe(&self, _r: &BackendRef) -> Result<Observed, BackendError> {
        Err(down())
    }

    async fn list(&self, _owner: &InstallId) -> Result<Vec<(MemberId, BackendRef)>, BackendError> {
        if self.state(|s| s.list_hangs) {
            std::future::pending::<()>().await;
        }
        self.state(|s| {
            if s.list_fails {
                return Err(down());
            }
            Ok(s.objects
                .iter()
                .map(|id| {
                    let mut m = Map::new();
                    m.insert("member".into(), Value::from(id.to_string()));
                    (MemberId(*id), BackendRef::from_object(m))
                })
                .collect())
        })
    }

    async fn update_trust(&self, _r: &BackendRef, _t: &TrustMaterial) -> Result<(), BackendError> {
        Err(down())
    }

    async fn renew_token(&self, _r: &BackendRef, _t: &MemberToken) -> Result<(), BackendError> {
        Err(down())
    }
}

/// An organization, workspace, compute and claim row; the compute is stopped, on the `local` backend.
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
         spark_version, owner_principal, created_by, idle_timeout, desired_state) \
         VALUES ($1, $2, $3, 'etl', 'etl', 'abcdefghijklmnopqrstuvwxyz', 'shared', 'small', 'sql', 'local', '4.1', \
         $4, $4, 600, $5)",
    )
    .bind(org)
    .bind(ws)
    .bind(id)
    .bind(Uuid::new_v4())
    .bind("stopped")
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

/// How a member row of a test stands.
#[derive(Clone, Copy)]
struct Row {
    state: &'static str,
    /// Whether the row still holds the object's reference.
    has_ref: bool,
    updated_at: Timestamp,
}

async fn member(db: &TestDb, key: ComputeKey, row: Row) -> Result<Uuid, Box<dyn Error>> {
    let id = Uuid::new_v4();
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    sqlx::query(
        "INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, state, state_reason, start_cause, \
         accepts_new, backend_ref, updated_at) VALUES ($1, $2, $3, $4, 'small', $5, 'test', 'start', false, \
         CASE WHEN $6 THEN jsonb_build_object('member', $3::text) END, to_timestamp($7::bigint / 1000000.0))",
    )
    .bind(key.org_id)
    .bind(key.workspace_id)
    .bind(id)
    .bind(key.compute_id)
    .bind(row.state)
    .bind(row.has_ref)
    .bind(row.updated_at.as_microsecond())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

/// Gives the member the user `uid`, held back, as the reconcile loop's role (which alone writes those columns).
async fn hold_back(db: &TestDb, key: ComputeKey, id: Uuid, uid: i32) -> TestResult {
    let mut tx = db.store.cross_organization().await?;
    sqlx::query("SELECT set_config('krishiv.org_id', $1, true), set_config('krishiv.workspace_id', $2, true)")
        .bind(key.org_id.to_string())
        .bind(key.workspace_id.to_string())
        .execute(&mut *tx)
        .await?;
    let done = sqlx::query(
        "UPDATE compute_members SET local_uid = $2, local_uid_held_back = true WHERE id = $1",
    )
    .bind(id)
    .bind(uid)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    assert_eq!(done.rows_affected(), 1);
    Ok(())
}

async fn events(db: &TestDb, key: ComputeKey) -> Result<Vec<(String, String)>, Box<dyn Error>> {
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT reason, message FROM compute_events WHERE compute_id = $1 ORDER BY seq",
    )
    .bind(key.compute_id)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(rows)
}

/// `(local_uid, freed, held back)` of member `id`.
async fn local_user(
    db: &TestDb,
    key: ComputeKey,
    id: Uuid,
) -> Result<(Option<i32>, bool, bool), Box<dyn Error>> {
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    let row: (Option<i32>, bool, bool) = sqlx::query_as(
        "SELECT local_uid, local_uid_freed_at IS NOT NULL, local_uid_held_back FROM compute_members WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(row)
}

/// One sweep at `now` by a process that just started.
async fn sweep(
    db: &TestDb,
    fake: &Fake,
    metrics: &Metrics,
    now: Timestamp,
) -> Result<Swept, SweepError> {
    Sweeper::new(&db.store, fake, InstallId(Uuid::nil()), || now, metrics)
        .sweep()
        .await
}

/// The rendered value of the orphans metric.
fn gauge(metrics: &Metrics) -> Option<String> {
    metrics.render().lines().find_map(|l| {
        l.strip_prefix("krishiv_platform_compute_orphan_objects ")
            .map(str::to_owned)
    })
}

/// How many steps of `step` the failures metric counts.
fn failures(metrics: &Metrics, step: &str) -> Option<String> {
    let series = format!("krishiv_platform_compute_orphan_failures_total{{step=\"{step}\"}} ");
    metrics
        .render()
        .lines()
        .find_map(|l| l.strip_prefix(&series).map(str::to_owned))
}

#[tokio::test(flavor = "multi_thread")]
async fn members_that_are_not_over_and_those_the_pass_still_removes_are_left() -> TestResult {
    let db = TestDb::new().await?;
    let now = Timestamp::now();
    let old = now - SignedDuration::from_hours(48);
    let row = |state, has_ref| Row {
        state,
        has_ref,
        updated_at: old,
    };
    let (one, two) = (compute(&db, "or1").await?, compute(&db, "or2").await?);
    // The sweep reads every organization: a member it did not see would look like an object with no row.
    let kept = vec![
        member(&db, one, row("draining", true)).await?,
        member(&db, two, row("running", true)).await?,
        member(&db, two, row("stopped", true)).await?,
    ];
    let fake = Fake::holding(&kept);
    let metrics = Metrics::new();
    let swept = sweep(&db, &fake, &metrics, now).await?;
    assert!(swept.removed.is_empty() && swept.failed.is_empty());
    assert_eq!(swept.left(), 0);
    assert_eq!(fake.objects(), kept);
    assert_eq!(gauge(&metrics).as_deref(), Some("0"));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_ended_members_object_is_removed_after_the_grace_with_one_event() -> TestResult {
    let db = TestDb::new().await?;
    let ended = Timestamp::now();
    let key = compute(&db, "or3").await?;
    let id = member(
        &db,
        key,
        Row {
            state: "failed",
            has_ref: false,
            updated_at: ended,
        },
    )
    .await?;
    let fake = Fake::holding(&[id]);
    let metrics = Metrics::new();

    let early = ended + GRACE - SignedDuration::from_secs(1);
    assert_eq!(sweep(&db, &fake, &metrics, early).await?.waiting, 1);
    assert_eq!(fake.objects(), [id]);
    assert_eq!(gauge(&metrics).as_deref(), Some("1"));
    assert!(events(&db, key).await?.is_empty());

    let late = ended + GRACE + SignedDuration::from_secs(1);
    let swept = sweep(&db, &fake, &metrics, late).await?;
    assert_eq!(swept.removed, [MemberId(id)]);
    assert!(fake.objects().is_empty());
    assert_eq!(gauge(&metrics).as_deref(), Some("0"));

    // Listed once more, as an object whose delete takes time is: deleted again, said once.
    fake.state(|s| s.objects.push(id));
    assert_eq!(
        sweep(&db, &fake, &metrics, late).await?.removed,
        [MemberId(id)]
    );
    let said = events(&db, key).await?;
    assert_eq!(said.len(), 1, "{said:?}");
    assert_eq!(said[0].0, REMOVED);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_object_no_row_knows_is_removed_after_the_grace_from_its_first_sight() -> TestResult {
    let db = TestDb::new().await?;
    let id = Uuid::new_v4();
    let fake = Fake::holding(&[id]);
    let metrics = Metrics::new();
    let clock = Mutex::new(Timestamp::now());
    let now = || {
        *clock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    };
    let advance = |by: SignedDuration| {
        let mut at = clock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *at += by;
    };
    let mut sweeper = Sweeper::new(&db.store, &fake, InstallId(Uuid::nil()), now, &metrics);
    assert_eq!(sweeper.sweep().await?.waiting, 1);
    advance(GRACE - SignedDuration::from_secs(1));
    assert_eq!(sweeper.sweep().await?.waiting, 1);

    // Gone and back: seen for the first time again.
    fake.state(|s| s.objects.clear());
    assert_eq!(sweeper.sweep().await?.left(), 0);
    fake.state(|s| s.objects.push(id));
    advance(SignedDuration::from_secs(2));
    assert_eq!(sweeper.sweep().await?.waiting, 1);

    advance(GRACE);
    assert_eq!(sweeper.sweep().await?.removed, [MemberId(id)]);
    assert!(fake.objects().is_empty());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_held_back_user_is_free_once_nothing_of_its_member_is_left() -> TestResult {
    let db = TestDb::new().await?;
    let ended = Timestamp::now();
    let now = ended + GRACE;
    let over = Row {
        state: "stopped",
        has_ref: false,
        updated_at: ended,
    };
    let (one, two) = (compute(&db, "or4").await?, compute(&db, "or5").await?);
    let stuck = member(&db, one, over).await?;
    hold_back(&db, one, stuck, 7001).await?;
    // The backend lists nothing for this one: its object went away by itself or by hand.
    let unlisted = member(&db, two, over).await?;
    hold_back(&db, two, unlisted, 7002).await?;
    let fake = Fake::holding(&[stuck]);
    fake.state(|s| s.stuck = Some(stuck));
    let metrics = Metrics::new();

    // One removal that fails keeps its user and does not stop the other.
    let swept = sweep(&db, &fake, &metrics, now).await?;
    assert_eq!(swept.removed, [MemberId(unlisted)]);
    assert_eq!(swept.failed.len(), 1);
    assert_eq!(gauge(&metrics).as_deref(), Some("1"));
    assert_eq!(failures(&metrics, "remove").as_deref(), Some("1"));
    assert_eq!(
        local_user(&db, one, stuck).await?,
        (Some(7001), false, true)
    );
    assert_eq!(
        local_user(&db, two, unlisted).await?,
        (Some(7002), true, false)
    );
    assert!(events(&db, one).await?.is_empty());
    let said = events(&db, two).await?;
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].1.contains("user 7002 is free again"), "{said:?}");

    fake.state(|s| {
        s.stuck = None;
        s.member_deletes.clear();
    });
    let swept = sweep(&db, &fake, &metrics, now).await?;
    assert_eq!(swept.removed, [MemberId(stuck)]);
    assert_eq!(fake.state(|s| s.member_deletes.clone()), [stuck]);
    assert_eq!(
        local_user(&db, one, stuck).await?,
        (Some(7001), true, false)
    );
    assert_eq!(gauge(&metrics).as_deref(), Some("0"));
    Ok(())
}

/// The pass gave up on the member's object at `at`.
async fn given_up(db: &TestDb, key: ComputeKey, id: Uuid, at: Timestamp) -> TestResult {
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    sqlx::query(
        "INSERT INTO compute_events (org_id, workspace_id, id, compute_id, compute_name, member_id, seq, reason, \
             message, actor, at) \
         SELECT $1, $2, $3, $4, 'etl', $5, coalesce(max(seq), 0) + 1, 'MemberObjectOrphaned', '', 'platform', \
             to_timestamp($6::bigint / 1000000.0) FROM compute_events WHERE compute_id = $4",
    )
    .bind(key.org_id)
    .bind(key.workspace_id)
    .bind(Uuid::now_v7())
    .bind(key.compute_id)
    .bind(id)
    .bind(at.as_microsecond())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// After a restore on another machine the object was never there, and nothing but the sweep can say so.
#[tokio::test(flavor = "multi_thread")]
async fn an_object_the_pass_gave_up_on_that_is_not_there_is_said_to_be_gone() -> TestResult {
    let db = TestDb::new().await?;
    let ended = Timestamp::now();
    let now = ended + GRACE;
    let over = Row {
        state: "stopped",
        has_ref: false,
        updated_at: ended,
    };
    let (key, other) = (compute(&db, "or7").await?, compute(&db, "or8").await?);
    let id = member(&db, key, over).await?;
    given_up(&db, key, id, ended).await?;
    // Nothing was ever wrong with this one, so nothing is said of it.
    member(&db, key, over).await?;
    let mut tx = db.store.workspace(other.org_id, other.workspace_id).await?;
    sqlx::query("UPDATE computes SET backend = 'kubernetes' WHERE id = $1")
        .bind(other.compute_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let elsewhere = member(&db, other, over).await?;
    given_up(&db, other, elsewhere, ended).await?;

    let fake = Fake::default();
    let metrics = Metrics::new();
    // While the backend cannot say that nothing is left, nothing is written.
    fake.state(|s| s.stuck = Some(id));
    assert_eq!(sweep(&db, &fake, &metrics, now).await?.failed.len(), 1);
    assert_eq!(events(&db, key).await?.len(), 1);

    fake.state(|s| s.stuck = None);
    let swept = sweep(&db, &fake, &metrics, now).await?;
    assert_eq!(swept.removed, [MemberId(id)]);
    let said = events(&db, key).await?;
    assert_eq!(said.len(), 2, "{said:?}");
    assert_eq!(said[1].0, REMOVED);
    assert_eq!(events(&db, other).await?.len(), 1);
    // Said once; and once more if the pass gives up again.
    assert!(sweep(&db, &fake, &metrics, now).await?.removed.is_empty());
    given_up(&db, key, id, now + GRACE).await?;
    let later = now + GRACE + GRACE;
    assert_eq!(
        sweep(&db, &fake, &metrics, later).await?.removed,
        [MemberId(id)]
    );
    assert_eq!(events(&db, key).await?.len(), 4);
    assert!(sweep(&db, &fake, &metrics, later).await?.removed.is_empty());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn another_backends_held_back_user_is_not_freed() -> TestResult {
    let db = TestDb::new().await?;
    let ended = Timestamp::now();
    let key = compute(&db, "or6").await?;
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    sqlx::query("UPDATE computes SET backend = 'kubernetes' WHERE id = $1")
        .bind(key.compute_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let id = member(
        &db,
        key,
        Row {
            state: "stopped",
            has_ref: false,
            updated_at: ended,
        },
    )
    .await?;
    hold_back(&db, key, id, 7003).await?;
    let fake = Fake::default();
    let swept = sweep(&db, &fake, &Metrics::new(), ended + GRACE).await?;
    assert!(swept.removed.is_empty());
    assert_eq!(local_user(&db, key, id).await?, (Some(7003), false, true));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_list_that_fails_removes_nothing_and_leaves_the_metric() -> TestResult {
    let db = TestDb::new().await?;
    let fake = Fake::holding(&[Uuid::new_v4()]);
    let metrics = Metrics::new();
    let now = Timestamp::now();
    fake.state(|s| s.list_fails = true);
    assert!(sweep(&db, &fake, &metrics, now).await.is_err());
    assert_eq!(gauge(&metrics), None);
    assert_eq!(failures(&metrics, "look").as_deref(), Some("1"));
    fake.state(|s| s.list_fails = false);
    sweep(&db, &fake, &metrics, now).await?;
    fake.state(|s| s.list_fails = true);
    assert!(sweep(&db, &fake, &metrics, now).await.is_err());
    assert_eq!(gauge(&metrics).as_deref(), Some("1"));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_backend_that_never_answers_fails_its_step_and_not_the_others() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "or9").await?;
    let now = Timestamp::now();
    let ended = Row {
        state: "stopped",
        has_ref: false,
        updated_at: now - GRACE,
    };
    let (hung, other) = (
        member(&db, key, ended).await?,
        member(&db, key, ended).await?,
    );
    let fake = Fake::holding(&[hung, other]);
    fake.state(|s| s.hangs = Some(hung));
    let metrics = Metrics::new();
    // Long enough for the database's part on a busy machine.
    let bound = Duration::from_secs(5);
    let mut sweeper = Sweeper::new(
        &db.store,
        &fake,
        InstallId(Uuid::nil()),
        move || now,
        &metrics,
    )
    .with_bound(bound);

    let swept = sweeper.sweep().await?;
    assert_eq!(swept.removed, [MemberId(other)]);
    assert!(
        matches!(&swept.failed[..], [(m, SweepError::TimedOut(b))] if *m == MemberId(hung) && *b == bound),
        "{:?}",
        swept.failed
    );
    assert_eq!(fake.objects(), [hung]);
    assert_eq!(gauge(&metrics).as_deref(), Some("1"));

    fake.state(|s| s.list_hangs = true);
    assert!(matches!(
        sweeper.sweep().await,
        Err(SweepError::TimedOut(_))
    ));

    // It answers again: the same sweeper goes on.
    fake.state(|s| {
        s.list_hangs = false;
        s.hangs = None;
    });
    assert_eq!(sweeper.sweep().await?.removed, [MemberId(hung)]);
    assert_eq!(gauge(&metrics).as_deref(), Some("0"));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removal_that_could_not_be_written_down_is_by_the_next_sweep() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "or10").await?;
    let now = Timestamp::now();
    let id = member(
        &db,
        key,
        Row {
            state: "stopped",
            has_ref: false,
            updated_at: now - GRACE,
        },
    )
    .await?;
    let fake = Fake::holding(&[id]);
    let metrics = Metrics::new();
    let mut sweeper = Sweeper::new(
        &db.store,
        &fake,
        InstallId(Uuid::nil()),
        move || now,
        &metrics,
    )
    .with_bound(Duration::from_secs(5));

    // The record waits for the claim row, longer than its bound.
    let mut busy = db.store.workspace(key.org_id, key.workspace_id).await?;
    let locked = sqlx::query("SELECT 1 FROM compute_claims WHERE compute_id = $1 FOR UPDATE")
        .bind(key.compute_id)
        .fetch_all(&mut *busy)
        .await?;
    assert_eq!(locked.len(), 1);
    let swept = sweeper.sweep().await?;
    assert!(swept.removed.is_empty(), "{:?}", swept.removed);
    assert!(
        matches!(&swept.failed[..], [(m, _)] if *m == MemberId(id)),
        "{:?}",
        swept.failed
    );
    assert!(fake.objects().is_empty(), "the object is gone all the same");
    assert_eq!(failures(&metrics, "record").as_deref(), Some("1"));
    assert_eq!(gauge(&metrics).as_deref(), Some("1"));
    busy.rollback().await?;
    assert!(events(&db, key).await?.is_empty());

    // The backend lists nothing now and no user is held back: only the sweeper knows.
    assert_eq!(sweeper.sweep().await?.removed, [MemberId(id)]);
    let said = events(&db, key).await?;
    assert_eq!(said.len(), 1, "{said:?}");
    assert_eq!(said[0].0, REMOVED);
    assert_eq!(gauge(&metrics).as_deref(), Some("0"));
    assert!(sweeper.sweep().await?.removed.is_empty());
    Ok(())
}
