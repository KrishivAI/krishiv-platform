// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The session lock: one holder at a time, free when its holder ends, and known to be lost when its connection is.

use std::error::Error;
use std::time::Duration;

use krishiv_platform_store::SessionLock;
use krishiv_platform_testkit::TestDb;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// Takes the lock once the server has ended the session that held it, which it does a moment after the client left.
async fn taken_soon(db: &TestDb, id: Uuid) -> Result<SessionLock, Box<dyn Error>> {
    for _ in 0..100 {
        if let Some(lock) = db.store.session_lock("deploy", id).await? {
            return Ok(lock);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err("the lock stayed held after its holder ended".into())
}

#[tokio::test]
async fn one_holder_at_a_time() -> TestResult {
    let db = TestDb::new().await?;
    let id = Uuid::now_v7();
    let mut held = taken_soon(&db, id).await?;
    held.check().await?;
    assert!(db.store.session_lock("deploy", id).await?.is_none());

    // Another object, and other work on the same object, are other locks.
    let other = db.store.session_lock("deploy", Uuid::now_v7()).await?;
    assert!(other.is_some());
    let work = db.store.session_lock("run", id).await?;
    assert!(work.is_some());

    held.release().await;
    let again = taken_soon(&db, id).await?;
    drop(again);
    taken_soon(&db, id).await?.release().await;
    Ok(())
}

#[tokio::test]
async fn a_lost_connection_is_a_lost_lock() -> TestResult {
    let db = TestDb::new().await?;
    let id = Uuid::now_v7();
    let mut held = taken_soon(&db, id).await?;
    held.check().await?;

    let mut admin = db.connect_admin().await?;
    let ended: i64 = sqlx::query_scalar(
        "SELECT count(pg_terminate_backend(pid)) FROM pg_locks \
         WHERE locktype = 'advisory' AND granted AND objsubid = 1 \
         AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
    )
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(ended, 1);

    assert!(held.check().await.is_err());
    // Another may hold it now, which is why the first one has to ask.
    taken_soon(&db, id).await?.release().await;
    assert!(held.check().await.is_err());
    Ok(())
}
