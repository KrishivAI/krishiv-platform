// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The sync state of a Git volume: one sync at a time, and what the last one did.

#[expect(dead_code, reason = "these tests need no object store (`Folder`)")]
mod common;

use krishiv_platform_catalog::volumes::git_sync::{claim, failed, state, succeeded};

use crate::common::{TestResult, volume};

#[tokio::test]
async fn one_sync_holds_a_volume_and_records_its_result() -> TestResult {
    let v = volume().await?;
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    sqlx::query("UPDATE volumes SET kind = 'git', git = '{}' WHERE object_id = $1")
        .bind(v.volume)
        .execute(&mut *tx)
        .await?;
    assert_eq!(claim(&mut tx, v.volume).await?, None, "no sync state yet");
    sqlx::query(
        "INSERT INTO volume_git_syncs (org_id, workspace_id, volume_id, sync_as, created_by) \
         VALUES ($1, $2, $3, $4, $4)",
    )
    .bind(v.org)
    .bind(v.ws)
    .bind(v.volume)
    .bind(v.person)
    .execute(&mut *tx)
    .await?;

    let first = claim(&mut tx, v.volume).await?.ok_or("not claimed")?;
    assert_eq!(first.sync_as, v.person);
    assert_eq!(claim(&mut tx, v.volume).await?, None, "one at a time");
    assert!(failed(&mut tx, v.volume, first.holder, "KRISHIV_GIT_AUTH").await?);
    let after = state(&mut tx, v.volume).await?.ok_or("no state")?;
    assert_eq!((after.running, after.failures), (false, 1));
    assert_eq!(after.last_error_code.as_deref(), Some("KRISHIV_GIT_AUTH"));

    let second = claim(&mut tx, v.volume).await?.ok_or("not claimed")?;
    assert!(
        !succeeded(&mut tx, v.volume, first.holder, "aaa").await?,
        "a sync that lost the volume records nothing"
    );
    assert!(succeeded(&mut tx, v.volume, second.holder, "bbb").await?);
    let after = state(&mut tx, v.volume).await?.ok_or("no state")?;
    assert_eq!((after.failures, after.last_error_code), (0, None));
    assert_eq!(after.last_commit.as_deref(), Some("bbb"));
    Ok(())
}
