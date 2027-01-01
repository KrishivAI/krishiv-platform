// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What holds the managed tables: the root's folder, or a prefix in the bucket of the install's object store.
//!
//! **In a bucket**, reads and the sample install's copies use the store's own key. A commit's metadata file is
//! written under the key mode's key ([`StoreKeys`]): the one shared key, or with `sts` a key cut for this one table,
//! whose record is in the database first ([`KeyRecords`]). Nothing is committed with `sts` until the STS has passed
//! its probe, which runs beside the routes and is tried until then; each failure is logged with what to set.
//!
//! The STS takes only public ids, so that mode looks up what kind of principal commits. Folder and `static` name
//! the raw ids: no one reads them there.

use std::sync::{Arc, Weak};

use krishiv_platform_catalog::iceberg::commit::route::WriteError;
use krishiv_platform_catalog::iceberg::commit::swap::Committer;
use krishiv_platform_catalog::iceberg::keys::{
    Asker, KeyAsk, KeyError, StorePlace, TableKey, granted,
};
use krishiv_platform_catalog::vended_keys::KeyRecords;
use krishiv_platform_ext::storage::folder::FolderBackend;
use krishiv_platform_ext::storage::{
    AccessMode, Caller as StorageCaller, KEY_TTL_FLOOR, KeyRequest, Prefix, S3Store, StaticBackend,
    StorageBackend, StorageError, StsBackend,
};
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{PersonId, PlatformId as _, ServicePrincipalId, TableId};
use uuid::Uuid;

use crate::log_text::log_error;
use crate::object_store::{ObjectStoreConfig, PUBLIC_URL, StoreKeys};
use crate::s3_transport::StoreTransport;
use crate::serve::{ServeError, log};
use crate::volume_files::{STORE_WAITS, not_ready};

type TableCutter = StsBackend<StoreTransport, KeyRecords>;

/// The key [`Backend::answers`] looks for; nothing writes it.
const LOOKED_FOR: &str = "krishiv-storage-check";

/// The store of the managed tables.
pub(crate) enum Backend {
    /// A folder of this machine.
    Folder(FolderBackend),
    /// The object store, every write under its one key.
    Static {
        files: S3Store<StoreTransport>,
        keys: Box<StaticBackend<StoreTransport>>,
    },
    /// The object store, a commit's write under a key cut for its table.
    Sts {
        files: S3Store<StoreTransport>,
        keys: Arc<TableCutter>,
        /// The store's own address, which the install's computes reach.
        endpoint: String,
        /// Tells a person from a service.
        store: Box<Store>,
    },
}

/// One commit's write: who commits to which table.
pub(crate) struct Write {
    pub(crate) org_id: Uuid,
    pub(crate) workspace_id: Uuid,
    pub(crate) by: Committer,
    pub(crate) table_id: Uuid,
    /// The table's folder.
    pub(crate) folder: Prefix,
}

impl Write {
    fn request(self, principal_id: String, object_id: String) -> KeyRequest {
        KeyRequest {
            org_id: self.org_id.to_string(),
            workspace_id: self.workspace_id.to_string(),
            principal_id,
            object_id,
            prefix: self.folder,
            mode: AccessMode::Commit,
            caller: StorageCaller::CommitPath,
            member_id: None,
            support_id: String::new(),
        }
    }

    /// The request with the ids as the rows have them.
    fn raw(self) -> KeyRequest {
        let principal = match self.by {
            Committer::Caller { principal, .. } => principal.to_string(),
            Committer::Work(name) => format!("work.{name}"),
        };
        let table = self.table_id.to_string();
        self.request(principal, table)
    }

    /// The request with public ids, the only ones an STS key is cut for.
    async fn public(self, store: &Store) -> Result<KeyRequest, StoreError> {
        let principal = match self.by {
            Committer::Caller { principal, .. } => {
                public_principal(store, self.org_id, principal).await?
            }
            Committer::Work(name) => work_id(name),
        };
        let table = TableId::from_uuid(self.table_id).to_string();
        Ok(self.request(principal, table))
    }
}

/// A principal's public id. One that is gone by now is named as a person: the commit's recheck refuses it.
async fn public_principal(store: &Store, org_id: Uuid, id: Uuid) -> Result<String, StoreError> {
    let mut tx = store.organization(org_id).await?;
    let kind: Option<String> = sqlx::query_scalar("SELECT kind FROM principals WHERE id = $1")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(match kind.as_deref() {
        Some("service" | "agent") => ServicePrincipalId::from_uuid(id).to_string(),
        _ => PersonId::from_uuid(id).to_string(),
    })
}

/// The platform's own work in the form of an id: `work_`, the letters and digits of its name, and zeros up to 26.
fn work_id(name: &str) -> String {
    const BODY: usize = 26;
    let body: String = name
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        .take(BODY)
        .collect();
    format!("work_{body:0<BODY$}")
}

/// What a failed create-only write left behind.
pub(super) fn write_error(e: &StorageError) -> WriteError {
    if matches!(e, StorageError::AlreadyExists { .. }) || e.write_is_unknown() {
        // The name is new, so an object already there is this write's own first try.
        WriteError::MayExist(e.to_string())
    } else {
        WriteError::NotWritten(e.to_string())
    }
}

/// One key a client asked for, its access checked.
pub(super) struct ClientKey<'a> {
    pub(super) ask: KeyAsk<'a>,
    /// The table's folder.
    pub(super) folder: Prefix,
}

impl Backend {
    /// Where `asker` finds the store; `None` when it gets no keys: a folder, one shared key, or, for a client, no
    /// public address.
    pub(super) fn place(&self, asker: Asker) -> Option<StorePlace> {
        let Self::Sts {
            files, endpoint, ..
        } = self
        else {
            return None;
        };
        Some(StorePlace {
            endpoint: match asker {
                Asker::Client => files.public_address()?,
                Asker::Compute => endpoint.clone(),
            },
            region: files.region().to_owned(),
        })
    }

    /// Cuts `key` for a client or a compute. The STS answers and the record is committed before this returns it.
    pub(super) async fn cut(&self, key: ClientKey<'_>) -> Result<Option<TableKey>, KeyError> {
        let (Some(place), Self::Sts { keys, store, .. }) = (self.place(key.ask.asker), self) else {
            return Ok(None);
        };
        let ClientKey { ask, folder } = key;
        let principal_id = public_principal(store, ask.org_id, ask.principal_id)
            .await
            .map_err(|e| {
                log_error("table_key_principal_not_read", None, &e);
                KeyError::Unavailable(Cause::new("the principal could not be read"))
            })?;
        let request = KeyRequest {
            org_id: ask.org_id.to_string(),
            workspace_id: ask.workspace_id.to_string(),
            principal_id,
            object_id: TableId::from_uuid(ask.table.id).to_string(),
            prefix: folder,
            mode: ask.access.mode(),
            caller: StorageCaller::Client,
            member_id: None,
            support_id: ask.support_id.to_owned(),
        };
        granted(keys.cut_key(&request).await)?
            .map(|key| TableKey::new(&ask.table.location, place, key))
            .transpose()
    }

    /// The tables under `prefix` in the bucket of `config`; clients get keys at its public address, or none when it
    /// has no address people reach (`console_url` tells whether they do). With key mode `sts`, starts the probe of
    /// its keys on the current runtime; it ends when the keys are ready or this backend is dropped.
    pub(crate) fn in_bucket(
        config: &ObjectStoreConfig,
        prefix: &str,
        console_url: &str,
        store: &Store,
    ) -> Result<Self, ServeError> {
        let mut files = config.open(prefix)?;
        let StoreKeys::Sts(sts) = &config.keys else {
            let keys = Box::new(StaticBackend::new(files.clone()));
            return Ok(Self::Static { files, keys });
        };
        if let Some(address) = config.public_address(console_url) {
            files = files
                .with_public_endpoint(address)
                .map_err(|e| ServeError::Config(format!("the object store: {e}")))?;
        } else {
            log(
                "table_keys_unavailable",
                &format!(
                    "no storage keys for the clients of tables: {PUBLIC_URL} is not set to an address people reach"
                ),
            );
        }
        let keys = StsBackend::with_recorder(
            files.clone(),
            &sts.endpoint,
            sts.role_arn.clone(),
            KEY_TTL_FLOOR,
            KeyRecords::start(store.clone()),
        )
        .map_err(|e| ServeError::Config(format!("the object store's STS: {e}")))?
        .with_dialect(sts.dialect)
        .after_probe();
        let keys = Arc::new(keys);
        tokio::spawn(probe(Arc::downgrade(&keys)));
        Ok(Self::Sts {
            files,
            keys,
            endpoint: config.endpoint.clone(),
            store: Box::new(store.clone()),
        })
    }

    pub(super) async fn read(&self, key: &Prefix, max: u64) -> Result<Vec<u8>, StorageError> {
        match self {
            Self::Folder(folder) => folder.read(key, max).await,
            Self::Static { files, .. } | Self::Sts { files, .. } => files.read(key, max).await,
        }
    }

    /// Writes a commit's new metadata file.
    pub(super) async fn put_new(
        &self,
        write: Write,
        key: &Prefix,
        bytes: Vec<u8>,
    ) -> Result<(), WriteError> {
        let written = match self {
            Self::Folder(folder) => folder.put_new(&write.raw(), key, bytes).await,
            Self::Static { keys, .. } => keys.put_new(&write.raw(), key, bytes).await,
            Self::Sts { keys, store, .. } => {
                let request = write.public(store).await.map_err(|e| {
                    log_error("table_key_principal_not_read", None, &e);
                    WriteError::NotWritten("the committer could not be read".to_owned())
                })?;
                keys.put_new(&request, key, bytes).await
            }
        };
        written.map_err(|e| write_error(&e))
    }

    /// Writes one sample data file, with the platform's own key.
    pub(super) async fn put_new_data(
        &self,
        key: &Prefix,
        bytes: Vec<u8>,
    ) -> Result<(), StorageError> {
        match self {
            Self::Folder(folder) => folder.put_new_data(key, bytes).await,
            Self::Static { files, .. } | Self::Sts { files, .. } => {
                files.put_new_data(key, bytes).await
            }
        }
    }

    /// Whether tables can be read and committed to now: the store answers, and with `sts` keys are cut.
    pub(super) async fn answers(&self) -> Result<(), StorageError> {
        let key = Prefix::key(LOOKED_FOR)?;
        match self {
            Self::Folder(folder) => folder.stat(&key).await.map(drop),
            Self::Static { files, .. } => files.stat(&key).await.map(drop),
            Self::Sts { files, keys, .. } => {
                files.stat(&key).await?;
                if keys.cuts_keys() {
                    Ok(())
                } else {
                    Err(StorageError::NotProbed)
                }
            }
        }
    }
}

/// Probes the STS until it passes or the backend is gone; each failure is logged with what to look at.
async fn probe(keys: Weak<TableCutter>) {
    let (mut wait, longest) = STORE_WAITS;
    while let Some(cutter) = keys.upgrade() {
        match cutter.probe().await {
            Ok(()) => return log("table_keys_ready", "the object store's STS cuts keys"),
            Err(e) => log(
                "table_keys_not_ready",
                &not_ready("no commits to managed tables", &e, wait),
            ),
        }
        drop(cutter);
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(longest);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use krishiv_platform_catalog::iceberg::commit::check::ReadError;
    use krishiv_platform_catalog::iceberg::commit::route::Commits as _;
    use krishiv_platform_catalog::iceberg::keys::{Access, Asker, TableKeys as _};
    use krishiv_platform_catalog::iceberg::store::TableRow;
    use krishiv_platform_catalog::samples::bundle::ObjectWrites as _;
    use krishiv_platform_ext::storage::VendedKey;
    use krishiv_platform_ext::storage::policy::PolicyDialect;
    use krishiv_platform_ext::storage::sigv4::Method;
    use krishiv_platform_ext::storage::sts::is_id;
    use krishiv_platform_ext_tests::minio::{ENDPOINT_VAR, Minio, REGION};
    use krishiv_platform_identity::setup::{SetupRequest, redeem};
    use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
    use krishiv_platform_testkit::TestDb;

    use super::*;
    use crate::managed::{ManagedCommits, StorageRoot};
    use crate::object_store::StsSettings;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    /// The console's address: this machine, so the store's own address is one its clients reach.
    const CONSOLE_URL: &str = "http://localhost:8080";

    /// The test's MinIO as the install's object store.
    fn store_at(minio: &Minio, sts: bool) -> Result<ObjectStoreConfig, std::env::VarError> {
        let endpoint = std::env::var(ENDPOINT_VAR)?;
        let keys = if sts {
            StoreKeys::Sts(StsSettings {
                endpoint: endpoint.clone(),
                role_arn: None,
                dialect: PolicyDialect::Minio,
            })
        } else {
            StoreKeys::Static
        };
        Ok(ObjectStoreConfig {
            endpoint,
            public_endpoint: None,
            bucket: minio.bucket().to_owned(),
            make_bucket: false,
            region: REGION.to_owned(),
            keys,
            access_key_id: minio.root_key().access_key_id.clone(),
            secret_access_key: minio.root_key().secret_access_key.clone(),
        })
    }

    /// An organization, its default workspace, its administrator and a service principal.
    async fn org(db: &TestDb) -> Result<(Uuid, Uuid, Uuid, Uuid), Box<dyn std::error::Error>> {
        let mut tx = db.store.cross_organization().await?;
        let identity = init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
        let link = mint_link(&mut tx, identity.org_id, LinkKind::Setup).await?;
        tx.commit().await?;
        let request = SetupRequest {
            code: &link.secret,
            organization: Some("Acme"),
            name: "Asha Rao",
            email: "asha@example.com",
            password: "a long enough password",
        };
        let made = redeem(&db.store, &request).await?;
        let (org, person) = (made.org_id, made.principal_id);
        let ws = made.workspace_id.ok_or("the default workspace")?;
        made.tx.commit().await?;
        let service = Uuid::new_v4();
        let mut tx = db.store.organization(org).await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES ($1, $2, 'service', 'etl', 'etl')",
        )
        .bind(org)
        .bind(service)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok((org, ws, person, service))
    }

    fn table(location: &str) -> TableRow {
        TableRow {
            id: Uuid::new_v4(),
            schema_id: Uuid::new_v4(),
            name: "t".to_owned(),
            name_key: "t".to_owned(),
            owner_id: Uuid::new_v4(),
            location: location.to_owned(),
            metadata_location: None,
            policy_version: 0,
            managed: true,
        }
    }

    /// While no STS answers, tables are read, nothing is committed, and the storage does not count as answering.
    #[tokio::test]
    async fn minio_managed_tables_take_no_commit_before_the_sts_answers() -> TestResult {
        let minio = Minio::new().await.map_err(|e| e.to_string())?;
        let db = TestDb::new().await?;
        let (org, ws, person, _) = org(&db).await?;
        let mut config = store_at(&minio, true)?;
        if let StoreKeys::Sts(sts) = &mut config.keys {
            // Nothing listens on the discard port.
            sts.endpoint = "http://127.0.0.1:9".to_owned();
        }
        let root = StorageRoot::parse(&format!("s3://{}/lake/", minio.bucket()))?;
        let commits = ManagedCommits::open(&root, Some(&config), CONSOLE_URL, &db.store)?;
        let row = table(&format!("{}o/{org}/w/{ws}/c/a/t/b", root.url()));
        let by = Committer::Caller {
            principal: person,
            token: None,
        };
        let files = commits.files(org, &by, &row);
        let file = format!("{}/metadata/v1.json", row.location);
        assert!(matches!(
            files.put_new(&file, b"{}".to_vec()).await,
            Err(WriteError::NotWritten(_))
        ));
        assert!(matches!(
            files.read(&file, 9).await,
            Err(ReadError::Missing)
        ));
        assert!(matches!(
            commits.answers().await,
            Err(StorageError::NotProbed)
        ));
        Ok(())
    }

    /// Commits' files and the samples' files on a root in MinIO: written once, read back, and in the bucket under
    /// the root's prefix. With `sts` each committer's key has its record.
    async fn tables_in_a_bucket(sts: bool) -> TestResult {
        let minio = Minio::new().await.map_err(|e| e.to_string())?;
        let db = TestDb::new().await?;
        let (org, ws, person, service) = org(&db).await?;
        let config = store_at(&minio, sts)?;
        let root = StorageRoot::parse(&format!("s3://{}/lake/", minio.bucket()))?;
        let commits = ManagedCommits::open(&root, Some(&config), CONSOLE_URL, &db.store)?;

        let folder = format!("o/{org}/w/{ws}/c/{}/t/{}", Uuid::new_v4(), Uuid::new_v4());
        let row = table(&format!("{}{folder}", root.url()));
        let caller = |principal| Committer::Caller {
            principal,
            token: None,
        };
        for (n, by) in [
            caller(person),
            caller(service),
            Committer::Work("catalog.branch_cleanup"),
        ]
        .into_iter()
        .enumerate()
        {
            let files = commits.files(org, &by, &row);
            let file = format!("{}/metadata/v{n}.json", row.location);
            // With `sts` nothing is written until the probe has passed.
            let mut tries = 0;
            while let Err(e) = files.put_new(&file, b"{}".to_vec()).await {
                tries += 1;
                if !matches!(e, WriteError::NotWritten(_)) || tries > 100 {
                    return Err(format!("{file}: {e:?}").into());
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            assert_eq!(
                files.read(&file, 1024).await.ok().as_deref(),
                Some(&b"{}"[..])
            );
            assert!(matches!(
                files.put_new(&file, b"[]".to_vec()).await,
                Err(WriteError::MayExist(_))
            ));
            assert!(matches!(
                files.read(&file, 1).await,
                Err(ReadError::TooLarge)
            ));
            let outside = format!("{}2/metadata/v1.json", row.location);
            assert!(matches!(
                files.put_new(&outside, Vec::new()).await,
                Err(WriteError::NotWritten(_))
            ));
        }
        commits.answers().await?;
        let missing = format!("{}/metadata/none.json", row.location);
        let files = commits.files(org, &caller(person), &row);
        assert!(matches!(
            files.read(&missing, 9).await,
            Err(ReadError::Missing)
        ));

        let sample = format!("{}/data/part-0.parquet", row.location);
        let writes = commits.writes();
        writes
            .put_new(&sample, b"PAR1".to_vec())
            .await
            .map_err(|e| format!("{e:?}"))?;
        assert!(matches!(
            writes.put_new(&sample, b"other".to_vec()).await,
            Err(WriteError::MayExist(_))
        ));
        for (name, holds) in [("metadata/v0.json", "{}"), ("data/part-0.parquet", "PAR1")] {
            let key = format!("lake/{folder}/{name}");
            let found = minio
                .send(minio.root_key(), Method::Get, &key, Vec::new(), &[], &[])
                .await
                .map_err(|e| e.to_string())?;
            assert_eq!(
                (found.status, found.body),
                (200, holds.as_bytes().to_vec()),
                "{key}"
            );
        }

        let mut tx = db.store.organization(org).await?;
        let mut cut: Vec<(String, String)> = sqlx::query_as(
            "SELECT DISTINCT principal_id, object_id FROM vended_keys WHERE mode = 'commit'",
        )
        .fetch_all(&mut *tx)
        .await?;
        cut.sort();
        let object = TableId::from_uuid(row.id).to_string();
        let mut expected = if sts {
            vec![
                (PersonId::from_uuid(person).to_string(), object.clone()),
                (
                    ServicePrincipalId::from_uuid(service).to_string(),
                    object.clone(),
                ),
                (work_id("catalog.branch_cleanup"), object),
            ]
        } else {
            Vec::new()
        };
        expected.sort();
        assert_eq!(cut, expected);

        // A bucket that is not there does not answer.
        let mut gone = config;
        gone.bucket = format!("{}-gone", minio.bucket());
        let root = StorageRoot::parse(&format!("s3://{}/lake/", gone.bucket))?;
        let commits = ManagedCommits::open(&root, Some(&gone), CONSOLE_URL, &db.store)?;
        assert!(commits.answers().await.is_err(), "no such bucket");
        Ok(())
    }

    #[tokio::test]
    async fn minio_managed_tables_live_in_a_bucket_under_the_shared_key() -> TestResult {
        tables_in_a_bucket(false).await
    }

    #[tokio::test]
    async fn minio_managed_tables_live_in_a_bucket_under_a_key_per_table() -> TestResult {
        tables_in_a_bucket(true).await
    }

    /// The key as the client that got it uses it.
    fn as_client(key: &TableKey) -> VendedKey {
        let config = key.config();
        let of = |name: &str| config[name].as_str().unwrap_or_default().to_owned();
        VendedKey {
            access_key_id: of("s3.access-key-id"),
            secret_access_key: of("s3.secret-access-key"),
            session_token: Some(of("s3.session-token")),
            expires_at: None,
        }
    }

    /// Waits until the STS has cut the probe's key.
    async fn keys_are_ready(commits: &ManagedCommits) -> TestResult {
        for _ in 0..100 {
            if commits.answers().await.is_ok() {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Err("no key within 10 s".into())
    }

    /// The modes of every recorded key of clients, with their holder, table and prefix.
    async fn records(
        db: &TestDb,
        org: Uuid,
    ) -> Result<Vec<(String, String, String, String)>, Box<dyn std::error::Error>> {
        let mut tx = db.store.organization(org).await?;
        let rows = sqlx::query_as(
            "SELECT principal_id, object_id, mode, prefix FROM vended_keys \
             WHERE mode IN ('read', 'write') ORDER BY at",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(rows)
    }

    /// The store itself holds a client's key to the table's folder and to reading or writing.
    #[tokio::test]
    async fn minio_a_clients_key_opens_its_own_table_only() -> TestResult {
        let minio = Minio::new().await.map_err(|e| e.to_string())?;
        let db = TestDb::new().await?;
        let (org, ws, person, _) = org(&db).await?;
        let config = store_at(&minio, true)?;
        let root = StorageRoot::parse(&format!("s3://{}/lake/", minio.bucket()))?;
        let commits = ManagedCommits::open(&root, Some(&config), CONSOLE_URL, &db.store)?;
        keys_are_ready(&commits).await?;

        let schema = format!("o/{org}/w/{ws}/c/{}", Uuid::new_v4());
        let id = Uuid::new_v4();
        let own = format!("{schema}/t/{id}");
        // The second starts with the table's own folder name: a key's prefix ends at the `/`.
        let others = [format!("{schema}/t/{}", Uuid::new_v4()), format!("{own}2")];
        for folder in others.iter().chain([&own]) {
            let path = format!("lake/{folder}/data/a.parquet");
            let put = minio
                .send(
                    minio.root_key(),
                    Method::Put,
                    &path,
                    b"PAR1".to_vec(),
                    &[],
                    &[],
                )
                .await
                .map_err(|e| e.to_string())?;
            assert_eq!(put.status, 200, "{path}");
        }
        let row = TableRow {
            id,
            ..table(&format!("{}{own}", root.url()))
        };
        let ask = |access| KeyAsk {
            org_id: org,
            workspace_id: ws,
            principal_id: person,
            table: &row,
            access,
            asker: Asker::Client,
            support_id: "sup_1",
        };
        assert!(commits.offers(org, &row, Asker::Client));

        for (access, writes) in [(Access::Read, false), (Access::ReadWrite, true)] {
            let key = commits.cut(ask(access)).await?.ok_or("a key")?;
            let key = as_client(&key);
            let status = async |method, path: &str, body: &[u8], query: &[(&str, &str)]| {
                minio
                    .send(&key, method, path, body.to_vec(), query, &[])
                    .await
                    .map(|answer| answer.status)
                    .map_err(|e| e.to_string())
            };
            let list = async |prefix: &str| {
                status(
                    Method::Get,
                    "",
                    b"",
                    &[("list-type", "2"), ("prefix", prefix)],
                )
                .await
            };
            let file = format!("lake/{own}/data/a.parquet");
            assert_eq!(status(Method::Get, &file, b"", &[]).await?, 200);
            assert_eq!(list(&format!("lake/{own}/")).await?, 200);
            let new = format!("lake/{own}/data/b.parquet");
            let put = status(Method::Put, &new, b"PAR1", &[]).await?;
            assert_eq!(put, if writes { 200 } else { 403 }, "{access:?}");
            for other in &others {
                let file = format!("lake/{other}/data/a.parquet");
                assert_eq!(status(Method::Get, &file, b"", &[]).await?, 403, "{file}");
                assert_eq!(status(Method::Put, &file, b"", &[]).await?, 403, "{file}");
                assert_eq!(list(&format!("lake/{other}/")).await?, 403, "{other}");
            }
            for wider in ["", "lake/", &format!("lake/{schema}/")] {
                assert_eq!(list(wider).await?, 403, "{wider:?}");
            }
        }
        let who = PersonId::from_uuid(person).to_string();
        let object = TableId::from_uuid(row.id).to_string();
        let record = |mode: &str| {
            (
                who.clone(),
                object.clone(),
                mode.to_owned(),
                format!("{own}/"),
            )
        };
        assert_eq!(records(&db, org).await?, [record("read"), record("write")]);
        Ok(())
    }

    /// A key goes out only for a folder of the asked workspace, and only when its record is kept.
    #[tokio::test]
    async fn minio_no_key_for_another_workspace_and_none_without_its_record() -> TestResult {
        let minio = Minio::new().await.map_err(|e| e.to_string())?;
        let db = TestDb::new().await?;
        let (org, ws, person, _) = org(&db).await?;
        let config = store_at(&minio, true)?;
        let root = StorageRoot::parse(&format!("s3://{}/lake/", minio.bucket()))?;
        let commits = ManagedCommits::open(&root, Some(&config), CONSOLE_URL, &db.store)?;
        keys_are_ready(&commits).await?;

        let asked_by = |table, asker| KeyAsk {
            org_id: org,
            workspace_id: ws,
            principal_id: person,
            table,
            access: Access::Read,
            asker,
            support_id: "sup_1",
        };
        let ask = |table| asked_by(table, Asker::Client);
        let at = |org: Uuid, ws: Uuid| {
            let mut row = table("");
            let (url, catalog, id) = (root.url(), Uuid::new_v4(), row.id);
            row.location = format!("{url}o/{org}/w/{ws}/c/{catalog}/t/{id}");
            row
        };
        // The folder of a whole catalog, and another table's.
        let catalog = Uuid::new_v4();
        let wide = table(&format!("{}o/{org}/w/{ws}/c/{catalog}", root.url()));
        let others = table(&at(org, ws).location);
        let elsewhere = [
            at(org, Uuid::new_v4()),
            at(Uuid::new_v4(), ws),
            table("s3://another-bucket/lake/t"),
            table(root.url()),
            wide,
            others,
        ];
        for row in &elsewhere {
            for asker in [Asker::Client, Asker::Compute] {
                let key = commits.cut(asked_by(row, asker)).await?;
                assert!(key.is_none(), "{asker:?} {}", row.location);
            }
        }
        for row in &elsewhere[1..] {
            assert!(!commits.offers(org, row, Asker::Client), "{}", row.location);
        }
        assert_eq!(records(&db, org).await?, []);

        // An install that hands its one key to nobody, and one whose store is no address of its people.
        let row = at(org, ws);
        let shared = store_at(&minio, false)?;
        for (config, console) in [
            (&shared, CONSOLE_URL),
            (&config, "https://console.krishiv.test"),
        ] {
            let commits = ManagedCommits::open(&root, Some(config), console, &db.store)?;
            assert!(!commits.offers(org, &row, Asker::Client), "{console}");
            assert!(commits.cut(ask(&row)).await?.is_none(), "{console}");
        }

        // A compute needs no public address, but keys it does: the shared key is handed to no compute either.
        let commits_shared = ManagedCommits::open(&root, Some(&shared), CONSOLE_URL, &db.store)?;
        assert!(!commits_shared.offers(org, &row, Asker::Compute));
        let key = commits_shared.cut(asked_by(&row, Asker::Compute)).await?;
        assert!(key.is_none());
        let inside = ManagedCommits::open(
            &root,
            Some(&config),
            "https://console.krishiv.test",
            &db.store,
        )?;
        keys_are_ready(&inside).await?;
        assert!(inside.offers(org, &row, Asker::Compute));
        let key = inside
            .cut(asked_by(&row, Asker::Compute))
            .await?
            .ok_or("a compute's key")?;
        assert_eq!(key.config()["s3.endpoint"], config.endpoint.as_str());

        let mut admin = db.connect_admin().await?;
        sqlx::query("ALTER TABLE vended_keys ADD CONSTRAINT no_more CHECK (false) NOT VALID")
            .execute(&mut admin)
            .await?;
        assert!(matches!(
            commits.cut(ask(&row)).await,
            Err(KeyError::Unavailable(_))
        ));
        Ok(())
    }

    #[test]
    fn a_write_that_may_have_landed_is_never_called_not_written() {
        let key = || "o/a/w/b/t/metadata/1.metadata.json".to_owned();
        let refused = |status| StorageError::Refused {
            operation: "PutObject",
            key: key(),
            status,
            code: String::new(),
        };
        let lost = || StorageError::Io {
            key: key(),
            source: std::io::Error::other("the connection was closed"),
        };
        let may_exist = [
            StorageError::AlreadyExists { key: key() },
            StorageError::WriteTimeout { key: key() },
            StorageError::WriteUnknown {
                key: key(),
                source: Box::new(lost()),
            },
            StorageError::WriteUnknown {
                key: key(),
                source: Box::new(refused(503)),
            },
        ];
        for e in may_exist {
            assert!(matches!(write_error(&e), WriteError::MayExist(_)), "{e}");
        }
        // Refused by the store, or failed before anything was sent to it.
        let not_written = [
            refused(403),
            lost(),
            StorageError::KeyTimeout { key: key() },
            StorageError::NotProbed,
            StorageError::TooManyCuts {
                retry_after: Duration::from_secs(1),
            },
        ];
        for e in not_written {
            assert!(matches!(write_error(&e), WriteError::NotWritten(_)), "{e}");
        }
    }

    #[test]
    fn the_platforms_own_work_has_the_form_of_an_id() {
        assert_eq!(
            work_id("catalog.branches_2"),
            "work_catalogbranches20000000000"
        );
        for name in ["", "a.b", "a_very_long_name_of_a_work_that_has_no_end"] {
            assert!(is_id(&work_id(name)), "{name}");
        }
    }
}
