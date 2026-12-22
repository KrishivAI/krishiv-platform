// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The members' collectors over a real root and the migrated schema (Postgres).

use std::error::Error;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use krishiv_platform_computes::backend::MemberId;
use krishiv_platform_computes::local::events::DrainEvents;
use krishiv_platform_records::serve::IngestService;
use krishiv_platform_testkit::TestDb;
use uuid::Uuid;

use super::EventCollectors;

type TestResult = Result<(), Box<dyn Error>>;

struct World {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    compute: Uuid,
    member: Uuid,
    root: tempfile::TempDir,
}

/// One compute with one running member.
async fn world() -> Result<World, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let (org, ws, compute, member) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', 'o')")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'w', 'w', 'o', 'local')",
    )
    .bind(org)
    .bind(ws)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut tx = db.store.workspace(org, ws).await?;
    sqlx::query(
        "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
         backend, spark_version, owner_principal, created_by) \
         VALUES ($1, $2, $3, 'etl', 'etl', 'abcdefghijklmnopqrstuvwxyz', 'shared', 'small', 'sql', 'local', '4.1', \
         $4, $4)",
    )
    .bind(org)
    .bind(ws)
    .bind(compute)
    .bind(Uuid::new_v4())
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, state, start_cause, accepts_new, \
                                      address) \
         VALUES ($1, $2, $3, $4, 'small', 'running', 'start', true, '127.0.0.1:15003')",
    )
    .bind(org)
    .bind(ws)
    .bind(member)
    .bind(compute)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(World {
        db,
        org,
        ws,
        compute,
        member,
        root: tempfile::tempdir()?,
    })
}

impl World {
    fn collectors(&self) -> EventCollectors {
        let service = IngestService::new(self.db.store.clone(), Arc::default());
        EventCollectors::new(self.db.store.clone(), service, self.root.path().to_owned())
    }

    /// Writes one `submitted` record of `compute` as the member's engine does, and returns the member's directory.
    fn write(&self, compute: &str) -> Result<PathBuf, Box<dyn Error>> {
        let dir = self.root.path().join(self.member.to_string());
        fs::create_dir_all(dir.join("events"))?;
        let ms = Timestamp::now().as_millisecond();
        let line = format!(
            r#"{{"schema":"krishiv.event.v1","minor":1,"seq":1,"emitted_at_ms":{ms},"query":{{"query_id":"q1","session_id":"s1","principal":"p@x","delegated_by":null,"compute_id":"{compute}","trace_id":"t1","tags":{{}},"stage_id":null,"task_id":null,"attempt":null,"worker_id":null}},"kind":"submitted","statement_class":"query","text":"SELECT 1"}}"#
        );
        fs::write(dir.join("events").join("ev.000001.jsonl"), line + "\n")?;
        Ok(dir)
    }

    async fn live(&self) -> Result<Option<String>, Box<dyn Error>> {
        let mut admin = self.db.connect_admin().await?;
        Ok(sqlx::query_scalar(
            "SELECT member_id FROM query_live WHERE org_id = $1 AND workspace_id = $2 AND query_id = 'q1'",
        )
        .bind(self.org)
        .bind(self.ws)
        .fetch_optional(&mut admin)
        .await?)
    }
}

/// A delete waits for the member's records: they are posted under the member of the directory's name.
#[tokio::test]
async fn a_drain_posts_what_the_member_wrote() -> TestResult {
    let w = world().await?;
    let dir = w.write(&w.compute.to_string())?;
    let collectors = w.collectors();
    collectors.drain(MemberId(w.member), &dir).await?;
    assert_eq!(w.live().await?, Some(w.member.to_string()));
    // Asked again, nothing is left to wait for.
    collectors.drain(MemberId(w.member), &dir).await?;
    Ok(())
}

/// A running collector posts without a delete, and a directory with no member row posts nothing.
#[tokio::test]
async fn a_scan_collects_the_members_of_the_root() -> TestResult {
    let w = world().await?;
    w.write(&w.compute.to_string())?;
    let stray = w.root.path().join(Uuid::new_v4().to_string());
    fs::create_dir_all(stray.join("events"))?;
    let collectors = w.collectors();
    tokio::select! {
        () = collectors.watch() => {}
        posted = async {
            while w.live().await?.is_none() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Ok::<_, Box<dyn Error>>(())
        } => posted?,
        () = tokio::time::sleep(Duration::from_secs(30)) => return Err("nothing was posted".into()),
    }
    Ok(())
}

/// A batch refused for good does not hold the delete back, and nothing of it is written.
#[tokio::test]
async fn a_refused_batch_does_not_hold_a_delete() -> TestResult {
    let w = world().await?;
    let dir = w.write(&Uuid::new_v4().to_string())?;
    w.collectors().drain(MemberId(w.member), &dir).await?;
    assert_eq!(w.live().await?, None);
    Ok(())
}

/// A buffer file that does not open cannot get better by asking again: the delete goes on.
#[tokio::test]
async fn a_bad_buffer_file_does_not_hold_a_delete() -> TestResult {
    let w = world().await?;
    let dir = w.write(&w.compute.to_string())?;
    fs::write(dir.join("events.buffer.head"), "not a position\n")?;
    w.collectors().drain(MemberId(w.member), &dir).await?;
    assert_eq!(w.live().await?, None);
    Ok(())
}

/// A collector that ended on a file error is started again, here by the delete.
#[tokio::test]
async fn a_collector_ended_on_a_file_error_is_started_again() -> TestResult {
    let w = world().await?;
    let dir = w.root.path().join(w.member.to_string());
    let file = dir.join("events").join("ev.000001.jsonl");
    fs::create_dir_all(&file)?;
    let collectors = w.collectors();
    collectors.scan().await;
    loop {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let mut state = collectors.state.lock().await;
        state.reap().await;
        if state.failed.contains_key(&MemberId(w.member)) {
            break;
        }
    }
    fs::remove_dir(&file)?;
    w.write(&w.compute.to_string())?;
    collectors.drain(MemberId(w.member), &dir).await?;
    assert_eq!(w.live().await?, Some(w.member.to_string()));
    Ok(())
}
