// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The files API's shapes (platform 0.2 topic T5, part DI-1 C3, draft):
//! the route table under `/api/v1/w/{ws}/` and the request and answer bodies. Handlers are in
//! [`crate::volumes::route`] as DI-1 builds them (design note in the PR); these shapes are what the console (T13),
//! the CLI's `krishiv fs cp` (T6) and the SDKs (T7) build against.
//!
//! The upload's declared plan is checked by [`UploadRequest::plan`] with the same rules as `uploads::Plan::new`, so
//! a route turns a bad plan into `400` before any handle is cut.

use std::fmt;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use krishiv_platform_ext::storage::PartSpec;
use krishiv_platform_types::{FileId, FileWriteHandleId, PageToken, PrincipalRef};

use crate::volumes::FilePath;
use crate::volumes::uploads::{Plan, PlanError};

/// One route of the files API: method, path under `/api/v1/w/{ws}`, and the operation id (never changes once
/// published, `api.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FilesRoute {
    /// The HTTP method.
    pub method: &'static str,
    /// The path under `/api/v1/w/{ws}`.
    pub path: &'static str,
    /// The operation id.
    pub operation_id: &'static str,
    /// The week of DI-1 that serves it (1: the first week's slice; 2, 3: later in the topic PR).
    pub week: u8,
}

/// The files API, in the order DI-1 builds it.
pub const ROUTES: &[FilesRoute] = &[
    FilesRoute {
        method: "POST",
        path: "/volumes/{vol}/files:upload",
        operation_id: "start_file_upload",
        week: 1,
    },
    FilesRoute {
        method: "POST",
        path: "/volumes/{vol}/files:complete",
        operation_id: "complete_file_upload",
        week: 1,
    },
    FilesRoute {
        method: "POST",
        path: "/volumes/{vol}/files:abort",
        operation_id: "abort_file_upload",
        week: 1,
    },
    FilesRoute {
        method: "GET",
        path: "/volumes/{vol}/files",
        operation_id: "list_files",
        week: 1,
    },
    FilesRoute {
        method: "GET",
        path: "/volumes/{vol}/files/{path}",
        operation_id: "read_file",
        week: 1,
    },
    FilesRoute {
        method: "DELETE",
        path: "/volumes/{vol}/files/{path}",
        operation_id: "delete_file",
        week: 1,
    },
    FilesRoute {
        method: "GET",
        path: "/volumes/{vol}/files/{path}/versions",
        operation_id: "list_file_versions",
        week: 2,
    },
    FilesRoute {
        method: "POST",
        path: "/volumes/{vol}/files/{path}:restore",
        operation_id: "restore_file",
        week: 2,
    },
    FilesRoute {
        method: "POST",
        path: "/volumes/{vol}/files/{path}:move",
        operation_id: "move_file",
        week: 2,
    },
    // D9 phase 2 (resume a broken upload): the parts already stored, so a client sends only the rest.
    FilesRoute {
        method: "GET",
        path: "/volumes/{vol}/uploads/{handle}",
        operation_id: "get_file_upload",
        week: 2,
    },
    FilesRoute {
        method: "POST",
        path: "/volumes/{vol}:credentials",
        operation_id: "get_volume_credentials",
        week: 3,
    },
];

/// What a key of a volume may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CredentialsMode {
    /// Read the files and list them.
    Read,
    /// Write files. Needs `write` on the volume, and room in its schema's storage limit.
    WriteFiles,
    /// Delete files. Needs `write` on the volume.
    DeleteFiles,
}

/// `POST /volumes/{vol}:credentials`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CredentialsRequest {
    /// The place in the volume: a folder when it ends in `/`, one exact file otherwise; empty or absent for the whole
    /// volume.
    #[serde(default)]
    pub prefix: String,
    /// What the key may do.
    pub mode: CredentialsMode,
}

/// A short-lived key of the object store. It works until `expires_at`, also when the caller's access is taken away
/// before.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct CredentialsAnswer {
    /// The object store's address.
    pub endpoint: String,
    /// The region to sign for.
    pub region: String,
    /// The bucket.
    pub bucket: String,
    /// The prefix in the bucket the key covers: everything below it when it ends in `/`, one exact key otherwise.
    pub prefix: String,
    /// The access key's id.
    pub access_key_id: String,
    /// The secret key.
    pub secret_access_key: String,
    /// The session token, sent with every request.
    pub session_token: String,
    /// When the key stops working.
    #[schema(format = DateTime)]
    pub expires_at: String,
}

impl fmt::Debug for CredentialsAnswer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CredentialsAnswer")
            .field("endpoint", &self.endpoint)
            .field("region", &self.region)
            .field("bucket", &self.bucket)
            .field("prefix", &self.prefix)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// One declared part of an upload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UploadPart {
    /// 1..n, no gap.
    pub number: u16,
    /// Bytes.
    pub size: u64,
    /// SHA-256, base64.
    pub sha256: String,
}

/// `POST /volumes/{vol}/files:upload`. `Idempotency-Key` is optional and the start does not replay under it: a retry starts a second upload (the first is aborted by housekeeping after 24 hours), and the same key with another request is not refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UploadRequest {
    /// The file's path in the volume.
    pub path: String,
    /// The file's size: at most 5 GB.
    pub size: u64,
    /// The parts, in order.
    pub parts: Vec<UploadPart>,
    /// The version token the upload replaces; absent for a new file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = String, required = false, nullable = false)]
    pub if_version: Option<Uuid>,
}

impl UploadRequest {
    /// The path, checked as a store key.
    ///
    /// # Errors
    /// [`crate::volumes::VolumePathError`] for a path the volume cannot hold.
    pub fn file_path(&self) -> Result<FilePath, crate::volumes::VolumePathError> {
        FilePath::new(&self.path)
    }

    /// The declared plan, checked.
    ///
    /// # Errors
    /// [`PlanError`]: `400 KRISHIV_FILE_TOO_LARGE` or `400 KRISHIV_UPLOAD_PLAN_INVALID` ([`PlanError::class`]).
    pub fn plan(&self) -> Result<Plan, PlanError> {
        Plan::new(
            self.size,
            self.parts
                .iter()
                .map(|p| PartSpec {
                    number: p.number,
                    size: p.size,
                    checksum_sha256: p.sha256.clone(),
                })
                .collect(),
        )
    }
}

/// The schema of `headers`: a list of `[name, value]` pairs, each exactly two strings.
fn header_pairs() -> utoipa::openapi::schema::Array {
    use utoipa::openapi::schema::{ArrayBuilder, ObjectBuilder, Type};
    let text = ObjectBuilder::new().schema_type(Type::String);
    let pair = ArrayBuilder::new()
        .items(text)
        .min_items(Some(2))
        .max_items(Some(2));
    ArrayBuilder::new()
        .items(pair)
        .description(Some(
            "The headers to send, signed with the URL (`content-length`, `x-amz-checksum-sha256`).",
        ))
        .build()
}

/// A part's URL: `PUT` the part's bytes there with exactly `headers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct UploadPartUrl {
    /// The part's number.
    pub number: u16,
    /// The URL: pre-signed for the store's public address, or the file proxy's. Never on the console's own origin,
    /// so the console's `connect-src` names that host.
    pub url: String,
    /// The headers to send, signed with the URL (`content-length`, `x-amz-checksum-sha256`).
    #[schema(schema_with = header_pairs)]
    pub headers: Vec<(String, String)>,
}

/// The answer to `files:upload`: `201`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct UploadAnswer {
    /// The upload's handle: `:complete`, `:abort` and the resume read name it.
    pub handle: FileWriteHandleId,
    /// The file's id (kept across moves).
    pub file_id: FileId,
    /// When the handle ends, RFC 3339 (24 h after the start; housekeeping aborts it then). The parts' URLs end
    /// sooner.
    #[schema(format = DateTime)]
    pub expires_at: String,
    /// One URL per declared part.
    pub parts: Vec<UploadPartUrl>,
}

/// One stored part, as the store answered its `PUT`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CompletedPart {
    /// The part's number.
    pub number: u16,
    /// The `ETag` header of the part's `PUT`, with its quotes. A browser reads it only when the store's CORS rules
    /// expose `ETag`.
    pub etag: String,
}

/// `POST /volumes/{vol}/files:complete`. `Idempotency-Key` optional.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CompleteRequest {
    /// The upload's handle.
    pub handle: FileWriteHandleId,
    /// Every declared part, in order. Their checksums are the ones `files:upload` declared.
    pub parts: Vec<CompletedPart>,
}

/// `POST /volumes/{vol}/files:abort`. `Idempotency-Key` optional.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct HandleRequest {
    /// The upload's handle.
    pub handle: FileWriteHandleId,
}

/// A file as a list or a completed upload shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct FileEntry {
    /// The path in the volume.
    pub path: String,
    /// The file's id.
    pub file_id: FileId,
    /// Bytes.
    pub size: u64,
    /// The current version's token (`If-Match` / `if_version` of the next write).
    #[schema(value_type = String)]
    pub version: Uuid,
    /// RFC 3339.
    #[schema(format = DateTime)]
    pub modified_at: String,
    /// The principal that wrote the current version, with its name; absent for bytes written outside the platform.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub modified_by: Option<PrincipalRef>,
}

/// `GET /volumes/{vol}/files?prefix=&delimiter=&page_token=&page_size=`: cursor-paged by path (TA4.3); `.staging/`
/// and `.versions/` never shown. Without `delimiter` every file under the prefix, flat. With `delimiter=/` (the only
/// one) one level: the files directly under the prefix and its `folders`, which page together in one byte order, so
/// `page_size` counts both.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct FileList {
    /// The page.
    pub files: Vec<FileEntry>,
    /// With `delimiter=/`: the page's folders, each the path from the volume's root with its final `/`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schema(required = false)]
    pub folders: Vec<String>,
    /// The next page's token; absent on the last page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub next_page_token: Option<PageToken>,
}

/// The answer to `GET /volumes/{vol}/files/{path}` (`{path}` is one percent-encoded segment): the file, and
/// where its bytes are. No content passes through this API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct FileRead {
    /// The file as it was when the URL was made.
    pub file: FileEntry,
    /// `GET` it with no credentials: the store sends the bytes as a download. It reads this one object for at most 15
    /// minutes, maybe less; anyone who has it can use it. A write to the file may end it sooner (`404`) or make it
    /// read the new bytes: ask again for another.
    pub url: String,
}

/// The answer to `DELETE /volumes/{vol}/files/{path}?if_version=`: the file id and the new token, which
/// an undelete (`:restore` with `file_id`) names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct DeleteAnswer {
    /// The file's id.
    pub file_id: FileId,
    /// The deleted row's token.
    #[schema(value_type = String)]
    pub version: Uuid,
}

/// How a version came to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum VersionKind {
    /// A write through the platform.
    Save,
    /// Bytes written to the store outside the platform.
    Outside,
}

/// A version of a file whose bytes are still held.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct FileVersionEntry {
    /// The version's name, which `:restore` takes: `s<number>`, or `x<store version id>` for an outside write found
    /// only in the store's history.
    pub version: String,
    /// What made it.
    pub kind: VersionKind,
    /// Whether it is the live file's current version, which a restore of it leaves as it is. A deleted file has none.
    pub current: bool,
    /// RFC 3339.
    #[schema(format = DateTime)]
    pub committed_at: String,
    /// Bytes; absent when they were not recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub size: Option<u64>,
    /// The principal that wrote it, with its name; absent for bytes written outside the platform.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub written_by: Option<PrincipalRef>,
}

/// A deleted file of the path: what an undelete (`:restore` with `file_id`) names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct DeletedFile {
    /// The file's id.
    pub file_id: FileId,
    /// The deleted row's token, the undelete's `if_version`.
    #[schema(value_type = String)]
    pub version: Uuid,
    /// RFC 3339.
    #[schema(format = DateTime)]
    pub deleted_at: String,
    /// Its newest versions whose bytes are still held, newest first, at most 100; none when it cannot come back.
    pub versions: Vec<FileVersionEntry>,
    /// Whether it has more versions than these.
    pub more_versions: bool,
}

/// The answer to `GET /volumes/{vol}/files/{path}/versions`: the versions of the file at the path or, with
/// `deleted=true`, the files deleted there. `page_size` counts the one it lists.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct FileVersionList {
    /// The live file's versions, newest first; empty with `deleted=true`.
    pub versions: Vec<FileVersionEntry>,
    /// With `deleted=true`: the files deleted at the path, the newest delete first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schema(required = false)]
    pub deleted: Vec<DeletedFile>,
    /// The next page's token; absent on the last page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub next_page_token: Option<PageToken>,
}

/// `POST /volumes/{vol}/files/{path}:restore`: makes a version's bytes the file's current version again or, with
/// `file_id`, brings back a file deleted at the path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RestoreRequest {
    /// The version's name, as `list_file_versions` gives it.
    pub version: String,
    /// The file's `version` as the caller read it; with `file_id`, the deleted file's.
    #[schema(value_type = String)]
    pub if_version: Uuid,
    /// The deleted file to bring back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub file_id: Option<FileId>,
}

/// `POST /volumes/{vol}/files/{path}:move`: moves a file inside its volume or, when both paths end in `/`, every file
/// of a folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MoveRequest {
    /// The new path in the same volume. A folder's ends in `/`.
    pub to: String,
    /// The file's `version` as the caller read it. Required for a file, refused for a folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = String, nullable = false)]
    pub if_version: Option<Uuid>,
}

/// The answer to `:move`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct MoveAnswer {
    /// How many files moved; `0` when the file was at that path already.
    pub moved: u32,
    /// The file at its new path; absent for a folder. Its `file_id` and `version` are the same as before the move.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub file: Option<FileEntry>,
}

/// The answer to `GET /volumes/{vol}/uploads/{handle}`: an open upload as a client that lost its state goes on with
/// it. It sends the `missing` parts, then calls `:complete` with their `ETag`s and the ones in `stored`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct UploadState {
    /// The handle.
    pub handle: FileWriteHandleId,
    /// The file's id.
    pub file_id: FileId,
    /// The file's path in the volume.
    pub path: String,
    /// When the handle ends, RFC 3339. Reading the upload does not move it.
    #[schema(format = DateTime)]
    pub expires_at: String,
    /// The parts as `files:upload` declared them, so a client can check it holds the same bytes.
    pub parts: Vec<UploadPart>,
    /// The parts the store holds with their declared size and SHA-256.
    pub stored: Vec<CompletedPart>,
    /// The other parts, each with a new URL.
    pub missing: Vec<UploadPartUrl>,
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    const MIB: u64 = 1024 * 1024;

    fn sha() -> String {
        // 32 zero bytes, base64.
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".to_owned()
    }

    #[test]
    fn every_route_is_unique_and_has_a_stable_operation_id() {
        let ids: BTreeSet<_> = ROUTES.iter().map(|r| r.operation_id).collect();
        assert_eq!(ids.len(), ROUTES.len());
        let keys: BTreeSet<_> = ROUTES.iter().map(|r| (r.method, r.path)).collect();
        assert_eq!(keys.len(), ROUTES.len());
        for route in ROUTES {
            assert!(route.path.starts_with("/volumes/{vol}"), "{route:?}");
            assert!((1..=3).contains(&route.week), "{route:?}");
        }
    }

    #[test]
    fn the_first_week_serves_upload_list_read_and_delete() {
        let week1: BTreeSet<_> = ROUTES
            .iter()
            .filter(|r| r.week == 1)
            .map(|r| r.operation_id)
            .collect();
        for id in [
            "start_file_upload",
            "complete_file_upload",
            "abort_file_upload",
            "list_files",
            "read_file",
            "delete_file",
        ] {
            assert!(week1.contains(id), "{id}");
        }
    }

    #[test]
    fn an_upload_request_reads_as_the_api_writes_it() -> Result<(), serde_json::Error> {
        let body = serde_json::json!({
            "path": "raw/orders.csv",
            "size": 6 * MIB,
            "parts": [
                {"number": 1, "size": 5 * MIB, "sha256": sha()},
                {"number": 2, "size": MIB, "sha256": sha()}
            ]
        });
        let request: UploadRequest = serde_json::from_value(body)?;
        assert_eq!(request.if_version, None);
        assert!(request.file_path().is_ok());
        assert!(request.plan().is_ok(), "{:?}", request.plan());
        Ok(())
    }

    #[test]
    fn a_bad_plan_is_refused_before_any_handle() {
        let request = UploadRequest {
            path: "a.csv".into(),
            size: 2 * MIB,
            parts: vec![
                UploadPart {
                    number: 1,
                    size: MIB,
                    sha256: sha(),
                },
                UploadPart {
                    number: 2,
                    size: MIB,
                    sha256: sha(),
                },
            ],
            if_version: None,
        };
        // Part 1 is under 5 MiB and not the last.
        assert_eq!(
            request.plan().map_err(|e| e.class()),
            Err("KRISHIV_UPLOAD_PLAN_INVALID")
        );
        let big = UploadRequest {
            size: 6_000_000_000,
            ..request
        };
        assert_eq!(
            big.plan().map_err(|e| e.class()),
            Err("KRISHIV_FILE_TOO_LARGE")
        );
    }
}
