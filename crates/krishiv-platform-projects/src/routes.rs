// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The routes of project deployments, under `/api/v1/w/{ws}/projects`.
//!
//! A project is no object of the access model: its targets have owners and the right to make one is a grant on the
//! workspace. So each entry asks the gate only for `use` on the workspace, and the handler decides the rest. Whoever
//! may not do a thing gets the `404` of a project that does not exist.

use std::sync::Arc;

use axum::Extension;
use axum::body::Bytes;
use axum::extract::{FromRequest, Path, Request};
use axum::http::StatusCode;
use krishiv_platform_api::access::HoldsCheck;
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::operation_routes::no_fields;
use krishiv_platform_api::{
    ApiJson, ApiRouter, Audit, Caller, Credential, HttpError, Method, MountError, RouteEntry,
    not_a_workspace_id, store_error,
};
use krishiv_platform_store::{Store, TenantTx};
use krishiv_platform_types::{ApiError, ErrorCode, FieldProblem, PlatformId, WorkspaceId};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::bundles::{self, BUNDLE_BYTES, Bundle, NotStored};
use crate::room::{Full, Hash, Limits};
use crate::suffix;

/// `PUT /api/v1/w/{ws}/projects/{project}/bundles/{version}`. An upload leaves no audit record: it changes nothing
/// that anyone else can see, and the deployment that uses it has one.
pub static PUT_BUNDLE: RouteEntry = RouteEntry::new(
    Method::Put,
    "/api/v1/w/{ws}/projects/{project}/bundles/{version}",
    Credential::Needs {
        verb: "use",
        resource_kind: "workspace",
    },
    Audit::ReadNotRecorded,
)
.phase(2)
.body_limit(BUNDLE_BYTES)
.bytes_body("application/x-tar")
.doc(Doc {
    operation_id: "put_project_bundle",
    summary: "Uploads the files of a project for a plan: a tar of at most 1 MiB, under the SHA-256 of its bytes.",
    request: None,
    answers: &[Answer::empty(204, "The bundle is stored.")],
});

/// `POST /api/v1/w/{ws}/projects:suffix`. The first call makes the suffix, every later one answers the same. It leaves
/// no audit record: it gives no right, and nobody else's answer changes.
pub static MAKE_SUFFIX: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/projects:suffix",
    Credential::Needs {
        verb: "use",
        resource_kind: "workspace",
    },
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "make_project_suffix",
    summary: "The caller's own suffix, which the names of their objects end in on a target with a row for each \
              person. The first call makes it; it never changes.",
    request: None,
    answers: &[Answer::json(200, "The suffix.", schema::<SuffixBody>)],
});

/// The answer of [`MAKE_SUFFIX`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct SuffixBody {
    /// The suffix: a lower case letter, then at most 15 of `a-z` and `0-9`.
    pub suffix: String,
}

/// The entries of this module.
#[must_use]
pub fn project_entries() -> Vec<&'static RouteEntry> {
    vec![&PUT_BUNDLE, &MAKE_SUFFIX]
}

/// The project routes: the store, the limits, and the question whether the caller may make a project.
#[derive(Clone)]
pub struct Projects {
    store: Store,
    holds: Arc<dyn HoldsCheck>,
    limits: Limits,
}

impl std::fmt::Debug for Projects {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Projects").finish_non_exhaustive()
    }
}

impl Projects {
    /// Over `store`, within `limits`; `holds` is asked whether the caller holds `CREATE PROJECT` on the workspace.
    #[must_use]
    pub fn new(store: Store, holds: Arc<dyn HoldsCheck>, limits: Limits) -> Self {
        Self {
            store,
            holds,
            limits,
        }
    }

    /// Refuses with `404` whoever may not upload to `project`: those who may are a holder of `CREATE PROJECT`, the
    /// owner of a target in it, and every member if it has a target for each person.
    async fn may_upload(&self, caller: &Caller, ws: &str, project: &str) -> Result<(), ApiError> {
        let params = [("ws".to_owned(), ws.to_owned())];
        if self
            .holds
            .holds(caller, "create", "project", &params)
            .await?
        {
            return Ok(());
        }
        let mut tx = self.workspace(caller, ws).await?;
        let may: bool = sqlx::query_scalar(
            "SELECT EXISTS ( \
               SELECT 1 FROM projects p \
               JOIN project_target_names n \
                 ON (n.org_id, n.workspace_id, n.project_id) = (p.org_id, p.workspace_id, p.id) \
               LEFT JOIN project_targets t \
                 ON (t.org_id, t.workspace_id, t.target_name_id) = (n.org_id, n.workspace_id, n.id) \
               WHERE p.name = $1 AND (n.per_person OR t.owner_id = $2))",
        )
        .bind(project)
        .bind(caller.principal_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| store_error(e.into()))?;
        tx.rollback().await.map_err(store_error)?;
        may.then_some(()).ok_or_else(ApiError::not_found)
    }

    async fn workspace(&self, caller: &Caller, ws: &str) -> Result<TenantTx, ApiError> {
        let id = workspace_of(ws)?;
        self.store
            .workspace(caller.org_id, id.as_uuid())
            .await
            .map_err(store_error)
    }

    async fn put_bundle(
        &self,
        caller: &Caller,
        (ws, project, version): (&str, &str, &str),
        request: Request,
    ) -> Result<(), ApiError> {
        let workspace = workspace_of(ws)?.as_uuid();
        self.may_upload(caller, ws, project).await?;
        if !is_name(project) {
            return Err(invalid(
                "The project's name is not valid.",
                "project",
                "starts with a lower case letter and has at most 63 of `a-z`, `0-9` and `-`",
            ));
        }
        let named = version_of(version).ok_or_else(|| {
            invalid(
                "The bundle's version is not valid.",
                "version",
                "is the SHA-256 of the bundle in 64 lower case hexadecimal digits",
            )
        })?;
        let tar = Bytes::from_request(request, &()).await.map_err(|e| {
            if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
                ApiError::payload_too_large().with_hint("A bundle has at most 1 MiB.")
            } else {
                ApiError::new(ErrorCode::InvalidRequest, "The body could not be read.")
            }
        })?;
        let hash = bundles::hash(&tar);
        if hash != named {
            return Err(ApiError::new(
                ErrorCode::InvalidRequest,
                "The bundle's SHA-256 is not the version in the path.",
            )
            .with_hint(
                "Upload it again: it was changed on the way, or the version is of other files.",
            ));
        }
        let mut tx = self.workspace(caller, ws).await?;
        let bundle = Bundle {
            org: caller.org_id,
            workspace,
            project,
            uploader: caller.principal_id,
            tar: &tar,
            hash,
        };
        // What went may hold `lost` deployments, each of which needs an audit record in this transaction. No route
        // makes a deployment yet; the one that does brings the records.
        bundles::store(&mut tx, bundle, self.limits)
            .await
            .map_err(|e| match e {
                NotStored::Full(full) => self.full(full),
                NotStored::Store(e) => store_error(e),
            })?;
        tx.commit().await.map_err(store_error)
    }

    async fn make_suffix(&self, caller: &Caller, ws: &str) -> Result<SuffixBody, ApiError> {
        let workspace = workspace_of(ws)?.as_uuid();
        let mut tx = self.workspace(caller, ws).await?;
        let suffix = suffix::suffix(&mut tx, caller.org_id, workspace, caller.principal_id)
            .await
            .map_err(store_error)?;
        tx.commit().await.map_err(store_error)?;
        suffix.map(|suffix| SuffixBody { suffix }).ok_or_else(|| {
            ApiError::new(
                ErrorCode::PermissionDenied,
                "Only a person or a service principal can have a target of its own.",
            )
        })
    }

    /// The refusal at a limit. It says whose limit it is, and nothing of what others store.
    fn full(&self, full: Full) -> ApiError {
        let (quota, limit, message, hint) = match full {
            Full::Principal => (
                "project_storage_principal",
                self.limits.principal,
                "Your uploads, plans and deployments use all the storage you may have in this workspace.",
                "Remove targets you no longer need, then try again.",
            ),
            Full::Workspace => (
                "project_storage_workspace",
                self.limits.workspace,
                "The workspace's storage for project deployments is full.",
                "Remove targets that nobody needs, or ask an admin of the workspace.",
            ),
        };
        let facts = Map::from_iter([
            ("quota".to_owned(), Value::from(quota)),
            ("limit_bytes".to_owned(), Value::from(limit)),
        ]);
        ApiError::new(ErrorCode::QuotaExceeded, message)
            .with_facts(facts)
            .with_hint(hint)
    }
}

fn signed_in(caller: Option<Extension<Caller>>) -> Result<Caller, HttpError> {
    caller
        .map(|Extension(caller)| caller)
        .ok_or_else(|| HttpError(ApiError::new(ErrorCode::Unauthenticated, "Sign in first.")))
}

fn workspace_of(text: &str) -> Result<WorkspaceId, ApiError> {
    text.parse()
        .map_err(|_| ApiError::not_found().with_cause(not_a_workspace_id(text)))
}

fn invalid(message: &str, field: &str, problem: &str) -> ApiError {
    let problem = FieldProblem {
        field: field.to_owned(),
        problem: problem.to_owned(),
    };
    ApiError::invalid_fields(message, vec![problem])
}

/// Whether `text` can name a project or a target, as the tables check it.
fn is_name(text: &str) -> bool {
    text.len() <= 63
        && text.starts_with(|c: char| c.is_ascii_lowercase())
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// The hash that `text` writes in lower case hexadecimal digits: one spelling for each version.
fn version_of(text: &str) -> Option<Hash> {
    let digit = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    };
    let (pairs, rest) = text.as_bytes().as_chunks::<2>();
    if !rest.is_empty() {
        return None;
    }
    let bytes: Option<Vec<u8>> = pairs
        .iter()
        .map(|[high, low]| Some(digit(*high)? * 16 + digit(*low)?))
        .collect();
    bytes?.try_into().ok()
}

/// Mounts the entries of [`project_entries`] on `router`, answered from `projects`. The router needs the access check.
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount_projects<S>(
    router: ApiRouter<S>,
    projects: &Projects,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let upload = projects.clone();
    let router = router.mount(
        &PUT_BUNDLE,
        move |caller: Option<Extension<Caller>>,
              Path((ws, project, version)): Path<(String, String, String)>,
              request: Request| async move {
            upload
                .put_bundle(&signed_in(caller)?, (&ws, &project, &version), request)
                .await
                .map(|()| StatusCode::NO_CONTENT)
                .map_err(HttpError)
        },
    )?;
    let projects = projects.clone();
    router.mount(
        &MAKE_SUFFIX,
        move |caller: Option<Extension<Caller>>, Path(ws): Path<String>, body: Bytes| async move {
            let caller = signed_in(caller)?;
            no_fields(&body).map_err(HttpError)?;
            projects
                .make_suffix(&caller, &ws)
                .await
                .map(ApiJson)
                .map_err(HttpError)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_version_has_one_spelling() {
        let hash = bundles::hash(b"tar");
        let text: String = hash.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(version_of(&text), Some(hash));
        assert_eq!(version_of(&text.to_uppercase()), None);
        assert_eq!(version_of(&text[..62]), None);
        assert_eq!(version_of(&text[..63]), None);
        assert_eq!(version_of(&format!("{text}00")), None);
        assert_eq!(version_of(&format!("{}zz", &text[..62])), None);
    }

    #[test]
    fn names_are_those_the_tables_take() {
        for good in ["a", "sales-2", &"a".repeat(63)] {
            assert!(is_name(good), "{good}");
        }
        for bad in ["", "-a", "2a", "Sales", "a_b", "a.b", "é", &"a".repeat(64)] {
            assert!(!is_name(bad), "{bad}");
        }
    }
}
