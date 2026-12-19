// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The routes of the Git copies, their operations and conflicts.

use axum::Extension;
use axum::body::Bytes;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::operation_routes::no_fields;
use krishiv_platform_api::{
    ApiJson, ApiRouter, Audit, Caller, Credential, HttpError, Method, MountError, RouteEntry,
};
use krishiv_platform_types::ApiError;
use uuid::Uuid;

use crate::Git;
use crate::common::{copy_of, operation_of, signed_in, workspace_of};
use crate::seams::Work;
use crate::shapes::{
    CheckoutGitBranch, CommitGitCopy, CreateGitCopy, DiscardGitChanges, GitConflict, GitCopy,
    GitCopyList, GitOperation, ResolveGitConflict, StartedGitCopy,
};

/// The route's own ask; whose copy it is and the secret are checked in the handler.
const MEMBER: Credential = Credential::Needs {
    verb: "use",
    resource_kind: "workspace",
};

/// `POST /api/v1/w/{ws}/git-copies`.
pub static CREATE_COPY: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/git-copies",
    MEMBER,
    Audit::Action("git.clone"),
)
.phase(2)
.doc(Doc {
    operation_id: "create_git_copy",
    summary: "Clones a repository into a new folder of the caller's Git folder. The secret must be a Git credential for the \
              repository's host.",
    request: Some(schema::<CreateGitCopy>),
    answers: &[Answer::json(202, "The copy and its clone.", schema::<StartedGitCopy>)],
});

/// `GET /api/v1/w/{ws}/git-copies`.
pub static LIST_COPIES: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/git-copies",
    MEMBER,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "list_git_copies",
    summary: "The caller's copies by folder name.",
    request: None,
    answers: &[Answer::json(200, "The copies.", schema::<GitCopyList>)],
});

/// `GET /api/v1/w/{ws}/git-copies/{copy}`.
pub static GET_COPY: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/git-copies/{copy}",
    MEMBER,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "get_git_copy",
    summary: "A copy as its last operation left it, with the newest operation.",
    request: None,
    answers: &[Answer::json(200, "The copy.", schema::<GitCopy>)],
});

/// `DELETE /api/v1/w/{ws}/git-copies/{copy}`.
pub static DELETE_COPY: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/w/{ws}/git-copies/{copy}",
    MEMBER,
    Audit::Action("git.delete"),
)
.phase(2)
.doc(Doc {
    operation_id: "delete_git_copy",
    summary: "Ends the copy. The folder's files stay as plain files.",
    request: None,
    answers: &[Answer::empty(204, "The copy is gone.")],
});

/// `GET /api/v1/w/{ws}/git-copies/{copy}/operations/{operation}`.
pub static GET_OPERATION: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/git-copies/{copy}/operations/{operation}",
    MEMBER,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "get_git_operation",
    summary: "One operation on a copy. A page asks until it has ended, then reads the copy once.",
    request: None,
    answers: &[Answer::json(200, "The operation.", schema::<GitOperation>)],
});

/// `POST /api/v1/w/{ws}/git-copies/{copy}:status`.
pub static READ_STATUS: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/git-copies/{copy}:status",
    MEMBER,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "read_git_status",
    summary: "Reads the changed files, and how far the copy is from the remote.",
    request: None,
    answers: &[Answer::json(202, "The operation.", schema::<GitOperation>)],
});

/// `POST /api/v1/w/{ws}/git-copies/{copy}:pull`.
pub static PULL: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/git-copies/{copy}:pull",
    MEMBER,
    Audit::Action("git.pull"),
)
.phase(2)
.doc(Doc {
    operation_id: "pull_git_copy",
    summary: "Fetches the remote's branch and merges it. Files that both sides changed leave the copy merging.",
    request: None,
    answers: &[Answer::json(202, "The operation.", schema::<GitOperation>)],
});

/// `POST /api/v1/w/{ws}/git-copies/{copy}:commit`.
pub static COMMIT: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/git-copies/{copy}:commit",
    MEMBER,
    Audit::Action("git.commit"),
)
.phase(2)
.doc(Doc {
    operation_id: "commit_git_copy",
    summary: "Commits the named files, or while merging every settled file. Notebook outputs are never committed.",
    request: Some(schema::<CommitGitCopy>),
    answers: &[Answer::json(202, "The operation.", schema::<GitOperation>)],
});

/// `POST /api/v1/w/{ws}/git-copies/{copy}:push`.
pub static PUSH: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/git-copies/{copy}:push",
    MEMBER,
    Audit::Action("git.push"),
)
.phase(2)
.doc(Doc {
    operation_id: "push_git_copy",
    summary: "Sends the copy's commits to the remote.",
    request: None,
    answers: &[Answer::json(202, "The operation.", schema::<GitOperation>)],
});

/// `POST /api/v1/w/{ws}/git-copies/{copy}:checkout`.
pub static CHECKOUT: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/git-copies/{copy}:checkout",
    MEMBER,
    Audit::Action("git.checkout"),
)
.phase(2)
.doc(Doc {
    operation_id: "checkout_git_branch",
    summary: "Changes the copy's branch, or makes a new one from the current commit.",
    request: Some(schema::<CheckoutGitBranch>),
    answers: &[Answer::json(202, "The operation.", schema::<GitOperation>)],
});

/// `POST /api/v1/w/{ws}/git-copies/{copy}:discard`.
pub static DISCARD: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/git-copies/{copy}:discard",
    MEMBER,
    Audit::Action("git.discard"),
)
.phase(2)
.doc(Doc {
    operation_id: "discard_git_changes",
    summary: "Brings the named files back to the last commit.",
    request: Some(schema::<DiscardGitChanges>),
    answers: &[Answer::json(202, "The operation.", schema::<GitOperation>)],
});

/// `POST /api/v1/w/{ws}/git-copies/{copy}:abort-merge`.
pub static ABORT_MERGE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/git-copies/{copy}:abort-merge",
    MEMBER,
    Audit::Action("git.abort_merge"),
)
.phase(2)
.doc(Doc {
    operation_id: "abort_git_merge",
    summary: "Ends the merge and brings the files back to the commit before the pull.",
    request: None,
    answers: &[Answer::json(202, "The operation.", schema::<GitOperation>)],
});

/// `POST /api/v1/w/{ws}/git-copies/{copy}:resolve`.
pub static RESOLVE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/git-copies/{copy}:resolve",
    MEMBER,
    Audit::Action("git.resolve"),
)
.phase(2)
.doc(Doc {
    operation_id: "resolve_git_conflict",
    summary: "Settles one conflict with the caller's side, the remote's, or the file as edited.",
    request: Some(schema::<ResolveGitConflict>),
    answers: &[Answer::json(200, "The conflict.", schema::<GitConflict>)],
});

/// `GET /api/v1/w/{ws}/git-copies/{copy}/conflicts/{path}`.
pub static GET_CONFLICT: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/git-copies/{copy}/conflicts/{path}",
    MEMBER,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "get_git_conflict",
    summary: "One conflict without content. The path is one segment: a slash in it is sent as `%2F`.",
    request: None,
    answers: &[Answer::json(200, "The conflict.", schema::<GitConflict>)],
});

/// Every route of this module.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![
        &CREATE_COPY,
        &LIST_COPIES,
        &GET_COPY,
        &DELETE_COPY,
        &GET_OPERATION,
        &READ_STATUS,
        &PULL,
        &COMMIT,
        &PUSH,
        &CHECKOUT,
        &DISCARD,
        &ABORT_MERGE,
        &RESOLVE,
        &GET_CONFLICT,
    ]
}

type Person = Option<Extension<Caller>>;

/// The caller, the workspace and the copy of a path.
struct On {
    caller: Caller,
    workspace: Uuid,
    copy: Uuid,
}

fn on(caller: Person, workspace: &str, copy: &str) -> Result<On, HttpError> {
    Ok(On {
        caller: signed_in(caller)?,
        workspace: workspace_of(workspace).map_err(HttpError)?,
        copy: copy_of(copy).map_err(HttpError)?,
    })
}

/// The answer of a change to a copy that failed, recorded.
async fn failed(
    git: &Git,
    on: &On,
    recorder: &Recorder,
    entry: &'static RouteEntry,
    error: ApiError,
) -> HttpError {
    git.failed(
        (&on.caller, on.workspace),
        recorder,
        entry,
        Some(on.copy),
        error,
    )
    .await
}

async fn start(
    git: &Git,
    on: On,
    recorder: &Recorder,
    entry: &'static RouteEntry,
    work: Work,
) -> Result<Response, HttpError> {
    // Reading the status makes no record, failed or not.
    let recorded = matches!(entry.audit, Audit::Action(_));
    match git
        .start(&on.caller, on.workspace, on.copy, work, recorder)
        .await
    {
        Ok(operation) => Ok((StatusCode::ACCEPTED, ApiJson(operation)).into_response()),
        Err(error) if recorded => Err(failed(git, &on, recorder, entry, error).await),
        Err(error) => Err(HttpError(error)),
    }
}

/// Mounts every route of the module.
///
/// # Errors
/// [`MountError`] when a route is mounted already.
pub fn mount_git<S>(router: ApiRouter<S>, git: &Git) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let router = mount_copies(router, git)?;
    let router = mount_conflicts(router, git)?;
    let router = mount_plain(router, git, &READ_STATUS, Work::Status)?;
    let router = mount_plain(router, git, &PULL, Work::Pull)?;
    let router = mount_plain(router, git, &PUSH, Work::Push)?;
    let router = mount_plain(router, git, &ABORT_MERGE, Work::AbortMerge)?;
    let g = git.clone();
    let router = router.mount(
        &COMMIT,
        move |caller: Person,
              recorder: Recorder,
              Path((ws, copy)): Path<(String, String)>,
              ApiJson(body): ApiJson<CommitGitCopy>| async move {
            let work = Work::Commit {
                message: body.message,
                paths: body.paths,
            };
            start(&g, on(caller, &ws, &copy)?, &recorder, &COMMIT, work).await
        },
    )?;
    let g = git.clone();
    let router = router.mount(
        &CHECKOUT,
        move |caller: Person,
              recorder: Recorder,
              Path((ws, copy)): Path<(String, String)>,
              ApiJson(body): ApiJson<CheckoutGitBranch>| async move {
            let work = Work::Checkout {
                branch: body.branch,
                create: body.create,
            };
            start(&g, on(caller, &ws, &copy)?, &recorder, &CHECKOUT, work).await
        },
    )?;
    let g = git.clone();
    router.mount(
        &DISCARD,
        move |caller: Person,
              recorder: Recorder,
              Path((ws, copy)): Path<(String, String)>,
              ApiJson(body): ApiJson<DiscardGitChanges>| async move {
            let work = Work::Discard { paths: body.paths };
            start(&g, on(caller, &ws, &copy)?, &recorder, &DISCARD, work).await
        },
    )
}

/// Mounts an operation that takes no body.
fn mount_plain<S>(
    router: ApiRouter<S>,
    git: &Git,
    entry: &'static RouteEntry,
    work: Work,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let g = git.clone();
    router.mount(
        entry,
        move |caller: Person,
              recorder: Recorder,
              Path((ws, copy)): Path<(String, String)>,
              body: Bytes| async move {
            let on = on(caller, &ws, &copy)?;
            no_fields(&body).map_err(HttpError)?;
            start(&g, on, &recorder, entry, work).await
        },
    )
}

fn mount_copies<S>(router: ApiRouter<S>, git: &Git) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let g = git.clone();
    let router = router.mount(
        &CREATE_COPY,
        move |caller: Person,
              recorder: Recorder,
              Path(ws): Path<String>,
              ApiJson(body): ApiJson<CreateGitCopy>| async move {
            let caller = signed_in(caller)?;
            let ws = workspace_of(&ws).map_err(HttpError)?;
            match g.create_copy(&caller, ws, &body, &recorder).await {
                Ok(started) => Ok((StatusCode::ACCEPTED, ApiJson(started)).into_response()),
                Err(error) => Err(g
                    .failed((&caller, ws), &recorder, &CREATE_COPY, None, error)
                    .await),
            }
        },
    )?;
    let g = git.clone();
    let router = router.mount(
        &LIST_COPIES,
        move |caller: Person, Path(ws): Path<String>| async move {
            let caller = signed_in(caller)?;
            let ws = workspace_of(&ws).map_err(HttpError)?;
            g.list_copies(&caller, ws)
                .await
                .map(ApiJson)
                .map_err(HttpError)
        },
    )?;
    let g = git.clone();
    let router = router.mount(
        &GET_COPY,
        move |caller: Person, Path((ws, copy)): Path<(String, String)>| async move {
            let on = on(caller, &ws, &copy)?;
            g.get_copy(&on.caller, on.workspace, on.copy)
                .await
                .map(ApiJson)
                .map_err(HttpError)
        },
    )?;
    let g = git.clone();
    let router = router.mount(
        &DELETE_COPY,
        move |caller: Person,
              recorder: Recorder,
              Path((ws, copy)): Path<(String, String)>,
              body: Bytes| async move {
            let on = on(caller, &ws, &copy)?;
            no_fields(&body).map_err(HttpError)?;
            match g
                .delete_copy(&on.caller, on.workspace, on.copy, &recorder)
                .await
            {
                Ok(()) => Ok(StatusCode::NO_CONTENT),
                Err(error) => Err(failed(&g, &on, &recorder, &DELETE_COPY, error).await),
            }
        },
    )?;
    let g = git.clone();
    router.mount(
        &GET_OPERATION,
        move |caller: Person, Path((ws, copy, operation)): Path<(String, String, String)>| async move {
            let on = on(caller, &ws, &copy)?;
            let operation = operation_of(&operation).map_err(HttpError)?;
            g.get_operation(&on.caller, on.workspace, on.copy, operation)
                .await
                .map(ApiJson)
                .map_err(HttpError)
        },
    )
}

fn mount_conflicts<S>(router: ApiRouter<S>, git: &Git) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let g = git.clone();
    let router = router.mount(
        &RESOLVE,
        move |caller: Person,
              recorder: Recorder,
              Path((ws, copy)): Path<(String, String)>,
              ApiJson(body): ApiJson<ResolveGitConflict>| async move {
            let on = on(caller, &ws, &copy)?;
            match g
                .resolve(&on.caller, on.workspace, on.copy, &body, &recorder)
                .await
            {
                Ok(conflict) => Ok(ApiJson(conflict)),
                Err(error) => Err(failed(&g, &on, &recorder, &RESOLVE, error).await),
            }
        },
    )?;
    let g = git.clone();
    router.mount(
        &GET_CONFLICT,
        move |caller: Person, Path((ws, copy, path)): Path<(String, String, String)>| async move {
            let on = on(caller, &ws, &copy)?;
            g.get_conflict(&on.caller, on.workspace, on.copy, &path)
                .await
                .map(ApiJson)
                .map_err(HttpError)
        },
    )
}
