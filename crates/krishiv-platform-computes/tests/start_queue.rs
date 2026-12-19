// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The queue of compute starts (T8 RT-2, K2.2) against a migrated Postgres: one entry per compute, the slots hold
//! under concurrent passes, the fair order, the bounds and displacement, parked entries, and the turns.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_computes::admission::Admission;
use krishiv_platform_computes::claims::ComputeKey;
use krishiv_platform_computes::start::{self, Asked, AskedStart, Outside};
use krishiv_platform_computes::start_queue::{
    self, Bounds, Class, EndedAs, Full, Queued, Standing, StartSlots,
};
use krishiv_platform_store::{CrossOrgTx, Store};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::SupportId;
use sqlx::Connection as _;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;
type Res<T> = Result<T, Box<dyn Error>>;

const WIDE: Bounds = Bounds {
    install: 1000,
    organization: None,
    workspace: 1000,
};

/// An organization with `workspaces` workspaces of `each` computes: the computes of each workspace.
async fn organization(db: &TestDb, workspaces: usize, each: i32) -> Res<Vec<Vec<ComputeKey>>> {
    let mut admin = db.connect_admin().await?;
    let org = Uuid::new_v4();
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut admin)
        .await?;
    let mut all = Vec::new();
    for _ in 0..workspaces {
        let ws = Uuid::new_v4();
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
            .bind(ws.to_string())
            .execute(&mut admin)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, $3, $3, $3, 'local')",
        )
        .bind(org)
        .bind(ws)
        .bind(ws.to_string())
        .execute(&mut admin)
        .await?;
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
                 backend, spark_version, owner_principal, created_by) \
             SELECT $1, $2, gen_random_uuid(), 'c' || i, 'c' || i, \
                 translate(left(replace(gen_random_uuid()::text, '-', ''), 26), '0189', 'ghij'), \
                 'shared', 'small', 'sql', 'local', '4.1', gen_random_uuid(), gen_random_uuid() \
             FROM generate_series(1, $3) i RETURNING id",
        )
        .bind(org)
        .bind(ws)
        .bind(each)
        .fetch_all(&mut admin)
        .await?;
        all.push(
            ids.into_iter()
                .map(|compute_id| ComputeKey {
                    org_id: org,
                    workspace_id: ws,
                    compute_id,
                })
                .collect(),
        );
    }
    Ok(all)
}

async fn slots(db: &TestDb, n: i32) -> TestResult {
    let mut admin = db.connect_admin().await?;
    // Pinned: the starts of the test do not move the limit.
    sqlx::query("UPDATE compute_admission SET slots = $1, slots_min = $1, slots_initial = $1, slots_max = $1")
        .bind(n)
        .execute(&mut admin)
        .await?;
    Ok(())
}

/// `secs` after a fixed start: the queue takes every time from its caller.
fn at(secs: i64) -> Res<Timestamp> {
    Ok(Timestamp::from_second(1_800_000_000)?.checked_add(SignedDuration::from_secs(secs))?)
}

async fn ask(
    db: &TestDb,
    key: &ComputeKey,
    class: Class,
    (now, deadline, parked): (i64, i64, Option<i64>),
    bounds: &Bounds,
) -> Res<Result<Queued, Full>> {
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    let times = (at(deadline)?, parked.map(at).transpose()?);
    let done =
        start_queue::enqueue(&mut tx, key.compute_id, class, times, at(now)?, bounds).await?;
    tx.commit().await?;
    Ok(done)
}

/// A person's start at `now` with a deadline 300 s later, which the queue takes.
async fn start(db: &TestDb, key: &ComputeKey, now: i64) -> Res<Queued> {
    ask(db, key, Class::Interactive, (now, now + 300, None), &WIDE)
        .await?
        .map_err(|full| format!("refused: {full:?}").into())
}

/// A transaction as a pass's fenced write has it: the loop's role, set to the compute's workspace.
async fn pass(store: &Store, key: &ComputeKey) -> Res<CrossOrgTx> {
    let mut tx = store.cross_organization().await?;
    sqlx::query("SELECT set_config('krishiv.org_id', $1, true), set_config('krishiv.workspace_id', $2, true)")
        .bind(key.org_id.to_string())
        .bind(key.workspace_id.to_string())
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

async fn admit(db: &TestDb, key: &ComputeKey, now: i64) -> Res<Option<(Standing, i64)>> {
    let mut tx = pass(&db.store, key).await?;
    let done = start_queue::admit(&mut tx, key.compute_id, at(now)?).await?;
    tx.commit().await?;
    Ok(done)
}

async fn release(db: &TestDb, key: &ComputeKey, turn: i64) -> Res<bool> {
    let mut tx = pass(&db.store, key).await?;
    let done = start_queue::release(&mut tx, key.compute_id, turn).await?;
    tx.commit().await?;
    Ok(done)
}

async fn next(db: &TestDb, now: i64) -> Res<Vec<ComputeKey>> {
    let mut tx = db.store.cross_organization().await?;
    let keys = start_queue::next(&mut tx, at(now)?).await?;
    tx.commit().await?;
    Ok(keys)
}

/// The computes whose entries were displaced.
async fn displaced(db: &TestDb) -> Res<BTreeSet<Uuid>> {
    let mut admin = db.connect_admin().await?;
    let ids: Vec<Uuid> =
        sqlx::query_scalar("SELECT compute_id FROM compute_start_queue WHERE state = 'displaced'")
            .fetch_all(&mut admin)
            .await?;
    Ok(ids.into_iter().collect())
}

fn ids(keys: &[ComputeKey]) -> BTreeSet<Uuid> {
    keys.iter().map(|key| key.compute_id).collect()
}

/// One slot: admits whoever is next and ends that start, `n` times. The computes in the order they started.
async fn one_by_one(db: &TestDb, now: i64, n: usize) -> Res<Vec<ComputeKey>> {
    let mut order = Vec::new();
    for _ in 0..n {
        let key = *next(db, now).await?.first().ok_or("nothing is next")?;
        let Some((Standing::Admitted, turn)) = admit(db, &key, now).await? else {
            return Err("the next compute was not admitted".into());
        };
        assert!(release(db, &key, turn).await?);
        order.push(key);
    }
    Ok(order)
}

/// What the metrics read: the limit, the starts that wait, and the wait of a start at the moment it got its slot.
#[tokio::test]
async fn the_metrics_count_waiting_and_parked_starts_and_each_wait_once() -> TestResult {
    let db = TestDb::new().await?;
    slots(&db, 1).await?;
    let keys = organization(&db, 1, 3).await?.remove(0);
    let counts = async |now| -> Res<(u64, u64)> {
        let mut tx = db.store.cross_organization().await?;
        let queue = start_queue::counts(&mut tx, at(now)?).await?;
        Ok((queue.slots, queue.queued))
    };
    assert_eq!(counts(0).await?, (1, 0));
    start(&db, &keys[0], 0).await?;
    ask(&db, &keys[1], Class::Job, (1, 50, None), &WIDE)
        .await?
        .map_err(|full| format!("{full:?}"))?;
    ask(&db, &keys[2], Class::Interactive, (2, 60, Some(100)), &WIDE)
        .await?
        .map_err(|full| format!("{full:?}"))?;
    assert_eq!(counts(2).await?, (1, 3));

    let mut tx = pass(&db.store, &keys[0]).await?;
    let id = keys[0].compute_id;
    assert_eq!(start_queue::waited(&mut tx, id, at(7)?).await?, None);
    start_queue::admit(&mut tx, id, at(7)?).await?;
    assert_eq!(
        start_queue::waited(&mut tx, id, at(7)?).await?,
        Some(("interactive", Duration::from_secs(7)))
    );
    // A later pass finds the slot it has.
    start_queue::admit(&mut tx, id, at(8)?).await?;
    assert_eq!(start_queue::waited(&mut tx, id, at(8)?).await?, None);
    // The counts are the install's: not for a transaction of one workspace.
    assert!(start_queue::counts(&mut tx, at(8)?).await.is_err());
    drop(tx);
    assert_eq!(
        admit(&db, &keys[0], 7).await?,
        Some((Standing::Admitted, 1))
    );

    // The admitted one waits no more; at 70 s the job's start is over and the wake's is parked; at 100 s none is left.
    assert_eq!(counts(8).await?, (1, 2));
    assert_eq!(counts(70).await?, (1, 1));
    assert_eq!(counts(100).await?, (1, 0));
    Ok(())
}

#[tokio::test]
async fn a_compute_has_one_entry_and_later_requests_attach_to_it() -> TestResult {
    let db = TestDb::new().await?;
    let key = organization(&db, 1, 1).await?[0][0];
    let first = start(&db, &key, 0).await?;
    assert_eq!(
        first,
        Queued {
            turn: 1,
            admitted: false,
            ended: None,
            displaced: false
        }
    );
    for now in 1..10 {
        assert_eq!(start(&db, &key, now).await?, first);
    }
    // The latest deadline holds: 309 s, not the first request's 300.
    assert_eq!(admit(&db, &key, 305).await?, Some((Standing::Admitted, 1)));
    assert!(start(&db, &key, 306).await?.admitted);
    assert!(release(&db, &key, 1).await?);
    assert_eq!(admit(&db, &key, 307).await?, None);
    Ok(())
}

#[tokio::test]
async fn concurrent_passes_never_admit_more_than_the_slots() -> TestResult {
    let db = TestDb::new().await?;
    slots(&db, 3).await?;
    let keys: Vec<_> = organization(&db, 4, 10).await?.concat();
    for key in &keys {
        start(&db, key, 0).await?;
    }
    let now = at(1)?;
    let mut passes = tokio::task::JoinSet::new();
    for key in keys.clone() {
        let store = db.store.clone();
        passes.spawn(async move {
            let mut tx = pass(&store, &key).await.map_err(|e| e.to_string())?;
            let done = start_queue::admit(&mut tx, key.compute_id, now)
                .await
                .map_err(|e| e.to_string())?;
            tx.commit().await.map_err(|e| e.to_string())?;
            Ok::<_, String>(matches!(done, Some((Standing::Admitted, _))))
        });
    }
    let mut admitted = 0;
    while let Some(done) = passes.join_next().await {
        admitted += usize::from(done??);
    }
    // Only a compute that was among the first three gets a slot, so a pass that came too early leaves one free.
    assert!((1..=3).contains(&admitted), "{admitted} admitted");
    for key in next(&db, 1).await? {
        assert!(matches!(
            admit(&db, &key, 1).await?,
            Some((Standing::Admitted, _))
        ));
        admitted += 1;
    }
    assert_eq!(admitted, 3);
    assert_eq!(next(&db, 1).await?, []);
    Ok(())
}

#[tokio::test]
async fn organizations_then_workspaces_get_equal_turns_whatever_their_number() -> TestResult {
    let db = TestDb::new().await?;
    slots(&db, 1).await?;
    // 40 starts of ten workspaces were there before the 20 of an organization with one.
    let many = organization(&db, 10, 4).await?;
    let one = organization(&db, 1, 20).await?;
    for key in many.concat().iter().chain(&one.concat()) {
        start(&db, key, 0).await?;
    }
    let order = one_by_one(&db, 1, 40).await?;
    let mut by_org = BTreeMap::new();
    let mut by_workspace = BTreeMap::new();
    for key in &order {
        *by_org.entry(key.org_id).or_insert(0) += 1;
        *by_workspace
            .entry((key.org_id, key.workspace_id))
            .or_insert(0) += 1;
    }
    assert_eq!(by_org.into_values().collect::<Vec<_>>(), [20, 20]);
    for ws in &many {
        assert_eq!(by_workspace[&(ws[0].org_id, ws[0].workspace_id)], 2);
    }
    Ok(())
}

#[tokio::test]
async fn a_share_that_comes_back_waits_behind_the_one_served_longer_ago() -> TestResult {
    let db = TestDb::new().await?;
    slots(&db, 1).await?;
    let backlog = organization(&db, 1, 10).await?[0].clone();
    let lone = organization(&db, 1, 1).await?[0][0];
    for key in &backlog {
        start(&db, key, 0).await?;
    }
    one_by_one(&db, 1, 1).await?;
    // It asks again as soon as it was served, and still takes every second slot only.
    let mut won = Vec::new();
    for _ in 0..8 {
        start(&db, &lone, 1).await?;
        won.push(one_by_one(&db, 1, 1).await? == [lone]);
    }
    assert_eq!(won.iter().filter(|w| **w).count(), 4, "{won:?}");
    assert!(
        won.windows(2).all(|pair| pair[0] != pair[1]),
        "the slots alternate: {won:?}"
    );
    Ok(())
}

#[tokio::test]
async fn classes_go_first_and_a_restore_is_never_refused() -> TestResult {
    let db = TestDb::new().await?;
    slots(&db, 1).await?;
    let keys = organization(&db, 1, 5).await?[0].clone();
    let full = Bounds {
        install: 3,
        organization: None,
        workspace: 3,
    };
    for (key, class) in keys
        .iter()
        .zip([Class::Warm, Class::Job, Class::Interactive])
    {
        assert!(ask(&db, key, class, (0, 300, None), &full).await?.is_ok());
    }
    assert_eq!(
        ask(&db, &keys[4], Class::Interactive, (0, 300, None), &full).await?,
        Err(Full::OverShare)
    );
    let mut tx = pass(&db.store, &keys[3]).await?;
    let restored = start_queue::restore(&mut tx, keys[3].compute_id, at(0)?).await?;
    tx.commit().await?;
    assert_eq!((restored.turn, restored.admitted), (1, false));
    // A start asked for the same compute keeps it a restore: no deadline ends it.
    start(&db, &keys[3], 0).await?;
    let mut tx = pass(&db.store, &keys[3]).await?;
    let late = start_queue::admit(&mut tx, keys[3].compute_id, at(10_000)?).await?;
    tx.rollback().await?;
    assert_eq!(late, Some((Standing::Admitted, 1)));
    assert_eq!(
        one_by_one(&db, 1, 4).await?,
        [keys[3], keys[2], keys[1], keys[0]]
    );
    Ok(())
}

#[tokio::test]
async fn each_arrival_displaces_another_entry_and_never_an_admitted_one() -> TestResult {
    let db = TestDb::new().await?;
    slots(&db, 1).await?;
    let big = organization(&db, 2, 4).await?;
    let small = organization(&db, 1, 4).await?[0].clone();
    let bounds = Bounds {
        install: 6,
        organization: None,
        workspace: 4,
    };
    let ask_at = |key, now| {
        ask(
            &db,
            key,
            Class::Interactive,
            (now, now + 300, None),
            &bounds,
        )
    };
    for key in big[0].iter().chain(&big[1][..2]) {
        assert!(ask_at(key, 0).await?.is_ok());
    }
    // An admitted entry leaves the queue's bounds, and is never displaced.
    let first = next(&db, 1).await?[0];
    admit(&db, &first, 1).await?;
    assert!(ask_at(&big[1][2], 1).await?.is_ok());

    // Its part is 3 of 6: three arrivals displace one each, never the same one twice.
    for (n, key) in small[..3].iter().enumerate() {
        let queued = ask_at(key, 2).await?.map_err(|f| format!("{f:?}"))?;
        assert!(queued.displaced, "arrival {n}");
    }
    assert_eq!(admit(&db, &first, 2).await?, Some((Standing::Admitted, 1)));
    let mut dead = 0;
    for key in big.concat() {
        if let Some((Standing::Dead(why), _)) = admit(&db, &key, 2).await? {
            assert_eq!(why, EndedAs::OverShare);
            dead += 1;
        }
    }
    assert_eq!(dead, 3);
    // Both organizations have their part now. How the other one's entries are spread over its workspaces does not
    // change the answer.
    assert_eq!(ask_at(&small[3], 2).await?, Err(Full::Degraded));
    Ok(())
}

#[tokio::test]
async fn with_one_organization_a_workspace_under_its_part_displaces_in_the_largest() -> TestResult {
    let db = TestDb::new().await?;
    let org = organization(&db, 3, 6).await?;
    let bounds = Bounds {
        install: 6,
        organization: None,
        workspace: 6,
    };
    let ask_at = |key| ask(&db, key, Class::Interactive, (0, 300, None), &bounds);
    for key in org[0][..5].iter().chain(&org[1][..1]) {
        assert!(ask_at(key).await?.is_ok());
    }
    // Workspaces of 5, 1 and 0 entries, a part of 2 each.
    assert_eq!(ask_at(&org[2][0]).await?.map(|q| q.displaced), Ok(true));
    assert_eq!(displaced(&db).await?, ids(&org[0][4..5]));
    assert_eq!(ask_at(&org[1][1]).await?.map(|q| q.displaced), Ok(true));
    assert_eq!(displaced(&db).await?, ids(&org[0][3..5]));
    // Now 3, 2 and 1: the first is over its part, the second has just its part.
    assert_eq!(ask_at(&org[0][5]).await?, Err(Full::OverShare));
    assert_eq!(ask_at(&org[1][2]).await?, Err(Full::Degraded));
    assert_eq!(displaced(&db).await?, ids(&org[0][3..5]));
    Ok(())
}

#[tokio::test]
async fn the_displaced_entry_is_the_newest_of_the_lowest_class_in_the_largest_workspace()
-> TestResult {
    let db = TestDb::new().await?;
    let big = organization(&db, 2, 4).await?;
    let small = organization(&db, 1, 3).await?[0].clone();
    let bounds = Bounds {
        install: 5,
        organization: None,
        workspace: 5,
    };
    let ask_as = |key, class| ask(&db, key, class, (0, 300, None), &bounds);
    for (key, class) in big[0].iter().zip([
        Class::Interactive,
        Class::Job,
        Class::Job,
        Class::Interactive,
    ]) {
        assert!(ask_as(key, class).await?.is_ok());
    }
    // The newest and lowest of the organization, but in its smaller workspace.
    assert!(ask_as(&big[1][0], Class::Warm).await?.is_ok());

    // The newer job, the older job, then the newer of the two people's starts.
    let mut dead = BTreeSet::new();
    for (arrival, victim) in small.iter().zip([2, 1, 3]) {
        let queued = ask_as(arrival, Class::Interactive).await?;
        assert_eq!(queued.map(|q| q.displaced), Ok(true));
        dead.insert(big[0][victim].compute_id);
        assert_eq!(displaced(&db).await?, dead);
    }
    Ok(())
}

#[tokio::test]
async fn a_parked_entry_may_be_displaced_and_a_restore_may_not() -> TestResult {
    let db = TestDb::new().await?;
    let org = organization(&db, 2, 2).await?;
    let other = organization(&db, 1, 1).await?[0][0];
    let bounds = |install| Bounds {
        install,
        organization: None,
        workspace: 5,
    };
    // Restores are in no bound: a queue that takes no one else has nothing to displace.
    for key in &org[1] {
        let mut tx = pass(&db.store, key).await?;
        start_queue::restore(&mut tx, key.compute_id, at(0)?).await?;
        tx.commit().await?;
    }
    let late = (100, 400, None);
    assert_eq!(
        ask(&db, &other, Class::Interactive, late, &bounds(0)).await?,
        Err(Full::Degraded)
    );
    // A start, then a wake that is parked at 100: the wake is the newest.
    start(&db, &org[0][0], 0).await?;
    let wake = (0, 70, Some(160));
    assert!(
        ask(&db, &org[0][1], Class::Interactive, wake, &WIDE)
            .await?
            .is_ok()
    );
    let queued = ask(&db, &other, Class::Interactive, late, &bounds(2)).await?;
    assert_eq!(queued.map(|q| q.displaced), Ok(true));
    assert_eq!(displaced(&db).await?, ids(&org[0][1..]));
    Ok(())
}

#[tokio::test]
async fn a_better_class_raises_an_entry_which_keeps_its_place() -> TestResult {
    let db = TestDb::new().await?;
    slots(&db, 1).await?;
    let keys = organization(&db, 1, 3).await?[0].clone();
    let ask_as = |key, class| ask(&db, key, class, (0, 300, None), &WIDE);
    for (key, class) in keys
        .iter()
        .zip([Class::Job, Class::Job, Class::Interactive])
    {
        assert!(ask_as(key, class).await?.is_ok());
    }
    // A person starts the second job's compute; a job asks for the compute a person started.
    assert_eq!(
        ask_as(&keys[1], Class::Interactive).await?.map(|q| q.turn),
        Ok(1)
    );
    assert!(ask_as(&keys[2], Class::Job).await?.is_ok());
    assert_eq!(
        one_by_one(&db, 1, 3).await?,
        [keys[1], keys[2], keys[0]],
        "ahead of the start that came after it"
    );
    Ok(())
}

#[tokio::test]
async fn an_older_snapshot_and_a_missing_time_are_refused() -> TestResult {
    let db = TestDb::new().await?;
    let key = organization(&db, 1, 1).await?[0][0];
    start(&db, &key, 0).await?;
    let mut admin = db.connect_admin().await?;
    for (level, call, state) in [
        ("REPEATABLE READ", "admit($1, now())", "25000"),
        ("SERIALIZABLE", "restore($1, now())", "25000"),
        ("REPEATABLE READ", "release($1, 1)", "25000"),
        ("READ COMMITTED", "admit($1, NULL)", "22023"),
        ("READ COMMITTED", "restore($1, NULL)", "22023"),
    ] {
        let mut tx = admin.begin().await?;
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "SET TRANSACTION ISOLATION LEVEL {level}"
        )))
        .execute(&mut *tx)
        .await?;
        sqlx::query("SELECT set_config('krishiv.org_id', $1, true), set_config('krishiv.workspace_id', $2, true)")
            .bind(key.org_id.to_string())
            .bind(key.workspace_id.to_string())
            .execute(&mut *tx)
            .await?;
        let done = sqlx::query(sqlx::AssertSqlSafe(format!("SELECT compute_start_{call}")))
            .bind(key.compute_id)
            .execute(&mut *tx)
            .await;
        let code = done
            .err()
            .and_then(|e| Some(e.as_database_error()?.code()?.into_owned()));
        assert_eq!(code.as_deref(), Some(state), "{level}: {call}");
        tx.rollback().await?;
    }
    Ok(())
}

#[tokio::test]
async fn degraded_is_the_answer_when_the_callers_shares_are_not_over_their_parts() -> TestResult {
    let db = TestDb::new().await?;
    let org = organization(&db, 2, 3).await?;
    let bounds = Bounds {
        install: 4,
        organization: None,
        workspace: 4,
    };
    let ask_at = |key| ask(&db, key, Class::Interactive, (0, 300, None), &bounds);
    for key in org[0][..2].iter().chain(&org[1][..2]) {
        assert!(ask_at(key).await?.is_ok());
    }
    assert_eq!(ask_at(&org[0][2]).await?, Err(Full::Degraded));
    let bounds = Bounds {
        organization: Some(4),
        ..bounds
    };
    assert_eq!(
        ask(&db, &org[0][2], Class::Interactive, (0, 300, None), &bounds).await?,
        Err(Full::OverShare)
    );
    Ok(())
}

#[tokio::test]
async fn a_parked_wake_keeps_its_place_and_holds_back_no_one() -> TestResult {
    let db = TestDb::new().await?;
    slots(&db, 1).await?;
    let keys = organization(&db, 1, 2).await?[0].clone();
    let wake = |now| {
        ask(
            &db,
            &keys[0],
            Class::Interactive,
            (now, now + 70, Some(now + 160)),
            &WIDE,
        )
    };
    assert!(wake(0).await?.is_ok());
    start(&db, &keys[1], 1).await?;
    // Past its deadline it takes no slot, and the next one does.
    assert_eq!(
        admit(&db, &keys[0], 100).await?,
        Some((Standing::Parked, 1))
    );
    assert_eq!(next(&db, 100).await?, [keys[1]]);
    // The client comes back: the same turn, ahead of the one that came later.
    assert_eq!(wake(101).await?.map(|q| q.turn), Ok(1));
    assert_eq!(next(&db, 101).await?, [keys[0]]);
    // No one comes back: dead at the end of its grace.
    assert_eq!(
        admit(&db, &keys[0], 101 + 160).await?,
        Some((Standing::Dead(EndedAs::Timeout), 1))
    );
    Ok(())
}

/// A queue that stays 90 s long, longer than a wake waits (70 s of the router's hold of 100 s): the client that comes back
/// at each end of its hold gets its compute.
#[tokio::test]
async fn a_client_that_comes_back_to_a_steady_queue_gets_its_compute_within_two_retries()
-> TestResult {
    let db = TestDb::new().await?;
    slots(&db, 1).await?;
    let mut others = organization(&db, 1, 16).await?.remove(0);
    let client = others.pop().ok_or("no compute")?;
    let wake = |now| {
        ask(
            &db,
            &client,
            Class::Interactive,
            (now, now + 70, Some(now + 160)),
            &WIDE,
        )
    };
    // Three starts of 30 s each are before it, and one more comes at the end of each.
    for key in &others[..3] {
        start(&db, key, 0).await?;
    }
    assert!(wake(0).await?.is_ok());
    let mut retries = 0;
    for round in 0..12 {
        let now = i64::from(round) * 30;
        while (retries + 1) * 100 <= now {
            retries += 1;
            assert!(wake(retries * 100).await?.is_ok());
        }
        if one_by_one(&db, now, 1).await? == [client] {
            assert!((1..=2).contains(&retries), "{retries} retries");
            return Ok(());
        }
        start(&db, &others[3 + usize::try_from(round)?], now).await?;
    }
    Err("the client never got its compute".into())
}

#[tokio::test]
async fn a_new_request_revives_a_dead_entry_with_a_new_turn() -> TestResult {
    let db = TestDb::new().await?;
    let key = organization(&db, 1, 1).await?[0][0];
    start(&db, &key, 0).await?;
    let again = start(&db, &key, 300).await?;
    assert_eq!((again.turn, again.ended), (2, Some(EndedAs::Timeout)));
    // The pass that read the first turn does not remove the second.
    assert!(!release(&db, &key, 1).await?);
    assert_eq!(admit(&db, &key, 301).await?, Some((Standing::Admitted, 2)));
    // Refused at a full queue, a dead entry stays as it was.
    assert!(release(&db, &key, 2).await?);
    start(&db, &key, 400).await?;
    let none = Bounds {
        install: 0,
        organization: None,
        workspace: 0,
    };
    let refused = ask(&db, &key, Class::Interactive, (700, 800, None), &none).await?;
    assert_eq!(refused, Err(Full::OverShare));
    assert_eq!(
        admit(&db, &key, 700).await?,
        Some((Standing::Dead(EndedAs::Timeout), 1))
    );
    Ok(())
}

#[tokio::test]
async fn a_request_at_the_moment_its_dead_entry_is_removed_is_always_queued() -> TestResult {
    let db = TestDb::new().await?;
    let key = organization(&db, 1, 1).await?[0][0];
    let mut admin = db.connect_admin().await?;
    let (mut revived, mut made) = (0, 0);
    for round in 0..1_000 {
        start(&db, &key, 0).await?;
        // The entry's deadline has passed: its pass removes it while a new request comes.
        let ends = async {
            let mut tx = pass(&db.store, &key).await?;
            let read = start_queue::admit(&mut tx, key.compute_id, at(300)?).await?;
            if let Some((Standing::Dead(_), turn)) = read {
                start_queue::release(&mut tx, key.compute_id, turn).await?;
            }
            tx.commit().await?;
            Ok::<_, Box<dyn Error>>(())
        };
        let (asked, ended) = tokio::join!(start(&db, &key, 300), ends);
        ended?;
        if asked?.ended.is_some() {
            revived += 1;
        } else {
            made += 1;
        }
        let rows: Vec<String> = sqlx::query_scalar(
            "DELETE FROM compute_start_queue \
             RETURNING compute_start_standing(state, deadline, parked_until, to_timestamp($1))",
        )
        .bind(at(300)?.as_second())
        .fetch_all(&mut admin)
        .await?;
        assert!(
            rows == ["waiting"] || rows == ["admitted"],
            "round {round}: {rows:?}"
        );
    }
    assert_eq!(revived + made, 1_000);
    Ok(())
}

#[tokio::test]
async fn a_tenant_queues_only_its_own_compute_and_the_loop_lists_with_no_holder() -> TestResult {
    let db = TestDb::new().await?;
    let mine = organization(&db, 1, 1).await?[0][0];
    let other = organization(&db, 1, 1).await?[0][0];
    let crossed = ComputeKey {
        compute_id: other.compute_id,
        ..mine
    };
    assert!(
        start(&db, &crossed, 0).await.is_err(),
        "no such compute here"
    );
    start(&db, &other, 0).await?;
    // A pass set to one tenant finds no entry of another, and cannot list the queue.
    assert_eq!(admit(&db, &crossed, 1).await?, None);
    assert!(!release(&db, &crossed, 1).await?);
    let mut tx = pass(&db.store, &mine).await?;
    assert_eq!(start_queue::next(&mut tx, at(1)?).await?, []);
    tx.commit().await?;
    assert_eq!(next(&db, 1).await?, [other]);
    Ok(())
}

#[tokio::test]
async fn displacement_release_and_attach_at_once_abort_no_transaction() -> TestResult {
    let db = TestDb::new().await?;
    slots(&db, 2).await?;
    let mut orgs = Vec::new();
    for _ in 0..3 {
        orgs.push(organization(&db, 2, 4).await?.concat());
    }
    let keys = orgs.concat();
    let bounds = Bounds {
        install: 6,
        organization: None,
        workspace: 4,
    };
    let (now, deadline) = (at(0)?, at(300)?);
    let mut work = tokio::task::JoinSet::new();
    for worker in 0..8_usize {
        let (store, keys) = (db.store.clone(), keys.clone());
        work.spawn(async move {
            let fail = |e: &dyn std::fmt::Display| format!("worker {worker}: {e}");
            for round in 0..125 {
                let key = keys[(round * 7 + worker * 5) % keys.len()];
                if worker % 2 == 0 {
                    let mut tx = store
                        .workspace(key.org_id, key.workspace_id)
                        .await
                        .map_err(|e| fail(&e))?;
                    let times = (deadline, None);
                    let _: Result<Queued, Full> = start_queue::enqueue(
                        &mut tx,
                        key.compute_id,
                        Class::Interactive,
                        times,
                        now,
                        &bounds,
                    )
                    .await
                    .map_err(|e| fail(&e))?;
                    tx.commit().await.map_err(|e| fail(&e))?;
                } else {
                    let mut tx = pass(&store, &key).await.map_err(|e| fail(&e))?;
                    let read = start_queue::admit(&mut tx, key.compute_id, now)
                        .await
                        .map_err(|e| fail(&e))?;
                    if let Some((Standing::Admitted | Standing::Dead(_), turn)) = read {
                        start_queue::release(&mut tx, key.compute_id, turn)
                            .await
                            .map_err(|e| fail(&e))?;
                    }
                    tx.commit().await.map_err(|e| fail(&e))?;
                }
            }
            Ok::<_, String>(())
        });
    }
    while let Some(done) = work.join_next().await {
        done??;
    }
    Ok(())
}

#[tokio::test]
async fn a_restore_newer_than_the_starts_of_its_workspace_is_not_the_one_displaced() -> TestResult {
    let db = TestDb::new().await?;
    let big = organization(&db, 1, 4).await?[0].clone();
    let other = organization(&db, 1, 1).await?[0][0];
    for key in &big[..2] {
        start(&db, key, 0).await?;
    }
    for key in &big[2..] {
        let mut tx = pass(&db.store, key).await?;
        start_queue::restore(&mut tx, key.compute_id, at(0)?).await?;
        tx.commit().await?;
    }
    let bounds = Bounds {
        install: 2,
        organization: None,
        workspace: 2,
    };
    let queued = ask(&db, &other, Class::Interactive, (0, 300, None), &bounds).await?;
    assert_eq!(queued.map(|q| q.displaced), Ok(true));
    assert_eq!(displaced(&db).await?, ids(&big[1..2]));
    Ok(())
}

/// Restores are in no bound: however many wait, another tenant's wake has its place.
#[tokio::test]
async fn a_hundred_waiting_restores_take_no_place_of_a_wake() -> TestResult {
    let db = TestDb::new().await?;
    slots(&db, 1).await?;
    for key in organization(&db, 1, 100).await?.concat() {
        let mut tx = pass(&db.store, &key).await?;
        start_queue::restore(&mut tx, key.compute_id, at(0)?).await?;
        tx.commit().await?;
    }
    let other = organization(&db, 1, 1).await?[0][0];
    let one = Bounds {
        install: 1,
        organization: Some(1),
        workspace: 1,
    };
    let queued = ask(&db, &other, Class::Interactive, (1, 71, Some(161)), &one).await?;
    assert_eq!(
        queued.map(|q| (q.admitted, q.displaced)),
        Ok((false, false))
    );
    Ok(())
}

/// With the default bounds and several organizations, neither one that fills ten workspaces nor nine that fill the
/// install keep the next one out.
#[tokio::test]
async fn organizations_at_their_bounds_refuse_no_other() -> TestResult {
    let bounds = Bounds {
        install: 256,
        organization: Some(128),
        workspace: 32,
    };
    for (organizations, workspaces, displaces) in [(1, 10, false), (9, 1, true)] {
        let db = TestDb::new().await?;
        let ask_at = async |key: ComputeKey| {
            ask(&db, &key, Class::Interactive, (0, 300, None), &bounds).await
        };
        let mut refused = 0;
        for _ in 0..organizations {
            for key in organization(&db, workspaces, 33).await?.concat() {
                refused += usize::from(ask_at(key).await?.is_err());
            }
        }
        assert!(refused > 0, "{organizations} organizations at their bounds");
        let other = organization(&db, 1, 1).await?[0][0];
        assert_eq!(
            ask_at(other).await?.map(|q| q.displaced),
            Ok(displaces),
            "beside {organizations} organizations"
        );
    }
    Ok(())
}

#[tokio::test]
async fn an_organization_over_its_part_is_refused_in_a_workspace_that_is_not() -> TestResult {
    let db = TestDb::new().await?;
    let org = organization(&db, 2, 2).await?;
    let other = organization(&db, 1, 1).await?[0][0];
    let bounds = Bounds {
        install: 4,
        organization: None,
        workspace: 4,
    };
    let ask_at = |key| ask(&db, key, Class::Interactive, (0, 300, None), &bounds);
    for key in org[0].iter().chain(&org[1][..1]).chain([&other]) {
        assert!(ask_at(key).await?.is_ok());
    }
    // Parts of 2 for the organization, which has 3, and of 1 for the workspace, which has 1.
    assert_eq!(ask_at(&org[1][1]).await?, Err(Full::OverShare));
    assert!(displaced(&db).await?.is_empty());
    Ok(())
}

/// The default bounds give the one organization of the open edition none of its own, so the install's is reached and
/// a start of a workspace under its part displaces. That start stands also when the displaced one cannot be told.
#[tokio::test]
async fn the_default_bounds_reach_the_installs_and_a_lost_wake_fails_no_start() -> TestResult {
    let db = TestDb::new().await?;
    let workspaces = organization(&db, 9, 32).await?;
    let key = *workspaces
        .last()
        .and_then(|w| w.first())
        .ok_or("no compute")?;
    let mut admin = db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO compute_start_queue (org_id, workspace_id, compute_id, class, deadline, org_served, \
                                          workspace_served, queued_at) \
         SELECT org_id, workspace_id, id, 2, now() + interval '1 hour', 0, 0, now() FROM computes \
         WHERE workspace_id <> $1",
    )
    .bind(key.workspace_id)
    .execute(&mut admin)
    .await?;
    sqlx::query(
        "INSERT INTO compute_claims (org_id, workspace_id, compute_id) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
    )
    .bind(key.org_id)
    .bind(key.workspace_id)
    .bind(key.compute_id)
    .execute(&mut admin)
    .await?;
    sqlx::query(
        "REVOKE EXECUTE ON FUNCTION compute_start_next(timestamptz) FROM krishiv_platform_xorg",
    )
    .execute(&mut admin)
    .await?;
    let outside = Outside {
        plan: false,
        spending_cap: false,
        quota: false,
        org_certificate_issued: true,
        in_operations_workspace: false,
    };
    let asked = start::ask_start(
        &db.store,
        &key,
        AskedStart::Statement,
        &outside,
        &Admission::default(),
    )
    .await?;
    assert_eq!(asked, Asked::Queued { displaced: true });
    assert_eq!(displaced(&db).await?.len(), 1);
    Ok(())
}

#[test]
fn a_full_queue_answers_its_reason_and_when_to_retry() -> TestResult {
    for (full, reason) in [
        (Full::OverShare, "over_share"),
        (Full::Degraded, "degraded"),
    ] {
        let error = full.error();
        assert_eq!(error.status(), 429);
        assert_eq!(error.retry_after(), Some(start_queue::RETRY_AFTER_SECONDS));
        let wire = serde_json::to_value(error.into_envelope(SupportId::from_bytes([1; 16])?))?;
        assert_eq!(wire["error"]["details"]["reason"], reason, "{wire}");
    }
    Ok(())
}

/// The limit: starts at once, and the fast starts counted towards the next one.
async fn limit(db: &TestDb) -> Res<(i32, i32)> {
    let mut admin = db.connect_admin().await?;
    Ok(sqlx::query_as("SELECT slots, fast FROM compute_admission")
        .fetch_one(&mut admin)
        .await?)
}

async fn set_limits(db: &TestDb, (min, initial, max): (i32, i32, i32)) -> TestResult {
    let mut tx = db.store.cross_organization().await?;
    start_queue::set_limits(&mut tx, StartSlots { min, initial, max }).await?;
    tx.commit().await?;
    Ok(())
}

/// Starts `key` at `from`; it runs at `to`, slow or not. The limit after it.
async fn ran(db: &TestDb, key: &ComputeKey, (from, to): (i64, i64), slow: bool) -> Res<(i32, i32)> {
    start(db, key, from).await?;
    let Some((Standing::Admitted, turn)) = admit(db, key, from).await? else {
        return Err("not admitted".into());
    };
    let mut tx = pass(&db.store, key).await?;
    start_queue::sample(&mut tx, key.compute_id, slow, at(from)?, at(to)?).await?;
    assert!(start_queue::release(&mut tx, key.compute_id, turn).await?);
    tx.commit().await?;
    limit(db).await
}

/// Four computes of one workspace; the last holds a slot for the whole test, so every start is beside another.
async fn beside_one(db: &TestDb) -> Res<Vec<ComputeKey>> {
    let all = organization(db, 1, 4).await?.concat();
    start(db, &all[3], 0).await?;
    let read = admit(db, &all[3], 0).await?;
    assert!(matches!(read, Some((Standing::Admitted, _))));
    Ok(all)
}

#[tokio::test]
async fn two_computes_slow_within_ten_minutes_halve_the_limit_and_one_does_not() -> TestResult {
    let db = TestDb::new().await?;
    let all = beside_one(&db).await?;
    let (a, b, c) = (&all[0], &all[1], &all[2]);
    // One compute, slow again and again.
    for from in [0, 100, 200] {
        assert_eq!(ran(&db, a, (from, from + 60), true).await?, (4, 0));
    }
    // Another's, but 10 minutes after the last: the first of a new spell.
    assert_eq!(ran(&db, b, (800, 860), true).await?, (4, 0));
    assert_eq!(ran(&db, a, (1_399, 1_459), true).await?, (2, 0));
    // Accepted before the decrease: the same spell.
    assert_eq!(ran(&db, b, (1_450, 1_500), true).await?, (2, 0));
    assert_eq!(ran(&db, c, (1_451, 1_501), true).await?, (2, 0));
    // After it the slow starts before it are forgotten: one compute alone does not cut again, two do.
    for from in [1_460, 1_520] {
        assert_eq!(ran(&db, b, (from, from + 50), true).await?, (2, 0));
    }
    assert_eq!(ran(&db, c, (1_530, 1_580), true).await?, (1, 0));
    Ok(())
}

#[tokio::test]
async fn the_limit_is_not_cut_under_the_smallest() -> TestResult {
    let db = TestDb::new().await?;
    set_limits(&db, (3, 4, 8)).await?;
    let all = beside_one(&db).await?;
    ran(&db, &all[0], (0, 60), true).await?;
    assert_eq!(ran(&db, &all[1], (0, 60), true).await?, (3, 0));
    ran(&db, &all[0], (70, 130), true).await?;
    assert_eq!(ran(&db, &all[1], (70, 130), true).await?, (3, 0));
    Ok(())
}

#[tokio::test]
async fn a_slow_start_counts_only_when_another_held_a_slot_during_it() -> TestResult {
    let db = TestDb::new().await?;
    let all = organization(&db, 1, 3).await?.concat();
    // One at a time on a slow host: no sign of too many at once.
    for (n, key) in all.iter().cycle().take(6).enumerate() {
        let from = i64::try_from(n)? * 40;
        assert_eq!(ran(&db, key, (from, from + 35), true).await?, (4, 0));
    }
    // Two beside each other, each slow: the first is still there when the second ends, and has left when the last
    // one does.
    let mut turns = Vec::new();
    for key in &all[..2] {
        start(&db, key, 300).await?;
        let Some((Standing::Admitted, turn)) = admit(&db, key, 300).await? else {
            return Err("not admitted".into());
        };
        turns.push(turn);
    }
    for ((key, turn), slots) in all.iter().zip(turns).zip([4, 2]) {
        let mut tx = pass(&db.store, key).await?;
        start_queue::sample(&mut tx, key.compute_id, true, at(300)?, at(340)?).await?;
        assert!(start_queue::release(&mut tx, key.compute_id, turn).await?);
        tx.commit().await?;
        assert_eq!(limit(&db).await?, (slots, 0));
    }
    Ok(())
}

#[tokio::test]
async fn the_limit_returns_to_its_initial_value_ten_minutes_after_the_last_slow_start() -> TestResult
{
    let db = TestDb::new().await?;
    let all = beside_one(&db).await?;
    let c = &all[2];
    ran(&db, &all[0], (0, 60), true).await?;
    assert_eq!(ran(&db, &all[1], (0, 60), true).await?, (2, 0));
    start(&db, c, 400).await?;
    admit(&db, c, 659).await?;
    assert_eq!(limit(&db).await?, (2, 0));
    admit(&db, c, 660).await?;
    assert_eq!(limit(&db).await?, (4, 0));
    Ok(())
}

#[tokio::test]
async fn a_slow_start_of_a_clock_ahead_does_not_hold_the_limit_down() -> TestResult {
    let db = TestDb::new().await?;
    let all = beside_one(&db).await?;
    let (a, b, c) = (&all[0], &all[1], &all[2]);
    let year = 31_536_000;
    ran(&db, a, (year, year + 60), true).await?;
    assert_eq!(ran(&db, b, (year, year + 60), true).await?, (2, 0));
    // The right time again: both the recovery and the next samples go on.
    start(&db, c, 0).await?;
    admit(&db, c, 0).await?;
    assert_eq!(limit(&db).await?, (4, 0));
    assert_eq!(ran(&db, a, (10, 70), true).await?, (4, 0));
    assert_eq!(ran(&db, b, (10, 70), true).await?, (2, 0));
    Ok(())
}

#[tokio::test]
async fn fast_starts_raise_a_limit_that_is_in_use() -> TestResult {
    let db = TestDb::new().await?;
    set_limits(&db, (1, 2, 3)).await?;
    let all = organization(&db, 1, 2).await?;
    let [a, b] = all[0].as_slice() else {
        return Err("two computes".into());
    };
    assert_eq!(ran(&db, a, (0, 5), false).await?, (2, 1));
    assert_eq!(ran(&db, a, (10, 15), false).await?, (3, 0));
    // One of three slots in use: nothing tries the limit.
    assert_eq!(ran(&db, a, (20, 25), false).await?, (3, 0));
    // Two of three: counted, and never over the largest.
    start(&db, b, 30).await?;
    assert!(matches!(
        admit(&db, b, 30).await?,
        Some((Standing::Admitted, _))
    ));
    for fast in [1, 2, 0] {
        assert_eq!(ran(&db, a, (30, 35), false).await?, (3, fast));
    }
    Ok(())
}

#[tokio::test]
async fn a_start_with_no_slot_gives_no_sample() -> TestResult {
    let db = TestDb::new().await?;
    set_limits(&db, (1, 1, 2)).await?;
    let all = organization(&db, 1, 1).await?;
    let key = &all[0][0];
    let mut tx = pass(&db.store, key).await?;
    start_queue::sample(&mut tx, key.compute_id, false, at(0)?, at(5)?).await?;
    tx.commit().await?;
    assert_eq!(limit(&db).await?, (1, 0));
    assert_eq!(ran(&db, key, (0, 5), false).await?, (2, 0));
    Ok(())
}

#[tokio::test]
async fn new_bounds_keep_a_limit_that_has_moved() -> TestResult {
    let db = TestDb::new().await?;
    // Still the initial value: it follows.
    set_limits(&db, (1, 6, 32)).await?;
    assert_eq!(limit(&db).await?.0, 6);
    let all = beside_one(&db).await?;
    ran(&db, &all[0], (0, 60), true).await?;
    assert_eq!(ran(&db, &all[1], (0, 60), true).await?.0, 3);
    // Moved: a restart with the same or another file keeps it, inside the bounds.
    set_limits(&db, (1, 6, 32)).await?;
    set_limits(&db, (1, 8, 32)).await?;
    assert_eq!(limit(&db).await?.0, 3);
    set_limits(&db, (4, 8, 32)).await?;
    assert_eq!(limit(&db).await?.0, 4);
    // An initial value outside the bounds, and a tenant's transaction.
    assert!(set_limits(&db, (4, 3, 32)).await.is_err());
    let mut tx = pass(&db.store, &all[0]).await?;
    let slots = StartSlots {
        min: 1,
        initial: 1,
        max: 1,
    };
    assert!(start_queue::set_limits(&mut tx, slots).await.is_err());
    Ok(())
}
