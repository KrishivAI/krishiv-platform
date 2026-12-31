// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What runs in a `dbt` task's sandbox ([`DbtLaunch`]).
//!
//! The project is a folder of a volume. It is read as the job's run-as identity when the attempt starts, so an attempt
//! runs the project as it is then, and an identity that lost `READ` on the volume runs nothing. Each file's read leaves
//! the record a download leaves. The files go into the sandbox as one file, because a sandbox takes few files, and
//! nothing dbt writes reaches the volume.
//!
//! `run_dbt.py` in the sandbox does the rest. No code of the project runs in this process, and what this module gives
//! the sandbox holds no secret: the token is the sandbox's own.

use std::collections::BTreeMap;

use krishiv_platform_api::sandboxes::{HomePath, InputFile, MAX_FILES, ResultFile, SandboxFuture};
use krishiv_platform_api::volumes::VolumeReader as _;
use krishiv_platform_api::{Caller, store_error};
use krishiv_platform_catalog::volumes::files::{self, File, MAX_PAGE_SIZE};
use krishiv_platform_jobs::dbt::{
    ARGUMENT_REFUSED, DbtDefinition, MAX_RESULTS, PROJECT_INVALID, RESULTS_NAME,
};
use krishiv_platform_jobs::sandbox_task::{Launch, LaunchRequest, TaskLaunch, TaskWork};
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_types::{ApiError, ErrorCode};
use krishiv_sandbox_protocol::FileName;
use uuid::Uuid;

use crate::JobVolumes;
use crate::job_container::SIZE;
use crate::job_python::{TaskFiles, refused};
use crate::volume_files::VolumeStore;

/// The program that runs dbt.
const RUNNER: &str = include_str!("run_dbt.py");
/// The file that makes a folder a dbt project.
const PROJECT_FILE: &str = "dbt_project.yml";
/// The variable with the task's key, for the tags of dbt's queries.
const TASK: &str = "KRISHIV_DBT_TASK";
/// The most files of a project, its installed packages included.
const MAX_PROJECT_FILES: usize = 2_000;
/// What the project's files may have together, each with its place in the index. The rest of a sandbox's
/// [`MAX_FILES`] is for the other two files.
const MAX_PROJECT_BYTES: usize = MAX_FILES - (1 << 20);
/// The most of a file's entry in the index, its path included.
const ENTRY_BYTES: usize = 3 * 1024;

/// Says what runs in a `dbt` task's sandbox.
#[derive(Debug, Clone)]
pub(crate) struct DbtLaunch {
    store: Store,
    volumes: JobVolumes,
    /// `None` on an install without a store for the volumes.
    files: Option<TaskFiles>,
}

fn invalid(message: impl Into<String>) -> ApiError {
    refused(message).with_class(PROJECT_INVALID, None)
}

/// Whether a file of the project, by its path in it, goes into the sandbox: not what an earlier dbt wrote, and not a
/// profile, which the platform writes itself and which may hold someone's password.
fn wanted(path: &str) -> bool {
    let top = path.split('/').next().unwrap_or_default();
    path != "profiles.yml"
        && !(path.contains('/') && matches!(top, "target" | "logs" | ".git" | ".venv"))
}

/// One file of the project: its path in it, its path in the volume.
struct Entry {
    inside: String,
    path: String,
}

/// The files of `found` that go into the sandbox, `folder` being the project's path in the volume.
fn chosen(found: Vec<File>, folder: &str, project: &str) -> Result<Vec<Entry>, ApiError> {
    let mut bytes = 0_usize;
    let mut entries = Vec::new();
    for file in found {
        let Some(inside) = file.path.strip_prefix(folder).filter(|p| wanted(p)) else {
            continue;
        };
        bytes = bytes
            .saturating_add(usize::try_from(file.size).unwrap_or(usize::MAX))
            .saturating_add(ENTRY_BYTES);
        entries.push(Entry {
            inside: inside.to_owned(),
            path: file.path.clone(),
        });
    }
    if entries.len() > MAX_PROJECT_FILES || bytes > MAX_PROJECT_BYTES {
        return Err(invalid(format!(
            "The dbt project {project} is too large: at most {MAX_PROJECT_FILES} files and about {} MiB together.",
            MAX_PROJECT_BYTES >> 20
        )));
    }
    Ok(entries)
}

/// The files as one: a line of JSON with each path and size, then their contents in that order. `run_dbt.py` reads it.
fn packed(files: &[(String, Vec<u8>)]) -> serde_json::Result<Vec<u8>> {
    let index: Vec<(&str, usize)> = files
        .iter()
        .map(|(path, body)| (path.as_str(), body.len()))
        .collect();
    let mut all = serde_json::to_vec(&index)?;
    all.push(b'\n');
    for (_, body) in files {
        all.extend_from_slice(body);
    }
    Ok(all)
}

impl DbtLaunch {
    pub(crate) fn new(store: &Store, volumes: Option<&VolumeStore>) -> Self {
        Self {
            store: store.clone(),
            volumes: JobVolumes::new(store.clone()),
            files: volumes.map(|volumes| TaskFiles::of(store, volumes)),
        }
    }

    /// The live files under `folder`. The caller has found that the identity may read the volume. It stops past the
    /// most files a project has, so a large folder costs no more.
    async fn list(
        &self,
        org_id: Uuid,
        workspace_id: Uuid,
        volume_id: Uuid,
        folder: &str,
    ) -> Result<Vec<File>, ApiError> {
        let failed = |e| store_error(StoreError::Database(e));
        let mut tx = self
            .store
            .workspace(org_id, workspace_id)
            .await
            .map_err(store_error)?;
        let mut found: Vec<File> = Vec::new();
        let mut kept = 0;
        loop {
            let after = found.last().map(|f| f.path.clone());
            let page = files::list(&mut tx, volume_id, folder, after.as_deref(), MAX_PAGE_SIZE)
                .await
                .map_err(failed)?;
            kept += page
                .files
                .iter()
                .filter(|f| f.path.strip_prefix(folder).is_some_and(wanted))
                .count();
            found.extend(page.files);
            // An earlier dbt's `target/` may be large; ten times the most is no project.
            if !page.more || kept > MAX_PROJECT_FILES || found.len() > 10 * MAX_PROJECT_FILES {
                break;
            }
        }
        tx.rollback().await.map_err(store_error)?;
        if found.len() > 10 * MAX_PROJECT_FILES {
            return Err(invalid(format!(
                "The folder has more than {} files; a dbt project has a folder of its own.",
                10 * MAX_PROJECT_FILES
            )));
        }
        Ok(found)
    }

    /// The project's files as one, read as `caller`. A folder that is not there and one the caller may not read
    /// answer the same.
    async fn project(
        &self,
        caller: Caller,
        workspace_id: Uuid,
        project: &str,
    ) -> Result<Vec<u8>, ApiError> {
        let Some(store) = &self.files else {
            return Err(refused(
                "This install has no store for volumes, where a dbt task's project lies.",
            ));
        };
        let absent = || {
            invalid(format!(
                "The folder {project} has no {PROJECT_FILE}, or the identity the job runs as may not read it."
            ))
        };
        let at = self
            .volumes
            .resolve(&caller, workspace_id, project)
            .await?
            .ok_or_else(absent)?;
        let folder = match at.prefix.trim_end_matches('/') {
            "" => String::new(),
            folder => format!("{folder}/"),
        };
        let found = self
            .list(caller.org_id, workspace_id, at.volume_id, &folder)
            .await?;
        let entries = chosen(found, &folder, project)?;
        if !entries.iter().any(|e| e.inside == PROJECT_FILE) {
            return Err(absent());
        }
        let mut read = Vec::with_capacity(entries.len());
        let mut bytes = 0_usize;
        for Entry { inside, path } in entries {
            let body = store
                .content(caller, workspace_id, at.volume_id, &path)
                .await
                .map_err(|e| match e.code() {
                    ErrorCode::NotFound => {
                        invalid(format!("{project}/{inside} went away while it was read."))
                    }
                    ErrorCode::InvalidRequest => {
                        invalid(format!("{project}/{inside}: {}", e.message()))
                    }
                    _ => e,
                })?;
            // A file may have grown since it was listed.
            bytes = bytes.saturating_add(body.len() + ENTRY_BYTES);
            if bytes > MAX_PROJECT_BYTES {
                return Err(invalid(format!("The dbt project {project} is too large.")));
            }
            read.push((inside, body));
        }
        packed(&read)
            .map_err(|e| invalid(format!("The dbt project {project} cannot be packed: {e}")))
    }

    async fn of(&self, request: &LaunchRequest) -> Result<Launch, ApiError> {
        let TaskWork::Dbt(dbt) = &request.work else {
            return Err(refused("Only a dbt task runs here."));
        };
        let settings = settings(dbt, &request.parameters)?;
        let caller = Caller {
            org_id: request.org_id,
            principal_id: request.run_as,
        };
        let project = self
            .project(caller, request.workspace_id, &dbt.project)
            .await?;
        let mut files = BTreeMap::new();
        for (name, body) in [
            ("run_dbt.py", RUNNER.as_bytes().to_vec()),
            ("run.json", settings),
            ("project.pack", project),
        ] {
            files.insert(home(name)?, InputFile(body));
        }
        Ok(Launch {
            size: SIZE,
            // The sandbox manager takes the workspace's image, then the install's.
            image: None,
            command: Some(vec!["python3".to_owned(), "run_dbt.py".to_owned()]),
            env: BTreeMap::from([
                (TASK.to_owned(), request.attempt.task_key.clone()),
                ("PYTHONUNBUFFERED".to_owned(), "1".to_owned()),
            ]),
            mounts: Vec::new(),
            secret_files: BTreeMap::new(),
            files,
            results: vec![ResultFile {
                path: home("run_results.json")?,
                name: FileName::try_from(RESULTS_NAME.to_owned())
                    .map_err(|e| refused(e.to_string()))?,
                max_size: MAX_RESULTS,
            }],
        })
    }
}

fn home(name: &str) -> Result<HomePath, ApiError> {
    name.parse()
        .map_err(|_| refused("The task's file has no name in the sandbox."))
}

/// What `run_dbt.py` is told: dbt's arguments, and what its profile holds beside the endpoint.
fn settings(
    dbt: &DbtDefinition,
    parameters: &BTreeMap<String, String>,
) -> Result<Vec<u8>, ApiError> {
    let arguments = dbt
        .arguments(parameters)
        .map_err(|why| refused(why).with_class(ARGUMENT_REFUSED, None))?;
    Ok(serde_json::json!({
        "arguments": arguments,
        "catalog": dbt.target_catalog,
        "schema": dbt.target_schema,
        "threads": dbt.threads,
    })
    .to_string()
    .into_bytes())
}

impl TaskLaunch for DbtLaunch {
    fn launch<'a>(&'a self, request: &'a LaunchRequest) -> SandboxFuture<'a, Launch> {
        Box::pin(self.of(request))
    }
}

#[cfg(test)]
mod tests;
