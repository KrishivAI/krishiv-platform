// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The logs in a folder store, with the hidden volume in a real Postgres.

use std::collections::BTreeMap;
use std::error::Error;

use jiff::Timestamp;
use krishiv_platform_catalog::iceberg::store::{self, SchemaRow, Writer};
use krishiv_platform_catalog::volumes::create::create_workspace_volumes;
use krishiv_platform_jobs::scheduler::AttemptKey;
use krishiv_platform_sandbox_backend::{OutputLine, OutputPlace};
use krishiv_platform_store::queue::housekeeping::{Step, Work};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{JobId, OrgId, RunId, SandboxId, WorkspaceId};
use uuid::Uuid;

use super::retention::LogRetention;
use super::*;

type TestResult = Result<(), Box<dyn Error>>;

async fn workspace(db: &TestDb) -> Result<Writer, Box<dyn Error>> {
    let writer = Writer {
        org_id: Uuid::new_v4(),
        workspace_id: Uuid::new_v4(),
        principal: Uuid::new_v4(),
    };
    let label = writer.workspace_id.to_string();
    let mut tx = db.store.organization(writer.org_id).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', $1::text)")
        .bind(writer.org_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(&label)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region, state) \
         VALUES ($1, $2, 'Acme', 'acme', $3, 'local', 'active')",
    )
    .bind(writer.org_id)
    .bind(writer.workspace_id)
    .bind(&label)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(writer)
}

/// Makes the workspace's hidden volumes, as its creation will; answers the folder of `__system_logs`.
async fn hidden_volumes(db: &TestDb, writer: Writer) -> Result<String, Box<dyn Error>> {
    let mut tx = db
        .store
        .workspace(writer.org_id, writer.workspace_id)
        .await?;
    let acme = store::create_managed_catalog(&mut tx, writer, "acme").await?;
    let raw = store::create_schema(&mut tx, writer, &acme, "raw", BTreeMap::new()).await?;
    let catalog_id: Uuid = sqlx::query_scalar(
        "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, role, owner_id, created_by) \
         VALUES ($1, $2, gen_random_uuid(), 'system', 'system', 'system', 'system', $3, $3) RETURNING id",
    )
    .bind(writer.org_id)
    .bind(writer.workspace_id)
    .bind(writer.principal)
    .fetch_one(&mut *tx)
    .await?;
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
         VALUES ($1, $2, gen_random_uuid(), $3, $4, $4, $5, $5) RETURNING id",
    )
    .bind(writer.org_id)
    .bind(writer.workspace_id)
    .bind(catalog_id)
    .bind(WORKSPACE_SCHEMA)
    .bind(writer.principal)
    .fetch_one(&mut *tx)
    .await?;
    let hidden = SchemaRow {
        id,
        catalog_id,
        name: WORKSPACE_SCHEMA.to_owned(),
        name_key: WORKSPACE_SCHEMA.to_owned(),
        ..raw
    };
    let made = create_workspace_volumes(&mut tx, writer, &hidden).await?;
    tx.commit().await?;
    Ok(made
        .into_iter()
        .find(|volume| volume.name == SYSTEM_LOGS)
        .ok_or("no volume for the logs")?
        .location)
}

fn key(writer: Writer, attempt: u32) -> LogKey {
    LogKey {
        holder: Holder {
            org_id: writer.org_id,
            workspace_id: writer.workspace_id,
        },
        attempt: AttemptKey {
            run_id: Uuid::new_v4(),
            task_key: "load".to_owned(),
            repair_pass: 0,
            attempt,
        },
    }
}

#[tokio::test]
async fn a_log_lies_in_the_workspaces_own_volume_and_no_chunk_is_written_twice() -> TestResult {
    let db = TestDb::new().await?;
    let root = tempfile::tempdir()?;
    let logs = VolumeLogs {
        store: db.store.clone(),
        files: Files::Folder(FolderBackend::new(root.path())),
        folders: Mutex::default(),
        told: AtomicBool::new(false),
    };
    let (one, two) = (workspace(&db).await?, workspace(&db).await?);
    let first = key(one, 1);

    // Before its volumes are made a workspace reads as empty and refuses a write; the miss is not remembered.
    assert!(logs.chunks(&first).await?.is_empty());
    assert!(logs.write(&first, 0, b"a\n".to_vec()).await.is_err());
    let folder = hidden_volumes(&db, one).await?;

    assert_eq!(
        logs.write(&first, 0, b"a\n".to_vec()).await?,
        Wrote::Written
    );
    assert_eq!(
        logs.write(&first, 2, b"bcd\n".to_vec()).await?,
        Wrote::Written
    );
    assert_eq!(
        logs.write(&first, 0, b"other\n".to_vec()).await?,
        Wrote::Exists
    );
    assert_eq!(
        logs.chunks(&first).await?,
        [Chunk { start: 0, size: 2 }, Chunk { start: 2, size: 4 }]
    );
    assert_eq!(logs.read(&first, 0).await?, b"a\n");
    let stored = root.path().join(format!(
        "{folder}jobs/{}/load/0-1/00000000000000000002",
        first.attempt.run_id
    ));
    assert_eq!(std::fs::read(stored)?, b"bcd\n");
    // The output lies beside the chunks, is written once and is no chunk.
    assert_eq!(logs.read_output(&first).await?, None);
    assert_eq!(
        logs.write_output(&first, b"{}".to_vec()).await?,
        Wrote::Written
    );
    assert_eq!(
        logs.write_output(&first, b"[]".to_vec()).await?,
        Wrote::Exists
    );
    assert_eq!(logs.read_output(&first).await?, Some(b"{}".to_vec()));
    assert_eq!(logs.chunks(&first).await?.len(), 2);

    // Another attempt of the run has a log of its own.
    let mut second = first.clone();
    second.attempt.attempt = 2;
    assert!(logs.chunks(&second).await?.is_empty());

    // The same run asked for as another workspace's is not found, before and after that workspace has volumes.
    let foreign = LogKey {
        holder: key(two, 1).holder,
        attempt: first.attempt.clone(),
    };
    assert!(logs.chunks(&foreign).await?.is_empty());
    hidden_volumes(&db, two).await?;
    assert!(logs.chunks(&foreign).await?.is_empty());
    assert!(logs.read(&foreign, 0).await.is_err());
    Ok(())
}

/// What a sandbox left goes beside the log of the attempt that asked for the sandbox, once.
#[tokio::test]
async fn a_result_lies_beside_the_log_of_its_attempt_and_is_written_once() -> TestResult {
    let db = TestDb::new().await?;
    let root = tempfile::tempdir()?;
    let logs = VolumeLogs {
        store: db.store.clone(),
        files: Files::Folder(FolderBackend::new(root.path())),
        folders: Mutex::default(),
        told: AtomicBool::new(false),
    };
    let writer = workspace(&db).await?;
    let log = ended_run(&db, writer, 0).await?;
    let (sandbox, by) = asked(&log);
    let name = "run_results.json".parse()?;
    let keep = |content: &[u8]| logs.keep(sandbox, &by, &name, content.to_vec());

    assert!(keep(b"early").await.is_err(), "no volumes yet");
    let folder = hidden_volumes(&db, writer).await?;
    keep(b"first").await?;
    keep(b"second").await?;
    let stored = root.path().join(format!(
        "{folder}jobs/{}/load/0-1/result-run_results.json",
        log.attempt.run_id
    ));
    assert_eq!(tokio::fs::read(stored).await?, b"first");
    assert!(logs.chunks(&log).await?.is_empty(), "it is no chunk");

    // What the sandbox printed is the log itself.
    let start = logs.output_end(sandbox, &by).await?;
    assert_eq!(start, KeptOutput::default());
    let piece = OutputPiece {
        lost: false,
        lines: vec![OutputLine {
            at: None,
            text: b"hello".to_vec(),
        }],
        next: OutputPlace("6".to_owned()),
    };
    let kept = logs.append_output(sandbox, &by, &start, &piece).await?;
    assert_eq!(
        kept.as_ref().and_then(|k| k.place.as_ref()),
        Some(&piece.next)
    );
    assert_eq!(
        logs.append_output(sandbox, &by, &start, &piece).await?,
        None
    );
    assert_eq!(Some(logs.output_end(sandbox, &by).await?), kept);
    let line: serde_json::Value = serde_json::from_slice(&logs.read(&log, 0).await?)?;
    assert_eq!(line["message"], "hello");
    let other = RequestedBy::Notebook(Uuid::nil());
    assert!(logs.output_end(sandbox, &other).await.is_err());
    Ok(())
}

/// A file in the store is a result only once the attempt's own sandbox is recorded to have left it.
#[tokio::test]
async fn a_result_is_read_only_when_its_sandbox_is_recorded_to_have_left_it() -> TestResult {
    let db = TestDb::new().await?;
    let root = tempfile::tempdir()?;
    let logs = VolumeLogs {
        store: db.store.clone(),
        files: Files::Folder(FolderBackend::new(root.path())),
        folders: Mutex::default(),
        told: AtomicBool::new(false),
    };
    let writer = workspace(&db).await?;
    hidden_volumes(&db, writer).await?;
    let log = ended_run(&db, writer, 0).await?;
    let (sandbox, by) = asked(&log);
    let name: FileName = "run_results.json".parse()?;
    logs.keep(sandbox, &by, &name, b"{}".to_vec()).await?;
    let read = || logs.read_result(&log, &name, 100);
    assert_eq!(read().await?, None, "no attempt names a sandbox");

    let mut conn = db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO task_attempts (org_id, workspace_id, run_id, task_key, repair_pass, attempt, state, \
                                    task_kind, job_version_id, executor_ref) \
         VALUES ($1, $2, $3, 'load', 0, 1, 'succeeded', 'dbt', gen_random_uuid(), $4)",
    )
    .bind(writer.org_id)
    .bind(writer.workspace_id)
    .bind(log.attempt.run_id)
    .bind(sandbox.id.to_string())
    .execute(&mut conn)
    .await?;
    for id in [sandbox.id.as_uuid(), Uuid::now_v7()] {
        sqlx::query(
            "INSERT INTO sandboxes (org_id, workspace_id, id, profile, owner_principal_id, requested_by, \
                                    cpu_millis, memory_bytes, disk_bytes, network_policy, lease_until, hard_limit_at) \
             VALUES ($1, $2, $3, 'task', $4, '{}', 1, 1, 1, '{}', now(), now())",
        )
        .bind(writer.org_id)
        .bind(writer.workspace_id)
        .bind(id)
        .bind(writer.principal)
        .execute(&mut conn)
        .await?;
    }
    let mut record = async |own: bool, kept: &str| {
        sqlx::query("UPDATE sandboxes SET results_kept = ARRAY[$3] WHERE (id = $1) = $2")
            .bind(sandbox.id.as_uuid())
            .bind(own)
            .bind(kept)
            .execute(&mut conn)
            .await
    };
    assert_eq!(read().await?, None, "its sandbox left nothing");
    record(false, name.as_str()).await?;
    assert_eq!(read().await?, None, "another sandbox did");
    record(true, "other.json").await?;
    assert_eq!(read().await?, None, "its sandbox left another file");
    record(true, name.as_str()).await?;
    assert_eq!(read().await?, Some(b"{}".to_vec()));
    Ok(())
}

/// The sandbox of the attempt of `log`, and what asked for it.
fn asked(log: &LogKey) -> (SandboxKey, RequestedBy) {
    let sandbox = SandboxKey {
        org: OrgId::from_uuid(log.holder.org_id),
        workspace: WorkspaceId::from_uuid(log.holder.workspace_id),
        id: SandboxId::from_uuid(Uuid::now_v7()),
    };
    let by = RequestedBy::Run {
        job: JobId::from_uuid(Uuid::nil()),
        run: RunId::from_uuid(log.attempt.run_id),
        task: log.attempt.task_key.clone(),
        repair_pass: log.attempt.repair_pass,
        attempt: log.attempt.attempt,
    };
    (sandbox, by)
}

/// A manager that was cut short tries again whenever it is back, which can be after the run's logs were deleted.
#[tokio::test]
async fn a_result_that_comes_after_its_runs_logs_were_deleted_is_not_kept() -> TestResult {
    let db = TestDb::new().await?;
    let root = tempfile::tempdir()?;
    let files = Files::Folder(FolderBackend::new(root.path()));
    let logs = VolumeLogs {
        store: db.store.clone(),
        files: files.clone(),
        folders: Mutex::default(),
        told: AtomicBool::new(false),
    };
    let writer = workspace(&db).await?;
    let folder = hidden_volumes(&db, writer).await?;
    let old = ended_run(&db, writer, 40).await?;
    let (sandbox, by) = asked(&old);
    let name = "run_results.json".parse()?;
    let stored = root.path().join(format!(
        "{folder}jobs/{}/load/0-1/result-run_results.json",
        old.attempt.run_id
    ));
    let work = LogRetention::over(&db.store, files, 30);

    let mut tx = db.store.cross_organization().await?;
    let read_before = work.due(&mut tx, Timestamp::now(), None).await?;
    tx.commit().await?;
    assert_eq!(read_before.len(), 1);
    logs.keep(sandbox, &by, &name, b"{}".to_vec()).await?;
    // The write may land after its caller gave up on it, so the deletion waits an hour from its beginning.
    removal(&db, &work).await?;
    for run in &read_before {
        work.remove(run).await?;
    }
    assert!(!marked(&db, &old).await?);
    assert!(stored.exists());
    let mut conn = db.connect_admin().await?;
    sqlx::query(
        "UPDATE runs SET logs_late_at = logs_late_at - interval '61 minutes' WHERE id = $1",
    )
    .bind(old.attempt.run_id)
    .execute(&mut conn)
    .await?;
    removal(&db, &work).await?;
    assert!(marked(&db, &old).await?);
    assert!(!stored.exists());

    assert!(
        logs.keep(sandbox, &by, &name, b"{}".to_vec())
            .await
            .is_err()
    );
    assert!(!stored.exists(), "nothing would delete it");

    // Nor is what it printed; the manager is told that the log takes no more, so it stops asking.
    let piece = OutputPiece {
        lost: false,
        lines: vec![OutputLine {
            at: None,
            text: b"late".to_vec(),
        }],
        next: OutputPlace("5".to_owned()),
    };
    let from = KeptOutput::default();
    let kept = logs.append_output(sandbox, &by, &from, &piece).await?;
    assert_eq!(kept, Some(KeptOutput { full: true, ..from }));
    assert!(logs.chunks(&old).await?.is_empty());

    // A run that is not there has no logs to go with.
    let (sandbox, by) = asked(&key(writer, 1));
    assert!(
        logs.keep(sandbox, &by, &name, b"{}".to_vec())
            .await
            .is_err()
    );
    Ok(())
}

/// The line of a result that was not kept says why, and never the file's name.
#[test]
fn a_failed_result_write_is_told_without_the_files_name() {
    let key = || "v/jobs/r/load/0-1/result-salaries.csv".to_owned();
    let denied = || std::io::Error::new(std::io::ErrorKind::PermissionDenied, key());
    for (error, said) in [
        (
            StorageError::Io {
                key: key(),
                source: denied(),
            },
            "storage I/O failed: permission denied",
        ),
        (
            StorageError::WriteUnknown {
                key: key(),
                source: Box::new(StorageError::WriteTimeout { key: key() }),
            },
            "it may or may not have been written: the store did not answer in time",
        ),
        (StorageError::NotFound { key: key() }, "the store failed"),
    ] {
        assert!(error.to_string().contains("salaries"), "{error}");
        assert_eq!(nameless(&error), said);
    }
}

#[test]
fn names_sort_as_offsets_and_only_the_writers_names_are_read() {
    let names: Vec<String> = [0, 9, 10, u64::MAX]
        .iter()
        .map(|n| chunk_path("f/", *n))
        .collect();
    assert!(names.is_sorted(), "{names:?}");
    for (name, start) in [
        ("00000000000000000010", Some(10)),
        ("18446744073709551615", Some(u64::MAX)),
        ("99999999999999999999", None),
        ("+0000000000000000010", None),
        ("10", None),
        ("00000000000000000010/x", None),
    ] {
        assert_eq!(start_of(name), start, "{name}");
    }
}

/// A run of `writer`'s workspace that ended `days` ago.
async fn ended_run(db: &TestDb, writer: Writer, days: i32) -> Result<LogKey, Box<dyn Error>> {
    let key = key(writer, 1);
    let mut conn = db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO runs (org_id, workspace_id, id, job_id, job_name, job_version_id, state, trigger_kind, \
                           run_as_principal, ended_at) \
         VALUES ($1, $2, $3, gen_random_uuid(), 'j', gen_random_uuid(), 'succeeded', 'manual', $4, \
                 now() - $5 * interval '1 day')",
    )
    .bind(writer.org_id)
    .bind(writer.workspace_id)
    .bind(key.attempt.run_id)
    .bind(writer.principal)
    .bind(days)
    .execute(&mut conn)
    .await?;
    Ok(key)
}

/// Runs the work's steps until it is done; answers how many there were.
async fn removal(db: &TestDb, work: &LogRetention) -> Result<usize, Box<dyn Error>> {
    work.begin();
    for steps in 1..50 {
        let mut tx = db.store.cross_organization().await?;
        let step = work.run(&mut tx, Timestamp::now()).await?;
        tx.commit().await?;
        if step == Step::Done {
            return Ok(steps);
        }
    }
    Err("the work never ends".into())
}

/// Whether the run is marked as one whose logs are gone.
async fn marked(db: &TestDb, key: &LogKey) -> Result<bool, Box<dyn Error>> {
    let mut conn = db.connect_admin().await?;
    Ok(
        sqlx::query_scalar("SELECT logs_removed_at IS NOT NULL FROM runs WHERE id = $1")
            .bind(key.attempt.run_id)
            .fetch_one(&mut conn)
            .await?,
    )
}

/// Places a legal hold on the writer's organization.
async fn hold(db: &TestDb, writer: Writer) -> TestResult {
    let mut conn = db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO legal_holds (org_id, id, reason, set_by) VALUES ($1, gen_random_uuid(), 'case', $2)",
    )
    .bind(writer.org_id)
    .bind(writer.principal.to_string())
    .execute(&mut conn)
    .await?;
    Ok(())
}

#[tokio::test]
async fn an_old_runs_logs_go_and_a_younger_runs_and_a_held_organizations_stay() -> TestResult {
    let db = TestDb::new().await?;
    let root = tempfile::tempdir()?;
    let files = Files::Folder(FolderBackend::new(root.path()));
    let logs = VolumeLogs {
        store: db.store.clone(),
        files: files.clone(),
        folders: Mutex::default(),
        told: AtomicBool::new(false),
    };
    let (one, other, held) = (
        workspace(&db).await?,
        workspace(&db).await?,
        workspace(&db).await?,
    );
    for writer in [one, other, held] {
        hidden_volumes(&db, writer).await?;
    }
    let old = [
        ended_run(&db, one, 40).await?,
        ended_run(&db, one, 31).await?,
        ended_run(&db, other, 35).await?,
    ];
    let kept = [
        ended_run(&db, one, 29).await?,
        ended_run(&db, other, 1).await?,
        ended_run(&db, held, 90).await?,
    ];
    for key in old.iter().chain(&kept) {
        logs.write(key, 0, b"a\n".to_vec()).await?;
        logs.write_output(key, b"{}".to_vec()).await?;
    }
    hold(&db, held).await?;
    let mut conn = db.connect_admin().await?;

    // One run a step: the next step goes on where the last one stopped.
    let mut work = LogRetention::over(&db.store, files, 30);
    work.budget = Duration::ZERO;
    work.batch = 2;
    assert_eq!(removal(&db, &work).await?, 4);
    for key in &old {
        assert!(logs.chunks(key).await?.is_empty());
        assert_eq!(logs.read_output(key).await?, None);
        assert!(marked(&db, key).await?);
    }
    for key in &kept {
        assert!(logs.read_output(key).await?.is_some());
        assert_eq!(logs.chunks(key).await?.len(), 1);
        assert!(!marked(&db, key).await?);
    }

    // With the hold lifted they are due.
    sqlx::query("UPDATE legal_holds SET lifted_at = now()")
        .execute(&mut conn)
        .await?;
    removal(&db, &work).await?;
    let [.., freed] = &kept;
    assert!(logs.chunks(freed).await?.is_empty());
    assert!(marked(&db, freed).await?);
    Ok(())
}

#[tokio::test]
async fn logs_that_cannot_be_deleted_hold_up_no_other_run_and_are_tried_again() -> TestResult {
    let db = TestDb::new().await?;
    let root = tempfile::tempdir()?;
    let files = Files::Folder(FolderBackend::new(root.path()));
    let writer = workspace(&db).await?;
    let folder = hidden_volumes(&db, writer).await?;
    let (stuck, next) = (
        ended_run(&db, writer, 50).await?,
        ended_run(&db, writer, 40).await?,
    );
    // A link where the run's folder should be is refused, never followed.
    let jobs = root.path().join(format!("{folder}jobs"));
    std::fs::create_dir_all(&jobs)?;
    let in_the_way = jobs.join(stuck.attempt.run_id.to_string());
    std::os::unix::fs::symlink(root.path(), &in_the_way)?;

    let work = LogRetention::over(&db.store, files, 30);
    removal(&db, &work).await?;
    assert!(!marked(&db, &stuck).await?);
    assert!(marked(&db, &next).await?);

    std::fs::remove_file(&in_the_way)?;
    removal(&db, &work).await?;
    assert!(marked(&db, &stuck).await?);
    Ok(())
}

#[tokio::test]
async fn a_hold_placed_after_the_run_was_read_keeps_its_logs() -> TestResult {
    let db = TestDb::new().await?;
    let root = tempfile::tempdir()?;
    let files = Files::Folder(FolderBackend::new(root.path()));
    let writer = workspace(&db).await?;
    let folder = hidden_volumes(&db, writer).await?;
    let old = ended_run(&db, writer, 40).await?;
    let stored = root
        .path()
        .join(format!("{folder}jobs/{}/load/0-1", old.attempt.run_id));
    std::fs::create_dir_all(&stored)?;
    std::fs::write(stored.join("00000000000000000000"), b"a\n")?;

    let work = LogRetention::over(&db.store, files, 30);
    let mut tx = db.store.cross_organization().await?;
    let due = work.due(&mut tx, Timestamp::now(), None).await?;
    tx.commit().await?;
    let [run] = due.as_slice() else {
        return Err(format!("{due:?}").into());
    };
    hold(&db, writer).await?;
    work.remove(run).await?;
    assert!(stored.join("00000000000000000000").exists());
    assert!(!marked(&db, &old).await?);
    Ok(())
}

#[tokio::test]
async fn a_slow_failure_ends_the_turn_of_its_workspace_only() -> TestResult {
    let db = TestDb::new().await?;
    let root = tempfile::tempdir()?;
    let files = Files::Folder(FolderBackend::new(root.path()));
    let (slow, other) = (workspace(&db).await?, workspace(&db).await?);
    let folder = hidden_volumes(&db, slow).await?;
    hidden_volumes(&db, other).await?;
    let stuck = ended_run(&db, slow, 50).await?;
    let same_batch = ended_run(&db, slow, 45).await?;
    let others = ended_run(&db, other, 40).await?;
    let later_batch = ended_run(&db, slow, 35).await?;
    let jobs = root.path().join(format!("{folder}jobs"));
    std::fs::create_dir_all(&jobs)?;
    let in_the_way = jobs.join(stuck.attempt.run_id.to_string());
    std::os::unix::fs::symlink(root.path(), &in_the_way)?;

    // Every failure counts as a slow one.
    let mut work = LogRetention::over(&db.store, files, 30);
    work.budget = Duration::from_mins(1);
    work.batch = 2;
    work.slow = Duration::ZERO;
    removal(&db, &work).await?;
    assert!(marked(&db, &others).await?);
    for key in [&stuck, &same_batch, &later_batch] {
        assert!(!marked(&db, key).await?);
    }

    // The next pass takes the workspace again.
    std::fs::remove_file(&in_the_way)?;
    removal(&db, &work).await?;
    for key in [&stuck, &same_batch, &later_batch] {
        assert!(marked(&db, key).await?);
    }
    Ok(())
}
