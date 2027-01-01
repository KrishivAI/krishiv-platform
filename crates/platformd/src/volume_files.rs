// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The volumes' files as `serve` mounts them (DI-1 C3): the store that holds them, their routes and the worker that
//! moves them.
//!
//! **Which store** ([`VolumeStore::from_config`]): the install's object store when it has one
//! ([`crate::object_store`]), else the managed storage root's folder. A folder gives no URLs, so there an upload and
//! a read answer `409`; listing and deleting work. So does an object store with no address people can reach
//! ([`ObjectStoreConfig::public_address`]). With neither, the routes are not mounted ([`leave_out`]).
//! The managed tables stay on the storage root either way, which may be a place in the same bucket. Objects lie at the top of the bucket, under the same
//! keys as below the folder (`o/<org>/...`).
//!
//! **The start does not wait for the store**: one that is down stops neither the start nor the other routes. A store
//! of the install's own ([`ObjectStoreConfig::make_bucket`]) gets its bucket from [`VolumeCopies::run`], tried until it
//! is there; an upload before that is refused by the store. The copy
//! checksum stays off (`krishiv.platform.storage.copyChecksum` is not a setting yet), so there is nothing to probe.
//!
//! **Which keys** ([`StoreKeys`]): with `sts`, every URL is signed with a key cut for its one place, and the key's record
//! is in the database first ([`KeyRecords`]). Listing, copying and deleting use the store's own key in both modes.
//!
//! With `sts` nothing signs a URL until the STS has passed its probe, which [`VolumeCopies::run`] tries until then
//! (`503 KRISHIV_STORAGE_KEYS_NOT_READY`); each failure is logged with what to set.
//!
//! [`VolumeCopies`] must run beside the routes: an uploaded file reaches its path, and a deleted one leaves it, by
//! that worker only. Its marks are made with the install's own key
//! ([`krishiv_platform_store::install::volume_copy_key`]). Over the object store it also runs the sweep that aborts
//! uploads left open for a day ([`UploadSweep`]), the one that clears the staging folders ([`StagingSweep`]), the
//! one that keeps the old versions of versioned volumes ([`VersionKeeper`]) and the one that removes those past the
//! volume's retention ([`VersionTrim`]); a folder takes no uploads and keeps no versions. With a managed storage root
//! in a folder it runs the one that clears the table loads' files ([`LoadSweep`]) over either store: loads bring
//! their source to that root. Over either store it runs the one that ends the shared results past their time and
//! deletes their files ([`ShareSweep`]).

use crate::notebooks_mount::notebook_contents;
use krishiv_platform_notebooks::seams::Contents;
use std::error::Error;
use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use krishiv_platform_api::{ApiRouter, RouteEntry};
use krishiv_platform_catalog::result_shares::files::BackendFiles;
use krishiv_platform_catalog::result_shares::source::ShareSource;
use krishiv_platform_catalog::result_shares::{ResultShares, route as share_route};
use krishiv_platform_catalog::table_loads::runner::{LocalFiles, SourceFiles};
use krishiv_platform_catalog::vended_keys::KeyRecords;
use krishiv_platform_catalog::volumes::copy_loop::{CopyLoop, CopyPass, Failure};
use krishiv_platform_catalog::volumes::copy_mark::CopyKeys;
use krishiv_platform_catalog::volumes::copy_worker::CopyError;
use krishiv_platform_catalog::volumes::credentials_route::ClientKeys;
use krishiv_platform_catalog::volumes::handles::HandleError;
use krishiv_platform_catalog::volumes::keeper::{
    self, KeeperError, KeeperPass, UnkeptVolume, VersionKeeper,
};
use krishiv_platform_catalog::volumes::load_copy::LoadCopyError;
use krishiv_platform_catalog::volumes::load_sweep::{self, LoadPass, LoadSweep, UnsweptLoads};
use krishiv_platform_catalog::volumes::route::{self, Files, mount_files};
use krishiv_platform_catalog::volumes::share_sweep::{
    self, SharePass, ShareSweep, ShareSweepError, UnsweptShares,
};
use krishiv_platform_catalog::volumes::staging::StagingError;
use krishiv_platform_catalog::volumes::staging_sweep::{
    self, StagingPass, StagingSweep, UnsweptVolume,
};
use krishiv_platform_catalog::volumes::upload_sweep::{self, SweepPass, Unswept, UploadSweep};
use krishiv_platform_catalog::volumes::uploads::UploadError;
use krishiv_platform_catalog::volumes::version_trim::{
    self, TrimError, TrimPass, UntrimmedVolume, VersionTrim,
};
use krishiv_platform_ext::storage::folder::FolderBackend;
use krishiv_platform_ext::storage::folder::scratch::ScratchFolders;
use krishiv_platform_ext::storage::{
    KEY_TTL_FLOOR, S3Store, StaticBackend, StorageBackend, StorageError, StsBackend,
};
use krishiv_platform_store::install::volume_copy_key;
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_types::clock::SystemClock;
use uuid::Uuid;

use crate::log_text::log_error;
use crate::managed::StorageRoot;
use crate::member_storage::MemberStorage;
use crate::object_store::{
    KEY_MODE, ObjectStoreConfig, PUBLIC_URL, STS_DIALECT, STS_ROLE_ARN, STS_URL, StoreKeys,
};
use crate::s3_transport::StoreTransport;
use crate::serve::{ServeConfig, ServeError, log, step};
use crate::volume_access::PublicCheck;
use crate::volume_access::volume_check;

/// The waits between two tries to make the bucket, or to probe the STS: the first, doubled up to the second.
pub(crate) const STORE_WAITS: (Duration, Duration) =
    (Duration::from_secs(1), Duration::from_mins(1));

/// The store of the install's volumes.
#[derive(Debug)]
pub enum VolumeStore {
    /// The object store.
    Bucket {
        /// The store, with its one configured key.
        store: Box<S3Store<StoreTransport>>,
        /// What uploads and downloads are signed with.
        keys: StoreKeys,
        /// Whether its bucket is made when it is not there.
        make: bool,
        /// The folder that members share with this process ([`MemberStorage::local_folder`]), for the files of table
        /// loads; `None` for an install without one.
        scratch: Option<ScratchFolders>,
    },
    /// The managed storage root's folder.
    Folder {
        /// The store.
        backend: FolderBackend,
        /// The same folder, for the files of table loads.
        scratch: ScratchFolders,
    },
}

impl fmt::Display for VolumeStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Bucket {
                keys: StoreKeys::Static,
                ..
            } => "the object store, key mode static",
            Self::Bucket {
                keys: StoreKeys::Sts(_),
                ..
            } => "the object store, key mode sts",
            Self::Folder { .. } => "the managed storage root (no uploads: a folder gives no URLs)",
        })
    }
}

/// Takes the files routes and the shared results' out of `entries`, for an install with no [`VolumeStore`].
pub fn leave_out(entries: &mut Vec<&'static RouteEntry>) {
    let mut files = route::entries();
    files.extend(share_route::entries());
    entries.retain(|entry| !files.iter().any(|file| std::ptr::eq(*file, *entry)));
}

impl VolumeStore {
    /// Whether there is a folder of this machine for the files of table loads.
    #[must_use]
    pub const fn has_folder(&self) -> bool {
        match self {
            Self::Bucket { scratch, .. } => scratch.is_some(),
            Self::Folder { .. } => true,
        }
    }

    /// The store `config` gives the volumes; `None` when it names no object store and no storage root.
    ///
    /// # Errors
    /// [`ServeError::Config`] when the object store's settings or its client's TLS set-up are refused.
    pub fn from_config(config: &ServeConfig) -> Result<Option<Self>, ServeError> {
        let root = config.storage_root.as_ref().and_then(StorageRoot::folder);
        if let Some(object_store) = &config.object_store {
            return bucket(object_store, &config.console_url).map(|store| {
                Some(Self::Bucket {
                    store: Box::new(store),
                    keys: object_store.keys.clone(),
                    make: object_store.make_bucket,
                    scratch: MemberStorage::of(config)
                        .ok()
                        .and_then(|storage| storage.local_folder().map(ScratchFolders::new)),
                })
            });
        }
        Ok(root.map(|root| Self::Folder {
            backend: FolderBackend::new(root),
            scratch: ScratchFolders::new(root),
        }))
    }

    /// The object store with its own key, when the volumes are in one: the purge deletes their files with it, in
    /// both key modes.
    #[must_use]
    pub fn object_store(&self) -> Option<Arc<StaticBackend<StoreTransport>>> {
        match self {
            Self::Bucket { store, .. } => Some(Arc::new(StaticBackend::new((**store).clone()))),
            Self::Folder { .. } => None,
        }
    }

    /// Mounts the files routes over this store, and makes the worker that must run beside them.
    ///
    /// # Errors
    /// The install's copy key could not be read or made; [`ServeError::Config`] when the STS's address is refused; [`ServeError::Router`] as
    /// [`mount_files`].
    pub async fn mount<S: Clone + Send + Sync + 'static>(
        self,
        router: ApiRouter<S>,
        store: &Store,
        shares: Arc<dyn ShareSource>,
    ) -> Result<Mounted<S>, ServeError> {
        let key = step("the volumes' copy key", async {
            let mut tx = store.cross_organization().await?;
            let key = volume_copy_key(&mut tx).await?;
            tx.commit().await?;
            Ok(key)
        })
        .await?;
        let keys = CopyKeys::new(key.to_vec(), None)
            .map_err(|e| ServeError::Config(format!("the volumes' copy key: {e}")))?;
        Ok(match self {
            Self::Bucket {
                store: files,
                keys: StoreKeys::Static,
                make,
                scratch,
            } => {
                let to_make = make.then(|| files.clone());
                let backend = Arc::new(StaticBackend::new(*files));
                let sources = scratch.clone().map(|s| source_files(&backend, s));
                let contents = notebook_contents(store, &backend);
                let files = Arc::clone(&backend);
                let (router, work) =
                    BucketWork::over(backend, to_make, scratch, keys, router, store, None)?;
                let router = mount_shares(router, store, shares, &files)?;
                let copies = VolumeCopies::Bucket(Box::new(work));
                Mounted {
                    router,
                    copies,
                    sources,
                    contents,
                }
            }
            Self::Bucket {
                store: files,
                keys: StoreKeys::Sts(sts),
                make,
                scratch,
            } => {
                let to_make = make.then(|| files.clone());
                let client = ClientKeys {
                    holds: Arc::new(volume_check(store)),
                    endpoint: files.public_address(),
                    region: files.region().to_owned(),
                    bucket: files.bucket().to_owned(),
                };
                let records = KeyRecords::start(store.clone());
                let backend = StsBackend::with_recorder(
                    *files,
                    &sts.endpoint,
                    sts.role_arn,
                    KEY_TTL_FLOOR,
                    records,
                )
                .map_err(|e| ServeError::Config(format!("the object store's STS: {e}")))?
                .with_dialect(sts.dialect)
                .after_probe();
                let backend = Arc::new(backend);
                let unprobed = Some(Arc::clone(&backend));
                let sources = scratch.clone().map(|s| source_files(&backend, s));
                let files = Arc::clone(&backend);
                let contents = notebook_contents(store, &backend);
                let (router, work) =
                    BucketWork::over(backend, to_make, scratch, keys, router, store, Some(client))?;
                let router = mount_shares(router, store, shares, &files)?;
                let work = Box::new(work);
                Mounted {
                    router,
                    copies: VolumeCopies::StsBucket { work, unprobed },
                    sources,
                    contents,
                }
            }
            Self::Folder { backend, scratch } => {
                let backend = Arc::new(backend);
                let sources = source_files(&backend, scratch.clone());
                let loads = Box::new(load_sweep(&backend, scratch, store));
                let ended = Box::new(share_sweep(&backend, store));
                let router = mount_shares(router, store, shares, &backend)?;
                let contents = notebook_contents(store, &backend);
                let (router, copies) = over(backend, keys, router, store, None)?;
                let copies = VolumeCopies::Folder {
                    copies: Box::new(copies),
                    loads,
                    shares: ended,
                };
                Mounted {
                    router,
                    copies,
                    sources: Some(sources),
                    contents,
                }
            }
        })
    }
}

/// What [`VolumeStore::mount`] makes.
pub struct Mounted<S> {
    /// The router with the files routes.
    pub router: ApiRouter<S>,
    /// The worker that must run beside them.
    pub copies: VolumeCopies,
    /// The files of table loads, when this process has a folder to bring them to.
    pub sources: Option<Arc<dyn SourceFiles>>,
    /// The bytes of notebook files, for the relay.
    pub contents: Arc<dyn Contents>,
}

impl<S> std::fmt::Debug for Mounted<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mounted")
            .field("copies", &self.copies)
            .finish_non_exhaustive()
    }
}

fn bucket(
    config: &ObjectStoreConfig,
    console_url: &str,
) -> Result<S3Store<StoreTransport>, ServeError> {
    let store = config.open("")?;
    match config.public_address(console_url) {
        Some(address) => store
            .with_public_endpoint(address)
            .map_err(|e| ServeError::Config(format!("the object store: {e}"))),
        None => {
            log(
                "volume_urls_unavailable",
                &format!(
                    "no uploads to volumes and no downloads: {PUBLIC_URL} is not set to an address people reach"
                ),
            );
            Ok(store)
        }
    }
}

fn over<S, B>(
    backend: Arc<B>,
    keys: CopyKeys,
    router: ApiRouter<S>,
    store: &Store,
    client: Option<ClientKeys>,
) -> Result<(ApiRouter<S>, CopyLoop<B>), ServeError>
where
    S: Clone + Send + Sync + 'static,
    B: StorageBackend + 'static,
{
    let holds = Arc::new(PublicCheck::new(store));
    let mut files = Files::new(store.clone(), Arc::clone(&backend), holds);
    if let Some(client) = client {
        files = files.with_keys(client);
    }
    let router = mount_files(router, &files)?;
    let copies = CopyLoop::new(
        store.clone(),
        Arc::new(SystemClock),
        backend,
        Arc::new(keys),
        Uuid::new_v4(),
    );
    Ok((router, copies))
}

/// The files of table loads, brought from `backend` to the folder `scratch`.
fn source_files<B: StorageBackend + 'static>(
    backend: &Arc<B>,
    scratch: ScratchFolders,
) -> Arc<dyn SourceFiles> {
    Arc::new(LocalFiles::new(Arc::clone(backend), scratch))
}

/// Mounts the routes of shared results, whose files `backend` keeps and whose rows `source` reads.
fn mount_shares<S, B>(
    router: ApiRouter<S>,
    store: &Store,
    source: Arc<dyn ShareSource>,
    backend: &Arc<B>,
) -> Result<ApiRouter<S>, ServeError>
where
    S: Clone + Send + Sync + 'static,
    B: StorageBackend + 'static,
{
    let files = Arc::new(BackendFiles::new(Arc::clone(backend)));
    let shares = ResultShares::new(store.clone(), Arc::new(SystemClock), source, files);
    Ok(share_route::mount_result_shares(router, &shares)?)
}

fn share_sweep<B: StorageBackend>(backend: &Arc<B>, store: &Store) -> ShareSweep<B> {
    ShareSweep::new(
        store.clone(),
        Arc::new(SystemClock),
        Arc::clone(backend),
        Uuid::new_v4(),
    )
}

fn load_sweep<B: StorageBackend>(
    backend: &Arc<B>,
    scratch: ScratchFolders,
    store: &Store,
) -> LoadSweep<B> {
    LoadSweep::new(
        store.clone(),
        Arc::new(SystemClock),
        Arc::clone(backend),
        scratch,
        Uuid::new_v4(),
    )
}

/// The copy worker over an object store, with its sweeps.
#[derive(Debug)]
pub struct BucketWork<B> {
    copies: CopyLoop<B>,
    /// The sweep of uploads nobody completed.
    sweep: UploadSweep<B>,
    /// The sweep of the staging folders.
    staging: StagingSweep<B>,
    /// The keeper of old versions.
    versions: VersionKeeper<B>,
    /// The trim of versions past their retention.
    trim: VersionTrim<B>,
    /// The sweep of the shared results.
    shares: Box<ShareSweep<B>>,
    /// The sweep of the table loads' files; `None` without a managed storage root.
    loads: Option<Box<LoadSweep<B>>>,
    /// The store whose bucket is still to be made; `None` when the bucket is the administrator's.
    to_make: Option<Box<S3Store<StoreTransport>>>,
}

impl<B: StorageBackend + 'static> BucketWork<B> {
    /// Mounts the files routes over `backend` and makes the work beside them.
    fn over<S: Clone + Send + Sync + 'static>(
        backend: Arc<B>,
        to_make: Option<Box<S3Store<StoreTransport>>>,
        scratch: Option<ScratchFolders>,
        keys: CopyKeys,
        router: ApiRouter<S>,
        store: &Store,
        client: Option<ClientKeys>,
    ) -> Result<(ApiRouter<S>, Self), ServeError> {
        let sweep = UploadSweep::new(
            store.clone(),
            Arc::new(SystemClock),
            Arc::clone(&backend),
            Uuid::new_v4(),
        );
        let staging = StagingSweep::new(
            store.clone(),
            Arc::new(SystemClock),
            Arc::clone(&backend),
            Uuid::new_v4(),
        );
        let versions = VersionKeeper::new(
            store.clone(),
            Arc::new(SystemClock),
            Arc::clone(&backend),
            Uuid::new_v4(),
        );
        // No Git module is built into this process yet. The one that is must pass it with `with_git`, or the trim
        // removes the versions it holds.
        let trim = VersionTrim::new(
            store.clone(),
            Arc::new(SystemClock),
            Arc::clone(&backend),
            Uuid::new_v4(),
        );
        let shares = Box::new(share_sweep(&backend, store));
        let loads = scratch.map(|s| Box::new(load_sweep(&backend, s, store)));
        let (router, copies) = over(backend, keys, router, store, client)?;
        let work = Self {
            copies,
            sweep,
            staging,
            versions,
            trim,
            shares,
            loads,
            to_make,
        };
        Ok((router, work))
    }

    async fn start(&self) -> Result<(), StoreError> {
        self.copies.start().await?;
        self.sweep.start().await?;
        self.staging.start().await?;
        self.versions.start().await?;
        self.trim.start().await?;
        self.shares.start().await?;
        match &self.loads {
            Some(loads) => loads.start().await,
            None => Ok(()),
        }
    }

    async fn run(&mut self, shutdown: impl Future<Output = ()>) {
        let store = self.to_make.take();
        // Beside the worker, not before it: a key that may not make buckets still copies into one that is there.
        let making = async {
            if let Some(store) = store {
                make_bucket(&store).await;
            }
            std::future::pending::<()>().await;
        };
        let loading = async {
            match &mut self.loads {
                Some(loads) => loads.run(report_loads).await,
                None => std::future::pending().await,
            }
        };
        // Boxed: held inline, the loops' futures make every frame above this one large enough that a debug build
        // overflows a thread's default stack.
        tokio::select! {
            () = Box::pin(self.copies.run(shutdown, report)) => {}
            () = Box::pin(self.sweep.run(report_sweep)) => {}
            () = Box::pin(self.staging.run(report_staging)) => {}
            () = Box::pin(self.versions.run(report_keeper)) => {}
            () = Box::pin(self.trim.run(report_trim)) => {}
            () = Box::pin(self.shares.run(report_shares)) => {}
            () = loading => {}
            () = making => {}
        }
    }
}

/// The store with keys from its STS.
type KeyCutter = StsBackend<StoreTransport, KeyRecords>;

/// The copy worker of a [`VolumeStore`], and its sweeps.
#[derive(Debug)]
pub enum VolumeCopies {
    /// Over the object store with its one key.
    Bucket(Box<BucketWork<StaticBackend<StoreTransport>>>),
    /// Over the object store with keys from its STS.
    StsBucket {
        /// The worker and the sweeps.
        work: Box<BucketWork<KeyCutter>>,
        /// The cutter until its probe has passed.
        unprobed: Option<Arc<KeyCutter>>,
    },
    /// Over the folder.
    Folder {
        /// The worker.
        copies: Box<CopyLoop<FolderBackend>>,
        /// The sweep of the table loads' files.
        loads: Box<LoadSweep<FolderBackend>>,
        /// The sweep of the shared results.
        shares: Box<ShareSweep<FolderBackend>>,
    },
}

impl VolumeCopies {
    /// Makes the queue rows of the worker and the sweeps if they are missing.
    ///
    /// # Errors
    /// The database.
    pub async fn start(&self) -> Result<(), StoreError> {
        match self {
            Self::Bucket(work) => work.start().await,
            Self::StsBucket { work, .. } => work.start().await,
            Self::Folder {
                copies,
                loads,
                shares,
            } => {
                copies.start().await?;
                loads.start().await?;
                shares.start().await
            }
        }
    }

    /// Runs the worker until `shutdown` resolves; each file it could not move is logged and tried again. Beside it
    /// the uploads left open are aborted, the staging folders and the table loads' files are cleared, old versions are
    /// kept and the install's own bucket is made.
    pub async fn run(&mut self, shutdown: impl Future<Output = ()>) {
        match self {
            Self::Bucket(work) => Box::pin(work.run(shutdown)).await,
            Self::StsBucket { work, unprobed } => {
                let cutter = unprobed.take();
                let probing = async {
                    if let Some(cutter) = cutter {
                        probe_keys(&cutter).await;
                    }
                    std::future::pending::<()>().await;
                };
                tokio::select! {
                    () = Box::pin(work.run(shutdown)) => {}
                    () = probing => {}
                }
            }
            Self::Folder {
                copies,
                loads,
                shares,
            } => {
                tokio::select! {
                    () = copies.run(shutdown, report) => {}
                    () = loads.run(report_loads) => {}
                    () = Box::pin(shares.run(report_shares)) => {}
                }
            }
        }
    }
}

/// Makes the bucket, trying until the store says it is there; each failure is logged.
async fn make_bucket(store: &S3Store<StoreTransport>) {
    let (mut wait, longest) = STORE_WAITS;
    loop {
        match store.make_bucket().await {
            Ok(true) => return log("volume_bucket_made", "the object store's bucket is made"),
            Ok(false) => return,
            Err(e) => log(
                "volume_bucket_failed",
                &format!(
                    "the object store's bucket is not made, next try in {} s: {}",
                    wait.as_secs(),
                    storage_cause(&e)
                ),
            ),
        }
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(longest);
    }
}

/// Probes the STS until it passes; each failure is logged with what to look at.
async fn probe_keys(cutter: &KeyCutter) {
    let (mut wait, longest) = STORE_WAITS;
    loop {
        match cutter.probe().await {
            Ok(()) => return log("volume_keys_ready", "the object store's STS cuts keys"),
            Err(e) => log(
                "volume_keys_not_ready",
                &not_ready("no uploads to volumes and no downloads", &e, wait),
            ),
        }
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(longest);
    }
}

/// What is missing (`lost`) while no keys are cut, why, and the settings that decide it.
pub(crate) fn not_ready(lost: &str, error: &StorageError, wait: Duration) -> String {
    let cause = match error {
        StorageError::StartProbe { source, .. } => storage_cause(source),
        other => storage_cause(other),
    };
    format!(
        "{lost}, next try in {} s: {cause}. Check {STS_URL}, {STS_ROLE_ARN} and \
         {STS_DIALECT} (minio for MinIO), or set {KEY_MODE} to static for one shared key",
        wait.as_secs()
    )
}

/// Logs what went wrong in a pass.
fn report(pass: Result<CopyPass, StoreError>) {
    match pass {
        Err(e) => log_error("volume_copies_failed", None, &e),
        Ok(pass) => pass.failed.iter().for_each(report_file),
    }
}

/// Logs what went wrong in a pass of the upload sweep.
fn report_sweep(pass: Result<SweepPass, StoreError>) {
    match pass {
        Err(e) => log_error("volume_upload_sweep_failed", None, &e),
        Ok(pass) => pass.unswept.iter().for_each(report_unswept),
    }
}

/// Logs a workspace with uploads left, by its id.
fn report_unswept(left: &Unswept) {
    const EVENT: &str = "volume_uploads_not_aborted";
    let context = format!("workspace {}", left.workspace_id);
    let driver: &(dyn Error + 'static) = match &left.error {
        Some(UploadError::Store(e)) => e,
        Some(UploadError::Handle(HandleError::Store(e))) => e,
        _ => return log(EVENT, &format!("{context}: {}", left_open(left))),
    };
    log_error(EVENT, Some(&context), driver);
}

/// Why uploads were left, in words that hold no key of the store.
fn left_open(left: &Unswept) -> String {
    match &left.error {
        Some(_) => "an upload's row names no place in the store".to_owned(),
        None => format!(
            "the store did not abort {} of its uploads, next try in {} min",
            left.failed,
            upload_sweep::PERIOD.as_mins()
        ),
    }
}

/// Logs what went wrong in a pass of the staging sweep: one line for all its volumes, as a store that is down fails
/// each of them.
fn report_staging(pass: Result<StagingPass, StoreError>) {
    const EVENT: &str = "volume_staging_not_cleared";
    let pass = match pass {
        Err(e) => return log_error("volume_staging_sweep_failed", None, &e),
        Ok(pass) => pass,
    };
    let Some(first) = pass.unswept.first() else {
        return;
    };
    let (text, driver) = not_cleared(&pass.unswept, first);
    match driver {
        Some(driver) => log_error(EVENT, Some(&text), driver),
        None => log(EVENT, &text),
    }
}

/// What to say of the volumes left, in words that hold no key of the store, and the database's error if that stopped
/// the first one.
fn not_cleared<'a>(
    all: &[UnsweptVolume],
    first: &'a UnsweptVolume,
) -> (String, Option<&'a (dyn Error + 'static)>) {
    let context = format!(
        "volumes left: {}, the first is volume {} workspace {}",
        all.len(),
        first.volume_id,
        first.workspace_id
    );
    match &first.error {
        Some(StagingError::Store(e)) => (context, Some(e)),
        Some(StagingError::Db(e)) => (context, Some(e)),
        Some(StagingError::Storage(e)) => (format!("{context}: {}", storage_cause(e)), None),
        None => (
            format!(
                "{context}: the store did not delete {} of its objects, next try in {} h",
                first.failed,
                staging_sweep::PERIOD.as_hours()
            ),
            None,
        ),
    }
}

/// Logs what went wrong in a pass of the version keeper: one line for all its volumes, as a store that is down fails
/// each of them.
fn report_keeper(pass: Result<KeeperPass, StoreError>) {
    const EVENT: &str = "volume_versions_not_kept";
    let pass = match pass {
        Err(e) => return log_error("volume_version_keeper_failed", None, &e),
        Ok(pass) => pass,
    };
    let Some(first) = pass.unkept.first() else {
        return;
    };
    let (text, driver) = not_kept(&pass.unkept, first);
    match driver {
        Some(driver) => log_error(EVENT, Some(&text), driver),
        None => log(EVENT, &text),
    }
}

/// Logs what went wrong in a pass of the version trim: one line for all its volumes.
fn report_trim(pass: Result<TrimPass, StoreError>) {
    const EVENT: &str = "volume_versions_not_trimmed";
    let pass = match pass {
        Err(e) => return log_error("volume_version_trim_failed", None, &e),
        Ok(pass) => pass,
    };
    let Some(first) = pass.untrimmed.first() else {
        return;
    };
    let (text, driver) = not_trimmed(&pass.untrimmed, first);
    match driver {
        Some(driver) => log_error(EVENT, Some(&text), driver),
        None => log(EVENT, &text),
    }
}

/// What to say of the volumes not wholly trimmed.
fn not_trimmed<'a>(
    all: &[UntrimmedVolume],
    first: &'a UntrimmedVolume,
) -> (String, Option<&'a (dyn Error + 'static)>) {
    let context = format!(
        "volumes left: {}, the first is volume {} workspace {}",
        all.len(),
        first.volume_id,
        first.workspace_id
    );
    match &first.error {
        Some(TrimError::Store(e)) => (context, Some(e)),
        Some(TrimError::Db(e)) => (context, Some(e)),
        Some(TrimError::Git(e)) => (context, Some(e)),
        None => (
            format!(
                "{context}: the store did not delete {} of its versions, next try in {} h",
                first.failed,
                version_trim::PERIOD.as_hours()
            ),
            None,
        ),
    }
}

/// Logs what went wrong in a pass of the shared results' sweep: one line for all its workspaces.
fn report_shares(pass: Result<SharePass, StoreError>) {
    const EVENT: &str = "result_share_files_not_cleared";
    let pass = match pass {
        Err(e) => return log_error("result_share_sweep_failed", None, &e),
        Ok(pass) => pass,
    };
    let Some(first) = pass.unswept.first() else {
        return;
    };
    let (text, driver) = shares_left(&pass.unswept, first);
    match driver {
        Some(driver) => log_error(EVENT, Some(&text), driver),
        None => log(EVENT, &text),
    }
}

/// What to say of the workspaces left, and the database's error if that stopped the first one.
fn shares_left<'a>(
    all: &[UnsweptShares],
    first: &'a UnsweptShares,
) -> (String, Option<&'a (dyn Error + 'static)>) {
    let context = format!(
        "workspaces left: {}, the first is {}, files not removed there: {}, next try in {} min",
        all.len(),
        first.workspace_id,
        first.failed,
        share_sweep::PERIOD.as_mins()
    );
    match &first.error {
        Some(ShareSweepError::Store(e)) => (context, Some(e)),
        Some(ShareSweepError::Storage(e)) => (format!("{context}: {}", storage_cause(e)), None),
        None => (context, None),
    }
}

/// Logs what went wrong in a pass of the table loads' sweep: one line for all its workspaces.
fn report_loads(pass: Result<LoadPass, StoreError>) {
    const EVENT: &str = "table_load_files_not_cleared";
    let pass = match pass {
        Err(e) => return log_error("table_load_sweep_failed", None, &e),
        Ok(pass) => pass,
    };
    let Some(first) = pass.unswept.first() else {
        return;
    };
    let (text, driver) = loads_left(&pass.unswept, first);
    match driver {
        Some(driver) => log_error(EVENT, Some(&text), driver),
        None => log(EVENT, &text),
    }
}

/// What to say of the volumes whose versions are not all kept, as [`not_cleared`] says it of staging folders.
fn not_kept<'a>(
    all: &[UnkeptVolume],
    first: &'a UnkeptVolume,
) -> (String, Option<&'a (dyn Error + 'static)>) {
    let context = format!(
        "volumes left: {}, the first is volume {} workspace {}",
        all.len(),
        first.volume_id,
        first.workspace_id
    );
    match &first.error {
        Some(KeeperError::Store(e)) => (context, Some(e)),
        Some(KeeperError::Db(e)) => (context, Some(e)),
        Some(KeeperError::Storage(e)) => (format!("{context}: {}", storage_cause(e)), None),
        None => (
            format!(
                "{context}: the store did not copy {} of its versions, next try in {} h",
                first.failed,
                keeper::PERIOD.as_hours()
            ),
            None,
        ),
    }
}

/// What to say of the workspaces left, and the database's error if that stopped the first one.
fn loads_left<'a>(
    all: &[UnsweptLoads],
    first: &'a UnsweptLoads,
) -> (String, Option<&'a (dyn Error + 'static)>) {
    let context = format!(
        "workspaces left: {}, the first is {}, files not removed there: {}, next try in {} h",
        all.len(),
        first.workspace_id,
        first.failed,
        load_sweep::PERIOD.as_hours()
    );
    match &first.error {
        LoadCopyError::Store(e) => (context, Some(e)),
        LoadCopyError::Storage(e) => (format!("{context}: {}", storage_cause(e)), None),
        other => (format!("{context}: {other}"), None),
    }
}

/// Logs one file's failure by the file's id: a key of the store holds the file's path, which is the customer's.
fn report_file(failure: &Failure) {
    const EVENT: &str = "volume_copy_failed";
    let context = format!(
        "file {} workspace {} attempt {}",
        failure.file.file_id, failure.file.workspace_id, failure.attempts
    );
    // The database's two are logged as themselves: `CopyError` passes their text on without naming them as its
    // source, and the driver's words are taken out only of an error that does.
    let driver: &(dyn Error + 'static) = match &failure.error {
        Some(CopyError::Store(e)) => e,
        Some(CopyError::Db(e)) => e,
        other => return log(EVENT, &format!("{context}: {}", cause(other.as_ref()))),
    };
    log_error(EVENT, Some(&context), driver);
}

/// Why a file was not moved, in words that hold no key of the store.
fn cause(error: Option<&CopyError>) -> String {
    match error {
        None => "not finished".to_owned(),
        Some(CopyError::Storage(e)) => storage_cause(e),
        Some(CopyError::StagingGone { .. }) => "its staging object is gone".to_owned(),
        Some(CopyError::Raced { .. }) => "another writer kept changing its path".to_owned(),
        Some(_) => "not a change this worker makes".to_owned(),
    }
}

/// The store's failure, in words that hold no key of it.
pub(crate) fn storage_cause(storage: &StorageError) -> String {
    let storage = match storage {
        StorageError::WriteUnknown { source, .. } => source,
        other => other,
    };
    match storage {
        StorageError::Refused {
            operation,
            status,
            code,
            ..
        } => format!("the store refused {operation}: HTTP {status} {code}"),
        StorageError::BadResponse {
            operation, reason, ..
        } => format!("the store's answer to {operation} cannot be read: {reason}"),
        StorageError::Io { source, .. } => format!("the store: {}", source.kind()),
        StorageError::WriteTimeout { .. } => "the store did not answer in time".to_owned(),
        StorageError::KeyTimeout { .. } => "a key for the store was not cut in time".to_owned(),
        StorageError::SourceChanged { .. } => "its staging object was changed".to_owned(),
        StorageError::TooManyCuts { .. } => "too many new keys were asked for at once".to_owned(),
        StorageError::NotRecorded { .. } => "the key's record could not be written".to_owned(),
        _ => "the store cannot do what is asked of it".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uploads_left_open_are_told_without_the_files_path() {
        let mut left = Unswept {
            org_id: Uuid::nil(),
            workspace_id: Uuid::nil(),
            failed: 2,
            error: None,
        };
        assert_eq!(
            left_open(&left),
            "the store did not abort 2 of its uploads, next try in 10 min"
        );
        left.error = Some(UploadError::Storage(StorageError::WriteTimeout {
            key: "o/1/w/2/v/3/.staging/salaries".to_owned(),
        }));
        assert_eq!(
            left_open(&left),
            "an upload's row names no place in the store"
        );
        report_sweep(Ok(SweepPass {
            unswept: vec![left],
            ..SweepPass::default()
        }));
    }

    #[test]
    fn staging_folders_left_are_told_in_one_line_without_a_key() {
        let left = |failed, error| UnsweptVolume {
            org_id: Uuid::nil(),
            workspace_id: Uuid::nil(),
            volume_id: Uuid::nil(),
            failed,
            error,
        };
        let id = Uuid::nil();
        let told = |all: &[UnsweptVolume]| {
            let (text, driver) = not_cleared(all, &all[0]);
            (text, driver.is_some())
        };
        let start = format!("volumes left: 2, the first is volume {id} workspace {id}");
        let down = || {
            StagingError::Storage(StorageError::WriteTimeout {
                key: "o/1/w/2/v/3/.staging/salaries".to_owned(),
            })
        };
        assert_eq!(
            told(&[left(0, Some(down())), left(1, None)]),
            (format!("{start}: the store did not answer in time"), false)
        );
        assert_eq!(
            told(&[left(3, None), left(1, None)]),
            (
                format!("{start}: the store did not delete 3 of its objects, next try in 6 h"),
                false
            )
        );
        let db = || StagingError::Db(sqlx::Error::PoolClosed);
        assert_eq!(told(&[left(0, Some(db())), left(1, None)]), (start, true));
        for unswept in [vec![], vec![left(3, None)], vec![left(0, Some(db()))]] {
            report_staging(Ok(StagingPass {
                unswept,
                ..StagingPass::default()
            }));
        }
        report_staging(Err(StoreError::Database(sqlx::Error::PoolClosed)));
    }

    #[test]
    fn versions_not_kept_are_told_in_one_line_without_a_key() {
        let left = |failed, error| UnkeptVolume {
            org_id: Uuid::nil(),
            workspace_id: Uuid::nil(),
            volume_id: Uuid::nil(),
            failed,
            error,
        };
        let id = Uuid::nil();
        let told = |all: &[UnkeptVolume]| {
            let (text, driver) = not_kept(all, &all[0]);
            (text, driver.is_some())
        };
        let start = format!("volumes left: 1, the first is volume {id} workspace {id}");
        let down = KeeperError::Storage(StorageError::WriteTimeout {
            key: "o/1/w/2/v/3/files/salaries.csv".to_owned(),
        });
        assert_eq!(
            told(&[left(0, Some(down))]),
            (format!("{start}: the store did not answer in time"), false)
        );
        assert_eq!(
            told(&[left(3, None)]),
            (
                format!("{start}: the store did not copy 3 of its versions, next try in 24 h"),
                false
            )
        );
        for error in [
            KeeperError::Db(sqlx::Error::PoolClosed),
            KeeperError::Store(StoreError::Database(sqlx::Error::PoolClosed)),
        ] {
            assert_eq!(told(&[left(0, Some(error))]), (start.clone(), true));
        }
        for unkept in [vec![], vec![left(3, None)]] {
            report_keeper(Ok(KeeperPass {
                unkept,
                ..KeeperPass::default()
            }));
        }
        report_keeper(Err(StoreError::Database(sqlx::Error::PoolClosed)));
    }

    #[test]
    fn load_files_left_are_told_in_one_line() {
        let left = |error| UnsweptLoads {
            org_id: Uuid::nil(),
            workspace_id: Uuid::nil(),
            failed: 2,
            error,
        };
        let told = |error| {
            let all = [left(error)];
            let (text, driver) = loads_left(&all, &all[0]);
            (text, driver.is_some())
        };
        let start = format!(
            "workspaces left: 1, the first is {}, files not removed there: 2, next try in 1 h",
            Uuid::nil()
        );
        let down = LoadCopyError::Storage(StorageError::WriteTimeout {
            key: "o/1/w/2/.load/3".to_owned(),
        });
        assert_eq!(
            told(down),
            (format!("{start}: the store did not answer in time"), false)
        );
        let db = || LoadCopyError::Store(StoreError::Database(sqlx::Error::PoolClosed));
        assert_eq!(told(db()), (start.clone(), true));
        assert_eq!(
            told(LoadCopyError::Absent),
            (format!("{start}: no such file"), false)
        );
        for unswept in [vec![], vec![left(db())], vec![left(LoadCopyError::Absent)]] {
            report_loads(Ok(LoadPass {
                unswept,
                ..LoadPass::default()
            }));
        }
        report_loads(Err(StoreError::Database(sqlx::Error::PoolClosed)));
    }

    #[test]
    fn a_failure_is_told_without_the_files_path() {
        let key = || "o/1/w/2/v/3/files/salaries.csv".to_owned();
        let refused = StorageError::Refused {
            operation: "HeadObject",
            key: key(),
            status: 403,
            code: "AccessDenied".to_owned(),
        };
        let told = [
            CopyError::Storage(StorageError::WriteUnknown {
                key: key(),
                source: Box::new(refused),
            }),
            CopyError::Storage(StorageError::Io {
                key: key(),
                source: std::io::ErrorKind::ConnectionRefused.into(),
            }),
            CopyError::Storage(StorageError::BadResponse {
                operation: "CopyObject",
                key: key(),
                reason: "no ETag",
            }),
            CopyError::Storage(StorageError::WriteTimeout { key: key() }),
            CopyError::Storage(StorageError::SourceChanged { key: key() }),
            CopyError::Storage(StorageError::SourceGone { key: key() }),
            CopyError::Storage(StorageError::NotRecorded {
                prefix: key(),
                source: key().into(),
            }),
            CopyError::StagingGone { key: key() },
            CopyError::Raced { key: key() },
            CopyError::Unsupported {
                kind: "rename".to_owned(),
            },
        ]
        .map(|e| cause(Some(&e)));
        for text in &told {
            assert!(!text.contains("salaries"), "{text}");
        }
        assert_eq!(
            told[0],
            "the store refused HeadObject: HTTP 403 AccessDenied"
        );
        assert_eq!(told[1], "the store: connection refused");
        assert_eq!(cause(None), "not finished");
    }
}
