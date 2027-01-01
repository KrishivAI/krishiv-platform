// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The sweep of the table loads' files, on a real Postgres, a folder store and a scratch folder.

use std::error::Error;
use std::path::PathBuf;
use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_catalog::volumes::load_sweep::{KEEP, LoadSweep, PERIOD};
use krishiv_platform_ext::storage::folder::FolderBackend;
use krishiv_platform_ext::storage::folder::scratch::ScratchFolders;
use krishiv_platform_store::clock::Clock as _;
use krishiv_platform_testkit::ManualClock;
use uuid::{NoContext, Uuid};

#[expect(
    dead_code,
    reason = "the setup is shared by the volume tests, which use more of it"
)]
mod common;

use common::{Folder, TestResult, Vol, volume};

/// An operation's id, made `ago` before the clock's now.
fn id(clock: &ManualClock, ago: SignedDuration) -> Result<Uuid, Box<dyn Error>> {
    let made = u64::try_from((clock.now() - ago).as_second())?;
    Ok(Uuid::new_v7(uuid::Timestamp::from_unix(NoContext, made, 0)))
}

impl Vol {
    fn loads(&self) -> String {
        format!("o/{}/w/{}/.load/", self.org, self.ws)
    }

    async fn operation(&self, id: Uuid, state: &str) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO operations (org_id, workspace_id, id, kind, state, target_type, target_id, created_by, \
                                     finished_at) \
             VALUES ($1, $2, $3, 'table.load', $4, 'workspace', $2, $5, \
                     CASE WHEN $4 = 'succeeded' THEN now() END)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(id)
        .bind(state)
        .bind(self.person)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// A statement of a job's load, which is no operation.
    async fn statement(&self, id: Uuid, state: &str) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "WITH c AS (INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, \
                                              profile, backend, spark_version, owner_principal, created_by) \
                        VALUES ($1, $2, $3, $3::text, $3::text, translate(substr(md5($3::text), 1, 26), '0189', 'ghij'), \
                                'shared', 'small', 'sql', 'local', '4.1', $5, $5) RETURNING id) \
             INSERT INTO console_statements (org_id, workspace_id, id, owner_principal, origin, compute_id, \
                                             session_id, operation_id, idempotency_key, request_hash, state, expires_at) \
             SELECT $1, $2, $3, $5, 'console', id, $3, $3, $3::text, decode(repeat('00', 32), 'hex'), $4, now() FROM c",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(id)
        .bind(state)
        .bind(self.person)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    fn sweep(
        &self,
        clock: &Arc<ManualClock>,
        store: &Folder,
        local: &Folder,
    ) -> LoadSweep<FolderBackend> {
        LoadSweep::new(
            self.db.store.clone(),
            Arc::clone(clock) as _,
            Arc::new(FolderBackend::new(&store.root)),
            ScratchFolders::new(&local.root),
            Uuid::new_v4(),
        )
    }
}

#[tokio::test]
async fn files_of_ended_loads_go_after_an_hour_and_nothing_else_does() -> TestResult {
    let vol = volume().await?;
    let clock = Arc::new(ManualClock::at(Timestamp::now()));
    // Over an object store the pins are apart from the scratch folders; over a folder store both are in one folder.
    for together in [false, true] {
        let store = Folder::new();
        let apart = Folder::new();
        let local = if together { &store } else { &apart };
        let old = KEEP + SignedDuration::from_mins(5);
        let [ended, rowless, pending, running, stated] = [
            id(&clock, old)?,
            id(&clock, old)?,
            id(&clock, old)?,
            id(&clock, old)?,
            id(&clock, old)?,
        ];
        let young = id(&clock, KEEP - SignedDuration::from_mins(5))?;
        vol.operation(ended, "succeeded").await?;
        vol.operation(pending, "pending").await?;
        vol.operation(running, "running").await?;
        vol.statement(stated, "running").await?;
        let above = vol.loads();
        let all = [ended, rowless, pending, running, stated, young];
        for id in all {
            store.put(&format!("{above}{id}.pin"), b"pin")?;
            local.put(&format!("{above}{id}/file"), b"file")?;
        }
        // Not a load's: an id of another kind, and another name.
        let foreign = [format!("{}.pin", Uuid::new_v4()), "notes".to_owned()];
        for name in &foreign {
            store.put(&format!("{above}{name}"), b"x")?;
        }

        let sweep = vol.sweep(&clock, &store, local);
        sweep.start().await?;
        let pass = sweep.pass().await?;
        assert!(
            !pass.standby && !pass.lost && pass.unswept.is_empty(),
            "{pass:?}"
        );
        assert_eq!(pass.removed, 4, "together: {together}");
        assert!(pass.foreign >= 2, "{pass:?}");
        let left = |id: &Uuid| -> [bool; 2] {
            let there = |root: &PathBuf, name: String| root.join(format!("{above}{name}")).exists();
            [
                there(&store.root, format!("{id}.pin")),
                there(&local.root, id.to_string()),
            ]
        };
        for id in all {
            let stays = ![ended, rowless].contains(&id);
            assert_eq!(left(&id), [stays, stays], "together: {together}, {id}");
        }
        for name in &foreign {
            assert!(store.root.join(format!("{above}{name}")).exists());
        }

        // Not due again before the period is over; then the young one is old.
        assert!(sweep.pass().await?.standby);
        clock.advance(PERIOD);
        let pass = sweep.pass().await?;
        assert_eq!((pass.standby, pass.removed), (false, 2), "{pass:?}");
        clock.advance(PERIOD);
    }
    Ok(())
}

#[tokio::test]
async fn a_folder_that_cannot_be_removed_is_told_and_the_others_go() -> TestResult {
    let vol = volume().await?;
    let (store, local) = (Folder::new(), Folder::new());
    let clock = Arc::new(ManualClock::at(Timestamp::now()));
    let sweep = vol.sweep(&clock, &store, &local);
    sweep.start().await?;
    // Nothing there yet.
    let pass = sweep.pass().await?;
    assert!(pass.removed == 0 && pass.unswept.is_empty(), "{pass:?}");
    clock.advance(PERIOD);

    let old = KEEP + SignedDuration::from_mins(5);
    let [stuck, other] = [id(&clock, old)?, id(&clock, old)?];
    let above = vol.loads();
    // A folder in the scratch folder: no load makes one.
    local.put(&format!("{above}{stuck}/deeper/file"), b"x")?;
    local.put(&format!("{above}{other}/file"), b"x")?;
    let pass = sweep.pass().await?;
    assert_eq!(pass.removed, 1, "{pass:?}");
    let [left] = pass.unswept.as_slice() else {
        return Err(format!("{pass:?}").into());
    };
    assert_eq!(
        (left.org_id, left.workspace_id, left.failed),
        (vol.org, vol.ws, 1)
    );
    assert!(!local.root.join(format!("{above}{other}")).exists());
    assert!(format!("{sweep:?}").starts_with("LoadSweep"));
    Ok(())
}
