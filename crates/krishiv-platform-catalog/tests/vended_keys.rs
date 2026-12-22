// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The writer of `vended_keys` on a real Postgres: a cut's row, its hand-outs, groups of several
//! organizations, what a refused or late write answers, and that no other organization reads a row.

use std::error::Error;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_catalog::vended_keys::{KeyRecordError, KeyRecords};
use krishiv_platform_ext::storage::{
    AccessMode, Caller, KeyCut, KeyRecorder, KeyRequest, Prefix, RecordError,
};
use krishiv_platform_testkit::TestDb;
use sqlx::Connection;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error + Send + Sync>>;

const FOLDER: &str = "o/1/w/2/v/3/reports/";

/// A read key of `org` on [`FOLDER`], cut now, with nothing handed out from a cache.
fn cut(org: Uuid) -> Result<KeyCut, Box<dyn Error + Send + Sync>> {
    let at = Timestamp::now();
    Ok(KeyCut {
        request: KeyRequest {
            org_id: org.to_string(),
            workspace_id: Uuid::new_v4().to_string(),
            principal_id: "usr_reader".to_owned(),
            object_id: "vol_reports".to_owned(),
            prefix: Prefix::folder(FOLDER)?,
            mode: AccessMode::Read,
            caller: Caller::Client,
            member_id: Some("mem_1".to_owned()),
            support_id: "sup-cut".to_owned(),
        },
        key_id: Uuid::now_v7(),
        at,
        expires_at: at + SignedDuration::from_mins(15),
        handed_again_at: None,
    })
}

/// The same key handed out again `after` its cut, for a request of its own.
fn again(cut: &KeyCut, after: SignedDuration) -> KeyCut {
    let mut again = cut.clone();
    again.handed_again_at = Some(cut.at + after);
    again.request.support_id = "sup-again".to_owned();
    again
}

/// `(key_id, handouts, last hand-out in microseconds)` of the rows `org` reads, oldest first.
async fn rows(
    db: &TestDb,
    org: Uuid,
) -> Result<Vec<(Uuid, i64, Option<i64>)>, Box<dyn Error + Send + Sync>> {
    let mut tx = db.store.organization(org).await?;
    let rows = sqlx::query_as(
        "SELECT key_id, handouts, (extract(epoch FROM last_handed_at) * 1000000)::bigint FROM vended_keys \
         ORDER BY at, key_id",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(rows)
}

fn why(refused: Result<(), RecordError>) -> Option<KeyRecordError> {
    refused
        .err()
        .and_then(|e| e.downcast_ref::<KeyRecordError>().cloned())
}

#[tokio::test]
async fn a_cut_is_a_row_and_each_hand_out_counts_on_it() -> TestResult {
    let db = TestDb::new().await?;
    let records = KeyRecords::start(db.store.clone());
    let org = Uuid::new_v4();
    let key = cut(org)?;
    records.record(key.clone()).await?;
    assert_eq!(rows(&db, org).await?, [(key.key_id, 0, None)]);
    // The later hand-out is written first: the row keeps the later time.
    let late = again(&key, SignedDuration::from_secs(90));
    records.record(late.clone()).await?;
    records
        .record(again(&key, SignedDuration::from_secs(30)))
        .await?;
    let last = late.handed_again_at.map(Timestamp::as_microsecond);
    assert_eq!(rows(&db, org).await?, [(key.key_id, 2, last)]);

    let mut tx = db.store.organization(org).await?;
    let row: (String, String, String, String, Option<String>, String, bool) = sqlx::query_as(
        "SELECT principal_id, object_id, mode, prefix, compute_member, support_id, \
                expires_at - at = interval '15 minutes' FROM vended_keys",
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    assert_eq!(
        row,
        (
            "usr_reader".to_owned(),
            "vol_reports".to_owned(),
            "read".to_owned(),
            FOLDER.to_owned(),
            Some("mem_1".to_owned()),
            // The cut's, not a later hand-out's.
            "sup-cut".to_owned(),
            true
        )
    );
    Ok(())
}

#[tokio::test]
async fn records_at_one_time_are_all_written_each_in_its_own_organization() -> TestResult {
    let db = TestDb::new().await?;
    let records = KeyRecords::start(db.store.clone());
    let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
    let (key_a, key_b) = (cut(a)?, cut(b)?);
    records.record(key_a.clone()).await?;
    let mut waiting = tokio::task::JoinSet::new();
    // More than one group, and the cut of `b` among the hand-outs of `a`.
    for i in 0..1_200 {
        let records = records.clone();
        let one = if i == 600 {
            key_b.clone()
        } else {
            again(&key_a, SignedDuration::from_millis(i))
        };
        waiting.spawn(async move { records.record(one).await.map_err(|e| e.to_string()) });
    }
    while let Some(done) = waiting.join_next().await {
        done??;
    }
    let last = (key_a.at + SignedDuration::from_millis(1_199)).as_microsecond();
    assert_eq!(rows(&db, a).await?, [(key_a.key_id, 1_199, Some(last))]);
    assert_eq!(rows(&db, b).await?, [(key_b.key_id, 0, None)]);
    Ok(())
}

#[tokio::test]
async fn every_mode_has_its_name_in_the_table() -> TestResult {
    let db = TestDb::new().await?;
    let records = KeyRecords::start(db.store.clone());
    let org = Uuid::new_v4();
    for mode in AccessMode::ALL {
        let mut key = cut(org)?;
        key.request.mode = mode;
        records.record(key).await?;
    }
    assert_eq!(rows(&db, org).await?.len(), AccessMode::ALL.len());
    Ok(())
}

#[tokio::test]
async fn a_refused_write_fails_its_organizations_callers_and_the_writer_goes_on() -> TestResult {
    let db = TestDb::new().await?;
    let records = KeyRecords::start(db.store.clone());
    let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
    // No month of the table takes a key cut ten years ago.
    let mut old = cut(a)?;
    old.at -= SignedDuration::from_hours(24 * 3_650);
    let good = cut(b)?;
    let (refused, written) = tokio::join!(records.record(old), records.record(good.clone()));
    assert!(matches!(why(refused), Some(KeyRecordError::Refused(_))));
    written?;
    assert_eq!(rows(&db, a).await?, []);
    assert_eq!(rows(&db, b).await?, [(good.key_id, 0, None)]);

    let mut nobody = cut(a)?;
    nobody.request.org_id = "acme".to_owned();
    assert!(matches!(
        why(records.record(nobody).await),
        Some(KeyRecordError::Organization)
    ));
    records.record(cut(a)?).await?;
    Ok(())
}

#[tokio::test]
async fn a_write_that_waits_too_long_fails_and_leaves_no_row_behind() -> TestResult {
    let db = TestDb::new().await?;
    let records = KeyRecords::start(db.store.clone());
    let org = Uuid::new_v4();
    let mut admin = db.connect_admin().await?;
    let mut lock = admin.begin().await?;
    sqlx::query("LOCK TABLE vended_keys IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *lock)
        .await?;
    assert!(matches!(
        why(records.record(cut(org)?).await),
        Some(KeyRecordError::TimedOut)
    ));
    lock.rollback().await?;
    // The next one is written, once the writer has given up the first.
    let key = cut(org)?;
    records.record(key.clone()).await?;
    let ids: Vec<Uuid> = rows(&db, org).await?.into_iter().map(|r| r.0).collect();
    assert!(ids.contains(&key.key_id));
    Ok(())
}

#[tokio::test]
async fn a_hand_out_whose_row_is_gone_writes_the_whole_record_again() -> TestResult {
    let db = TestDb::new().await?;
    let records = KeyRecords::start(db.store.clone());
    let org = Uuid::new_v4();
    let key = cut(org)?;
    records.record(key.clone()).await?;
    // As after a restore of the database from before the cut.
    let mut admin = db.connect_admin().await?;
    sqlx::query("DELETE FROM vended_keys")
        .execute(&mut admin)
        .await?;
    admin.close().await?;
    let later = again(&key, SignedDuration::from_secs(30));
    records.record(later.clone()).await?;
    let last = later.handed_again_at.map(Timestamp::as_microsecond);
    assert_eq!(rows(&db, org).await?, [(key.key_id, 1, last)]);
    Ok(())
}

#[tokio::test]
async fn flushes_of_one_organization_over_the_same_keys_do_not_deadlock() -> TestResult {
    let db = TestDb::new().await?;
    let records = KeyRecords::start(db.store.clone());
    let org = Uuid::new_v4();
    let keys = (0..50).map(|_| cut(org)).collect::<Result<Vec<_>, _>>()?;
    for key in &keys {
        records.record(key.clone()).await?;
    }
    let mut waiting = tokio::task::JoinSet::new();
    // Each round asks in the other order than the one before, and the rounds overlap in groups of their own.
    for round in 0..40 {
        for n in 0..keys.len() {
            let n = if round % 2 == 0 {
                n
            } else {
                keys.len() - 1 - n
            };
            let (records, one) = (
                records.clone(),
                again(&keys[n], SignedDuration::from_secs(1)),
            );
            waiting.spawn(async move { records.record(one).await.map_err(|e| e.to_string()) });
        }
    }
    while let Some(done) = waiting.join_next().await {
        done??;
    }
    let kept = rows(&db, org).await?;
    assert_eq!(kept.len(), keys.len());
    assert!(
        kept.iter().all(|(_, handouts, _)| *handouts == 40),
        "{kept:?}"
    );
    Ok(())
}

#[tokio::test]
async fn callers_past_a_full_queue_fail_in_time_and_the_writer_goes_on() -> TestResult {
    let db = TestDb::new().await?;
    let records = KeyRecords::start(db.store.clone());
    let org = Uuid::new_v4();
    let mut admin = db.connect_admin().await?;
    let mut tx = admin.begin().await?;
    sqlx::query("LOCK TABLE vended_keys IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *tx)
        .await?;
    let started = std::time::Instant::now();
    let mut waiting = tokio::task::JoinSet::new();
    // More than the queue and the four transactions hold.
    for _ in 0..5_000 {
        let (records, one) = (records.clone(), cut(org)?);
        waiting.spawn(async move { why(records.record(one).await) });
    }
    while let Some(refused) = waiting.join_next().await {
        assert!(matches!(refused?, Some(KeyRecordError::TimedOut)));
    }
    assert!(started.elapsed() < Duration::from_secs(15));
    tx.rollback().await?;
    admin.close().await?;
    let key = cut(org)?;
    records.record(key.clone()).await?;
    assert!(
        rows(&db, org)
            .await?
            .iter()
            .any(|(id, _, _)| *id == key.key_id)
    );
    Ok(())
}

#[tokio::test]
async fn one_organizations_blocked_writes_hold_up_no_other() -> TestResult {
    let db = TestDb::new().await?;
    let records = KeyRecords::start(db.store.clone());
    let blocked = cut(Uuid::new_v4())?;
    records.record(blocked.clone()).await?;
    let mut admin = db.connect_admin().await?;
    let mut lock = admin.begin().await?;
    sqlx::query("SELECT 1 FROM vended_keys WHERE key_id = $1 FOR UPDATE")
        .bind(blocked.key_id)
        .execute(&mut *lock)
        .await?;
    // More groups of the blocked organization than the writer has transactions.
    let mut waiting = tokio::task::JoinSet::new();
    let ask = |waiting: &mut tokio::task::JoinSet<_>| {
        let records = records.clone();
        let key = again(&blocked, SignedDuration::from_secs(1));
        waiting.spawn(async move { why(records.record(key).await) });
    };
    for _ in 0..8 {
        ask(&mut waiting);
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let other = records.record(cut(Uuid::new_v4())?);
    tokio::time::timeout(Duration::from_secs(4), other).await??;
    // Past the most one organization has waiting, a caller is answered at once.
    for _ in 0..3 * krishiv_platform_catalog::vended_keys::FLUSH_ENTRIES {
        ask(&mut waiting);
    }
    let first = tokio::time::timeout(Duration::from_secs(4), waiting.join_next()).await?;
    assert!(
        matches!(first, Some(Ok(Some(KeyRecordError::TimedOut)))),
        "{first:?}"
    );
    waiting.join_all().await;
    lock.rollback().await?;
    records.record(blocked).await?;
    Ok(())
}
