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
use krishiv_platform_catalog::vended_keys::KeyRecords;
use krishiv_platform_ext::storage::folder::FolderBackend;
use krishiv_platform_ext::storage::{
    AccessMode, Caller as StorageCaller, KEY_TTL_FLOOR, KeyRequest, Prefix, S3Store, StaticBackend,
    StorageBackend, StorageError, StsBackend,
};
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_types::{PersonId, PlatformId as _, ServicePrincipalId, TableId};
use uuid::Uuid;

use crate::log_text::log_error;
use crate::object_store::{ObjectStoreConfig, StoreKeys};
use crate::s3_transport::StoreTransport;
use crate::serve::{ServeError, log};
use crate::volume_files::{STORE_WAITS, not_ready};

type TableKeys = StsBackend<StoreTransport, KeyRecords>;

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
        keys: Arc<TableKeys>,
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

impl Backend {
    /// The tables under `prefix` in the bucket of `config`. With key mode `sts`, starts the probe of its keys on the
    /// current runtime; it ends when the keys are ready or this backend is dropped.
    pub(crate) fn in_bucket(
        config: &ObjectStoreConfig,
        prefix: &str,
        store: &Store,
    ) -> Result<Self, ServeError> {
        let files = config.open(prefix)?;
        let StoreKeys::Sts(sts) = &config.keys else {
            let keys = Box::new(StaticBackend::new(files.clone()));
            return Ok(Self::Static { files, keys });
        };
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
async fn probe(keys: Weak<TableKeys>) {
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
    use krishiv_platform_catalog::iceberg::store::TableRow;
    use krishiv_platform_catalog::samples::bundle::ObjectWrites as _;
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
        let commits = ManagedCommits::open(&root, Some(&config), &db.store)?;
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
        let commits = ManagedCommits::open(&root, Some(&config), &db.store)?;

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
        let commits = ManagedCommits::open(&root, Some(&gone), &db.store)?;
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
