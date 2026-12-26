// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `platformd restore check-files` over a real Postgres, a storage folder and a real MinIO: what a restored database
//! says against the files that are there.

use std::error::Error;
use std::fs;
use std::path::Path;

use jiff::Timestamp;
use krishiv_platform_backup::Vault as _;
use krishiv_platform_ext::storage::Prefix;
use krishiv_platform_ext_tests::minio::{ENDPOINT_VAR, Minio, REGION};
use krishiv_platform_store::StoreError;
use krishiv_platform_store::restore::{self, Restored, files};
use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;
use platformd::backup::files::compare;
use platformd::backup::targets::{BackupSettings, INSTALL};
use platformd::managed::StorageRoot;
use platformd::object_store::{ObjectStoreConfig, StoreKeys};
use sqlx::PgConnection;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// A held install with a storage folder: one workspace, catalog `lake` and schema `s`.
struct Rig {
    db: TestDb,
    admin: PgConnection,
    owner: PgConnection,
    dir: tempfile::TempDir,
    root: StorageRoot,
    /// The workspace, organization, catalog and schema all have this id.
    id: Uuid,
}

impl Rig {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let mut admin = db.connect_admin().await?;
        // References are not checked, so a row needs no others.
        sqlx::query("SET session_replication_role = replica")
            .execute(&mut admin)
            .await?;
        let id = Uuid::now_v7();
        for statement in [
            "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
             VALUES ($1, $1, $1, 'lake', 'lake', 'managed', $1, $1)",
            "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
             VALUES ($1, $1, $1, $1, 's', 's', $1, $1)",
        ] {
            sqlx::query(statement).bind(id).execute(&mut admin).await?;
        }
        let mut owner = db.connect(Role::Owner).await?;
        let now = Timestamp::now();
        restore::begin(
            &mut owner,
            Restored {
                taken_at: now,
                restored_at: now,
                keep_tokens: false,
            },
        )
        .await?;
        let dir = tempfile::tempdir()?;
        // Whatever the umask: a folder others can write to is refused.
        std::fs::set_permissions(
            dir.path(),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )?;
        let root = StorageRoot::parse(&format!("file://{}/", dir.path().display()))?;
        Ok(Self {
            db,
            admin,
            owner,
            dir,
            root,
            id,
        })
    }

    async fn object(&mut self, kind: &str, name: &str) -> Result<Uuid, Box<dyn Error>> {
        let object = Uuid::now_v7();
        let class = if kind == "table" { "relation" } else { kind };
        sqlx::query(
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
             created_by) VALUES ($1, $1, $2, $1, $3, $4, $5, $5, $1, $1)",
        )
        .bind(self.id)
        .bind(object)
        .bind(kind)
        .bind(class)
        .bind(name)
        .execute(&mut self.admin)
        .await?;
        Ok(object)
    }

    /// A table whose row names version 2, with metadata files of the versions `there`.
    async fn table(&mut self, name: &str, there: &[i64]) -> Result<Uuid, Box<dyn Error>> {
        let table = self.object("table", name).await?;
        let id = self.id;
        let folder = format!("o/{id}/w/{id}/c/{id}/t/{table}");
        let file = |version: i64| format!("metadata/{version:020}-{table}.metadata.json");
        for version in there {
            write(
                self.dir.path(),
                &format!("{folder}/{}", file(*version)),
                "{}",
            )?;
        }
        let location = format!("{}{folder}", self.root.url());
        sqlx::query(
            "INSERT INTO tables (org_id, workspace_id, object_id, format, location, metadata_location, \
             metadata_version, managed, created_by) VALUES ($1, $1, $2, 'iceberg', $3, $4, 2, true, $1)",
        )
        .bind(id)
        .bind(table)
        .bind(&location)
        .bind(format!("{location}/{}", file(2)))
        .execute(&mut self.admin)
        .await?;
        Ok(table)
    }

    /// A volume with a row of 3 bytes for each of `files`; the folder's key.
    async fn volume(&mut self, name: &str, files: &[&str]) -> Result<String, Box<dyn Error>> {
        let volume = self.object("volume", name).await?;
        let id = self.id;
        let folder = format!("o/{id}/w/{id}/c/{id}/v/{volume}/");
        sqlx::query(
            "INSERT INTO volumes (org_id, workspace_id, object_id, kind, location, created_by) \
             VALUES ($1, $1, $2, 'managed', $3, $1)",
        )
        .bind(id)
        .bind(volume)
        .bind(&folder)
        .execute(&mut self.admin)
        .await?;
        for file in files {
            sqlx::query(
                "INSERT INTO volume_files (org_id, workspace_id, id, volume_id, path, version_token, version_seq, \
                 head_object, size) VALUES ($1, $1, $2, $3, $4, $2, 1, $5, 3)",
            )
            .bind(id)
            .bind(Uuid::now_v7())
            .bind(volume)
            .bind(file)
            .bind(format!("{folder}{file}"))
            .execute(&mut self.admin)
            .await?;
        }
        Ok(folder)
    }

    async fn waits(&mut self, table: Uuid) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar("SELECT reconciling FROM tables WHERE object_id = $1")
            .bind(table)
            .fetch_one(&mut self.admin)
            .await
    }
}

/// MinIO's bucket as the install's object store.
fn bucket_of(minio: &Minio) -> Result<ObjectStoreConfig, Box<dyn Error>> {
    let key = minio.root_key();
    Ok(ObjectStoreConfig {
        endpoint: std::env::var(ENDPOINT_VAR)?
            .trim_end_matches('/')
            .to_owned(),
        public_endpoint: None,
        bucket: minio.bucket().to_owned(),
        make_bucket: false,
        region: REGION.to_owned(),
        keys: StoreKeys::Static,
        access_key_id: key.access_key_id.clone(),
        secret_access_key: key.secret_access_key.clone(),
    })
}

fn write(root: &Path, key: &str, text: &str) -> TestResult {
    let file = root.join(key);
    fs::create_dir_all(file.parent().ok_or("a key has a folder")?)?;
    Ok(fs::write(file, text)?)
}

/// Section 10, test 7: a table that was committed to after the backup.
#[tokio::test]
async fn a_table_committed_to_after_the_backup_waits_until_it_is_accepted() -> TestResult {
    let mut rig = Rig::new().await?;
    let same = rig.table("same", &[1, 2]).await?;
    let newer = rig.table("newer", &[1, 2, 3, 4]).await?;
    let lost = rig.table("lost", &[1]).await?;

    let early = restore::release(&mut rig.owner, Timestamp::now()).await;
    assert!(
        matches!(&early, Err(StoreError::Refused(why)) if why.contains("check-files")),
        "{early:?}"
    );

    let found = compare(&mut rig.owner, Some(&rig.root), None).await?;
    assert_eq!(found.newer, [("lake.s.newer".to_owned(), newer, 2, 4)]);
    assert_eq!(found.lost.len(), 1);
    assert_eq!(found.lost[0].1, lost);
    assert!(found.unknown.is_empty(), "{found}");
    let text = found.to_string();
    assert!(
        text.contains(&format!("krishiv-host restore accept {newer}")),
        "{text}"
    );
    assert!(rig.waits(newer).await?);
    assert!(!rig.waits(same).await? && !rig.waits(lost).await?);

    let waiting = restore::release(&mut rig.owner, Timestamp::now()).await;
    assert!(
        matches!(&waiting, Err(StoreError::Refused(why)) if why.contains("lake.s.newer")),
        "{waiting:?}"
    );
    assert!(!files::accept(&mut rig.owner, same).await?);
    assert!(files::accept(&mut rig.owner, newer).await?);

    // A later look tells the same and does not take the acceptance back.
    let again = compare(&mut rig.owner, Some(&rig.root), None).await?;
    assert_eq!(again.newer, found.newer);
    assert!(again.waiting.is_empty());
    assert!(!rig.waits(newer).await?);
    let folder = rig
        .dir
        .path()
        .join(format!("o/{0}/w/{0}/c/{0}/t/{newer}/metadata", rig.id));
    assert_eq!(fs::read_dir(folder)?.count(), 4, "a file was deleted");
    assert!(
        restore::release(&mut rig.owner, Timestamp::now())
            .await?
            .is_some()
    );

    // The policies are in force again for the owner.
    let mut owner = rig.db.connect(Role::Owner).await?;
    let seen: i64 = sqlx::query_scalar("SELECT count(*) FROM tables")
        .fetch_one(&mut owner)
        .await?;
    assert_eq!(seen, 0);
    Ok(())
}

/// Its first commit may have come after the backup.
#[tokio::test]
async fn a_table_without_a_commit_in_the_backup_is_checked_too() -> TestResult {
    let mut rig = Rig::new().await?;
    let begun = rig.table("begun", &[1]).await?;
    let empty = rig.table("empty", &[]).await?;
    sqlx::query("UPDATE tables SET metadata_location = NULL, metadata_version = NULL")
        .execute(&mut rig.admin)
        .await?;
    let found = compare(&mut rig.owner, Some(&rig.root), None).await?;
    assert_eq!(found.newer, [("lake.s.begun".to_owned(), begun, 0, 1)]);
    assert!(found.lost.is_empty(), "{found}");
    assert!(rig.waits(begun).await? && !rig.waits(empty).await?);
    Ok(())
}

/// The restore checks by itself at once; a person may put a table's folder back only after that.
#[tokio::test]
async fn a_table_whose_files_come_back_after_the_first_check_waits_too() -> TestResult {
    let mut rig = Rig::new().await?;
    let accepted = rig.table("accepted", &[2, 3]).await?;
    let late = rig.table("late", &[]).await?;
    let first = compare(&mut rig.owner, Some(&rig.root), None).await?;
    assert_eq!(first.lost.len(), 1);
    assert!(!rig.waits(late).await?);
    assert!(files::accept(&mut rig.owner, accepted).await?);

    let folder = format!("o/{0}/w/{0}/c/{0}/t/{late}/metadata", rig.id);
    for version in [2, 5] {
        let file = format!("{folder}/{version:020}-{late}.metadata.json");
        write(rig.dir.path(), &file, "{}")?;
    }
    let second = compare(&mut rig.owner, Some(&rig.root), None).await?;
    assert!(second.lost.is_empty());
    assert_eq!(
        second.waiting.iter().map(|t| t.id).collect::<Vec<_>>(),
        [late]
    );
    assert!(rig.waits(late).await? && !rig.waits(accepted).await?);
    let refused = restore::release(&mut rig.owner, Timestamp::now()).await;
    assert!(
        matches!(&refused, Err(StoreError::Refused(why)) if why.contains("lake.s.late")),
        "{refused:?}"
    );

    // A commit made while the files were read is not a newer version.
    assert!(files::accept(&mut rig.owner, late).await?);
    let committed = rig.table("committed", &[2]).await?;
    files::checked(&mut rig.owner, Timestamp::now(), &[(committed, 2)]).await?;
    assert!(!rig.waits(committed).await?);

    // After the release a check only reports.
    assert!(
        restore::release(&mut rig.owner, Timestamp::now())
            .await?
            .is_some()
    );
    let after = rig.table("after", &[2, 3]).await?;
    let third = compare(&mut rig.owner, Some(&rig.root), None).await?;
    assert_eq!(third.newer.len(), 3);
    assert!(third.waiting.is_empty() && !rig.waits(after).await?);
    Ok(())
}

#[tokio::test]
async fn volume_files_and_folders_are_compared_in_the_storage_folder() -> TestResult {
    let mut rig = Rig::new().await?;
    let id = rig.id;
    let volume = rig.volume("files", &["same", "changed", "gone"]).await?;
    let left = format!("o/{id}/w/{id}/users/{id}/t/{}", Uuid::now_v7());
    for (key, text) in [
        (format!("{volume}same"), "abc"),
        (format!("{volume}changed"), "abcd"),
        (format!("{left}/metadata/x"), ""),
        (format!("o/{id}/_x/{id}/export"), ""),
    ] {
        write(rig.dir.path(), &key, text)?;
    }
    let found = compare(&mut rig.owner, Some(&rig.root), None).await?;
    assert_eq!(
        found.volumes.into_iter().collect::<Vec<_>>(),
        [("lake.s.files".to_owned(), (1, 1))]
    );
    assert_eq!(found.unknown.into_iter().collect::<Vec<_>>(), [left]);
    Ok(())
}

#[tokio::test]
async fn volume_files_and_folders_are_compared_in_the_object_store() -> TestResult {
    let mut rig = Rig::new().await?;
    let id = rig.id;
    let volume = rig.volume("files", &["same", "changed", "gone"]).await?;
    let minio = Minio::new().await.map_err(|e| -> Box<dyn Error> { e })?;
    let bucket = bucket_of(&minio)?;
    let store = BackupSettings::default()
        .store(INSTALL, Some(&bucket))?
        .ok_or("the install's store")?;
    let left = format!("o/{id}/w/{id}/v/{}", Uuid::now_v7());
    for (key, text) in [
        (format!("{volume}same"), "abc"),
        (format!("{volume}changed"), "abcd"),
        (format!("{left}/a/b"), "a"),
    ] {
        store
            .put_new(&Prefix::key(&key)?, text.as_bytes().to_vec())
            .await?;
    }
    let found = compare(&mut rig.owner, Some(&rig.root), Some(&bucket)).await?;
    assert_eq!(
        found.volumes.into_iter().collect::<Vec<_>>(),
        [("lake.s.files".to_owned(), (1, 1))]
    );
    assert_eq!(found.unknown.into_iter().collect::<Vec<_>>(), [left]);
    Ok(())
}

/// The root at the bucket's top shares the volumes' listing; one under a prefix has its own.
#[tokio::test]
async fn tables_and_folders_are_compared_in_a_bucket() -> TestResult {
    for prefix in ["lake/", ""] {
        let minio = Minio::new().await.map_err(|e| -> Box<dyn Error> { e })?;
        let bucket = bucket_of(&minio)?;
        let store = BackupSettings::default()
            .store(INSTALL, Some(&bucket))?
            .ok_or("the install's store")?;
        let mut rig = Rig::new().await?;
        let id = rig.id;
        rig.root = StorageRoot::parse(&format!("s3://{}/{prefix}", bucket.bucket))?;
        let volume = rig.volume("files", &["same"]).await?;
        let same = rig.table("same", &[]).await?;
        let newer = rig.table("newer", &[]).await?;
        let lost = rig.table("lost", &[]).await?;
        let folder = |table: Uuid| format!("{prefix}o/{id}/w/{id}/c/{id}/t/{table}");
        let left = folder(Uuid::now_v7());
        let mut keys = vec![
            (format!("{volume}same"), "abc"),
            (format!("{left}/metadata/x"), "{}"),
        ];
        for (table, versions) in [(same, 1..=2), (newer, 1..=4), (lost, 1..=1)] {
            keys.extend(versions.map(|version: i64| {
                let file = format!("metadata/{version:020}-{table}.metadata.json");
                (format!("{}/{file}", folder(table)), "{}")
            }));
        }
        for (key, text) in &keys {
            store
                .put_new(&Prefix::key(key)?, text.as_bytes().to_vec())
                .await?;
        }

        let found = compare(&mut rig.owner, Some(&rig.root), Some(&bucket)).await?;
        assert_eq!(
            found.newer,
            [("lake.s.newer".to_owned(), newer, 2, 4)],
            "{prefix}"
        );
        assert_eq!(
            found.lost,
            [(
                "lake.s.lost".to_owned(),
                lost,
                "its current metadata file is gone"
            )]
        );
        assert!(found.volumes.is_empty(), "{found}");
        assert_eq!(found.unknown.into_iter().collect::<Vec<_>>(), [left]);
        assert!(rig.waits(newer).await?);
        assert!(!rig.waits(same).await? && !rig.waits(lost).await?);

        let without = compare(&mut rig.owner, Some(&rig.root), None).await;
        assert!(without.is_err(), "a bucket root needs the object store");
    }
    Ok(())
}
