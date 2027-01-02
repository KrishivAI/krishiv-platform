// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The loop that calls the file copy worker, on a real Postgres and a folder
//! store.

use std::error::Error;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_catalog::volumes::FilePath;
use krishiv_platform_catalog::volumes::copy_loop::{
    CopyLoop, CopyPass, Drained, DueFile, TASK, drain,
};
use krishiv_platform_catalog::volumes::copy_mark::CopyKeys;
use krishiv_platform_catalog::volumes::copy_worker::CopyError;
use krishiv_platform_catalog::volumes::handles::{self, Cut, Handle, MAX_LIFETIME};
use krishiv_platform_catalog::volumes::{commit_read, files};
use krishiv_platform_ext::storage::folder::FolderBackend;
use krishiv_platform_ext::storage::{
    Copied, CopyDeadline, CopyRequest, KeyGrant, KeyMode, KeyRequest, ObjectEntry, ObjectStat,
    PartSpec, PartUrl, Prefix, StorageBackend, StorageError, StoredPart, UploadedPart,
};
use krishiv_platform_store::clock::{Clock, SystemClock};
use krishiv_platform_testkit::ManualClock;
use tokio::sync::Notify;
use uuid::Uuid;

mod common;

use common::{Folder, TestResult, Vol, volume};

const LEASE: SignedDuration = SignedDuration::from_secs(30);
const TICK: Duration = Duration::from_millis(20);

fn keys() -> Result<Arc<CopyKeys>, Box<dyn Error>> {
    Ok(Arc::new(CopyKeys::new(b"region-copy-key".to_vec(), None)?))
}

/// A started loop over `folder` with its own holder id.
async fn copy_loop(
    v: &Vol,
    folder: &Folder,
    clock: Arc<dyn Clock>,
) -> Result<CopyLoop<FolderBackend>, Box<dyn Error>> {
    let made = CopyLoop::new(
        v.db.store.clone(),
        clock,
        Arc::new(FolderBackend::new(&folder.root)),
        keys()?,
        Uuid::new_v4(),
    )
    .with_timing(LEASE, TICK);
    made.start().await?;
    Ok(made)
}

impl Vol {
    /// A save of `bytes` at `path` on its current token.
    async fn save_at(
        &self,
        folder: &Folder,
        path: &str,
        bytes: &[u8],
    ) -> Result<Handle, Box<dyn Error>> {
        let path = FilePath::new(path)?;
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let token = files::find(&mut tx, self.volume, &path)
            .await?
            .map(|file| file.version_token);
        let cut = Cut {
            volume_id: self.volume,
            path: &path,
            principal_id: self.person,
            if_version: token,
            replace_head: false,
            lifetime: MAX_LIFETIME,
        };
        let handle = handles::cut(&mut tx, &cut).await?;
        tx.commit().await?;
        folder.put(&handle.staging_key, bytes)?;
        commit_read::commit(
            &self.db.store,
            self.org,
            self.ws,
            &folder.backend,
            handle.file_id,
            handle.id,
        )
        .await?;
        Ok(handle)
    }

    async fn delete_at(&self, path: &str) -> TestResult {
        let path = FilePath::new(path)?;
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let file = files::find(&mut tx, self.volume, &path)
            .await?
            .ok_or("no file")?;
        files::delete(&mut tx, self.volume, &path, file.version_token, self.person).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn pending(&self) -> Result<i64, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        Ok(
            sqlx::query_scalar("SELECT count(*) FROM file_versions WHERE state = 'pending'")
                .fetch_one(&mut *tx)
                .await?,
        )
    }

    const fn due(&self, file_id: Uuid) -> DueFile {
        DueFile {
            org_id: self.org,
            workspace_id: self.ws,
            file_id,
        }
    }
}

fn at(folder: &Folder, path: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    Ok(std::fs::read(folder.root.join("w/v/1").join(path))?)
}

/// Fails unless the pass ran to its end with nothing failed; answers how many files it finished.
fn clean(pass: &CopyPass) -> Result<u64, Box<dyn Error>> {
    if pass.standby || pass.lost || !pass.failed.is_empty() {
        return Err(format!("{pass:?}").into());
    }
    Ok(pass.finished)
}

#[tokio::test]
async fn one_pass_runs_every_file_in_order() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    // More files than run at once.
    for n in 0..20 {
        v.save_at(&f, &format!("f{n}"), b"first").await?;
        v.save_at(&f, &format!("f{n}"), format!("last {n}").as_bytes())
            .await?;
    }
    let mut l = copy_loop(&v, &f, Arc::new(SystemClock)).await?;
    assert_eq!(clean(&l.pass().await?)?, 20);
    for n in 0..20 {
        assert_eq!(at(&f, &format!("f{n}"))?, format!("last {n}").as_bytes());
    }
    assert_eq!(v.pending().await?, 0);
    assert_eq!(clean(&l.pass().await?)?, 0);
    Ok(())
}

/// A delete made while the install is held after a restore waits for the release: an undo may still need the bytes.
#[tokio::test]
async fn nothing_runs_while_the_install_is_held() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    v.save_at(&f, "a", b"kept").await?;
    let mut l = copy_loop(&v, &f, Arc::new(SystemClock)).await?;
    assert_eq!(clean(&l.pass().await?)?, 1);
    v.db.hold(Timestamp::now()).await?;
    v.delete_at("a").await?;
    assert!(l.pass().await?.standby);
    assert_eq!(at(&f, "a")?, b"kept");
    v.db.release(Timestamp::now()).await?;
    assert_eq!(clean(&l.pass().await?)?, 1);
    assert!(at(&f, "a").is_err());
    Ok(())
}

/// A new file at a deleted file's path: the delete runs first, whichever of the two the loop was given.
#[tokio::test]
async fn a_blocking_delete_runs_before_the_new_file() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let keys = keys()?;
    let run = |file| drain(&v.db.store, &f.backend, &keys, file);
    let old = v.save_at(&f, "a", b"old").await?.file_id;
    assert_eq!(run(v.due(old)).await?, Drained::Done);
    v.delete_at("a").await?;
    let new = v.save_at(&f, "a", b"new").await?.file_id;
    assert_ne!(old, new);
    assert_eq!(run(v.due(new)).await?, Drained::Done);
    assert_eq!(at(&f, "a")?, b"new");
    assert_eq!(v.pending().await?, 0);
    Ok(())
}

/// The path of a deleted file whose delete is marked not done, with no version left to do it: the new file waits for
/// a later pass instead of looping.
#[tokio::test]
async fn a_delete_that_never_ends_does_not_spin() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let keys = keys()?;
    let old = v.save_at(&f, "a", b"old").await?.file_id;
    v.delete_at("a").await?;
    let new = v.save_at(&f, "a", b"new").await?.file_id;
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    sqlx::query("UPDATE file_versions SET state = 'copied' WHERE file_id = $1")
        .bind(old)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let ended = drain(&v.db.store, &f.backend, &keys, v.due(new)).await?;
    assert_eq!(ended, Drained::Again);
    let mut l = copy_loop(&v, &f, Arc::new(SystemClock)).await?;
    let pass = l.pass().await?;
    assert_eq!((pass.finished, pass.failed.len()), (0, 1), "{pass:?}");
    assert!(pass.failed[0].error.is_none(), "{pass:?}");
    Ok(())
}

/// A file that cannot be copied holds up no other, waits longer each time, and is done once its cause is gone.
#[tokio::test]
async fn a_failed_file_waits_and_holds_up_no_other() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let clock = Arc::new(ManualClock::at(Timestamp::now()));
    let bad = v.save_at(&f, "bad", b"bad").await?;
    v.save_at(&f, "good", b"good").await?;
    f.remove(&bad.staging_key)?;
    let mut l = copy_loop(&v, &f, clock.clone()).await?;
    let pass = l.pass().await?;
    assert_eq!((pass.finished, pass.failed.len()), (1, 1), "{pass:?}");
    let failed = &pass.failed[0];
    assert_eq!((failed.file, failed.attempts), (v.due(bad.file_id), 1));
    assert!(matches!(failed.error, Some(CopyError::StagingGone { .. })));
    assert_eq!(at(&f, "good")?, b"good");
    // Not before its wait is over.
    clock.advance(SignedDuration::from_millis(900));
    assert_eq!(clean(&l.pass().await?)?, 0);
    clock.advance(SignedDuration::from_millis(200));
    assert_eq!(l.pass().await?.failed[0].attempts, 2);
    clock.advance(SignedDuration::from_millis(1100));
    assert_eq!(clean(&l.pass().await?)?, 0);
    f.put(&bad.staging_key, b"bad")?;
    clock.advance(SignedDuration::from_secs(1));
    let pass = l.pass().await?;
    assert_eq!(clean(&pass)?, 1, "{pass:?}");
    assert_eq!(at(&f, "bad")?, b"bad");
    Ok(())
}

/// One worker at a time; one whose lease lapsed while a run was stuck finds it lost and stops, and the other ends the
/// work.
#[tokio::test]
async fn a_lost_lease_ends_the_pass() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let clock = Arc::new(ManualClock::at(Timestamp::now()));
    let file = v.save_at(&f, "a", b"one").await?.file_id;
    let mut first = copy_loop(&v, &f, clock.clone()).await?;
    let mut second = copy_loop(&v, &f, clock.clone()).await?;
    // Holds the file's row, so the first worker's run waits at its record.
    let mut held = v.db.store.workspace(v.org, v.ws).await?;
    sqlx::query("SELECT id FROM volume_files WHERE id = $1 FOR UPDATE")
        .bind(file)
        .execute(&mut *held)
        .await?;
    let stuck = tokio::spawn(async move { first.pass().await });
    let mut check = v.db.store.cross_organization().await?;
    loop {
        let taken: bool =
            sqlx::query_scalar("SELECT holder IS NOT NULL FROM queue_tasks WHERE name = $1")
                .bind(TASK)
                .fetch_one(&mut *check)
                .await?;
        if taken {
            break;
        }
        tokio::time::sleep(TICK).await;
    }
    check.commit().await?;
    assert!(second.pass().await?.standby);
    // The jump may meet a renewal by the first worker, which then keeps its lease: jump again.
    let other = tokio::spawn(async move {
        loop {
            clock.advance(LEASE);
            match second.pass().await {
                Ok(pass) if pass.standby => {}
                ended => return ended,
            }
        }
    });
    let lost = tokio::time::timeout(Duration::from_secs(30), stuck).await???;
    assert!(lost.lost, "{lost:?}");
    held.commit().await?;
    let ended = tokio::time::timeout(Duration::from_secs(30), other).await???;
    assert!(!ended.standby && !ended.lost, "{ended:?}");
    assert_eq!(v.pending().await?, 0);
    assert_eq!(at(&f, "a")?, b"one");
    Ok(())
}

/// Two runs of one file at the same time, as after a lost lease: every version still lands once, in order.
#[tokio::test]
async fn two_runs_of_one_file_do_no_harm() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let keys = keys()?;
    for n in 0..20 {
        let bytes = format!("last {n}");
        v.save_at(&f, "a", b"first").await?;
        let file = v.save_at(&f, "a", bytes.as_bytes()).await?.file_id;
        let run = || drain(&v.db.store, &f.backend, &keys, v.due(file));
        let (one, two) = tokio::join!(run(), run());
        one?;
        two?;
        assert_eq!(run().await?, Drained::Done);
        assert_eq!(at(&f, "a")?, bytes.as_bytes(), "round {n}");
    }
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    let odd: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM file_versions WHERE kind <> 'save' OR state <> 'copied'",
    )
    .fetch_one(&mut *tx)
    .await?;
    assert_eq!(odd, 0);
    Ok(())
}

/// A commit and a delete wake the loop: its tick is far longer than the test waits.
#[tokio::test]
async fn a_commit_and_a_delete_wake_the_loop() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let mut l = copy_loop(&v, &f, Arc::new(SystemClock))
        .await?
        .with_timing(LEASE, Duration::from_secs(600));
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let (seen, mut passes) = tokio::sync::mpsc::unbounded_channel();
    let running = tokio::spawn(async move {
        let shutdown = async {
            let _ = stopped.await;
        };
        l.run(shutdown, |pass| {
            let _ = seen.send(pass.map(|p| p.finished));
        })
        .await;
    });
    // The initial pass runs before any save: it must find nothing, so the commit notification is what wakes the next.
    let initial = tokio::time::timeout(Duration::from_secs(30), passes.recv())
        .await?
        .ok_or("the loop ended")??;
    assert_eq!(initial, 0, "the initial pass finds no file");
    let mut finished = async || -> Result<u64, Box<dyn Error>> {
        loop {
            let pass = tokio::time::timeout(Duration::from_secs(30), passes.recv())
                .await?
                .ok_or("the loop ended")??;
            if pass > 0 {
                return Ok(pass);
            }
        }
    };
    v.save_at(&f, "a", b"one").await?;
    assert_eq!(finished().await?, 1);
    assert_eq!(at(&f, "a")?, b"one");
    v.delete_at("a").await?;
    assert_eq!(finished().await?, 1);
    assert!(!f.root.join("w/v/1/a").exists());
    drop(stop);
    tokio::time::timeout(Duration::from_secs(30), running).await??;
    Ok(())
}

/// A folder store whose first copy runs apart from its caller, as a folder store's file work does, and waits for
/// [`HeldCopy::go`]: it goes on when the future that asked for it is dropped.
struct HeldCopy {
    inner: Arc<FolderBackend>,
    root: PathBuf,
    first: AtomicBool,
    held: Arc<Notify>,
    go: Arc<Notify>,
    /// What the held copy answered.
    answered: Arc<Notify>,
    expired: Arc<AtomicBool>,
    /// Whether a delete's answer is lost, and how many deletes were asked for.
    lose_deletes: AtomicBool,
    deletes: AtomicU32,
}

impl HeldCopy {
    fn new(folder: &Folder) -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(FolderBackend::new(&folder.root)),
            root: folder.root.clone(),
            first: AtomicBool::new(true),
            held: Arc::default(),
            go: Arc::default(),
            answered: Arc::default(),
            expired: Arc::default(),
            lose_deletes: AtomicBool::new(false),
            deletes: AtomicU32::new(0),
        })
    }

    /// Lets the held copy go on, and says whether it was refused for its time.
    async fn release(&self) -> bool {
        self.go.notify_one();
        self.answered.notified().await;
        self.expired.load(Ordering::SeqCst)
    }
}

impl StorageBackend for HeldCopy {
    fn key_mode(&self) -> KeyMode {
        self.inner.key_mode()
    }
    async fn cut_key(&self, request: &KeyRequest) -> Result<KeyGrant, StorageError> {
        self.inner.cut_key(request).await
    }
    async fn list(&self, prefix: &Prefix) -> Result<Vec<ObjectEntry>, StorageError> {
        self.inner.list(prefix).await
    }
    async fn read(&self, key: &Prefix, max: u64) -> Result<Vec<u8>, StorageError> {
        self.inner.read(key, max).await
    }
    async fn stat(&self, key: &Prefix) -> Result<Option<ObjectStat>, StorageError> {
        self.inner.stat(key).await
    }
    async fn sha256(&self, key: &Prefix, max: u64) -> Result<[u8; 32], StorageError> {
        self.inner.sha256(key, max).await
    }

    async fn read_range(
        &self,
        key: &Prefix,
        etag: &str,
        offset: u64,
        len: u64,
    ) -> Result<Vec<u8>, StorageError> {
        self.inner.read_range(key, etag, offset, len).await
    }
    async fn put_new(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        body: Vec<u8>,
    ) -> Result<(), StorageError> {
        self.inner.put_new(request, key, body).await
    }
    async fn delete(&self, key: &Prefix) -> Result<(), StorageError> {
        self.inner.delete(key).await
    }
    async fn delete_match_by(
        &self,
        key: &Prefix,
        etag: &str,
        deadline: Option<&CopyDeadline>,
    ) -> Result<bool, StorageError> {
        self.deletes.fetch_add(1, Ordering::SeqCst);
        if self.lose_deletes.load(Ordering::SeqCst) {
            return Err(StorageError::WriteTimeout {
                key: key.as_str().to_owned(),
            });
        }
        self.inner.delete_match_by(key, etag, deadline).await
    }
    fn late_write_window(&self) -> Duration {
        Duration::from_millis(100)
    }
    async fn copy_with(&self, request: &CopyRequest) -> Result<Copied, StorageError> {
        self.copy_by(request, None).await
    }
    async fn copy_by(
        &self,
        request: &CopyRequest,
        deadline: Option<&CopyDeadline>,
    ) -> Result<Copied, StorageError> {
        if !self.first.swap(false, Ordering::SeqCst) {
            return self.inner.copy_by(request, deadline).await;
        }
        // The copy in flight has the source's bytes already: its object may be removed meanwhile.
        let source = self.inner.read(&request.source, 1 << 20).await?;
        let path = self.root.join(request.source.as_str());
        let (inner, request) = (self.inner.clone(), request.clone());
        let deadline = deadline.cloned();
        let (held, go) = (self.held.clone(), self.go.clone());
        let (answered, expired) = (self.answered.clone(), self.expired.clone());
        let work = tokio::spawn(async move {
            held.notify_one();
            go.notified().await;
            let back = std::fs::write(&path, source);
            assert!(back.is_ok(), "{back:?}");
            let got = inner.copy_by(&request, deadline.as_ref()).await;
            expired.store(
                matches!(got, Err(StorageError::Expired { .. })),
                Ordering::SeqCst,
            );
            answered.notify_one();
            got
        });
        work.await.unwrap_or_else(|_| {
            Err(StorageError::Unsupported {
                what: "a copy that panicked",
                key: String::new(),
            })
        })
    }
    async fn start_upload(
        &self,
        request: &KeyRequest,
        key: &Prefix,
    ) -> Result<String, StorageError> {
        self.inner.start_upload(request, key).await
    }
    async fn part_url(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        upload_id: &str,
        part: &PartSpec,
        expires_secs: u32,
    ) -> Result<PartUrl, StorageError> {
        self.inner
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
        self.inner
            .put_part(request, key, upload_id, part, body)
            .await
    }
    async fn list_parts(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        upload_id: &str,
    ) -> Result<Vec<StoredPart>, StorageError> {
        self.inner.list_parts(request, key, upload_id).await
    }
    async fn complete_upload(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        upload_id: &str,
        parts: &[UploadedPart],
    ) -> Result<(), StorageError> {
        self.inner
            .complete_upload(request, key, upload_id, parts)
            .await
    }
    async fn abort_upload(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        upload_id: &str,
    ) -> Result<(), StorageError> {
        self.inner.abort_upload(request, key, upload_id).await
    }
    fn etag_is_content_sha256(&self) -> bool {
        self.inner.etag_is_content_sha256()
    }
}

/// A loop over [`HeldCopy`] with the lease `lease`.
async fn held_loop(
    v: &Vol,
    held: &Arc<HeldCopy>,
    lease: SignedDuration,
) -> Result<CopyLoop<HeldCopy>, Box<dyn Error>> {
    let made = CopyLoop::new(
        v.db.store.clone(),
        Arc::new(SystemClock),
        held.clone(),
        keys()?,
        Uuid::new_v4(),
    )
    .with_timing(lease, TICK);
    made.start().await?;
    Ok(made)
}

/// A run that is dropped leaves its copy running. The same bytes are saved again meanwhile (X, Y, X): the path has
/// the `ETag` the late copy of Y names, and only the ended lease keeps Y off it.
#[tokio::test]
async fn the_copy_of_a_dropped_run_does_not_land() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let mut next = copy_loop(&v, &f, Arc::new(SystemClock)).await?;
    v.save_at(&f, "a", b"X").await?;
    next.pass().await?;
    v.save_at(&f, "a", b"Y").await?;
    let held = HeldCopy::new(&f);
    let lease = SignedDuration::from_secs(1);
    let mut first = held_loop(&v, &held, lease).await?;
    tokio::select! {
        pass = first.pass() => return Err(format!("the pass ended: {pass:?}").into()),
        () = held.held.notified() => {}
    }
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(next.pass().await?.finished, 1);
    v.save_at(&f, "a", b"X").await?;
    assert_eq!(next.pass().await?.finished, 1);
    assert!(held.release().await, "the late copy was not refused");
    assert_eq!(at(&f, "a")?, b"X");
    Ok(())
}

/// A pass that renews its lease moves the end of the copies it runs: one held past the first end still lands.
#[tokio::test]
async fn a_renewed_lease_lets_a_slow_copy_land() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    v.save_at(&f, "a", b"X").await?;
    let held = HeldCopy::new(&f);
    let lease = SignedDuration::from_secs(1);
    let mut first = held_loop(&v, &held, lease).await?;
    let release = async {
        held.held.notified().await;
        tokio::time::sleep(Duration::from_millis(2500)).await;
        held.release().await
    };
    let (pass, expired) = tokio::join!(first.pass(), release);
    assert!(!expired);
    assert_eq!(pass?.finished, 1);
    assert_eq!(at(&f, "a")?, b"X");
    Ok(())
}

/// A delete whose answer was lost can still happen: the new file that waits for it does not run it again in the
/// same pass, which would clear the path for its own bytes with the first delete still on its way.
#[tokio::test]
async fn a_lost_delete_is_not_run_again_for_the_file_that_waits() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let lost = HeldCopy::new(&f);
    lost.first.store(false, Ordering::SeqCst);
    let mut next = held_loop(&v, &lost, LEASE).await?;
    v.save_at(&f, "a", b"X").await?;
    next.pass().await?;
    v.delete_at("a").await?;
    v.save_at(&f, "a", b"Y").await?;
    lost.lose_deletes.store(true, Ordering::SeqCst);
    let pass = next.pass().await?;
    assert_eq!((pass.finished, pass.failed.len()), (0, 1), "{pass:?}");
    assert_eq!(lost.deletes.load(Ordering::SeqCst), 1);
    assert_eq!(v.pending().await?, 2);
    Ok(())
}
