// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The managed storage root at start: the Iceberg commits and the sample bundle over it, and its part of the
//! system health.

use std::sync::Arc;

use krishiv_platform_catalog::iceberg::commit::route::Commits;
use krishiv_platform_catalog::samples::bundle::DirBundle;
use krishiv_platform_catalog::samples::install::SampleData;
use krishiv_platform_store::{Store, StoreError};

use super::{SAMPLES_DIR, ServeConfig, ServeError, log, step};
use crate::managed::{ManagedCommits, STORAGE_LOCAL_FOLDER, STORAGE_ROOT, StorageRoot};
use crate::member_storage::{MemberStorage, NoMemberStorage};
use crate::mounts;
use crate::system_health::{KeptRoot, StoragePart};

/// What [`super::start_parts`] takes from the storage root.
pub(super) struct ManagedStorage {
    pub(super) commits: Arc<dyn Commits>,
    pub(super) bundle: Arc<dyn SampleData>,
    pub(super) health: StorageHealth,
}

/// What the system health looks at in the storage root.
pub(super) struct StorageHealth {
    /// The root's folder as it was at the start; `None` without a root and for one in the object store.
    pub(super) kept_root: Option<KeptRoot>,
    pub(super) part: StoragePart,
}

impl ManagedStorage {
    /// Opens the configured root; without one, commits are refused and there are no samples.
    pub(super) fn open(config: &ServeConfig, store: &Store) -> Result<Self, ServeError> {
        let mut kept_root = None;
        let mut storage_part = StoragePart::new(None);
        let (commits, bundle): (Arc<dyn Commits>, Arc<dyn SampleData>) = match (
            &config.storage_root,
            &config.samples_dir,
        ) {
            (Some(root), samples_dir) => {
                let folder_variable = if root.folder().is_some() {
                    STORAGE_ROOT
                } else {
                    STORAGE_LOCAL_FOLDER
                };
                root.prepare()
                    .map_err(|e| ServeError::Config(format!("{folder_variable}: {e}")))?;
                log("storage", &format!("managed root {root:?}"));
                let commits = ManagedCommits::open(
                    root,
                    config.object_store.as_ref(),
                    &config.console_url,
                    store,
                )?;
                if let Some(folder) = root.folder() {
                    // The system health's storage part checks later that the root is still this folder.
                    let kept = KeptRoot::at_start(folder)
                        .map_err(|e| ServeError::Config(format!("{STORAGE_ROOT}: {e}")))?;
                    storage_part = StoragePart::new(Some(kept.clone()));
                    kept_root = Some(kept);
                } else {
                    storage_part = StoragePart::in_bucket(commits.clone());
                    log("storage", &bucket_line(&MemberStorage::of(config)));
                }
                let bundle: Arc<dyn SampleData> = match samples_dir {
                    Some(dir) => {
                        let bundle = DirBundle::open(dir, Arc::new(commits.writes()))
                            .map_err(|e| ServeError::Config(format!("{SAMPLES_DIR}: {e}")))?;
                        log("samples", &format!("bundle {}", dir.display()));
                        Arc::new(bundle)
                    }
                    None => {
                        log("samples", &format!("no bundle ({SAMPLES_DIR} unset)"));
                        Arc::new(mounts::NoBundle)
                    }
                };
                (Arc::new(commits), bundle)
            }
            (None, Some(_)) => {
                return Err(ServeError::Config(format!(
                    "{SAMPLES_DIR} is set without {STORAGE_ROOT}: the samples need managed storage"
                )));
            }
            (None, None) => {
                log(
                    "storage",
                    &format!("no managed root ({STORAGE_ROOT} unset): Iceberg commits are refused"),
                );
                (Arc::new(mounts::NoCommits), Arc::new(mounts::NoBundle))
            }
        };
        Ok(Self {
            commits,
            bundle,
            health: StorageHealth {
                kept_root,
                part: storage_part,
            },
        })
    }
}

/// What computes do with a root in the object store, for the log.
fn bucket_line(storage: &Result<MemberStorage, NoMemberStorage>) -> String {
    match storage {
        Err(reason) => {
            format!("the root is in the object store; computes get no catalog: {reason}")
        }
        Ok(storage) => match storage.local_folder() {
            Some(folder) => format!(
                "the root is in the object store; computes get a short-lived key per table, and keep pipelines and \
                 the files of table loads in {}",
                folder.display()
            ),
            None => format!(
                "the root is in the object store; computes get a short-lived key per table; no pipelines and no \
                 table loads without {STORAGE_LOCAL_FOLDER}"
            ),
        },
    }
}

/// Refuses a root in the object store while managed tables lie in a folder: nothing moves their files, so they would
/// be listed and not be readable. Tables in the trash count, as they can be restored.
///
/// # Errors
/// [`ServeError::Config`] that says what to do; [`ServeError`] when the tables cannot be read.
pub(super) async fn refuse_moved_root(
    root: Option<&StorageRoot>,
    store: &Store,
) -> Result<(), ServeError> {
    if root.is_none_or(|root| root.bucket_prefix().is_none()) {
        return Ok(());
    }
    let left: bool = step("the managed tables' root", async {
        let mut tx = store.cross_organization().await?;
        let left = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM tables WHERE managed AND location LIKE 'file://%')",
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(StoreError::from)?;
        tx.commit().await?;
        Ok(left)
    })
    .await?;
    if left {
        return Err(ServeError::Config(format!(
            "{STORAGE_ROOT} is in an object store, but this install has managed tables in a folder, and this version \
             does not move tables. Set {STORAGE_ROOT} to the folder it had (`file://...`) and start again. To use the \
             object store, make a new install, or export the tables, delete them for good and load them again"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use krishiv_platform_testkit::TestDb;
    use sqlx::Connection as _;
    use uuid::Uuid;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn the_log_says_what_computes_do_with_a_root_in_the_object_store() {
        let bucket = |folder: Option<&str>| {
            Ok(MemberStorage::Bucket {
                local_folder: folder.map(Into::into),
                endpoint: "http://minio:9000".to_owned(),
                region: "us-east-1".to_owned(),
            })
        };
        assert!(bucket_line(&bucket(None)).contains(STORAGE_LOCAL_FOLDER));
        assert!(bucket_line(&bucket(Some("/var/local"))).contains("/var/local"));
        let none = bucket_line(&Err(NoMemberStorage::StaticKeys));
        assert!(
            none.contains(&NoMemberStorage::StaticKeys.to_string()),
            "{none}"
        );
    }

    #[tokio::test]
    async fn a_root_does_not_move_to_the_object_store_while_tables_lie_in_a_folder() -> TestResult {
        let db = TestDb::new().await?;
        let bucket = StorageRoot::parse("s3://bucket/lake/")?;
        let folder = StorageRoot::parse("file:///var/lake/")?;
        refuse_moved_root(Some(&bucket), &db.store).await?;
        table_at(&db, "s3://bucket/lake/t/").await?;
        refuse_moved_root(Some(&bucket), &db.store).await?;

        table_at(&db, "file:///var/lake/t/").await?;
        refuse_moved_root(Some(&folder), &db.store).await?;
        refuse_moved_root(None, &db.store).await?;
        let refused = refuse_moved_root(Some(&bucket), &db.store).await;
        let Err(ServeError::Config(message)) = refused else {
            return Err(format!("{refused:?}").into());
        };
        assert!(message.contains(STORAGE_ROOT), "{message}");
        assert!(!message.contains("/var/lake"), "{message}");
        Ok(())
    }

    /// A managed table at `location`, in an organization of its own.
    async fn table_at(db: &TestDb, location: &str) -> TestResult {
        let id = Uuid::new_v4();
        let mut admin = db.connect_admin().await?;
        let mut tx = admin.begin().await?;
        for sql in [
            "INSERT INTO organizations (id, name, name_key) VALUES ($1, $1::text, $1::text)",
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             VALUES ($1, $1, 'person', 'a', 'a', 'a@x', 'a@x')",
            "INSERT INTO endpoint_labels (region, label) VALUES ('local', 'w' || left($1::text, 8))",
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $1, 'w', 'w', 'w' || left($1::text, 8), 'local')",
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $1, $1, $1)",
            "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
             VALUES ($1, $1, $1, 'main', 'main', 'managed', $1, $1)",
            "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
             VALUES ($1, $1, $1, $1, 'sales', 'sales', $1, $1)",
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
             created_by) VALUES ($1, $1, $1, $1, 'table', 'relation', 'orders', 'orders', $1, $1)",
        ] {
            sqlx::query(sql).bind(id).execute(&mut *tx).await?;
        }
        sqlx::query(
            "INSERT INTO tables (org_id, workspace_id, object_id, format, location, managed, created_by) \
             VALUES ($1, $1, $1, 'iceberg', $2, true, $1)",
        )
        .bind(id)
        .bind(location)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}
