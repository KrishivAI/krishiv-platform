// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The files of a deployment as a download, and the audit record of it, which commits before the first byte.

use axum::http::header::{CONTENT_DISPOSITION, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS};
use axum::http::{HeaderMap, HeaderValue};
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::{Caller, CallerToken, store_error};
use krishiv_platform_store::records::audit::{
    AuditRecord, Object, Outcome, Party, PrincipalKind, RecordTable, write_record,
};
use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_types::{
    ApiError, PersonId, PlatformId, ProjectDeploymentId, ServicePrincipalId, SupportId,
};
use uuid::Uuid;

use crate::reads::{Found, deployment_id, version_text};

/// The action of the record.
pub const DOWNLOAD: &str = "project_deployment.download";

/// The class of the `410` of a deployment whose files went to make room.
pub const FILES_REMOVED: &str = "KRISHIV_PROJECT_DEPLOYMENT_FILES_REMOVED";

/// The media type of a bundle.
pub const TAR: &str = "application/x-tar";

/// A deployment's files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Files {
    id: ProjectDeploymentId,
    version: String,
    tar: Vec<u8>,
}

/// Who downloads, and with what.
#[derive(Debug, Clone, Copy)]
pub struct By {
    /// The caller.
    pub caller: Caller,
    /// The token of the request, if it came with one.
    pub token: Option<CallerToken>,
    /// The request's support id.
    pub support: Option<SupportId>,
}

/// The files of the deployment `id` of `found`.
///
/// # Errors
/// `404` if that target has no such deployment; `410` once it lost its files, also if the same files are stored again;
/// the store refused.
pub async fn files(tx: &mut TenantTx, found: &Found, id: &str) -> Result<Files, ApiError> {
    let id = deployment_id(id)?;
    let target = found.row.ok_or_else(ApiError::not_found)?;
    let row: Option<(Vec<u8>, Option<Vec<u8>>)> = sqlx::query_as(
        "SELECT d.bundle_hash, b.bytes FROM project_deployments d \
         LEFT JOIN project_blobs b \
           ON (b.org_id, b.workspace_id, b.hash) = (d.org_id, d.workspace_id, d.bundle_hash) \
              AND d.storage <> 'lost' \
         WHERE d.target_id = $1 AND d.id = $2",
    )
    .bind(target)
    .bind(id.as_uuid())
    .fetch_optional(&mut **tx)
    .await
    .map_err(|e| store_error(e.into()))?;
    let (hash, tar) = row.ok_or_else(ApiError::not_found)?;
    let tar = tar.ok_or_else(|| {
        ApiError::gone("The files of this deployment are no longer stored.")
            .with_class(FILES_REMOVED, None)
            .with_hint("They were removed to make room for newer ones. Its version names them: look in the project's repository.")
    })?;
    Ok(Files {
        id,
        version: version_text(&hash),
        tar,
    })
}

/// Records in `tx` that `by` downloaded `files` of `target` in `project`, and whose row `found` is on a per-person one. Commit it before the first byte is sent.
///
/// # Errors
/// The store refused: then nothing may be sent.
pub async fn record(
    tx: &mut TenantTx,
    by: By,
    (project, target): (&str, &str),
    found: &Found,
    files: &Files,
) -> Result<(), ApiError> {
    let principal = by.caller.principal_id;
    let kind: String = sqlx::query_scalar("SELECT kind FROM principals WHERE id = $1")
        .bind(principal)
        .fetch_one(&mut **tx)
        .await
        .map_err(|e| store_error(StoreError::from(e)))?;
    let (kind, principal) = match kind.as_str() {
        "person" => (
            PrincipalKind::Person,
            PersonId::from_uuid(principal).to_string(),
        ),
        "agent" => (
            PrincipalKind::Agent,
            ServicePrincipalId::from_uuid(principal).to_string(),
        ),
        _ => (
            PrincipalKind::Service,
            ServicePrincipalId::from_uuid(principal).to_string(),
        ),
    };
    let id = files.id.to_string();
    let token = by.token.map(|token| token.0.to_string());
    let support = by.support.map(|support| support.to_string());
    let mut details = vec![
        ("project", project),
        ("target", target),
        ("version", files.version.as_str()),
    ];
    details.extend(found.person().map(|person| ("person", person)));
    let mut record = AuditRecord::new(
        Uuid::new_v4(),
        RecordTable::Workspace,
        DOWNLOAD,
        Outcome::Allowed,
    );
    record.principal = Some(Party {
        id: &principal,
        name: None,
        kind,
    });
    record.token_id = token.as_deref();
    record.object = Some(Object {
        kind: "project_deployment",
        id: Some(&id),
        name: None,
    });
    record.details = &details;
    record.support_id = support.as_deref();
    write_record(tx, &record)
        .await
        .map(|_| ())
        .map_err(store_error)
}

impl IntoResponse for Files {
    /// A file to save, never a page to show: a bundle is whatever somebody uploaded.
    fn into_response(self) -> Response {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static(TAR));
        headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
        // An id is letters, digits and `_`.
        let name = HeaderValue::try_from(format!("attachment; filename=\"{}.tar\"", self.id));
        headers.insert(
            CONTENT_DISPOSITION,
            name.unwrap_or(HeaderValue::from_static("attachment")),
        );
        (headers, self.tar).into_response()
    }
}
