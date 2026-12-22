// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `GET .../volumes/{vol}/files/{path}/versions` (`list_file_versions`), with `read` on the
//! volume: the versions of the file at the path that still have bytes, or with `deleted=true` the files deleted
//! there, each with the id and the token an undelete names. It leaves no record, as `list_files`.

use std::collections::BTreeMap;

use axum::extract::{Path, RawQuery};
use axum::{Extension, Json};
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::operation_routes::{signed_in, workspace_of};
use krishiv_platform_api::{
    ApiQuery, ApiRouter, Audit, Caller, Credential, HttpError, Method, MountError, QueryParam,
    RouteEntry, page,
};
use krishiv_platform_ext::storage::StorageBackend;
use krishiv_platform_types::{
    ApiError, DEFAULT_PAGE_SIZE, FileId, MAX_PAGE_SIZE, PageSize, PageToken, PlatformId,
    PrincipalRef, VolumeId,
};
use serde::Deserialize;
use uuid::Uuid;

use crate::volumes::FilePath;
use crate::volumes::api::{DeletedFile, FileVersionEntry, FileVersionList};
use crate::volumes::files;
use crate::volumes::route::{Files, failed, path_refusal, principals, refused};
use crate::volumes::versions::{self, DeletedPage, Version, Versions};

const QUERY: &[QueryParam] = &[
    QueryParam::one_of(
        "deleted",
        "With `true`, the files deleted at the path, in place of the live file's versions.",
        &["true", "false"],
    ),
    QueryParam::integer(
        "page_size",
        "The most versions, or deleted files, of one page.",
        1,
        MAX_PAGE_SIZE,
        DEFAULT_PAGE_SIZE,
    ),
    QueryParam::optional("page_token", "The `next_page_token` of the page before."),
];

/// `GET /api/v1/w/{ws}/volumes/{vol}/files/{path}/versions`.
pub static LIST_FILE_VERSIONS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/volumes/{vol}/files/{path}/versions",
    Credential::Needs {
        verb: "read",
        resource_kind: "volume",
    },
    Audit::ReadNotRecorded,
)
.phase(2)
.query(QUERY)
.doc(Doc {
    operation_id: "list_file_versions",
    summary: "The versions of a file whose bytes are still held, or the files deleted at its path.",
    request: None,
    answers: &[Answer::json(
        200,
        "A page of versions, or of deleted files with `deleted=true`, newest first.",
        schema::<FileVersionList>,
    )],
});

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct VersionsQuery {
    #[serde(default)]
    deleted: bool,
    page_size: Option<u32>,
    page_token: Option<PageToken>,
}

impl<B: StorageBackend> Files<B> {
    async fn versions(
        &self,
        caller: Caller,
        workspace_id: Uuid,
        volume_id: Uuid,
        path: &str,
        raw: Option<&str>,
        query: VersionsQuery,
    ) -> Result<FileVersionList, ApiError> {
        let path = FilePath::new(path).map_err(|e| path_refusal(&e))?;
        let limit = u16::try_from(PageSize::new(query.page_size)?.get()).unwrap_or(u16::MAX);
        // A token holds the path too, so it resumes no other file's list.
        let filters = format!("{}\n{}", path.as_str(), page::filters_of(raw));
        let now = jiff::Timestamp::now();
        let key = query
            .page_token
            .as_ref()
            .map(|token| page::decode(token, &filters, now))
            .transpose()?;

        let mut tx = self
            .store
            .workspace(caller.org_id, workspace_id)
            .await
            .map_err(failed)?;
        files::volume_at(&mut tx, volume_id)
            .await
            .map_err(failed)?
            .ok_or_else(ApiError::not_found)?;
        if !path.visible() {
            return Err(ApiError::not_found());
        }
        let (live, deleted) = if query.deleted {
            let after = key.as_deref().map(delete_of).transpose()?;
            let page = versions::deleted_at(&mut tx, volume_id, &path, after, limit)
                .await
                .map_err(failed)?;
            (Versions::default(), page)
        } else {
            let after = key.as_deref().map(version_of).transpose()?;
            let file = files::find(&mut tx, volume_id, &path)
                .await
                .map_err(failed)?
                .ok_or_else(ApiError::not_found)?;
            let found = versions::list(&mut tx, file.file_id, after, limit)
                .await
                .map_err(failed)?;
            (found, DeletedPage::default())
        };
        let of_deleted = deleted.files.iter().flat_map(|f| &f.versions.versions);
        let all = live.versions.iter().chain(of_deleted);
        let writers = principals(&mut tx, all.filter_map(|v| v.written_by))
            .await
            .map_err(failed)?;
        tx.commit().await.map_err(failed)?;

        let last_version = live.versions.last().filter(|_| live.more);
        let last_delete = deleted.files.last().filter(|_| deleted.more);
        let next = last_version
            .map(|v| vec![v.id.to_string().into()])
            .or_else(|| {
                last_delete.map(|f| {
                    let at = f.deleted_at.as_microsecond();
                    vec![at.into(), f.file_id.to_string().into()]
                })
            });
        Ok(FileVersionList {
            versions: shown(live.versions, true, &writers),
            deleted: deleted
                .files
                .into_iter()
                .map(|f| DeletedFile {
                    file_id: FileId::from_uuid(f.file_id),
                    version: f.version_token,
                    deleted_at: f.deleted_at.to_string(),
                    more_versions: f.versions.more,
                    versions: shown(f.versions.versions, false, &writers),
                })
                .collect(),
            next_page_token: next.map(|key| page::encode(key, &filters, now)),
        })
    }
}

/// `live`: they are the versions of a file that is there.
fn shown(
    versions: Vec<Version>,
    live: bool,
    writers: &BTreeMap<Uuid, PrincipalRef>,
) -> Vec<FileVersionEntry> {
    versions
        .into_iter()
        .map(|v| FileVersionEntry {
            version: v.name,
            kind: v.kind,
            current: live && v.head,
            committed_at: v.committed_at.to_string(),
            size: v.size.and_then(|s| u64::try_from(s).ok()),
            written_by: v.written_by.and_then(|id| writers.get(&id).cloned()),
        })
        .collect()
}

fn bad_token() -> ApiError {
    refused(
        "The page token is not one this server wrote.",
        "page_token",
        "is not valid",
    )
}

fn uuid_of(value: &serde_json::Value) -> Option<Uuid> {
    value.as_str()?.parse().ok()
}

/// The version row a page of versions resumes after.
fn version_of(key: &[serde_json::Value]) -> Result<Uuid, ApiError> {
    match key {
        [id] => uuid_of(id),
        _ => None,
    }
    .ok_or_else(bad_token)
}

/// The delete a page of deleted files resumes after.
fn delete_of(key: &[serde_json::Value]) -> Result<(jiff::Timestamp, Uuid), ApiError> {
    match key {
        [at, id] => at
            .as_i64()
            .and_then(|at| jiff::Timestamp::from_microsecond(at).ok())
            .zip(uuid_of(id)),
        _ => None,
    }
    .ok_or_else(bad_token)
}

/// Mounts [`LIST_FILE_VERSIONS`] on `router`.
pub(crate) fn mount<S, B>(
    router: ApiRouter<S>,
    files: &Files<B>,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
    B: StorageBackend + 'static,
{
    let files = files.clone();
    router.mount(
        &LIST_FILE_VERSIONS,
        move |caller: Option<Extension<Caller>>,
              Path((ws, vol, path)): Path<(String, String, String)>,
              RawQuery(raw): RawQuery,
              ApiQuery(query): ApiQuery<VersionsQuery>| async move {
            let caller = signed_in(caller).map_err(HttpError)?;
            let workspace_id = workspace_of(&ws).map_err(HttpError)?;
            let volume: VolumeId = vol.parse().map_err(|e| HttpError(ApiError::from(e)))?;
            let volume_id = volume.as_uuid();
            files
                .versions(
                    caller,
                    workspace_id,
                    volume_id,
                    &path,
                    raw.as_deref(),
                    query,
                )
                .await
                .map(Json)
                .map_err(HttpError)
        },
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_token_resumes_only_the_list_that_made_it() {
        let id = Uuid::from_u128(7);
        assert_eq!(version_of(&[json!(id)]).ok(), Some(id));
        let epoch = jiff::Timestamp::UNIX_EPOCH;
        assert_eq!(delete_of(&[json!(0), json!(id)]).ok(), Some((epoch, id)));
        for key in [vec![], vec![json!(1)], vec![json!("x")], vec![json!(id); 2]] {
            assert!(version_of(&key).is_err(), "{key:?}");
            assert!(delete_of(&key).is_err(), "{key:?}");
        }
    }
}
