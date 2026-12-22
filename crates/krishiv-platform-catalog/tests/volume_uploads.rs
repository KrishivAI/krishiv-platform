// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Uploads in parts on a real Postgres and a folder store: start, parts, completion with the commit, a completion
//! whose answer was lost, the size limit, abort, an expired handle, another principal, the housekeeping sweep; and
//! on MinIO (a missing MinIO fails the `minio_` tests, never skips them): parts sent to their pre-signed URLs, a
//! lost completion, an abort.

use std::error::Error;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_catalog::volumes::FilePath;
use krishiv_platform_catalog::volumes::commit_read::{CommitError, Target};
use krishiv_platform_catalog::volumes::files;
use krishiv_platform_catalog::volumes::handles::{self, HandleError};
use krishiv_platform_catalog::volumes::moves::{Move, Moving, move_open};
use krishiv_platform_catalog::volumes::staging::{self, StagingSwept};
use krishiv_platform_catalog::volumes::upload_sweep::{PERIOD, TASK, UploadSweep};
use krishiv_platform_catalog::volumes::uploads::{
    self, Asker, MAX_PLAN_PARTS, MIN_PART_BYTES, Plan, PlanError, Start, Started, Swept,
    UPLOAD_LIFETIME, UploadError, Uploader,
};
use krishiv_platform_ext::storage::folder::FolderBackend;
use krishiv_platform_ext::storage::{
    AccessMode, Caller, Copied, CopyRequest, KeyGrant, KeyMode, KeyRequest, ObjectEntry,
    ObjectStat, PartSpec, PartUrl, Prefix, StorageBackend, StorageError, StoredPart, UploadedPart,
    checksum,
};
use krishiv_platform_ext_tests::http::put_to;
use krishiv_platform_ext_tests::minio::Minio;
use krishiv_platform_store::clock::{Clock as _, SystemClock};
use krishiv_platform_store::queue;
use krishiv_platform_testkit::ManualClock;
use krishiv_platform_types::{PersonId, PlatformId, PrincipalKind, VolumeId};
use sqlx::Row;
use uuid::Uuid;

mod common;

use common::{Folder, TestResult, Vol, volume};

const SUPPORT: &str = "sup_test";

/// A volume at a real layout (`o/<org>/w/<ws>/v/<volume>/`, the only place a staging key is one) and a folder.
async fn setup() -> Result<(Vol, Folder), Box<dyn Error>> {
    let vol = volume().await?;
    let location = format!("o/{}/w/{}/v/{}/", vol.org, vol.ws, vol.volume);
    vol.set(
        "UPDATE volumes SET location = $1 WHERE object_id = $2",
        &location,
        vol.volume,
    )
    .await?;
    Ok((vol, Folder::new()))
}

impl Vol {
    async fn set(&self, sql: &'static str, text: &str, id: Uuid) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(sql)
            .bind(text)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    fn asker(&self) -> Asker<'static> {
        Asker {
            principal_id: self.person,
            principal_kind: Uploader::Person,
            support_id: SUPPORT,
        }
    }

    fn at(&self, started: &Started) -> Target {
        Target {
            org_id: self.org,
            workspace_id: self.ws,
            file_id: started.handle.file_id,
            handle_id: started.handle.id,
        }
    }

    /// Starts an upload of one declared part, `abc`.
    async fn start<B: StorageBackend>(
        &self,
        backend: &B,
        path: &str,
    ) -> Result<Started, UploadError> {
        self.start_with(backend, path, &[b"abc"]).await
    }

    /// Starts an upload declaring `bodies` as its parts 1..n.
    async fn start_with<B: StorageBackend>(
        &self,
        backend: &B,
        path: &str,
        bodies: &[&[u8]],
    ) -> Result<Started, UploadError> {
        self.start_as(backend, path, &self.asker(), bodies).await
    }

    async fn start_as<B: StorageBackend>(
        &self,
        backend: &B,
        path: &str,
        asker: &Asker<'_>,
        bodies: &[&[u8]],
    ) -> Result<Started, UploadError> {
        let plan = plan_of(bodies)?;
        let path = FilePath::new(path).map_err(|_| HandleError::Absent)?;
        uploads::start(
            &self.db.store,
            self.org,
            self.ws,
            backend,
            &Start {
                volume_id: self.volume,
                path: &path,
                if_version: None,
                replace_head: false,
                plan: &plan,
            },
            asker,
        )
        .await
    }

    async fn part(
        &self,
        folder: &Folder,
        started: &Started,
        n: u16,
        body: &[u8],
    ) -> Result<UploadedPart, UploadError> {
        uploads::put_part(
            &self.db.store,
            &folder.backend,
            &self.at(started),
            &self.asker(),
            n,
            body.to_vec(),
        )
        .await
    }

    async fn state(&self, handle_id: Uuid) -> Result<String, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let state: String =
            sqlx::query_scalar("SELECT state FROM file_write_handles WHERE id = $1")
                .bind(handle_id)
                .fetch_one(&mut *tx)
                .await?;
        tx.commit().await?;
        Ok(state)
    }

    async fn expire(&self, handle_id: Uuid) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "UPDATE file_write_handles SET expires_at = clock_timestamp() - interval '1 second' WHERE id = $1",
        )
        .bind(handle_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

/// The declared part of `body` as part `number`.
fn spec(number: u16, body: &[u8]) -> PartSpec {
    PartSpec {
        number,
        size: body.len() as u64,
        checksum_sha256: checksum::full_sha256(body),
    }
}

/// The plan declaring `bodies` as parts 1..n.
fn plan_of(bodies: &[&[u8]]) -> Result<Plan, PlanError> {
    let parts: Vec<PartSpec> = (1..).zip(bodies).map(|(n, body)| spec(n, body)).collect();
    Plan::new(parts.iter().map(|p| p.size).sum(), parts)
}

fn now_micros() -> Result<i64, Box<dyn Error>> {
    Ok(i64::try_from(
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_micros(),
    )?)
}

/// The request an upload call is signed for, built as the module does.
fn request(vol: &Vol, started: &Started) -> Result<(KeyRequest, Prefix), Box<dyn Error>> {
    let key = Prefix::key(&started.handle.staging_key)?;
    Ok((
        KeyRequest {
            org_id: vol.org.to_string(),
            workspace_id: vol.ws.to_string(),
            principal_id: PersonId::from_uuid(vol.person).to_string(),
            object_id: VolumeId::from_uuid(vol.volume).to_string(),
            prefix: key.clone(),
            mode: AccessMode::Write,
            caller: Caller::Client,
            member_id: None,
            support_id: SUPPORT.to_owned(),
        },
        key,
    ))
}

#[tokio::test]
async fn two_parts_complete_and_commit_with_a_handle_of_a_day() -> TestResult {
    let (vol, folder) = setup().await?;
    let first = vec![b'a'; 5 << 20];
    let started = vol
        .start_with(&folder.backend, "data/big.csv", &[&first, b"def"])
        .await?;
    let left = started.handle.expires_at_micros - now_micros()?;
    assert!(
        left > i64::try_from((UPLOAD_LIFETIME - Duration::from_mins(5)).as_micros())?,
        "an upload's handle lives a day, not a small write's 5 minutes: {left} us left"
    );
    let parts = vec![
        vol.part(&folder, &started, 1, &first).await?,
        vol.part(&folder, &started, 2, b"def").await?,
    ];
    let done = uploads::complete(
        &vol.db.store,
        &folder.backend,
        &vol.at(&started),
        &vol.asker(),
        &parts,
    )
    .await?;
    assert_eq!(done.version_seq, 1);
    assert_eq!(done.file_id, started.handle.file_id);
    assert_eq!(vol.state(started.handle.id).await?, "committed");
    let bytes = folder
        .backend
        .read(&Prefix::key(&started.handle.staging_key)?, 6 << 20)
        .await?;
    assert_eq!(bytes.len(), (5 << 20) + 3);
    assert!(bytes.ends_with(b"def"));
    Ok(())
}

#[tokio::test]
async fn a_completion_whose_answer_was_lost_commits_on_the_retry() -> TestResult {
    let (vol, folder) = setup().await?;
    let started = vol.start_with(&folder.backend, "a.bin", &[b"xyz"]).await?;
    let parts = vec![vol.part(&folder, &started, 1, b"xyz").await?];
    // The store completed the upload; the answer never reached platformd.
    let (req, key) = request(&vol, &started)?;
    folder
        .backend
        .complete_upload(&req, &key, &started.upload_id, &parts)
        .await?;
    let done = uploads::complete(
        &vol.db.store,
        &folder.backend,
        &vol.at(&started),
        &vol.asker(),
        &parts,
    )
    .await?;
    assert_eq!(done.version_seq, 1);
    Ok(())
}

#[tokio::test]
async fn a_file_over_the_limit_is_refused_and_ends_its_handle() -> TestResult {
    let (vol, folder) = setup().await?;
    let started = vol
        .start_with(&folder.backend, "a.bin", &[b"12345"])
        .await?;
    let parts = vec![vol.part(&folder, &started, 1, b"12345").await?];
    let refused = uploads::complete_within(
        &vol.db.store,
        &folder.backend,
        &vol.at(&started),
        &vol.asker(),
        &parts,
        4,
    )
    .await;
    let Err(e) = refused else {
        return Err("a 5-byte file over a 4-byte limit was committed".into());
    };
    assert!(matches!(
        e,
        UploadError::Commit(CommitError::TooLarge { size: 5, limit: 4 })
    ));
    assert_eq!(e.class(), Some("KRISHIV_FILE_TOO_LARGE"));
    assert_eq!(vol.state(started.handle.id).await?, "void");
    assert!(
        folder
            .backend
            .stat(&Prefix::key(&started.handle.staging_key)?)
            .await?
            .is_none(),
        "the staged object is deleted"
    );
    Ok(())
}

#[tokio::test]
async fn an_abort_ends_the_handle_and_a_later_completion_is_refused() -> TestResult {
    let (vol, folder) = setup().await?;
    let started = vol.start(&folder.backend, "a.bin").await?;
    let parts = vec![vol.part(&folder, &started, 1, b"abc").await?];
    let at = vol.at(&started);
    uploads::abort(&vol.db.store, &folder.backend, &at, &vol.asker()).await?;
    assert_eq!(vol.state(started.handle.id).await?, "void");
    let late = uploads::complete(&vol.db.store, &folder.backend, &at, &vol.asker(), &parts).await;
    assert!(matches!(late, Err(UploadError::Handle(HandleError::Ended))));
    let again = uploads::abort(&vol.db.store, &folder.backend, &at, &vol.asker()).await;
    assert!(matches!(
        again,
        Err(UploadError::Handle(HandleError::Ended))
    ));
    Ok(())
}

#[tokio::test]
async fn an_expired_handle_takes_no_part_and_no_completion_but_aborts() -> TestResult {
    let (vol, folder) = setup().await?;
    let started = vol.start(&folder.backend, "a.bin").await?;
    let parts = vec![vol.part(&folder, &started, 1, b"abc").await?];
    vol.expire(started.handle.id).await?;
    let at = vol.at(&started);
    let part = vol.part(&folder, &started, 2, b"def").await;
    assert!(matches!(part, Err(UploadError::Handle(HandleError::Ended))));
    let url = uploads::part_url(&vol.db.store, &folder.backend, &at, &vol.asker(), 1).await;
    assert!(matches!(url, Err(UploadError::Handle(HandleError::Ended))));
    let done = uploads::complete(&vol.db.store, &folder.backend, &at, &vol.asker(), &parts).await;
    assert!(matches!(done, Err(UploadError::Handle(HandleError::Ended))));
    uploads::abort(&vol.db.store, &folder.backend, &at, &vol.asker()).await?;
    assert_eq!(vol.state(started.handle.id).await?, "void");
    Ok(())
}

#[tokio::test]
async fn a_resume_names_the_parts_held_and_ends_with_the_upload() -> TestResult {
    let (vol, folder) = setup().await?;
    let first = vec![b'a'; 5 << 20];
    let started = vol
        .start_with(&folder.backend, "raw/a.bin", &[&first, b"tail"])
        .await?;
    let at = vol.at(&started);
    let resume = async |asker: Asker<'static>| {
        uploads::resume(&vol.db.store, &folder.backend, &at, &asker).await
    };
    let one = vol.part(&folder, &started, 1, &first).await?;
    // Part 2 is missing, and a folder has no URL to send it to.
    assert!(matches!(
        resume(vol.asker()).await,
        Err(UploadError::Storage(StorageError::Unsupported { .. }))
    ));
    let two = vol.part(&folder, &started, 2, b"tail").await?;
    let open = resume(vol.asker()).await?;
    assert_eq!(open.path, "raw/a.bin");
    assert_eq!(open.expires_at_micros, started.handle.expires_at_micros);
    assert_eq!(open.parts, [spec(1, &first), spec(2, b"tail")]);
    assert_eq!(open.stored, [(1, one.etag.clone()), (2, two.etag.clone())]);
    assert!(open.missing.is_empty());

    let other = Asker {
        principal_id: Uuid::new_v4(),
        ..vol.asker()
    };
    assert!(matches!(
        resume(other).await,
        Err(UploadError::Handle(HandleError::Absent))
    ));

    // The store completed the upload and the answer was lost: nothing is left to send.
    let (request, key) = request(&vol, &started)?;
    folder
        .backend
        .complete_upload(&request, &key, &started.upload_id, &[one, two])
        .await?;
    assert!(matches!(
        resume(vol.asker()).await,
        Err(UploadError::Handle(HandleError::Ended))
    ));
    Ok(())
}

#[tokio::test]
async fn another_principal_finds_no_upload() -> TestResult {
    let (vol, folder) = setup().await?;
    let started = vol.start(&folder.backend, "a.bin").await?;
    let other = Asker {
        principal_id: Uuid::new_v4(),
        principal_kind: Uploader::Person,
        support_id: SUPPORT,
    };
    let at = vol.at(&started);
    let part = uploads::put_part(
        &vol.db.store,
        &folder.backend,
        &at,
        &other,
        1,
        b"x".to_vec(),
    )
    .await;
    assert!(matches!(
        part,
        Err(UploadError::Handle(HandleError::Absent))
    ));
    let abort = uploads::abort(&vol.db.store, &folder.backend, &at, &other).await;
    assert!(matches!(
        abort,
        Err(UploadError::Handle(HandleError::Absent))
    ));
    assert_eq!(vol.state(started.handle.id).await?, "open");
    Ok(())
}

#[tokio::test]
async fn a_folder_store_has_no_part_urls() -> TestResult {
    let (vol, folder) = setup().await?;
    let started = vol.start(&folder.backend, "a.bin").await?;
    let url = uploads::part_url(
        &vol.db.store,
        &folder.backend,
        &vol.at(&started),
        &vol.asker(),
        1,
    )
    .await;
    assert!(matches!(
        url,
        Err(UploadError::Storage(StorageError::Unsupported { .. }))
    ));
    Ok(())
}

#[tokio::test]
async fn a_start_the_store_refuses_voids_its_handle() -> TestResult {
    // A volume folder outside the volume layouts: the staging key is no volume's, so the store refuses.
    let vol = volume().await?;
    let folder = Folder::new();
    let refused = vol.start(&folder.backend, "a.bin").await;
    assert!(matches!(
        refused,
        Err(UploadError::Storage(StorageError::WrongShape { .. }))
    ));
    let mut tx = vol.db.store.workspace(vol.org, vol.ws).await?;
    let states: Vec<String> = sqlx::query("SELECT state FROM file_write_handles")
        .fetch_all(&mut *tx)
        .await?
        .iter()
        .map(|r| r.try_get("state"))
        .collect::<Result<_, _>>()?;
    tx.commit().await?;
    assert_eq!(states, ["void"]);
    Ok(())
}

#[tokio::test]
async fn the_sweep_aborts_only_uploads_past_their_handle() -> TestResult {
    let (vol, folder) = setup().await?;
    let stale = vol.start(&folder.backend, "old.bin").await?;
    vol.part(&folder, &stale, 1, b"abc").await?;
    let fresh = vol.start(&folder.backend, "new.bin").await?;
    vol.expire(stale.handle.id).await?;
    let swept =
        uploads::abort_stale(&vol.db.store, vol.org, vol.ws, &folder.backend, SUPPORT, 10).await?;
    assert_eq!(
        swept,
        Swept {
            aborted: 1,
            failed: 0
        }
    );
    assert_eq!(vol.state(stale.handle.id).await?, "void");
    assert_eq!(vol.state(fresh.handle.id).await?, "open");
    let again =
        uploads::abort_stale(&vol.db.store, vol.org, vol.ws, &folder.backend, SUPPORT, 10).await?;
    assert_eq!(again, Swept::default());
    Ok(())
}

#[tokio::test]
async fn a_completion_with_nothing_staged_is_empty_and_the_handle_stays_open() -> TestResult {
    let (vol, folder) = setup().await?;
    let started = vol.start(&folder.backend, "a.bin").await?;
    let parts = vec![vol.part(&folder, &started, 1, b"abc").await?];
    let (req, key) = request(&vol, &started)?;
    folder
        .backend
        .complete_upload(&req, &key, &started.upload_id, &parts)
        .await?;
    // The object went before the retry's read (i): nothing staged, and the store no longer knows the upload.
    folder.remove(&started.handle.staging_key)?;
    let at = vol.at(&started);
    let empty = uploads::complete(&vol.db.store, &folder.backend, &at, &vol.asker(), &parts).await;
    let Err(e) = empty else {
        return Err("a completion with nothing staged committed".into());
    };
    assert!(matches!(e, UploadError::Commit(CommitError::HandleEmpty)));
    assert_eq!(e.class(), Some("KRISHIV_FILE_HANDLE_EMPTY"));
    assert_eq!(vol.state(started.handle.id).await?, "open");
    // Once the bytes are there, the same completion commits.
    folder.put(&started.handle.staging_key, b"abc")?;
    let done = uploads::complete(&vol.db.store, &folder.backend, &at, &vol.asker(), &parts).await?;
    assert_eq!(done.version_seq, 1);
    Ok(())
}

#[tokio::test]
async fn an_abort_that_a_commit_overtakes_answers_ended() -> TestResult {
    let (vol, folder) = setup().await?;
    let started = vol.start(&folder.backend, "a.bin").await?;
    let parts = vec![vol.part(&folder, &started, 1, b"abc").await?];
    let at = vol.at(&started);
    // The `:complete` commits after the abort read the open handle and before it voids it.
    let racing = CommitsFirst {
        folder: &folder,
        vol: &vol,
        at,
        parts,
    };
    let aborted = uploads::abort(&vol.db.store, &racing, &at, &vol.asker()).await;
    assert!(
        matches!(aborted, Err(UploadError::Handle(HandleError::Ended))),
        "the file is live: the abort must not answer success, got {aborted:?}"
    );
    assert_eq!(vol.state(started.handle.id).await?, "committed");
    Ok(())
}

#[tokio::test]
async fn a_completion_another_write_overtook_ends_its_handle_and_deletes_the_object() -> TestResult
{
    let (vol, folder) = setup().await?;
    // Two first writes of one path: the second commit finds the token moved.
    let first = vol.start_with(&folder.backend, "a.bin", &[b"one"]).await?;
    let second = vol.start_with(&folder.backend, "a.bin", &[b"two"]).await?;
    let one = vec![vol.part(&folder, &first, 1, b"one").await?];
    let two = vec![vol.part(&folder, &second, 1, b"two").await?];
    let asker = vol.asker();
    uploads::complete(
        &vol.db.store,
        &folder.backend,
        &vol.at(&first),
        &asker,
        &one,
    )
    .await?;
    let refused = uploads::complete(
        &vol.db.store,
        &folder.backend,
        &vol.at(&second),
        &asker,
        &two,
    )
    .await;
    let Err(e) = refused else {
        return Err("a write after the cut was committed over".into());
    };
    assert_eq!(e.class(), Some("KRISHIV_FILE_CHANGED"));
    assert_eq!(vol.state(second.handle.id).await?, "void");
    assert!(
        folder
            .backend
            .stat(&Prefix::key(&second.handle.staging_key)?)
            .await?
            .is_none(),
        "the staged object that can never commit is deleted"
    );
    assert_eq!(vol.state(first.handle.id).await?, "committed");
    Ok(())
}

#[tokio::test]
async fn the_sweep_counts_no_abort_another_call_overtook() -> TestResult {
    let (vol, folder) = setup().await?;
    let started = vol.start(&folder.backend, "a.bin").await?;
    let at = vol.at(&started);
    vol.expire(started.handle.id).await?;
    // A commit cannot land on an expired handle; the race is a user's `:abort` that ends it after the sweep's read.
    let racing = EndsFirst {
        folder: &folder,
        vol: &vol,
        at,
    };
    let swept = uploads::abort_stale(&vol.db.store, vol.org, vol.ws, &racing, SUPPORT, 10).await?;
    assert_eq!(
        swept,
        Swept {
            aborted: 0,
            failed: 0
        }
    );
    Ok(())
}

#[tokio::test]
async fn the_sweep_s_loop_aborts_a_day_old_upload_once_a_period() -> TestResult {
    let (vol, folder) = setup().await?;
    let stale = vol.start(&folder.backend, "old.bin").await?;
    let fresh = vol.start(&folder.backend, "new.bin").await?;
    vol.expire(stale.handle.id).await?;
    let clock = Arc::new(ManualClock::at(Timestamp::now()));
    let backend = Arc::new(FolderBackend::new(&folder.root));
    let store = vol.db.store.clone();
    let sweep = UploadSweep::new(store, clock.clone(), backend, Uuid::new_v4());
    sweep.start().await?;

    let pass = sweep.pass().await?;
    assert_eq!((pass.standby, pass.lost, pass.aborted), (false, false, 1));
    assert!(pass.unswept.is_empty(), "{pass:?}");
    assert_eq!(vol.state(stale.handle.id).await?, "void");
    assert_eq!(vol.state(fresh.handle.id).await?, "open");

    // Nothing more until the period has passed.
    vol.expire(fresh.handle.id).await?;
    assert!(sweep.pass().await?.standby);
    assert_eq!(vol.state(fresh.handle.id).await?, "open");
    clock.advance(PERIOD);
    assert_eq!(sweep.pass().await?.aborted, 1);
    assert_eq!(vol.state(fresh.handle.id).await?, "void");
    Ok(())
}

#[tokio::test]
async fn an_upload_the_store_will_not_abort_stays_for_the_next_pass() -> TestResult {
    let (vol, folder) = setup().await?;
    let stale = vol.start(&folder.backend, "a.bin").await?;
    vol.expire(stale.handle.id).await?;
    let clock = Arc::new(ManualClock::at(Timestamp::now()));
    let refusing = Arc::new(Refuses { folder: &folder });
    let store = vol.db.store.clone();
    let sweep = UploadSweep::new(store.clone(), clock.clone(), refusing, Uuid::new_v4());
    sweep.start().await?;
    let pass = sweep.pass().await?;
    assert_eq!((pass.lost, pass.aborted), (false, 0));
    let [left] = pass.unswept.as_slice() else {
        return Err(format!("one workspace is left: {pass:?}").into());
    };
    assert_eq!((left.org_id, left.workspace_id), (vol.org, vol.ws));
    assert!(left.failed == 1 && left.error.is_none(), "{left:?}");
    assert_eq!(vol.state(stale.handle.id).await?, "open");

    clock.advance(PERIOD);
    let working = Arc::new(FolderBackend::new(&folder.root));
    let next = UploadSweep::new(store, clock, working, Uuid::new_v4());
    assert_eq!(next.pass().await?.aborted, 1);
    assert_eq!(vol.state(stale.handle.id).await?, "void");
    Ok(())
}

#[tokio::test]
async fn a_sweep_that_lost_its_lease_stops() -> TestResult {
    let (vol, folder) = setup().await?;
    let stale = vol.start(&folder.backend, "a.bin").await?;
    vol.expire(stale.handle.id).await?;
    let taken = Arc::new(TakenOver {
        folder: &folder,
        vol: &vol,
    });
    let store = vol.db.store.clone();
    let lease = SignedDuration::from_millis(60);
    let sweep = UploadSweep::new(store, Arc::new(SystemClock), taken, Uuid::new_v4())
        .with_timing(lease, Duration::from_millis(20));
    sweep.start().await?;
    // The abort never answers: only the lost lease ends the pass.
    let pass = tokio::time::timeout(Duration::from_secs(30), sweep.pass()).await??;
    assert!(pass.lost && pass.aborted == 0, "{pass:?}");
    assert_eq!(vol.state(stale.handle.id).await?, "open");
    Ok(())
}

/// A folder store that refuses every abort.
struct Refuses<'a> {
    folder: &'a Folder,
}

/// A file that moved to an upload's path took it: the upload gets no more URLs, and its abort still works.
#[tokio::test]
async fn an_upload_whose_path_was_taken_has_ended() -> TestResult {
    let (vol, folder) = setup().await?;
    let moving = vol.start(&folder.backend, "raw/b.bin").await?;
    let parts = [vol.part(&folder, &moving, 1, b"abc").await?];
    uploads::complete(
        &vol.db.store,
        &folder.backend,
        &vol.at(&moving),
        &vol.asker(),
        &parts,
    )
    .await?;
    let started = vol
        .start_with(&folder.backend, "raw/a.bin", &[b"tail"])
        .await?;
    let at = vol.at(&started);

    // The other file moves to the path of the upload that has not ended.
    let (from, to) = (FilePath::new("raw/b.bin")?, FilePath::new("raw/a.bin")?);
    let mut tx = vol.db.store.workspace(vol.org, vol.ws).await?;
    let file = files::find(&mut tx, vol.volume, &from)
        .await?
        .ok_or("no file")?;
    drop(tx);
    let change = Move {
        volume_id: vol.volume,
        what: Moving::File {
            from,
            to,
            if_version: file.version_token,
        },
        principal_id: vol.person,
    };
    let backend = Arc::new(folder.backend.clone());
    let (tx, moved) = move_open(&vol.db.store, vol.org, vol.ws, &backend, &change).await?;
    tx.commit().await?;
    assert_eq!(moved.file_id, Some(moving.handle.file_id));

    let resumed = uploads::resume(&vol.db.store, &folder.backend, &at, &vol.asker()).await;
    assert!(
        matches!(resumed, Err(UploadError::Handle(HandleError::Ended))),
        "{resumed:?}"
    );
    uploads::abort(&vol.db.store, &folder.backend, &at, &vol.asker()).await?;
    Ok(())
}

/// A folder store whose `abort_upload` gives the sweep's lease to another worker, then never answers.
struct TakenOver<'a> {
    folder: &'a Folder,
    vol: &'a Vol,
}

/// A folder store whose `abort_upload` first lets a `:complete` commit the upload.
struct CommitsFirst<'a> {
    folder: &'a Folder,
    vol: &'a Vol,
    at: Target,
    parts: Vec<UploadedPart>,
}

/// A folder store whose `abort_upload` first voids the handle (another call, a user's `:abort`, ended it).
struct EndsFirst<'a> {
    folder: &'a Folder,
    vol: &'a Vol,
    at: Target,
}

/// What a racing call does inside `abort_upload`, before the folder store's abort.
trait Race {
    fn folder(&self) -> &Folder;
    async fn race(&self) -> Result<(), Box<dyn Error>>;
}

impl Race for CommitsFirst<'_> {
    fn folder(&self) -> &Folder {
        self.folder
    }
    async fn race(&self) -> Result<(), Box<dyn Error>> {
        let asker = self.vol.asker();
        uploads::complete(
            &self.vol.db.store,
            &self.folder.backend,
            &self.at,
            &asker,
            &self.parts,
        )
        .await?;
        Ok(())
    }
}

impl Race for EndsFirst<'_> {
    fn folder(&self) -> &Folder {
        self.folder
    }
    async fn race(&self) -> Result<(), Box<dyn Error>> {
        let mut tx = self
            .vol
            .db
            .store
            .workspace(self.vol.org, self.vol.ws)
            .await?;
        assert!(handles::void(&mut tx, self.at.handle_id).await?);
        tx.commit().await?;
        Ok(())
    }
}

impl Race for Refuses<'_> {
    fn folder(&self) -> &Folder {
        self.folder
    }
    async fn race(&self) -> Result<(), Box<dyn Error>> {
        Err("refused".into())
    }
}

impl Race for TakenOver<'_> {
    fn folder(&self) -> &Folder {
        self.folder
    }
    async fn race(&self) -> Result<(), Box<dyn Error>> {
        let lease = SignedDuration::from_hours(1);
        // The claim skips a locked row, and the sweep's renewals lock it briefly (the first one as the pass starts):
        // like a worker's next tick, try again until the lapsed lease is taken.
        let mut tries = 0;
        let tx = loop {
            let mut tx = self.vol.db.store.cross_organization().await?;
            let later = SystemClock.now() + SignedDuration::from_hours(1);
            let names = [TASK.to_owned()];
            let claim = queue::claim(&mut tx, &names, Uuid::new_v4(), later, lease);
            if claim.await?.is_some() {
                break tx;
            }
            tx.rollback().await?;
            tries += 1;
            if tries == 400 {
                return Err("the lapsed lease is never free".into());
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        // The row stays locked past a renewal: the renewal waits for this transaction, which must still be polled.
        tokio::time::sleep(Duration::from_millis(100)).await;
        tx.commit().await?;
        std::future::pending().await
    }
}

macro_rules! racing_backend {
    ($ty:ident) => {
        impl StorageBackend for $ty<'_> {
            fn key_mode(&self) -> KeyMode {
                self.folder().backend.key_mode()
            }
            async fn cut_key(&self, request: &KeyRequest) -> Result<KeyGrant, StorageError> {
                self.folder().backend.cut_key(request).await
            }
            async fn list(&self, prefix: &Prefix) -> Result<Vec<ObjectEntry>, StorageError> {
                self.folder().backend.list(prefix).await
            }
            async fn read(&self, key: &Prefix, max: u64) -> Result<Vec<u8>, StorageError> {
                self.folder().backend.read(key, max).await
            }
            async fn stat(&self, key: &Prefix) -> Result<Option<ObjectStat>, StorageError> {
                self.folder().backend.stat(key).await
            }
            async fn sha256(&self, key: &Prefix, max: u64) -> Result<[u8; 32], StorageError> {
                self.folder().backend.sha256(key, max).await
            }

            async fn read_range(
                &self,
                key: &Prefix,
                etag: &str,
                offset: u64,
                len: u64,
            ) -> Result<Vec<u8>, StorageError> {
                self.folder()
                    .backend
                    .read_range(key, etag, offset, len)
                    .await
            }
            async fn put_new(
                &self,
                request: &KeyRequest,
                key: &Prefix,
                body: Vec<u8>,
            ) -> Result<(), StorageError> {
                self.folder().backend.put_new(request, key, body).await
            }
            async fn delete(&self, key: &Prefix) -> Result<(), StorageError> {
                self.folder().backend.delete(key).await
            }
            async fn copy_with(&self, request: &CopyRequest) -> Result<Copied, StorageError> {
                self.folder().backend.copy_with(request).await
            }
            async fn start_upload(
                &self,
                request: &KeyRequest,
                key: &Prefix,
            ) -> Result<String, StorageError> {
                self.folder().backend.start_upload(request, key).await
            }
            async fn part_url(
                &self,
                request: &KeyRequest,
                key: &Prefix,
                upload_id: &str,
                part: &PartSpec,
                expires_secs: u32,
            ) -> Result<PartUrl, StorageError> {
                self.folder()
                    .backend
                    .part_url(request, key, upload_id, part, expires_secs)
                    .await
            }
            async fn put_part(
                &self,
                request: &KeyRequest,
                key: &Prefix,
                upload_id: &str,
                part: u16,
                body: Vec<u8>,
            ) -> Result<UploadedPart, StorageError> {
                self.folder()
                    .backend
                    .put_part(request, key, upload_id, part, body)
                    .await
            }
            async fn list_parts(
                &self,
                request: &KeyRequest,
                key: &Prefix,
                upload_id: &str,
            ) -> Result<Vec<StoredPart>, StorageError> {
                self.folder()
                    .backend
                    .list_parts(request, key, upload_id)
                    .await
            }
            async fn complete_upload(
                &self,
                request: &KeyRequest,
                key: &Prefix,
                upload_id: &str,
                parts: &[UploadedPart],
            ) -> Result<(), StorageError> {
                self.folder()
                    .backend
                    .complete_upload(request, key, upload_id, parts)
                    .await
            }
            async fn abort_upload(
                &self,
                request: &KeyRequest,
                key: &Prefix,
                upload_id: &str,
            ) -> Result<(), StorageError> {
                self.race().await.map_err(|e| StorageError::Io {
                    key: e.to_string(),
                    source: std::io::Error::other("the race failed"),
                })?;
                self.folder()
                    .backend
                    .abort_upload(request, key, upload_id)
                    .await
            }
            fn etag_is_content_sha256(&self) -> bool {
                self.folder().backend.etag_is_content_sha256()
            }
        }
    };
}

racing_backend!(CommitsFirst);
racing_backend!(EndsFirst);
racing_backend!(Refuses);
racing_backend!(TakenOver);

fn ext(e: krishiv_platform_ext_tests::Error) -> Box<dyn Error> {
    e
}

/// Sends part `n` to its pre-signed URL, as a browser or the CLI does; the part the completion names.
async fn put_by_url<B: StorageBackend>(
    vol: &Vol,
    backend: &B,
    started: &Started,
    n: u16,
    body: &[u8],
) -> Result<UploadedPart, Box<dyn Error>> {
    let sha = checksum::full_sha256(body);
    let url = uploads::part_url(&vol.db.store, backend, &vol.at(started), &vol.asker(), n).await?;
    let (status, etag) = put_to(&url, body).await.map_err(ext)?;
    if status != 200 {
        return Err(format!("part {n} on its URL: HTTP {status}").into());
    }
    Ok(UploadedPart {
        number: n,
        etag: etag.ok_or("no ETag on the part's answer")?,
        checksum_sha256: sha,
    })
}

#[tokio::test]
async fn minio_parts_on_their_urls_complete_and_commit() -> TestResult {
    let (vol, _) = setup().await?;
    let minio = Minio::new().await.map_err(ext)?;
    let s3 = minio.sts_backend().map_err(ext)?;
    // Every part but the last is at least 5 MiB on S3.
    let first = vec![b'a'; 5 << 20];
    let started = vol
        .start_with(&s3, "data/big.csv", &[&first, b"tail"])
        .await?;
    let parts = vec![
        put_by_url(&vol, &s3, &started, 1, &first).await?,
        put_by_url(&vol, &s3, &started, 2, b"tail").await?,
    ];
    let done =
        uploads::complete(&vol.db.store, &s3, &vol.at(&started), &vol.asker(), &parts).await?;
    assert_eq!(done.version_seq, 1);
    assert_eq!(vol.state(started.handle.id).await?, "committed");
    let bytes = s3
        .read(&Prefix::key(&started.handle.staging_key)?, 6 << 20)
        .await?;
    assert_eq!(bytes.len(), (5 << 20) + 4);
    assert!(bytes.ends_with(b"tail"));
    Ok(())
}

#[tokio::test]
async fn minio_a_completion_whose_answer_was_lost_commits_on_the_retry() -> TestResult {
    let (vol, _) = setup().await?;
    let minio = Minio::new().await.map_err(ext)?;
    let s3 = minio.sts_backend().map_err(ext)?;
    let started = vol.start_with(&s3, "a.bin", &[b"xyz"]).await?;
    let parts = vec![put_by_url(&vol, &s3, &started, 1, b"xyz").await?];
    // S3 completed the upload and forgot its id; the answer never reached platformd.
    let (req, key) = request(&vol, &started)?;
    s3.complete_upload(&req, &key, &started.upload_id, &parts)
        .await?;
    let done =
        uploads::complete(&vol.db.store, &s3, &vol.at(&started), &vol.asker(), &parts).await?;
    assert_eq!(done.version_seq, 1);
    Ok(())
}

#[tokio::test]
async fn minio_an_abort_ends_the_upload_and_its_urls() -> TestResult {
    let (vol, _) = setup().await?;
    let minio = Minio::new().await.map_err(ext)?;
    let s3 = minio.sts_backend().map_err(ext)?;
    let started = vol.start(&s3, "a.bin").await?;
    let body = b"abc";
    let url = uploads::part_url(&vol.db.store, &s3, &vol.at(&started), &vol.asker(), 1).await?;
    uploads::abort(&vol.db.store, &s3, &vol.at(&started), &vol.asker()).await?;
    assert_eq!(vol.state(started.handle.id).await?, "void");
    let (status, _) = put_to(&url, body).await.map_err(ext)?;
    assert_eq!(status, 404, "a part sent after the abort: NoSuchUpload");
    Ok(())
}

#[tokio::test]
async fn minio_a_service_principal_uploads_and_the_sweep_aborts_its_stale_upload() -> TestResult {
    let (vol, _) = setup().await?;
    let minio = Minio::new().await.map_err(ext)?;
    let s3 = minio.sts_backend().map_err(ext)?;
    let service = Asker {
        principal_kind: Uploader::ServicePrincipal,
        ..vol.asker()
    };
    let done = vol
        .start_as(&s3, "by-service.bin", &service, &[b"xyz"])
        .await?;
    let parts = vec![put_by_url(&vol, &s3, &done, 1, b"xyz").await?];
    uploads::complete(&vol.db.store, &s3, &vol.at(&done), &service, &parts).await?;
    assert_eq!(vol.state(done.handle.id).await?, "committed");
    // The sweep names the principal by the kind its handle recorded: `sp_`, which the STS backend's check takes.
    let stale = vol.start_as(&s3, "stale.bin", &service, &[b"abc"]).await?;
    let url = uploads::part_url(&vol.db.store, &s3, &vol.at(&stale), &service, 1).await?;
    vol.expire(stale.handle.id).await?;
    let swept = uploads::abort_stale(&vol.db.store, vol.org, vol.ws, &s3, SUPPORT, 10).await?;
    assert_eq!(
        swept,
        Swept {
            aborted: 1,
            failed: 0
        }
    );
    assert_eq!(vol.state(stale.handle.id).await?, "void");
    let (status, _) = put_to(&url, b"abc").await.map_err(ext)?;
    assert_eq!(status, 404, "a part sent after the sweep: NoSuchUpload");
    Ok(())
}

/// A part of `size` bytes as part `number`, with a well-formed checksum (the plan checks its shape only).
fn sized(number: u16, size: u64) -> PartSpec {
    PartSpec {
        number,
        size,
        checksum_sha256: checksum::full_sha256(b"any"),
    }
}

#[test]
fn a_plan_is_bounded_before_any_url() {
    let mib5 = MIN_PART_BYTES;
    // Good: a small last part, one small part alone, and exactly 5 GB.
    assert!(Plan::new(mib5 + 1, vec![sized(1, mib5), sized(2, 1)]).is_ok());
    assert!(Plan::new(0, vec![sized(1, 0)]).is_ok());
    let limit = 5_000_000_000;
    let plan = Plan::new(limit, vec![sized(1, limit - mib5), sized(2, mib5)]);
    assert_eq!(plan.map(|p| (p.size(), p.parts().len())), Ok((limit, 2)));

    let over = Plan::new(limit + 1, vec![sized(1, limit + 1)]);
    assert_eq!(
        over,
        Err(PlanError::TooLarge {
            size: limit + 1,
            limit
        })
    );
    assert_eq!(
        over.err().map(|e| e.class()),
        Some("KRISHIV_FILE_TOO_LARGE")
    );
    assert_eq!(
        Plan::new(0, Vec::new()),
        Err(PlanError::PartCount { count: 0 })
    );
    let many: Vec<PartSpec> = (1..=1_001).map(|n| sized(n, 1)).collect();
    assert_eq!(
        Plan::new(1_001, many),
        Err(PlanError::PartCount {
            count: MAX_PLAN_PARTS + 1
        })
    );
    // Numbers run 1..n in order: no 0, no gap, no swap.
    assert_eq!(
        Plan::new(1, vec![sized(0, 1)]),
        Err(PlanError::Numbering {
            index: 1,
            number: 0
        })
    );
    assert_eq!(
        Plan::new(mib5 + 1, vec![sized(1, mib5), sized(3, 1)]),
        Err(PlanError::Numbering {
            index: 2,
            number: 3
        })
    );
    assert_eq!(
        Plan::new(mib5 + 1, vec![sized(2, mib5), sized(1, 1)]),
        Err(PlanError::Numbering {
            index: 1,
            number: 2
        })
    );
    assert_eq!(
        Plan::new(mib5, vec![sized(1, mib5 - 1), sized(2, 1)]),
        Err(PlanError::PartTooSmall {
            number: 1,
            size: mib5 - 1
        })
    );
    assert_eq!(
        Plan::new(5, vec![sized(1, 4)]),
        Err(PlanError::SizeMismatch { sum: 4, size: 5 })
    );
    let bad = PartSpec {
        checksum_sha256: "c3VtCg==".to_owned(),
        ..sized(1, 1)
    };
    let refused = Plan::new(1, vec![bad]);
    assert_eq!(refused, Err(PlanError::Checksum { number: 1 }));
    assert_eq!(
        refused.err().map(|e| e.class()),
        Some("KRISHIV_UPLOAD_PLAN_INVALID")
    );
}

#[tokio::test]
async fn the_start_records_the_plan_and_no_url_is_made_for_an_undeclared_part() -> TestResult {
    let (vol, folder) = setup().await?;
    let started = vol.start(&folder.backend, "a.bin").await?;
    let mut tx = vol.db.store.workspace(vol.org, vol.ws).await?;
    let row = sqlx::query(
        "SELECT upload_size, upload_part_sizes, upload_part_sha256 FROM file_write_handles WHERE id = $1",
    )
    .bind(started.handle.id)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    assert_eq!(row.try_get::<i64, _>("upload_size")?, 3);
    assert_eq!(row.try_get::<Vec<i64>, _>("upload_part_sizes")?, [3]);
    assert_eq!(
        row.try_get::<Vec<String>, _>("upload_part_sha256")?,
        [checksum::full_sha256(b"abc")]
    );
    let at = vol.at(&started);
    for n in [0, 2] {
        let url = uploads::part_url(&vol.db.store, &folder.backend, &at, &vol.asker(), n).await;
        let Err(e) = url else {
            return Err(format!("a URL for undeclared part {n}").into());
        };
        assert!(
            matches!(e, UploadError::Plan(PlanError::Undeclared { number, count: 1 }) if number == n),
            "part {n}: {e:?}"
        );
        assert_eq!(e.class(), Some("KRISHIV_UPLOAD_PLAN_INVALID"));
        let part = vol.part(&folder, &started, n, b"abc").await;
        assert!(
            matches!(part, Err(UploadError::Plan(PlanError::Undeclared { .. }))),
            "part {n} through the proxy: {part:?}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn the_proxy_takes_only_a_part_s_declared_bytes() -> TestResult {
    let (vol, folder) = setup().await?;
    let started = vol.start(&folder.backend, "a.bin").await?;
    // Same size, other bytes; then other sizes.
    for body in [&b"abx"[..], b"ab", b"abcd"] {
        let part = vol.part(&folder, &started, 1, body).await;
        assert!(
            matches!(
                part,
                Err(UploadError::Plan(PlanError::PartMismatch { number: 1 }))
            ),
            "{body:?}: {part:?}"
        );
    }
    let parts = vec![vol.part(&folder, &started, 1, b"abc").await?];
    let done = uploads::complete(
        &vol.db.store,
        &folder.backend,
        &vol.at(&started),
        &vol.asker(),
        &parts,
    )
    .await?;
    assert_eq!(done.version_seq, 1);
    Ok(())
}

#[tokio::test]
async fn an_upload_id_needs_its_plan_in_the_table() -> TestResult {
    let (vol, folder) = setup().await?;
    let started = vol.start(&folder.backend, "a.bin").await?;
    let mut tx = vol.db.store.workspace(vol.org, vol.ws).await?;
    let cleared = sqlx::query(
        "UPDATE file_write_handles SET upload_size = NULL, upload_part_sizes = NULL, \
         upload_part_sha256 = NULL WHERE id = $1",
    )
    .bind(started.handle.id)
    .execute(&mut *tx)
    .await;
    assert!(cleared.is_err(), "an upload id with no plan was kept");
    tx.rollback().await?;
    let mut tx = vol.db.store.workspace(vol.org, vol.ws).await?;
    let uneven = sqlx::query(
        "UPDATE file_write_handles SET upload_part_sizes = ARRAY[1, 2]::bigint[] WHERE id = $1",
    )
    .bind(started.handle.id)
    .execute(&mut *tx)
    .await;
    assert!(uneven.is_err(), "two sizes for one checksum were kept");
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn minio_a_part_url_takes_only_the_declared_size() -> TestResult {
    let (vol, _) = setup().await?;
    let minio = Minio::new().await.map_err(ext)?;
    let s3 = minio.sts_backend().map_err(ext)?;
    let started = vol.start(&s3, "a.bin").await?;
    let url = uploads::part_url(&vol.db.store, &s3, &vol.at(&started), &vol.asker(), 1).await?;
    assert!(
        url.headers
            .contains(&("content-length".to_owned(), "3".to_owned())),
        "the URL signs the declared size: {:?}",
        url.headers
    );
    let (longer, _) = put_to(&url, b"abcabc").await.map_err(ext)?;
    assert_eq!(longer, 403, "a body of another size fails the signature");
    let parts = vec![put_by_url(&vol, &s3, &started, 1, b"abc").await?];
    uploads::complete(&vol.db.store, &s3, &vol.at(&started), &vol.asker(), &parts).await?;
    Ok(())
}

#[test]
fn only_people_and_service_principals_upload() {
    assert_eq!(Uploader::of(PrincipalKind::Person), Some(Uploader::Person));
    assert_eq!(
        Uploader::of(PrincipalKind::ServicePrincipal),
        Some(Uploader::ServicePrincipal)
    );
    assert_eq!(Uploader::of(PrincipalKind::Team), None);
    assert_eq!(Uploader::of(PrincipalKind::Agent), None);
}

impl Vol {
    /// Runs one statement on the handle (or other row) `id`.
    async fn run(&self, sql: &'static str, id: Uuid) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(sql).bind(id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Moves the handle's times two days back: it ended (or expired) more than [`staging::STAGING_KEPT`] ago.
    async fn age(&self, handle_id: Uuid) -> TestResult {
        self.run(
            "UPDATE file_write_handles SET created_at = created_at - interval '49 hours', \
                    expires_at = expires_at - interval '49 hours', ended_at = ended_at - interval '49 hours' \
             WHERE id = $1",
            handle_id,
        )
        .await
    }

    /// Sets the handle's end and expiry to the given hours before now (`ended_at` only if the handle ended), so
    /// each of the two times is pinned on its own.
    async fn times(
        &self,
        handle_id: Uuid,
        ended_hours_ago: i32,
        expired_hours_ago: i32,
    ) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "UPDATE file_write_handles SET created_at = clock_timestamp() - interval '100 hours', \
                    ended_at = CASE WHEN ended_at IS NULL THEN NULL \
                                    ELSE clock_timestamp() - $2 * interval '1 hour' END, \
                    expires_at = clock_timestamp() - $3 * interval '1 hour' \
             WHERE id = $1",
        )
        .bind(handle_id)
        .bind(ended_hours_ago)
        .bind(expired_hours_ago)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The volume's `.staging/` folder.
    fn staging(&self) -> String {
        format!("o/{}/w/{}/v/{}/.staging/", self.org, self.ws, self.volume)
    }

    async fn sweep_staging(
        &self,
        folder: &Folder,
        limit: u64,
    ) -> Result<StagingSwept, Box<dyn Error>> {
        Ok(staging::sweep(
            &self.db.store,
            self.org,
            self.ws,
            self.volume,
            &folder.backend,
            limit,
        )
        .await?)
    }
}

impl Folder {
    fn has(&self, key: &str) -> bool {
        self.root.join(key).exists()
    }
}

#[tokio::test]
async fn the_staging_sweep_removes_what_no_handle_needs_a_day_after_it_ended() -> TestResult {
    let (vol, folder) = setup().await?;
    // Void a day ago, with an object a key cut before the void wrote late: removed.
    let old_void = vol.start(&folder.backend, "a.bin").await?;
    uploads::abort(
        &vol.db.store,
        &folder.backend,
        &vol.at(&old_void),
        &vol.asker(),
    )
    .await?;
    folder.put(&old_void.handle.staging_key, b"late")?;
    vol.age(old_void.handle.id).await?;
    // Void just now: kept.
    let new_void = vol.start(&folder.backend, "b.bin").await?;
    uploads::abort(
        &vol.db.store,
        &folder.backend,
        &vol.at(&new_void),
        &vol.asker(),
    )
    .await?;
    folder.put(&new_void.handle.staging_key, b"late")?;
    // Open with no upload id (a crash between the store's start and its record), expired a day ago: its part goes.
    let crashed = vol.start(&folder.backend, "c.bin").await?;
    vol.part(&folder, &crashed, 1, b"abc").await?;
    vol.run(
        "UPDATE file_write_handles SET upload_id = NULL WHERE id = $1",
        crashed.handle.id,
    )
    .await?;
    vol.age(crashed.handle.id).await?;
    // Open with its upload id, expired a day ago: the upload sweep's to abort first, so kept.
    let stale = vol.start(&folder.backend, "d.bin").await?;
    let stale_part = vol.part(&folder, &stale, 1, b"abc").await?;
    vol.age(stale.handle.id).await?;
    // A key naming a handle with no row: removed. A name that is no handle: left.
    let orphan = format!("{}{}", vol.staging(), Uuid::now_v7());
    folder.put(&orphan, b"o")?;
    let foreign = format!("{}notes.txt", vol.staging());
    folder.put(&foreign, b"n")?;

    let swept = vol.sweep_staging(&folder, 100).await?;
    assert_eq!(
        swept,
        StagingSwept {
            removed: 3,
            kept: 2,
            failed: 0,
            foreign: 1
        }
    );
    assert!(!folder.has(&old_void.handle.staging_key));
    assert!(folder.has(&new_void.handle.staging_key));
    assert!(!folder.has(&orphan));
    assert!(folder.has(&foreign));
    // The stale upload is untouched: its completion still finds every part.
    vol.run(
        "UPDATE file_write_handles SET expires_at = clock_timestamp() + interval '1 hour' WHERE id = $1",
        stale.handle.id,
    )
    .await?;
    let parts = vec![stale_part];
    let done = uploads::complete(
        &vol.db.store,
        &folder.backend,
        &vol.at(&stale),
        &vol.asker(),
        &parts,
    )
    .await?;
    assert_eq!(done.version_seq, 1);
    // A second sweep finds nothing more to remove.
    let again = vol.sweep_staging(&folder, 100).await?;
    assert_eq!(again.removed, 0);
    Ok(())
}

#[tokio::test]
async fn the_staging_sweep_keeps_a_committed_object_until_its_version_left_pending_and_the_head_moved()
-> TestResult {
    let (vol, folder) = setup().await?;
    let started = vol.start(&folder.backend, "e.bin").await?;
    let parts = vec![vol.part(&folder, &started, 1, b"abc").await?];
    uploads::complete(
        &vol.db.store,
        &folder.backend,
        &vol.at(&started),
        &vol.asker(),
        &parts,
    )
    .await?;
    let key = started.handle.staging_key.clone();
    let id = started.handle.id;
    // A version not yet copied, a day after its commit: kept.
    vol.age(id).await?;
    let kept = StagingSwept {
        kept: 1,
        ..StagingSwept::default()
    };
    assert_eq!(vol.sweep_staging(&folder, 100).await?, kept);
    // Copied, but the file's head is still the staging key: kept.
    vol.run(
        "UPDATE file_versions SET state = 'copied' WHERE handle_id = $1",
        id,
    )
    .await?;
    assert_eq!(vol.sweep_staging(&folder, 100).await?, kept);
    assert!(folder.has(&key));
    // The head moved to the path and the worker died before its step 4: the backstop removes it.
    vol.run(
        "UPDATE volume_files SET head_object = 'moved' WHERE id = $1",
        started.handle.file_id,
    )
    .await?;
    let swept = vol.sweep_staging(&folder, 100).await?;
    assert_eq!(
        swept,
        StagingSwept {
            removed: 1,
            ..StagingSwept::default()
        }
    );
    assert!(!folder.has(&key));
    Ok(())
}

#[tokio::test]
async fn the_staging_sweep_stops_at_its_limit_and_skips_a_dropped_volume() -> TestResult {
    let (vol, folder) = setup().await?;
    let (one, two) = (
        format!("{}{}", vol.staging(), Uuid::now_v7()),
        format!("{}{}", vol.staging(), Uuid::now_v7()),
    );
    folder.put(&one, b"1")?;
    folder.put(&two, b"2")?;
    let swept = vol.sweep_staging(&folder, 1).await?;
    assert_eq!(
        swept,
        StagingSwept {
            removed: 1,
            kept: 1,
            ..StagingSwept::default()
        }
    );
    assert_ne!(folder.has(&one), folder.has(&two));
    vol.run(
        "UPDATE objects SET deleted_at = now(), purge_after = now() + interval '7 days' WHERE id = $1",
        vol.volume,
    )
    .await?;
    assert_eq!(
        vol.sweep_staging(&folder, 10).await?,
        StagingSwept::default()
    );
    assert!(folder.has(&one) || folder.has(&two));
    Ok(())
}

#[tokio::test]
async fn the_staging_sweep_counts_each_time_on_its_own() -> TestResult {
    let (vol, folder) = setup().await?;
    // Void 49 hours ago, but a key cut before the void may write until its expiry an hour ago: kept.
    let void = vol.start(&folder.backend, "v.bin").await?;
    uploads::abort(&vol.db.store, &folder.backend, &vol.at(&void), &vol.asker()).await?;
    folder.put(&void.handle.staging_key, b"late")?;
    vol.times(void.handle.id, 49, 1).await?;
    // Open with no upload id, expired an hour ago: kept.
    let open = vol.start(&folder.backend, "o.bin").await?;
    vol.run(
        "UPDATE file_write_handles SET upload_id = NULL WHERE id = $1",
        open.handle.id,
    )
    .await?;
    folder.put(&open.handle.staging_key, b"x")?;
    vol.times(open.handle.id, 0, 1).await?;
    // Committed an hour ago, copied and the head moved: kept until a day after the commit.
    let done = vol.start(&folder.backend, "c.bin").await?;
    let parts = vec![vol.part(&folder, &done, 1, b"abc").await?];
    uploads::complete(
        &vol.db.store,
        &folder.backend,
        &vol.at(&done),
        &vol.asker(),
        &parts,
    )
    .await?;
    vol.run(
        "UPDATE file_versions SET state = 'copied' WHERE handle_id = $1",
        done.handle.id,
    )
    .await?;
    vol.run(
        "UPDATE volume_files SET head_object = 'moved' WHERE id = $1",
        done.handle.file_id,
    )
    .await?;
    vol.times(done.handle.id, 1, 0).await?;
    let swept = vol.sweep_staging(&folder, 100).await?;
    assert_eq!(
        swept,
        StagingSwept {
            kept: 3,
            ..StagingSwept::default()
        }
    );
    assert!(folder.has(&void.handle.staging_key));
    assert!(folder.has(&open.handle.staging_key));
    assert!(folder.has(&done.handle.staging_key));
    // The same three a day further on: removed.
    vol.times(void.handle.id, 73, 25).await?;
    vol.times(open.handle.id, 0, 25).await?;
    vol.times(done.handle.id, 25, 0).await?;
    let swept = vol.sweep_staging(&folder, 100).await?;
    assert_eq!(
        swept,
        StagingSwept {
            removed: 3,
            ..StagingSwept::default()
        }
    );
    Ok(())
}

#[tokio::test]
async fn the_staging_sweep_keeps_a_row_less_handle_s_object_its_version_or_file_still_needs()
-> TestResult {
    let (vol, folder) = setup().await?;
    let started = vol.start(&folder.backend, "h.bin").await?;
    let parts = vec![vol.part(&folder, &started, 1, b"abc").await?];
    uploads::complete(
        &vol.db.store,
        &folder.backend,
        &vol.at(&started),
        &vol.asker(),
        &parts,
    )
    .await?;
    let (id, key) = (started.handle.id, started.handle.staging_key.clone());
    // The copy keeps failing past the handle row's 7 days: the row goes, the version stays pending.
    vol.run("DELETE FROM file_write_handles WHERE id = $1", id)
        .await?;
    let kept = StagingSwept {
        kept: 1,
        ..StagingSwept::default()
    };
    assert_eq!(vol.sweep_staging(&folder, 100).await?, kept);
    // Copied, but the file's head is still the staging key: kept.
    vol.run(
        "UPDATE file_versions SET state = 'copied' WHERE handle_id = $1",
        id,
    )
    .await?;
    assert_eq!(vol.sweep_staging(&folder, 100).await?, kept);
    assert!(folder.has(&key));
    // The head moved: nothing needs it.
    vol.run(
        "UPDATE volume_files SET head_object = 'moved' WHERE id = $1",
        started.handle.file_id,
    )
    .await?;
    let swept = vol.sweep_staging(&folder, 100).await?;
    assert_eq!(
        swept,
        StagingSwept {
            removed: 1,
            ..StagingSwept::default()
        }
    );
    assert!(!folder.has(&key));
    Ok(())
}
