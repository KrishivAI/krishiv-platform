// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The loop that clears the volumes' `.staging/` folders on a real Postgres and a folder store:
//! which volumes it asks, once a period, a volume it cannot sweep, and the indexes its question uses. What one
//! volume's sweep keeps and removes is `volume_uploads.rs`.

use std::sync::Arc;

use jiff::Timestamp;
use krishiv_platform_catalog::volumes::staging;
use krishiv_platform_catalog::volumes::staging_sweep::{PERIOD, StagingSweep};
use krishiv_platform_ext::storage::folder::FolderBackend;
use krishiv_platform_testkit::ManualClock;
use uuid::Uuid;

#[expect(
    dead_code,
    reason = "the loop has a backend of its own (`Folder::backend`)"
)]
mod common;

use common::{Folder, TestResult, Vol, volume};

impl Vol {
    /// Adds a volume of `kind` at `location` beside the first one.
    async fn add(&self, name: &str, kind: &str, location: &str) -> Result<Uuid, sqlx::Error> {
        let id = Uuid::new_v4();
        let mut tx = self
            .db
            .store
            .workspace(self.org, self.ws)
            .await
            .map_err(|e| sqlx::Error::Protocol(e.to_string()))?;
        sqlx::query(
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                                  created_by) \
             SELECT org_id, workspace_id, $1, schema_id, kind, ns_class, $2, $2, owner_id, created_by \
             FROM objects WHERE id = $3",
        )
        .bind(id)
        .bind(name)
        .bind(self.volume)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO volumes (org_id, workspace_id, object_id, kind, location, versions, created_by) \
             VALUES ($1, $2, $3, $4, $5, false, $6)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(id)
        .bind(kind)
        .bind(location)
        .bind(self.person)
        .execute(&mut *tx)
        .await?;
        tx.commit()
            .await
            .map_err(|e| sqlx::Error::Protocol(e.to_string()))?;
        Ok(id)
    }

    async fn on(&self, sql: &'static str, id: Uuid) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(sql).bind(id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }
}

/// An object no handle needs in the staging folder of the volume at `location`.
fn leftover(folder: &Folder, location: &str) -> Result<String, Box<dyn std::error::Error>> {
    let key = format!("{location}.staging/{}", Uuid::now_v7());
    folder.put(&key, b"left")?;
    Ok(key)
}

#[tokio::test]
async fn the_loop_clears_every_live_volume_once_a_period() -> TestResult {
    let (vol, folder) = (volume().await?, Folder::new());
    vol.add("second", "managed", "w/v/2/").await?;
    vol.add("elsewhere", "external", "w/v/3/").await?;
    let dropped = vol.add("dropped", "managed", "w/v/4/").await?;
    vol.on(
        "UPDATE objects SET deleted_at = now(), purge_after = now() + interval '7 days' WHERE id = $1",
        dropped,
    )
    .await?;
    let keys = ["w/v/1/", "w/v/2/", "w/v/3/", "w/v/4/"]
        .map(|location| leftover(&folder, location))
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
    let there = || keys.iter().map(|key| folder.root.join(key).exists());

    let clock = Arc::new(ManualClock::at(Timestamp::now()));
    let backend = Arc::new(FolderBackend::new(&folder.root));
    let sweep = StagingSweep::new(vol.db.store.clone(), clock.clone(), backend, Uuid::new_v4());
    sweep.start().await?;
    let pass = sweep.pass().await?;
    assert_eq!((pass.standby, pass.lost, pass.removed), (false, false, 2));
    assert!(pass.unswept.is_empty(), "{pass:?}");
    assert!(there().eq([false, false, true, true]));

    // Nothing more until the period has passed.
    let next = leftover(&folder, "w/v/1/")?;
    assert!(sweep.pass().await?.standby);
    assert!(folder.root.join(&next).exists());
    clock.advance(PERIOD);
    assert_eq!(sweep.pass().await?.removed, 1);
    assert!(!folder.root.join(&next).exists());
    assert!(format!("{sweep:?}").starts_with("StagingSweep"));
    Ok(())
}

#[tokio::test]
async fn a_volume_that_cannot_be_swept_does_not_stop_the_others() -> TestResult {
    let (vol, folder) = (volume().await?, Folder::new());
    let broken = [
        vol.add("broken1", "managed", "../1/").await?,
        vol.add("broken2", "managed", "../2/").await?,
    ];
    let key = leftover(&folder, "w/v/1/")?;
    let clock = Arc::new(ManualClock::at(Timestamp::now()));
    let backend = Arc::new(FolderBackend::new(&folder.root));
    let sweep = StagingSweep::new(vol.db.store.clone(), clock, backend, Uuid::new_v4());
    sweep.start().await?;
    let pass = sweep.pass().await?;
    assert_eq!((pass.lost, pass.removed), (false, 1));
    assert!(!folder.root.join(key).exists());
    assert_eq!(pass.unswept.len(), 2, "{pass:?}");
    for left in &pass.unswept {
        assert_eq!((left.org_id, left.workspace_id), (vol.org, vol.ws));
        assert!(broken.contains(&left.volume_id));
        assert!(left.failed == 0 && left.error.is_some(), "{left:?}");
    }
    Ok(())
}

#[tokio::test]
async fn the_sweep_s_question_is_served_by_its_indexes() -> TestResult {
    let vol = volume().await?;
    // Enough rows, counted, that reading a workspace's rows costs more than asking for one.
    let mut admin = vol.db.connect_admin().await?;
    sqlx::query(
        "WITH f AS (INSERT INTO volume_files (org_id, workspace_id, id, volume_id, path, version_token, version_seq, \
                                              head_object, size) \
                    SELECT $1, $2, gen_random_uuid(), $3, 'f' || n, gen_random_uuid(), 1, 'w/v/1/f' || n, 1 \
                    FROM generate_series(1, 3000) n RETURNING id) \
         INSERT INTO file_versions (org_id, workspace_id, id, file_id, version_seq, kind, handle_id, kept, state, \
                                    store_key) \
         SELECT $1, $2, gen_random_uuid(), id, 1, 'save', gen_random_uuid(), true, 'pending', 'k' FROM f",
    )
    .bind(vol.org)
    .bind(vol.ws)
    .bind(vol.volume)
    .execute(&mut admin)
    .await?;
    sqlx::query("ANALYZE volume_files, file_versions")
        .execute(&mut admin)
        .await?;
    let mut tx = vol.db.store.workspace(vol.org, vol.ws).await?;
    // The row-level policies stay in the plan: an index the planner may not use under them shows here.
    let explain = format!("EXPLAIN {}", staging::REMOVABLE);
    let id = Uuid::now_v7();
    let plan: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(explain))
        .bind(vec![id])
        .bind(86_400_i64)
        .bind(vec![format!("w/v/1/.staging/{id}")])
        .fetch_all(&mut *tx)
        .await?;
    let plan = plan.join("\n");
    for index in [
        "file_versions_pending_handle_idx",
        "volume_files_head_object_idx",
    ] {
        assert!(plan.contains(index), "{index} is not used:\n{plan}");
    }
    Ok(())
}

#[tokio::test]
async fn no_file_goes_while_the_install_is_held() -> TestResult {
    let (vol, folder) = (volume().await?, Folder::new());
    let key = leftover(&folder, "w/v/1/")?;
    let clock = Arc::new(ManualClock::at(Timestamp::now()));
    let backend = Arc::new(FolderBackend::new(&folder.root));
    let sweep = StagingSweep::new(vol.db.store.clone(), clock.clone(), backend, Uuid::new_v4());
    sweep.start().await?;
    vol.db.hold(Timestamp::now()).await?;
    assert!(sweep.pass().await?.standby);
    assert!(folder.root.join(&key).exists());
    vol.db.release(Timestamp::now()).await?;
    assert_eq!(sweep.pass().await?.removed, 1);
    assert!(!folder.root.join(&key).exists());
    Ok(())
}
