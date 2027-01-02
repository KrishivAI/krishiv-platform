// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the routes of this crate share: the module's state, the ids of a path, a person's name and the audit record.

use std::fmt;
use std::sync::Arc;

use axum::Extension;
use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::access::HoldsCheck;
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::sandboxes::SandboxService;
use krishiv_platform_api::{Caller, HttpError, RouteEntry, not_a_workspace_id, store_error};
use krishiv_platform_sandbox_backend::Image;
use krishiv_platform_store::records::audit::{
    self, AuditRecord, Object, Outcome, Party, PrincipalKind, RecordTable,
};
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::clock::Clock;
use krishiv_platform_types::{
    ApiError, ErrorCode, FieldProblem, FileId, GitCopyId, KernelId, NotebookSessionId, PersonId,
    PlatformId, ServicePrincipalId, WorkspaceId,
};
use uuid::Uuid;

use crate::run::Runtime;
use crate::seams::{Computes, Contents, FileFacts, Files, GitCopies, NoContents, TicketMint};
use crate::shapes::NotebookPerson;

/// The SQL of a time bound as microseconds since 1970.
macro_rules! at {
    ($param:literal) => {
        concat!("to_timestamp(", $param, "::bigint / 1000000.0)")
    };
}
/// The SQL of a time column as microseconds since 1970.
macro_rules! micros {
    ($column:literal) => {
        concat!("(extract(epoch FROM ", $column, ") * 1000000)::bigint")
    };
}
pub(crate) use {at, micros};

/// The largest notebook a save uploads: what the relay opens.
pub const MAX_SAVE_BYTES: u64 = 64 * 1024 * 1024;

/// The notebook routes' state.
#[derive(Clone)]
pub struct Notebooks {
    pub(crate) store: Store,
    pub(crate) holds: Arc<dyn HoldsCheck>,
    pub(crate) files: Arc<dyn Files>,
    pub(crate) computes: Arc<dyn Computes>,
    pub(crate) copies: Arc<dyn GitCopies>,
    pub(crate) contents: Arc<dyn Contents>,
    pub(crate) mint: Arc<dyn TicketMint>,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) runtime: Option<Runtime>,
}

impl fmt::Debug for Notebooks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Notebooks")
            .field("store", &self.store)
            .field("clock", &self.clock)
            .finish_non_exhaustive()
    }
}

impl Notebooks {
    /// The module over the store, the role check and the four seams.
    #[must_use]
    pub fn new(
        store: Store,
        holds: Arc<dyn HoldsCheck>,
        files: Arc<dyn Files>,
        computes: Arc<dyn Computes>,
        copies: Arc<dyn GitCopies>,
        mint: Arc<dyn TicketMint>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            store,
            holds,
            files,
            computes,
            copies,
            contents: Arc::new(NoContents),
            mint,
            clock,
            runtime: None,
        }
    }

    /// The same module, reading notebook files from `contents`; without it the relay is given no file.
    #[must_use]
    pub fn with_contents(mut self, contents: Arc<dyn Contents>) -> Self {
        self.contents = contents;
        self
    }

    /// The same module, running Python kernels in `sandboxes` from `image`; without it no kernel starts.
    #[must_use]
    pub fn with_kernels(mut self, sandboxes: Arc<dyn SandboxService>, image: Image) -> Self {
        self.runtime = Some(Runtime { sandboxes, image });
        self
    }

    pub(crate) async fn tx(&self, caller: &Caller, workspace: Uuid) -> Result<TenantTx, ApiError> {
        self.store
            .workspace(caller.org_id, workspace)
            .await
            .map_err(store_error)
    }

    /// Writes the audit record of the change `entry` to the `kind` with this `id` (none when it was being made) that
    /// failed with `error`, and gives the answer. The change itself is already rolled back; what the caller may not
    /// see or do leaves no record here.
    pub(crate) async fn failed(
        &self,
        (caller, workspace): (&Caller, Uuid),
        recorder: &Recorder,
        entry: &'static RouteEntry,
        (kind, id): (&'static str, Option<&str>),
        error: ApiError,
    ) -> HttpError {
        let error = HttpError(error);
        let attempt = match self.tx(caller, workspace).await {
            Ok(tx) => Attempt::begin(tx).await,
            Err(e) => Err(HttpError(e)),
        };
        let Ok(attempt) = attempt else {
            return error;
        };
        let on = Changed {
            table: RecordTable::Workspace,
            object: Object {
                kind,
                id,
                name: None,
            },
            changes: &[],
            details: &[],
            compute_id: None,
        };
        attempt.failed(recorder, entry, &on, error).await
    }

    /// The file, when the caller may read it, else 404.
    pub(crate) async fn file(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        workspace: Uuid,
        file: Uuid,
    ) -> Result<FileFacts, ApiError> {
        self.files
            .files(tx, caller, workspace, &[file])
            .await?
            .into_iter()
            .find(|facts| facts.id == file)
            .ok_or_else(ApiError::not_found)
    }
}

pub(crate) fn signed_in(caller: Option<Extension<Caller>>) -> Result<Caller, HttpError> {
    caller.map(|Extension(caller)| caller).ok_or_else(|| {
        HttpError(ApiError::new(
            ErrorCode::Unauthenticated,
            "Sign in to continue.",
        ))
    })
}

pub(crate) fn workspace_of(text: &str) -> Result<Uuid, ApiError> {
    text.parse::<WorkspaceId>()
        .map(|id| id.as_uuid())
        .map_err(|_| ApiError::not_found().with_cause(not_a_workspace_id(text)))
}

pub(crate) fn session_of(text: &str) -> Result<Uuid, ApiError> {
    text.parse::<NotebookSessionId>()
        .map(|id| id.as_uuid())
        .map_err(|_| ApiError::not_found())
}

pub(crate) fn kernel_of(text: &str) -> Result<Uuid, ApiError> {
    text.parse::<KernelId>()
        .map(|id| id.as_uuid())
        .map_err(|_| ApiError::not_found())
}

/// The file id of a path.
pub(crate) fn file_of(text: &str) -> Result<Uuid, ApiError> {
    text.parse::<FileId>()
        .map(|id| id.as_uuid())
        .map_err(|_| ApiError::not_found())
}

/// The file id of a request body.
pub(crate) fn file_field(text: &str) -> Result<Uuid, ApiError> {
    text.parse::<FileId>().map(|id| id.as_uuid()).map_err(|_| {
        invalid(
            "The notebook's file id is not valid.",
            "file_id",
            "not a file id",
        )
    })
}

/// The Git copy id of a request body.
pub(crate) fn git_copy_field(text: &str) -> Result<Uuid, ApiError> {
    text.parse::<GitCopyId>()
        .map(|id| id.as_uuid())
        .map_err(|_| {
            invalid(
                "The Git copy's id is not valid.",
                "git_copy_id",
                "not a Git copy id",
            )
        })
}

/// The kernel id of a request body.
pub(crate) fn kernel_field(text: &str) -> Result<Uuid, ApiError> {
    text.parse::<KernelId>()
        .map(|id| id.as_uuid())
        .map_err(|_| {
            invalid(
                "The kernel id is not valid.",
                "kernel_id",
                "not a kernel id",
            )
        })
}

pub(crate) fn invalid(message: &str, field: &str, problem: &str) -> ApiError {
    ApiError::invalid_fields(
        message,
        vec![FieldProblem {
            field: field.to_owned(),
            problem: problem.to_owned(),
        }],
    )
}

pub(crate) fn sql(error: sqlx::Error) -> ApiError {
    store_error(error.into())
}

/// `now` less `age`, in microseconds since 1970: the cut of "older than".
pub(crate) fn before(now: Timestamp, age: SignedDuration) -> i64 {
    now.as_microsecond()
        .saturating_sub(i64::try_from(age.as_micros()).unwrap_or(i64::MAX))
}

/// A row of `principals`, as its name and the public form of its id.
#[derive(Debug, Clone)]
pub(crate) struct Principal {
    pub(crate) id: String,
    pub(crate) kind: PrincipalKind,
    pub(crate) name: String,
}

impl Principal {
    /// From the row's kind and name; both absent when the row is gone.
    pub(crate) fn of(id: Uuid, kind: Option<&str>, name: Option<String>) -> Self {
        let (text, kind) = match kind {
            Some("service") => (
                ServicePrincipalId::from_uuid(id).to_string(),
                PrincipalKind::Service,
            ),
            Some("agent") => (
                ServicePrincipalId::from_uuid(id).to_string(),
                PrincipalKind::Agent,
            ),
            _ => (PersonId::from_uuid(id).to_string(), PrincipalKind::Person),
        };
        Self {
            id: text,
            kind,
            name: name.unwrap_or_else(|| "Removed person".to_owned()),
        }
    }

    pub(crate) fn person(self) -> NotebookPerson {
        NotebookPerson {
            id: self.id,
            name: self.name,
        }
    }
}

pub(crate) async fn principal(tx: &mut TenantTx, id: Uuid) -> Result<Principal, sqlx::Error> {
    let row: Option<(String, String)> =
        sqlx::query_as("SELECT kind, name FROM principals WHERE id = $1")
            .bind(id)
            .fetch_optional(&mut **tx)
            .await?;
    let (kind, name) = row.unzip();
    Ok(Principal::of(id, kind.as_deref(), name))
}

/// Who made a change.
#[derive(Debug, Clone, Copy)]
pub(crate) enum By<'a> {
    /// The caller of a request, and what the request says of itself.
    Caller(Uuid, &'a Recorder),
    /// The platform itself, for this reason.
    System(&'static str),
}

/// Writes the audit record of a change to one session or kernel.
pub(crate) async fn record(
    tx: &mut TenantTx,
    action: &'static str,
    kind: &'static str,
    id: &str,
    by: By<'_>,
    details: &[(&str, &str)],
) -> Result<(), StoreError> {
    let mut record = AuditRecord::new(
        Uuid::now_v7(),
        RecordTable::Workspace,
        action,
        Outcome::Allowed,
    );
    record.object = Some(Object {
        kind,
        id: Some(id),
        name: None,
    });
    let mut all = details.to_vec();
    let who = match by {
        By::Caller(person, recorder) => {
            recorder.fill(&mut record);
            Some(principal(tx, person).await?)
        }
        By::System(reason) => {
            all.extend([("actor", "system"), ("reason", reason)]);
            None
        }
    };
    record.principal = who.as_ref().map(|p| Party {
        id: &p.id,
        name: None,
        kind: p.kind,
    });
    record.details = &all;
    audit::write_record(tx, &record).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_without_a_caller_is_told_to_sign_in() {
        let refused = signed_in(None).err().map(|HttpError(e)| e);
        assert_eq!(
            refused.as_ref().map(|e| (e.code(), e.message())),
            Some((ErrorCode::Unauthenticated, "Sign in to continue."))
        );
    }
}
