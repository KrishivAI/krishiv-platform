// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the runner of `python` tasks needs beside the sandboxes ([`crate::job_container`]): what runs in an attempt's
//! sandbox ([`PythonLaunch`]).
//!
//! The task's file is read as the job's run-as identity twice: when the job is saved, which keeps the file's SHA-256
//! with the job's version, and when an attempt starts. The attempt runs the file only if it is still the saved one, and
//! an identity that lost `READ` on the volume runs nothing. Each read leaves the record a download leaves.
//! The file is put into the sandbox's home as [`MAIN`], whatever its own name is, so that a file named like a module
//! does not hide that module. The Python is the one of the sandbox's image.

use std::collections::BTreeMap;
use std::sync::Arc;

use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_api::Caller;
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::sandboxes::{HomePath, InputFile, MAX_FILES, SandboxFuture};
use krishiv_platform_api::volumes::{FileHashes, VolumeFuture, sha256_hex};
use krishiv_platform_catalog::volumes::route::Files;
use krishiv_platform_ext::storage::StaticBackend;
use krishiv_platform_ext::storage::folder::FolderBackend;
use krishiv_platform_jobs::sandbox_task::{Launch, LaunchRequest, TaskLaunch, TaskWork};
use krishiv_platform_store::Store;
use krishiv_platform_types::{ApiError, ErrorCode};
use uuid::Uuid;

use crate::JobVolumes;
use crate::job_container::SIZE;
use crate::job_volumes::Named;
use crate::s3_transport::StoreTransport;
use crate::volume_files::VolumeStore;

/// The name the task's file has in the sandbox's home.
const MAIN: &str = "main.py";
/// The variable with the run's parameters, one JSON object of strings.
const PARAMETERS: &str = "KRISHIV_JOB_PARAMETERS";

/// The volumes' files on the install's store.
#[derive(Debug, Clone)]
enum TaskFiles {
    Bucket(Files<StaticBackend<StoreTransport>>),
    Folder(Files<FolderBackend>),
}

impl TaskFiles {
    fn of(store: &Store, volumes: &VolumeStore) -> Self {
        let holds = Arc::new(RoleCheck::new(store.clone()));
        match volumes {
            VolumeStore::Bucket { store: bucket, .. } => {
                let backend = Arc::new(StaticBackend::new((**bucket).clone()));
                Self::Bucket(Files::new(store.clone(), backend, holds))
            }
            VolumeStore::Folder { backend, .. } => {
                Self::Folder(Files::new(store.clone(), Arc::new(backend.clone()), holds))
            }
        }
    }

    async fn content(
        &self,
        caller: Caller,
        workspace_id: Uuid,
        volume_id: Uuid,
        path: &str,
    ) -> Result<Vec<u8>, ApiError> {
        let max = MAX_FILES as u64;
        let recorder = Recorder::default();
        match self {
            Self::Bucket(files) => {
                files
                    .content(caller, workspace_id, volume_id, path, max, &recorder)
                    .await
            }
            Self::Folder(files) => {
                files
                    .content(caller, workspace_id, volume_id, path, max, &recorder)
                    .await
            }
        }
    }

    /// Records that `caller` may not read the volume.
    async fn refused(
        &self,
        caller: Caller,
        workspace_id: Uuid,
        volume_id: Uuid,
    ) -> Result<(), ApiError> {
        let recorder = Recorder::default();
        match self {
            Self::Bucket(files) => {
                files
                    .refused(caller, workspace_id, volume_id, &recorder)
                    .await
            }
            Self::Folder(files) => {
                files
                    .refused(caller, workspace_id, volume_id, &recorder)
                    .await
            }
        }
    }
}

/// Says what runs in a `python` task's sandbox.
#[derive(Debug, Clone)]
pub(crate) struct PythonLaunch {
    volumes: JobVolumes,
    /// `None` on an install without a store for the volumes.
    files: Option<TaskFiles>,
}

fn refused(message: impl Into<String>) -> ApiError {
    ApiError::new(ErrorCode::InvalidRequest, message)
}

impl PythonLaunch {
    pub(crate) fn new(store: &Store, volumes: Option<&VolumeStore>) -> Self {
        Self {
            volumes: JobVolumes::new(store.clone()),
            files: volumes.map(|volumes| TaskFiles::of(store, volumes)),
        }
    }

    /// The bytes of `file`, read as `caller`. A file that is not there and one the caller may not read answer the same.
    async fn read(
        &self,
        caller: Caller,
        workspace_id: Uuid,
        file: &str,
    ) -> Result<Vec<u8>, ApiError> {
        let absent = || {
            refused(format!(
                "The task's file {file} is not there, or the identity the job runs as may not read it."
            ))
        };
        let Some(files) = &self.files else {
            return Err(refused(
                "This install has no store for volumes, where a python task's file lies.",
            ));
        };
        let at = match self.volumes.look(&caller, workspace_id, file).await? {
            Named::Readable(at) => at,
            Named::Refused(volume_id) => {
                files.refused(caller, workspace_id, volume_id).await?;
                return Err(absent());
            }
            Named::Absent => return Err(absent()),
        };
        if at.prefix.is_empty() {
            return Err(refused(format!("{file} is a volume, not a file in one.")));
        }
        files
            .content(caller, workspace_id, at.volume_id, &at.prefix)
            .await
            .map_err(|e| match e.code() {
                ErrorCode::NotFound => absent(),
                ErrorCode::InvalidRequest => refused(format!("{file}: {}", e.message())),
                _ => e,
            })
    }

    async fn of(&self, request: &LaunchRequest) -> Result<Launch, ApiError> {
        let TaskWork::Python { file, sha256 } = &request.work else {
            return Err(refused("Only a python task runs here."));
        };
        let caller = Caller {
            org_id: request.org_id,
            principal_id: request.run_as,
        };
        let main = self.read(caller, request.workspace_id, file).await?;
        if sha256.as_deref() != Some(sha256_hex(&main).as_str()) {
            return Err(refused(format!(
                "The file {file} changed since the job was saved. Save the job again to run the file as it is now."
            )));
        }
        let parameters = serde_json::json!(request.parameters).to_string();
        let name: HomePath = MAIN
            .parse()
            .map_err(|_| refused("The task's file has no name in the sandbox."))?;
        Ok(Launch {
            size: SIZE,
            // The sandbox manager takes the workspace's image, then the install's.
            image: None,
            command: Some(vec!["python3".to_owned(), MAIN.to_owned()]),
            env: BTreeMap::from([
                (PARAMETERS.to_owned(), parameters),
                // What the code prints is in the log when it prints it, not when it ends.
                ("PYTHONUNBUFFERED".to_owned(), "1".to_owned()),
            ]),
            mounts: Vec::new(),
            secret_files: BTreeMap::new(),
            files: BTreeMap::from([(name, InputFile(main))]),
            results: Vec::new(),
        })
    }
}

impl FileHashes for PythonLaunch {
    fn sha256<'a>(
        &'a self,
        caller: &'a Caller,
        workspace_id: Uuid,
        path: &'a str,
    ) -> VolumeFuture<'a, String> {
        Box::pin(async move {
            let bytes = self.read(*caller, workspace_id, path).await?;
            Ok(sha256_hex(&bytes))
        })
    }
}

impl TaskLaunch for PythonLaunch {
    fn launch<'a>(&'a self, request: &'a LaunchRequest) -> SandboxFuture<'a, Launch> {
        Box::pin(self.of(request))
    }
}

#[cfg(test)]
mod tests {
    #![expect(clippy::unwrap_used, reason = "tests")]

    use std::path::Path;
    use std::time::Duration;

    use krishiv_platform_catalog::volumes::FilePath;
    use krishiv_platform_catalog::volumes::handles::{self, Cut, MAX_LIFETIME, Staged};
    use krishiv_platform_jobs::definition::file_in_volume;
    use krishiv_platform_jobs::scheduler::AttemptKey;
    use krishiv_platform_types::{PersonId, PlatformId as _, VolumeId};

    use super::*;
    use crate::job_container::NoSandboxes;
    use crate::tests::volume::{Owned, volume};

    const CODE: &[u8] = b"print('hello')\n";

    /// Writes `CODE` to `path` of the volume, as an upload whose copy has not run yet.
    async fn write(v: &Owned, root: &Path, path: &str) {
        let mut tx = v.db.store.workspace(v.org, v.ws).await.unwrap();
        sqlx::query(
            "INSERT INTO volumes (org_id, workspace_id, object_id, kind, location, versions, created_by) \
             VALUES ($1, $2, $3, 'managed', 'w/v/1/', true, $4)",
        )
        .bind(v.org)
        .bind(v.ws)
        .bind(v.volume)
        .bind(v.owner)
        .execute(&mut *tx)
        .await
        .unwrap();
        let path = FilePath::new(path).unwrap();
        let cut = Cut {
            volume_id: v.volume,
            path: &path,
            principal_id: v.owner,
            if_version: None,
            replace_head: false,
            lifetime: MAX_LIFETIME,
        };
        let handle = handles::cut(&mut tx, &cut).await.unwrap();
        let staged = Staged {
            etag: "e1",
            size: 15,
            checksum: Some("sha"),
        };
        handles::commit(&mut tx, handle.file_id, handle.id, &staged)
            .await
            .unwrap();
        let head: String =
            sqlx::query_scalar("SELECT head_object FROM volume_files WHERE volume_id = $1")
                .bind(v.volume)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        tx.commit().await.unwrap();
        let at = root.join(head);
        tokio::fs::create_dir_all(at.parent().unwrap())
            .await
            .unwrap();
        tokio::fs::write(at, CODE).await.unwrap();
    }

    fn request(v: &Owned, run_as: Uuid, work: TaskWork) -> LaunchRequest {
        LaunchRequest {
            org_id: v.org,
            workspace_id: v.ws,
            attempt: AttemptKey {
                run_id: Uuid::new_v4(),
                task_key: "a".to_owned(),
                repair_pass: 0,
                attempt: 1,
            },
            compute_id: Uuid::new_v4(),
            run_as,
            work,
            parameters: BTreeMap::from([("day".to_owned(), "a \"b\"".to_owned())]),
            time_left: Duration::from_secs(60),
        }
    }

    fn python(file: &str) -> TaskWork {
        TaskWork::Python {
            file: file.to_owned(),
            sha256: Some(sha256_hex(CODE)),
        }
    }

    fn over(v: &Owned, root: &Path) -> PythonLaunch {
        let holds = Arc::new(RoleCheck::new(v.db.store.clone()));
        let backend = Arc::new(FolderBackend::new(root));
        PythonLaunch {
            volumes: JobVolumes::new(v.db.store.clone()),
            files: Some(TaskFiles::Folder(Files::new(
                v.db.store.clone(),
                backend,
                holds,
            ))),
        }
    }

    #[tokio::test]
    async fn the_file_is_read_as_the_run_as_identity_and_run_with_the_parameters() {
        let v = volume().await.unwrap();
        let root = tempfile::tempdir().unwrap();
        write(&v, root.path(), "jobs/random.py").await;
        let launch = over(&v, root.path());

        let work = python("/Volumes/c/s/v/jobs/random.py");
        let made = launch.launch(&request(&v, v.owner, work)).await.unwrap();
        assert_eq!(made.command.unwrap(), ["python3", "main.py"]);
        let files: Vec<_> = made.files.into_iter().collect();
        assert_eq!(
            files,
            [("main.py".parse().unwrap(), InputFile(CODE.to_vec()))]
        );
        assert_eq!(made.env[PARAMETERS], r#"{"day":"a \"b\""}"#);
        assert!(made.image.is_none() && made.secret_files.is_empty());

        let mut tx = v.db.store.workspace(v.org, v.ws).await.unwrap();
        let read: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM audit_records WHERE action = 'file.download' AND outcome = 'allowed'",
        )
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        assert_eq!(read, 1);
    }

    /// A job is saved with exactly the paths that the catalog can read later; only a folder's `/` at the end differs.
    #[test]
    fn a_saved_path_is_one_the_catalog_reads() {
        use krishiv_platform_catalog::volumes::VolumePath;
        let long = |n: usize| format!("/Volumes/c/s/v/{}", "a".repeat(n));
        let paths = [
            ("/Volumes/c/s/v/a.py", true),
            ("/Volumes/c/s/v/sub/a b.py", true),
            ("/Volumes/é/s/v/é.py", true),
            ("vol://c.s.v/a.py", true),
            (&long(512), true),
            (&long(513), false),
            ("/Volumes/c/s/v", false),
            ("/Volumes//s/v/a.py", false),
            ("/Volumes/c/s/v//a.py", false),
            ("/Volumes/c/s/v/./a.py", false),
            ("/Volumes/c/s/v/../a.py", false),
            ("/Volumes/c/s/v/a\\b.py", false),
            ("/Volumes/c/s/v/a\n.py", false),
            ("/Volumes/c\u{0}/s/v/a.py", false),
            ("/Volumes/c\u{e000}/s/v/a.py", false),
            ("vol://c.s/a.py", false),
            ("vol://c.s.v.w/a.py", false),
            ("a.py", false),
        ];
        for (path, good) in paths {
            let read = VolumePath::parse(path).is_ok_and(|p| p.file.is_some());
            assert_eq!(read, good, "the catalog: {path:?}");
            assert_eq!(file_in_volume(path), good, "the job: {path:?}");
        }
        assert!(!file_in_volume("/Volumes/c/s/v/a/"), "a folder");
    }

    #[tokio::test]
    async fn only_the_file_that_was_saved_runs() {
        let v = volume().await.unwrap();
        let root = tempfile::tempdir().unwrap();
        write(&v, root.path(), "etl.py").await;
        let launch = over(&v, root.path());
        let file = "/Volumes/c/s/v/etl.py";
        let caller = Caller {
            org_id: v.org,
            principal_id: v.owner,
        };
        let saved = launch.sha256(&caller, v.ws, file).await.unwrap();
        assert_eq!(saved, sha256_hex(CODE));
        let mut tx = v.db.store.workspace(v.org, v.ws).await.unwrap();
        let head: String = sqlx::query_scalar("SELECT head_object FROM volume_files")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        tx.rollback().await.unwrap();
        // As long as the saved one, so its size says nothing.
        tokio::fs::write(root.path().join(&head), b"print('olleh')\n")
            .await
            .unwrap();

        let with = |sha256| TaskWork::Python {
            file: file.to_owned(),
            sha256,
        };
        for hash in [Some(saved), None] {
            let refused = launch
                .launch(&request(&v, v.owner, with(hash)))
                .await
                .unwrap_err();
            assert_eq!(refused.code(), ErrorCode::InvalidRequest);
            assert!(
                refused.message().contains("changed since"),
                "{}",
                refused.message()
            );
        }
        let again = launch.sha256(&caller, v.ws, file).await.unwrap();
        let made = launch
            .launch(&request(&v, v.owner, with(Some(again))))
            .await
            .unwrap();
        let files: Vec<_> = made.files.into_values().collect();
        assert_eq!(files, [InputFile(b"print('olleh')\n".to_vec())]);

        tokio::fs::remove_file(root.path().join(head))
            .await
            .unwrap();
        let gone = launch.sha256(&caller, v.ws, file).await.unwrap_err();
        assert!(
            gone.message().contains("is not there"),
            "{}",
            gone.message()
        );
    }

    #[tokio::test]
    async fn a_file_that_cannot_be_run_is_refused_with_the_reason() {
        let v = volume().await.unwrap();
        let root = tempfile::tempdir().unwrap();
        write(&v, root.path(), "etl.py").await;
        let launch = over(&v, root.path());
        let bare = PythonLaunch::new(&v.db.store, None);
        let there = "/Volumes/c/s/v/etl.py";
        let cases: [(&dyn TaskLaunch, Uuid, &str, &str); 6] = [
            (&launch, v.outsider, there, "may not read it"),
            (&launch, v.owner, "/Volumes/c/s/v/no.py", "is not there"),
            (&launch, v.owner, "/Volumes/c/s/w/etl.py", "is not there"),
            (&launch, v.owner, "/Volumes/c/s/v", "is a volume"),
            (&bare, v.owner, there, "no store for volumes"),
            (&NoSandboxes, v.owner, there, "has no sandboxes"),
        ];
        for (launch, run_as, file, says) in cases {
            let refused = launch
                .launch(&request(&v, run_as, python(file)))
                .await
                .unwrap_err();
            assert_eq!(refused.code(), ErrorCode::InvalidRequest, "{file}");
            assert!(refused.message().contains(says), "{}", refused.message());
        }
        // The refusal is in the audit log, for the volume and the identity; what is not there was not refused.
        let mut tx = v.db.store.workspace(v.org, v.ws).await.unwrap();
        let denied: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT principal_id, object_kind, object_id FROM audit_records \
             WHERE action = 'file.download' AND outcome = 'denied'",
        )
        .fetch_all(&mut *tx)
        .await
        .unwrap();
        let outsider = PersonId::from_uuid(v.outsider).to_string();
        let volume = VolumeId::from_uuid(v.volume).to_string();
        assert_eq!(denied, [(outsider, "volume".to_owned(), volume)]);
    }
}
