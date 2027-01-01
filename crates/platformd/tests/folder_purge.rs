// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The purge deletes the files of a dropped managed table or volume, from the storage root and from the object store
//! (a missing MinIO fails the `minio_` tests, never skips them), and leaves every other file alone.

use std::collections::BTreeSet;
use std::error::Error;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_catalog::trash::{HARD_KINDS, ROWS_ONLY_KINDS, due_at, release, stopped};
use krishiv_platform_ext::storage::sigv4::{HttpRequest, Method};
use krishiv_platform_ext::storage::{
    HttpResponse, Prefix, S3Store, S3Transport, StaticBackend, StorageBackend as _, VendedKey,
};
use krishiv_platform_ext_tests::{http::TcpTransport, minio::Minio};
use krishiv_platform_store::queue::housekeeping::{Step, Work};
use krishiv_platform_tenancy::purge::{Kinds, WorkspacePurge};
use krishiv_platform_testkit::TestDb;
use platformd::folder_purge::{FolderPurges, TemporaryFiles};
use platformd::managed::StorageRoot;
use platformd::system_health::KeptRoot;
use platformd::trash::{trash, trash_purge};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;
type Purges = FolderPurges<StaticBackend<TcpTransport>>;

struct World {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    owner: Uuid,
    schema: Uuid,
    lines: Arc<Mutex<Vec<String>>>,
}

async fn world() -> Result<World, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let (org, ws, owner) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let (catalog, schema) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    for (sql, ids) in [
        (
            "INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')",
            vec![org],
        ),
        (
            "INSERT INTO endpoint_labels (region, label) VALUES ('local', $1::text)",
            vec![ws],
        ),
        (
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, 'a', 'a', $2::text, 'local')",
            vec![org, ws],
        ),
        (
            "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES ($1, $2, 'service', 'p', 'p')",
            vec![org, owner],
        ),
    ] {
        let mut query = sqlx::query(sql);
        for id in ids {
            query = query.bind(id);
        }
        query.execute(&mut *tx).await?;
    }
    tx.commit().await?;
    let mut tx = db.store.workspace(org, ws).await?;
    sqlx::query(
        "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
         VALUES ($1, $2, $3, 'main', 'main', 'managed', $4, $4)",
    )
    .bind(org)
    .bind(ws)
    .bind(catalog)
    .bind(owner)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
         VALUES ($1, $2, $3, $4, 's', 's', $5, $5)",
    )
    .bind(org)
    .bind(ws)
    .bind(schema)
    .bind(catalog)
    .bind(owner)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(World {
        db,
        org,
        ws,
        owner,
        schema,
        lines: Arc::default(),
    })
}

impl World {
    /// Where an object of this workspace has its files: `kind` is `t` or `v`.
    fn path(&self, kind: char, id: Uuid) -> String {
        format!(
            "o/{}/w/{}/c/{}/{kind}/{id}/",
            self.org, self.ws, self.schema
        )
    }

    /// A table or volume dropped two days ago with a day in the trash. An external table has no trash: it is gone.
    async fn dropped(&self, kind: &str, id: Uuid, managed: bool, location: &str) -> TestResult {
        self.made(kind, id, managed, location).await?;
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        trash()
            .drop_object(
                &mut tx,
                id,
                self.owner,
                Timestamp::now() - SignedDuration::from_hours(48),
                SignedDuration::from_hours(24),
            )
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// A live table or volume.
    async fn made(&self, kind: &str, id: Uuid, managed: bool, location: &str) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                                  created_by) \
             VALUES ($1, $2, $3, $4, $5, CASE $5 WHEN 'table' THEN 'relation' ELSE $5 END, $3::text, $3::text, $6, \
                     $6)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(id)
        .bind(self.schema)
        .bind(kind)
        .bind(self.owner)
        .execute(&mut *tx)
        .await?;
        let row = if kind == "table" {
            "INSERT INTO tables (org_id, workspace_id, object_id, format, managed, location, created_by) \
             VALUES ($1, $2, $3, 'iceberg', $4, $5, $6)"
        } else {
            "INSERT INTO volumes (org_id, workspace_id, object_id, kind, location, created_by) \
             VALUES ($1, $2, $3, CASE WHEN $4 THEN 'managed' ELSE 'external' END, $5, $6)"
        };
        sqlx::query(row)
            .bind(self.org)
            .bind(self.ws)
            .bind(id)
            .bind(managed)
            .bind(location)
            .bind(self.owner)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    fn purges(
        &self,
        root: Option<&StorageRoot>,
        minio: Option<&Minio>,
    ) -> Result<Purges, Box<dyn Error>> {
        let root = root
            .map(|root| {
                let kept = root.folder().map(KeptRoot::at_start).transpose()?;
                Ok::<_, Box<dyn Error>>((root, kept))
            })
            .transpose()?;
        let bucket = minio
            .map(|m| m.static_backend().map_err(|e| e.to_string()))
            .transpose()?
            .map(Arc::new);
        let lines = Arc::clone(&self.lines);
        Ok(FolderPurges::new(
            root,
            bucket,
            Arc::new(move |line: &str| {
                if let Ok(mut lines) = lines.lock() {
                    lines.push(line.to_owned());
                }
            }),
        ))
    }

    /// Runs the purge until its run is done: the steps it took.
    async fn purge(&self, work: &dyn Work) -> Result<usize, Box<dyn Error>> {
        self.purge_at(work, Timestamp::now()).await
    }

    /// As [`Self::purge`], at `now`.
    async fn purge_at(&self, work: &dyn Work, now: Timestamp) -> Result<usize, Box<dyn Error>> {
        work.begin();
        for steps in 1..50 {
            let mut tx = self.db.store.cross_organization().await?;
            let step = work.run(&mut tx, now).await?;
            tx.commit().await?;
            if step == Step::Done {
                return Ok(steps);
            }
        }
        Err("the purge did not end".into())
    }

    /// The objects still there, of `ids`.
    async fn left(&self, ids: &[Uuid]) -> Result<Vec<bool>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let mut left = Vec::new();
        for id in ids {
            left.push(
                sqlx::query_scalar("SELECT EXISTS (SELECT FROM objects WHERE id = $1)")
                    .bind(id)
                    .fetch_one(&mut *tx)
                    .await?,
            );
        }
        Ok(left)
    }

    fn logged(&self) -> Result<Vec<String>, Box<dyn Error>> {
        Ok(self.lines.lock().map_err(|_| "poisoned")?.clone())
    }
}

fn write(root: &Path, folder: &str, names: &[&str]) -> TestResult {
    for name in names {
        let file = root.join(folder).join(name);
        fs::create_dir_all(file.parent().ok_or("no parent")?)?;
        fs::write(file, b"x")?;
    }
    Ok(())
}

fn root_in(dir: &Path) -> Result<StorageRoot, Box<dyn Error>> {
    let folder = dir.join("lake");
    let root = StorageRoot::parse(&format!("file://{}", folder.to_str().ok_or("not UTF-8")?))?;
    root.prepare()?;
    Ok(root)
}

/// The folder of `root`.
fn folder(root: &StorageRoot) -> Result<&Path, Box<dyn Error>> {
    root.folder().ok_or_else(|| "not a folder root".into())
}

#[tokio::test]
async fn the_purge_deletes_the_files_of_managed_objects_only() -> TestResult {
    let w = world().await?;
    let dir = tempfile::tempdir()?;
    let root = root_in(dir.path())?;
    let [
        table,
        volume,
        external,
        external_volume,
        live,
        wrong,
        elsewhere,
    ] = [(); 7].map(|()| Uuid::new_v4());
    let url = |path: &str| format!("{}{}", root.url(), path.trim_end_matches('/'));

    write(
        folder(&root)?,
        &w.path('t', table),
        &["metadata/v1.json", "data/a=1/b.parquet"],
    )?;
    w.dropped("table", table, true, &url(&w.path('t', table)))
        .await?;
    write(
        folder(&root)?,
        &w.path('v', volume),
        &["a.csv", "deep/b.csv"],
    )?;
    w.dropped("volume", volume, true, &w.path('v', volume))
        .await?;
    // External objects, even with files below the root.
    write(folder(&root)?, &w.path('t', external), &["a.parquet"])?;
    w.dropped("table", external, false, &url(&w.path('t', external)))
        .await?;
    write(folder(&root)?, &w.path('v', external_volume), &["a.csv"])?;
    w.dropped(
        "volume",
        external_volume,
        false,
        &w.path('v', external_volume),
    )
    .await?;
    // Rows that name another object's folder, and a folder outside the root.
    write(folder(&root)?, &w.path('t', live), &["a.parquet"])?;
    w.dropped("table", wrong, true, &url(&w.path('t', live)))
        .await?;
    let outside = format!("file:///elsewhere/{}", w.path('t', elsewhere));
    w.dropped("table", elsewhere, true, &outside).await?;

    let work = trash_purge(Some(Arc::new(w.purges(Some(&root), None)?)), |_| {});
    w.purge(&work).await?;
    w.purge(&work).await?;
    assert_eq!(
        w.left(&[table, volume, external, external_volume, wrong, elsewhere])
            .await?,
        [false, false, false, false, true, true]
    );
    let files = folder(&root)?;
    let there = |kind, id| files.join(w.path(kind, id)).exists();
    assert!(!there('t', table) && !there('v', volume));
    assert!(there('t', external) && there('v', external_volume) && there('t', live));
    let mut logged = w.logged()?;
    logged.sort();
    let mut expected = [wrong, elsewhere].map(|id| {
        format!(
            "the files of dropped object {id} cannot be deleted: its location is not its own folder below the \
             managed storage root"
        )
    });
    expected.sort();
    assert_eq!(logged, expected, "one line each, not one a run");
    Ok(())
}

/// A disk that is not mounted is an empty folder: nothing in it is taken for deleted.
#[tokio::test]
async fn a_replaced_storage_root_holds_its_objects() -> TestResult {
    let w = world().await?;
    let dir = tempfile::tempdir()?;
    let root = root_in(dir.path())?;
    let (table, external) = (Uuid::new_v4(), Uuid::new_v4());
    let path = w.path('t', table);
    write(folder(&root)?, &path, &["a.parquet"])?;
    w.dropped("table", table, true, &format!("{}{path}", root.url()))
        .await?;
    w.dropped("table", external, false, "s3://theirs/t").await?;
    let work = trash_purge(Some(Arc::new(w.purges(Some(&root), None)?)), |_| {});

    let away = dir.path().join("away");
    fs::rename(folder(&root)?, &away)?;
    fs::create_dir(folder(&root)?)?;
    fs::set_permissions(folder(&root)?, fs::Permissions::from_mode(0o700))?;
    w.purge(&work).await?;
    w.purge(&work).await?;
    assert_eq!(w.left(&[table, external]).await?, [true, false]);
    assert_eq!(
        w.logged()?,
        [format!(
            "the files of dropped object {table} cannot be deleted: the managed storage root is not the folder this \
             process started with"
        )]
    );

    fs::remove_dir(folder(&root)?)?;
    fs::rename(&away, folder(&root)?)?;
    w.purge(&work).await?;
    assert_eq!(w.left(&[table]).await?, [false]);
    assert!(!folder(&root)?.join(path).exists());
    Ok(())
}

/// A volume's files are in the object store, and below the storage root when the install got its store later. One
/// that takes longer than its time goes on in the run's next step.
#[tokio::test]
async fn minio_the_purge_deletes_a_volumes_files_in_both_stores() -> TestResult {
    let w = world().await?;
    let minio = Minio::new().await.map_err(|e| e.to_string())?;
    let dir = tempfile::tempdir()?;
    let root = root_in(dir.path())?;
    let (volume, other) = (Uuid::new_v4(), Uuid::new_v4());
    let (path, kept) = (w.path('v', volume), w.path('v', other));
    for key in (0..40)
        .map(|n| format!("{path}d{}/{n}.csv", n % 3))
        .chain([format!("{kept}a.csv")])
    {
        let status = minio
            .put_with(minio.root_key(), &key, b"x")
            .await
            .map_err(|e| e.to_string())?;
        assert_eq!(status, 200);
    }
    write(folder(&root)?, &path, &["old.csv"])?;
    w.dropped("volume", volume, true, &path).await?;

    let purges = w
        .purges(Some(&root), Some(&minio))?
        .with_object_time(Duration::ZERO);
    let work = trash_purge(Some(Arc::new(purges)), |_| {});
    let steps = w.purge(&work).await?;
    assert!(steps > 1, "{steps}");
    assert_eq!(w.left(&[volume]).await?, [false]);
    let store = minio.static_backend().map_err(|e| e.to_string())?;
    assert_eq!(store.list(&Prefix::folder(&path)?).await?.len(), 0);
    assert_eq!(store.list(&Prefix::folder(&kept)?).await?.len(), 1);
    assert!(!folder(&root)?.join(&path).exists());
    assert_eq!(w.logged()?, Vec::<String>::new());
    Ok(())
}

/// A managed table's files below a storage root in the object store's bucket; a table whose location is not its own
/// folder there stays, with its files.
#[tokio::test]
async fn minio_the_purge_deletes_a_tables_files_below_a_root_in_the_bucket() -> TestResult {
    let w = world().await?;
    let minio = Minio::new().await.map_err(|e| e.to_string())?;
    let root = StorageRoot::parse(&format!("s3://{}/lake/", minio.bucket()))?;
    let (table, wrong, other) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let (path, kept) = (w.path('t', table), w.path('t', other));
    // The same path at the bucket's top is not below the root.
    let keys = [
        format!("lake/{path}data/a.parquet"),
        format!("lake/{path}metadata/v1.metadata.json"),
        format!("lake/{kept}a.parquet"),
        format!("{path}a.parquet"),
    ];
    for key in &keys {
        let status = minio
            .put_with(minio.root_key(), key, b"x")
            .await
            .map_err(|e| e.to_string())?;
        assert_eq!(status, 200);
    }
    let at = |path: &str| format!("{}{path}", root.url());
    w.dropped("table", table, true, &at(&path)).await?;
    w.dropped("table", wrong, true, &at(&kept)).await?;

    let work = trash_purge(Some(Arc::new(w.purges(Some(&root), Some(&minio))?)), |_| {});
    w.purge(&work).await?;
    assert_eq!(w.left(&[table, wrong]).await?, [false, true]);
    let store = minio.static_backend().map_err(|e| e.to_string())?;
    let mut left = Vec::new();
    for folder in [format!("lake/{path}"), format!("lake/{kept}"), path] {
        left.push(store.list(&Prefix::folder(&folder)?).await?.len());
    }
    assert_eq!(left, [0, 1, 1]);
    let logged = w.logged()?;
    assert!(
        matches!(&logged[..], [line] if line.contains(&wrong.to_string())),
        "{logged:?}"
    );
    Ok(())
}

/// A store that always lists the same two files below `folder` and answers every delete with `deletes`.
struct Stuck {
    folder: String,
    deletes: u16,
}

impl S3Transport for Stuck {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, std::io::Error> {
        let (status, body) = match request.method {
            Method::Get => {
                let files: String = ["a.csv", "b.csv"]
                    .iter()
                    .map(|name| {
                        format!(
                            "<Contents><Key>root/{}{name}</Key><Size>1</Size></Contents>",
                            self.folder
                        )
                    })
                    .collect();
                (
                    200,
                    format!(
                        "<ListBucketResult><IsTruncated>false</IsTruncated>{files}</ListBucketResult>"
                    ),
                )
            }
            _ if self.deletes == 403 => {
                (403, "<Error><Code>AccessDenied</Code></Error>".to_owned())
            }
            _ => (self.deletes, String::new()),
        };
        Ok(HttpResponse {
            status,
            headers: Vec::new(),
            body: body.into_bytes(),
        })
    }
}

/// A store that refuses the deletes, and one that acknowledges them and still lists the files: both keep the object
/// and its files in the storage root, end the run and say why.
#[tokio::test]
async fn a_store_that_does_not_delete_holds_the_object() -> TestResult {
    for (deletes, cause) in [
        (403, "HTTP 403 AccessDenied"),
        (204, "still lists files after their deletion"),
    ] {
        let w = world().await?;
        let dir = tempfile::tempdir()?;
        let root = root_in(dir.path())?;
        let volume = Uuid::new_v4();
        let path = w.path('v', volume);
        write(folder(&root)?, &path, &["old.csv"])?;
        w.dropped("volume", volume, true, &path).await?;

        let key = VendedKey {
            access_key_id: "AKIDPLATFORM".to_owned(),
            secret_access_key: "platform-secret".to_owned(),
            session_token: None,
            expires_at: None,
        };
        let stuck = Stuck {
            folder: path.clone(),
            deletes,
        };
        let store = S3Store::new(stuck, "http://store.test", "local", "bucket", "root", key)?;
        let lines = Arc::clone(&w.lines);
        let purges = FolderPurges::new(
            Some((&root, Some(KeptRoot::at_start(folder(&root)?)?))),
            Some(Arc::new(StaticBackend::new(store))),
            Arc::new(move |line: &str| {
                if let Ok(mut lines) = lines.lock() {
                    lines.push(line.to_owned());
                }
            }),
        );
        let work = trash_purge(Some(Arc::new(purges)), |_| {});
        w.purge(&work).await?;
        assert_eq!(w.left(&[volume]).await?, [true], "{deletes}");
        assert!(folder(&root)?.join(&path).join("old.csv").exists());
        let logged = w.logged()?;
        assert!(
            matches!(&logged[..], [line] if line.contains(cause) && line.contains(&volume.to_string())),
            "{logged:?}"
        );
    }
    Ok(())
}

/// A bucket named `bucket` with these keys, which lists and deletes as S3 does. A listing is never marked as cut
/// short, so a caller that wants the rest lists again.
#[derive(Clone, Default)]
struct Keys(Arc<Mutex<BTreeSet<String>>>);

impl Keys {
    fn add(&self, keys: impl IntoIterator<Item = String>) -> TestResult {
        self.0.lock().map_err(|_| "poisoned")?.extend(keys);
        Ok(())
    }

    fn left(&self) -> Result<Vec<String>, Box<dyn Error>> {
        Ok(self
            .0
            .lock()
            .map_err(|_| "poisoned")?
            .iter()
            .cloned()
            .collect())
    }

    /// The purge below `root` with this bucket as the object store.
    fn purges(
        &self,
        w: &World,
        root: &StorageRoot,
    ) -> Result<FolderPurges<StaticBackend<Self>>, Box<dyn Error>> {
        let key = VendedKey {
            access_key_id: "AKIDPLATFORM".to_owned(),
            secret_access_key: "platform-secret".to_owned(),
            session_token: None,
            expires_at: None,
        };
        let store = S3Store::new(
            self.clone(),
            "http://store.test",
            "local",
            "bucket",
            "",
            key,
        )?;
        let lines = Arc::clone(&w.lines);
        Ok(FolderPurges::new(
            Some((root, None)),
            Some(Arc::new(StaticBackend::new(store))),
            Arc::new(move |line: &str| {
                if let Ok(mut lines) = lines.lock() {
                    lines.push(line.to_owned());
                }
            }),
        ))
    }
}

impl S3Transport for Keys {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, std::io::Error> {
        let mut keys = self
            .0
            .lock()
            .map_err(|_| std::io::Error::other("poisoned"))?;
        let asked = |name: &str| {
            request
                .query
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
        };
        let (status, body) = match request.method {
            Method::Get => {
                let prefix = asked("prefix").unwrap_or_default();
                let max = asked("max-keys")
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(1000);
                let files: String = keys
                    .iter()
                    .filter(|key| key.starts_with(prefix))
                    .take(max)
                    .map(|key| format!("<Contents><Key>{key}</Key><Size>1</Size></Contents>"))
                    .collect();
                (
                    200,
                    format!(
                        "<ListBucketResult><IsTruncated>false</IsTruncated>{files}</ListBucketResult>"
                    ),
                )
            }
            _ => {
                if let Some(key) = request.path.strip_prefix("/bucket/") {
                    keys.remove(key);
                }
                (204, String::new())
            }
        };
        Ok(HttpResponse {
            status,
            headers: Vec::new(),
            body: body.into_bytes(),
        })
    }
}

/// A root that is the whole bucket, and a table of more files than one listing gives: all of them go, and a folder
/// whose name only starts with the table's stays.
#[tokio::test]
async fn the_purge_empties_a_folder_of_several_listings() -> TestResult {
    let w = world().await?;
    let root = StorageRoot::parse("s3://bucket/")?;
    let table = Uuid::new_v4();
    let path = w.path('t', table);
    let sibling = format!("{}-2/a.parquet", path.trim_end_matches('/'));
    let keys = Keys::default();
    keys.add((0..2_100).map(|n| format!("{path}data/{n:04}.parquet")))?;
    keys.add([sibling.clone()])?;
    w.dropped("table", table, true, &format!("{}{path}", root.url()))
        .await?;

    let work = trash_purge(Some(Arc::new(keys.purges(&w, &root)?)), |_| {});
    w.purge(&work).await?;
    assert_eq!(w.left(&[table]).await?, [false]);
    assert_eq!(keys.left()?, [sibling]);
    assert_eq!(w.logged()?, Vec::<String>::new());
    Ok(())
}

/// Names no key of ours can have (another program wrote them) do not keep the other files, only the table's row.
#[tokio::test]
async fn a_file_under_a_name_that_cannot_be_deleted_holds_only_the_row() -> TestResult {
    let w = world().await?;
    let root = StorageRoot::parse("s3://bucket/lake/")?;
    let table = Uuid::new_v4();
    let path = format!("lake/{}", w.path('t', table));
    let refused = [
        format!("{path}/empty-part.parquet"),
        format!("{path}data/{}.parquet", "x".repeat(512)),
    ];
    let keys = Keys::default();
    keys.add(refused.clone())?;
    keys.add(["a", "data/b", "z"].map(|name| format!("{path}{name}.parquet")))?;
    w.dropped("table", table, true, &format!("s3://bucket/{path}"))
        .await?;

    let work = trash_purge(Some(Arc::new(keys.purges(&w, &root)?)), |_| {});
    w.purge(&work).await?;
    w.purge(&work).await?;
    assert_eq!(w.left(&[table]).await?, [true]);
    let mut expected = refused.to_vec();
    expected.sort();
    assert_eq!(keys.left()?, expected);
    assert_eq!(
        w.logged()?,
        [format!(
            "the files of dropped object {table} cannot be deleted: the store has files under names that cannot be \
             deleted from here"
        )],
        "one line, not one a run"
    );

    // Someone removed them.
    keys.0.lock().map_err(|_| "poisoned")?.clear();
    w.purge(&work).await?;
    assert_eq!(w.left(&[table]).await?, [false]);
    Ok(())
}

/// A root in a bucket and no object store to reach it with: the table and its row stay.
#[tokio::test]
async fn a_root_in_a_bucket_without_an_object_store_holds_its_tables() -> TestResult {
    let w = world().await?;
    let root = StorageRoot::parse("s3://bucket/lake/")?;
    let table = Uuid::new_v4();
    let location = format!("{}{}", root.url(), w.path('t', table));
    w.dropped("table", table, true, &location).await?;
    let work = trash_purge(Some(Arc::new(w.purges(Some(&root), None)?)), |_| {});
    w.purge(&work).await?;
    assert_eq!(w.left(&[table]).await?, [true]);
    assert_eq!(
        w.logged()?,
        [format!(
            "the files of dropped object {table} cannot be deleted: this install has no managed storage root"
        )]
    );
    Ok(())
}

#[tokio::test]
async fn the_sweep_removes_old_temporary_files() -> TestResult {
    let w = world().await?;
    let dir = tempfile::tempdir()?;
    let root = root_in(dir.path())?;
    let path = w.path('t', Uuid::new_v4());
    write(folder(&root)?, &path, &[".krishiv-copy-1-2-3", "a.parquet"])?;
    let lines = Arc::clone(&w.lines);
    let work = TemporaryFiles::new(
        folder(&root)?,
        Arc::new(move |line: &str| {
            if let Ok(mut lines) = lines.lock() {
                lines.push(line.to_owned());
            }
        }),
    );
    let mut tx = w.db.store.cross_organization().await?;
    let later = Timestamp::now() + SignedDuration::from_hours(25);
    assert_eq!(work.run(&mut tx, later).await?, Step::Done);
    tx.commit().await?;
    // The sweep runs beside the step.
    for _ in 0..100 {
        if !w.logged()?.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        w.logged()?,
        [
            "1 temporary files older than a day removed from the managed storage root, 0 names skipped"
        ]
    );
    let folder = folder(&root)?.join(path);
    assert!(!folder.join(".krishiv-copy-1-2-3").exists() && folder.join("a.parquet").exists());
    Ok(())
}

/// Deleted workspaces.
impl World {
    /// Takes the object out of the trash.
    async fn live(&self, id: Uuid) -> TestResult {
        self.run_sql(
            "UPDATE objects SET deleted_at = NULL, deleted_by = NULL, purge_after = NULL WHERE id = $1",
            id,
        )
        .await
    }

    async fn run_sql(&self, sql: &'static str, id: Uuid) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(sql).bind(id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Deletes the workspace; its grace period ends in `hours`.
    async fn delete_workspace(&self, hours: i32) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "UPDATE workspaces SET state = 'deleting', deleted_at = now() - interval '8 days', \
             purge_after = now() + $2 * interval '1 hour' WHERE id = $1",
        )
        .bind(self.ws)
        .bind(hours)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Runs the workspace purge and then, past the trash purge's margin, the trash purge.
    async fn purge_workspaces<B>(&self, purges: &Arc<FolderPurges<B>>) -> TestResult
    where
        B: krishiv_platform_ext::storage::StorageBackend + 'static,
    {
        self.purge(&workspace_purge(purges)).await?;
        let later = Timestamp::now() + SignedDuration::from_mins(61);
        self.purge_at(&trash_purge(Some(Arc::clone(purges) as _), |_| {}), later)
            .await?;
        Ok(())
    }

    /// The number of catalogs of the workspace.
    async fn catalogs(&self) -> Result<i64, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        Ok(sqlx::query_scalar("SELECT count(*) FROM catalogs")
            .fetch_one(&mut *tx)
            .await?)
    }

    /// The folder of the workspace's pipelines.
    fn pipelines(&self) -> String {
        format!("o/{}/w/{}/_pipelines/", self.org, self.ws)
    }
}

fn workspace_purge<B>(purges: &Arc<FolderPurges<B>>) -> WorkspacePurge
where
    B: krishiv_platform_ext::storage::StorageBackend + 'static,
{
    WorkspacePurge::new(
        Kinds {
            rows_only: &ROWS_ONLY_KINDS,
            hard: &HARD_KINDS,
        },
        216 * 3_600_000_000,
        Arc::new(|_: &str| {}),
    )
    .with_folders(Some(Arc::clone(purges) as _))
}

/// Everything the platform wrote for the workspace goes: live and dropped tables and volumes, a volume in no schema,
/// one person's volume and the pipelines' folder. What is the customer's, another workspace's or known to no row stays.
#[tokio::test]
async fn a_deleted_workspace_leaves_no_files() -> TestResult {
    let w = world().await?;
    let dir = tempfile::tempdir()?;
    let root = root_in(dir.path())?;
    let files = folder(&root)?;
    let url = |path: &str| format!("{}{}", root.url(), path.trim_end_matches('/'));
    let [live, dropped, volume, hidden, external, external_volume] =
        [(); 6].map(|()| Uuid::new_v4());
    let other = Uuid::new_v4();

    for id in [live, dropped] {
        write(
            files,
            &w.path('t', id),
            &["metadata/v1.json", "data/a.parquet"],
        )?;
        w.dropped("table", id, true, &url(&w.path('t', id))).await?;
    }
    write(files, &w.path('v', volume), &["deep/b.csv"])?;
    w.dropped("volume", volume, true, &w.path('v', volume))
        .await?;
    let hidden_path = format!("o/{}/w/{}/v/{hidden}/", w.org, w.ws);
    write(files, &hidden_path, &["output.json"])?;
    w.dropped("volume", hidden, true, &hidden_path).await?;
    write(files, &w.path('t', external), &["a.parquet"])?;
    w.made("table", external, false, &url(&w.path('t', external)))
        .await?;
    write(files, &w.path('v', external_volume), &["a.csv"])?;
    w.made(
        "volume",
        external_volume,
        false,
        &w.path('v', external_volume),
    )
    .await?;
    for id in [live, volume, hidden] {
        w.live(id).await?;
    }
    // Weeks left in the trash.
    w.run_sql(
        "UPDATE objects SET purge_after = now() + interval '20 days' WHERE id = $1",
        dropped,
    )
    .await?;
    write(files, &w.pipelines(), &["p1/state/1", "p2/state/1"])?;
    let neighbour = format!("o/{}/w/{other}/", w.org);
    write(files, &neighbour, &["_pipelines/p/1", "c/s/t/x/a.parquet"])?;
    let unknown = format!("o/{}/w/{}/", w.org, w.ws);
    write(files, &unknown, &["_pipelines-2/a", "notes.txt"])?;

    let purges = Arc::new(w.purges(Some(&root), None)?);
    let everything = [
        w.path('t', live),
        w.path('t', dropped),
        w.path('v', volume),
        hidden_path,
        w.pipelines(),
    ];
    let there = || {
        everything
            .iter()
            .filter(|path| files.join(path).exists())
            .count()
    };

    // A live workspace, and a deleted one that can still be restored.
    w.purge_workspaces(&purges).await?;
    assert_eq!(there(), 5, "live");
    w.delete_workspace(2).await?;
    w.purge_workspaces(&purges).await?;
    assert_eq!(there(), 5, "in its grace period");
    assert_eq!(
        w.left(&[live, dropped, volume, hidden, external, external_volume])
            .await?,
        [true; 6]
    );

    w.delete_workspace(-2).await?;
    // The first run only marks; files go in the trash purge, an hour after the mark.
    w.purge(&workspace_purge(&purges)).await?;
    w.purge(&trash_purge(Some(Arc::clone(&purges) as _), |_| {}))
        .await?;
    assert_eq!(there(), 5, "before the trash purge's margin");
    w.purge_workspaces(&purges).await?;
    assert!(
        files.join(w.pipelines()).exists(),
        "goes with the last rows"
    );
    assert_eq!(there(), 1);
    assert_eq!(w.catalogs().await?, 1);
    w.purge_workspaces(&purges).await?;
    assert_eq!(there(), 0);
    assert_eq!(w.catalogs().await?, 0);
    for kept in [
        format!("{neighbour}_pipelines/p/1"),
        format!("{neighbour}c/s/t/x/a.parquet"),
        format!("{unknown}_pipelines-2/a"),
        format!("{unknown}notes.txt"),
        format!("{}a.parquet", w.path('t', external)),
        format!("{}a.csv", w.path('v', external_volume)),
    ] {
        assert!(files.join(&kept).exists(), "{kept}");
    }
    assert_eq!(w.logged()?, Vec::<String>::new());
    Ok(())
}

/// A hold placed before the first run, and one placed after the objects were marked, keep every file.
#[tokio::test]
async fn a_legal_hold_keeps_the_files_of_a_deleted_workspace() -> TestResult {
    const LIFT: &str =
        "UPDATE legal_holds SET lifted_at = now() WHERE org_id = $1 AND lifted_at IS NULL";
    const HOLD: &str = "INSERT INTO legal_holds (org_id, id, reason, set_by) VALUES ($1, gen_random_uuid(), 'case', 'op')";
    for marked in [false, true] {
        let w = world().await?;
        let dir = tempfile::tempdir()?;
        let root = root_in(dir.path())?;
        let table = Uuid::new_v4();
        let path = w.path('t', table);
        write(folder(&root)?, &path, &["a.parquet"])?;
        w.dropped("table", table, true, &format!("{}{path}", root.url()))
            .await?;
        w.live(table).await?;
        w.delete_workspace(-2).await?;
        let purges = Arc::new(w.purges(Some(&root), None)?);
        if marked {
            w.purge(&workspace_purge(&purges)).await?;
        }
        let mut tx = w.db.store.organization(w.org).await?;
        sqlx::query(HOLD).bind(w.org).execute(&mut *tx).await?;
        tx.commit().await?;
        for _ in 0..2 {
            w.purge_workspaces(&purges).await?;
        }
        assert!(folder(&root)?.join(&path).join("a.parquet").exists());
        assert_eq!(w.left(&[table]).await?, [true], "{marked}");

        let mut tx = w.db.store.organization(w.org).await?;
        sqlx::query(LIFT).bind(w.org).execute(&mut *tx).await?;
        tx.commit().await?;
        w.purge_workspaces(&purges).await?;
        assert!(!folder(&root)?.join(&path).exists());
        assert_eq!(w.left(&[table]).await?, [false], "{marked}");
    }
    Ok(())
}

/// More objects than the safety stop allows wait for a release, and one given before they were marked is not for them.
#[tokio::test]
async fn the_safety_stop_covers_a_deleted_workspace() -> TestResult {
    let w = world().await?;
    let dir = tempfile::tempdir()?;
    let root = root_in(dir.path())?;
    let mut ids = Vec::new();
    for _ in 0..51 {
        let id = Uuid::new_v4();
        write(folder(&root)?, &w.path('t', id), &["a.parquet"])?;
        w.dropped(
            "table",
            id,
            true,
            &format!("{}{}", root.url(), w.path('t', id)),
        )
        .await?;
        w.live(id).await?;
        ids.push(id);
    }
    let release_now = async |at: Timestamp| -> TestResult {
        let mut tx = w.db.store.cross_organization().await?;
        release(&mut tx, at).await?;
        tx.commit().await?;
        Ok(())
    };
    release_now(Timestamp::now()).await?;
    w.delete_workspace(-2).await?;
    let purges = Arc::new(w.purges(Some(&root), None)?);
    for _ in 0..2 {
        w.purge_workspaces(&purges).await?;
    }
    assert_eq!(w.left(&ids).await?, vec![true; 51]);
    assert!(
        ids.iter()
            .all(|id| folder(&root).is_ok_and(|f| f.join(w.path('t', *id)).exists()))
    );
    let later = Timestamp::now() + SignedDuration::from_mins(61);
    let mut tx = w.db.store.cross_organization().await?;
    assert!(stopped(&mut tx, due_at(later)?).await?.is_some());
    drop(tx);

    release_now(Timestamp::now()).await?;
    w.purge_workspaces(&purges).await?;
    assert_eq!(w.left(&ids).await?, vec![false; 51]);
    w.purge_workspaces(&purges).await?;
    assert_eq!(w.catalogs().await?, 0);
    Ok(())
}

/// A step whose transaction is lost after the files went is done again; a file that is gone is no error. The workspace
/// purge passes over a workspace whose step was lost, for those behind it, and comes back to it in the run after.
#[tokio::test]
async fn a_run_that_stops_half_way_is_taken_up_again() -> TestResult {
    let w = world().await?;
    let dir = tempfile::tempdir()?;
    let root = root_in(dir.path())?;
    let (first, second) = (Uuid::new_v4(), Uuid::new_v4());
    for id in [first, second] {
        write(folder(&root)?, &w.path('t', id), &["a.parquet"])?;
        w.dropped(
            "table",
            id,
            true,
            &format!("{}{}", root.url(), w.path('t', id)),
        )
        .await?;
        w.live(id).await?;
    }
    write(folder(&root)?, &w.pipelines(), &["p/1"])?;
    w.delete_workspace(-2).await?;
    let purges = Arc::new(w.purges(Some(&root), None)?);
    // Marked, and lost.
    let marks = workspace_purge(&purges);
    let mut tx = w.db.store.cross_organization().await?;
    marks.run(&mut tx, Timestamp::now()).await?;
    drop(tx);
    for _ in 0..2 {
        w.purge(&marks).await?;
    }
    // Files deleted, and the rows' deletion lost.
    let later = Timestamp::now() + SignedDuration::from_mins(61);
    let trash = trash_purge(Some(Arc::clone(&purges) as _), |_| {});
    trash.begin();
    let mut tx = w.db.store.cross_organization().await?;
    trash.run(&mut tx, later).await?;
    drop(tx);
    assert!(!folder(&root)?.join(w.path('t', first)).exists());
    assert_eq!(w.left(&[first, second]).await?, [true, true]);
    w.purge_at(&trash, later).await?;
    assert_eq!(w.left(&[first, second]).await?, [false, false]);
    // The pipelines' folder deleted, and the last rows' deletion lost.
    for _ in 0..50 {
        if !folder(&root)?.join(w.pipelines()).exists() {
            break;
        }
        let mut tx = w.db.store.cross_organization().await?;
        marks.run(&mut tx, Timestamp::now()).await?;
        drop(tx);
    }
    assert!(!folder(&root)?.join(w.pipelines()).exists());
    assert_eq!(w.catalogs().await?, 1);
    for _ in 0..2 {
        w.purge(&marks).await?;
    }
    assert_eq!(w.catalogs().await?, 0);
    Ok(())
}

/// A storage root that is not the one this process started with keeps the workspace's last rows, told once.
#[tokio::test]
async fn a_replaced_storage_root_holds_the_folder_of_the_pipelines() -> TestResult {
    let w = world().await?;
    let dir = tempfile::tempdir()?;
    let root = root_in(dir.path())?;
    write(folder(&root)?, &w.pipelines(), &["p/1"])?;
    w.delete_workspace(-2).await?;
    let purges = Arc::new(w.purges(Some(&root), None)?);
    let away = dir.path().join("away");
    fs::rename(folder(&root)?, &away)?;
    fs::create_dir(folder(&root)?)?;
    fs::set_permissions(folder(&root)?, fs::Permissions::from_mode(0o700))?;
    for _ in 0..2 {
        w.purge_workspaces(&purges).await?;
    }
    assert_eq!(w.catalogs().await?, 1);
    assert_eq!(
        w.logged()?,
        [format!(
            "the files of the pipelines of deleted workspace {} cannot be deleted: the managed storage root is not \
             the folder this process started with",
            w.ws
        )]
    );
    fs::remove_dir(folder(&root)?)?;
    fs::rename(&away, folder(&root)?)?;
    w.purge_workspaces(&purges).await?;
    assert_eq!(w.catalogs().await?, 0);
    assert!(!folder(&root)?.join(w.pipelines()).exists());
    Ok(())
}

/// Below a root in a bucket, and held without the object store to reach it with. An install without a storage root has
/// no such folder.
#[tokio::test]
async fn the_pipelines_folder_goes_from_a_bucket() -> TestResult {
    let w = world().await?;
    let root = StorageRoot::parse("s3://bucket/lake/")?;
    let keys = Keys::default();
    let kept = [
        format!("{}p/1", w.pipelines()),
        format!("lake/o/{}/w/{}/_pipelines/p/1", w.org, Uuid::new_v4()),
    ];
    keys.add(kept.clone())?;
    keys.add((0..1_200).map(|n| format!("lake/{}p/{n:04}", w.pipelines())))?;
    w.delete_workspace(-2).await?;
    w.purge_workspaces(&Arc::new(w.purges(Some(&root), None)?))
        .await?;
    assert_eq!(w.catalogs().await?, 1);
    assert!(
        matches!(&w.logged()?[..], [line] if line.contains("the managed storage root cannot be used")),
    );

    w.purge_workspaces(&Arc::new(keys.purges(&w, &root)?))
        .await?;
    assert_eq!(w.catalogs().await?, 0);
    let mut expected = kept.to_vec();
    expected.sort();
    assert_eq!(keys.left()?, expected);

    let w = world().await?;
    w.delete_workspace(-2).await?;
    w.purge_workspaces(&Arc::new(w.purges(None, None)?)).await?;
    assert_eq!(w.catalogs().await?, 0);
    Ok(())
}
