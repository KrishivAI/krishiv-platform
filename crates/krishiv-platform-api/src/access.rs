// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The access check in front of every public route that needs a grant.
//!
//! A [`Credential::Needs`] entry names the verb and the resource kind; [`crate::ApiRouter::mount`] refuses to mount
//! one on a router without an [`AccessCheck`] ([`crate::MountError::NoAccessCheck`]), as it refuses an internal
//! entry without the proof of its callers, so a route that needs a grant can never be served unchecked. The check
//! runs before the handler: a request without a [`Caller`] is `401 unauthenticated`; then the checker decides for
//! the caller, the entry's verb and kind and the path's parameters, and answers `403 permission_denied` or `404
//! not_found` (hidden means absent) as the decision says. The real checker is the access module's `decide`
//! (identity and access rows); until it is composed, nothing serves a `Needs` route.
//!
//! **A bearer token's cap comes first** (Fable 6f0e991 P2 on identity's ID1-3). A request that carries a
//! [`TokenCap`] is refused `403` with class [`TOKEN_SCOPE`] before the checker runs when the token's scope does
//! not cover the route (`read`: `GET`s, and running and cancelling statements; `run`: those and `run` on a `job`;
//! `write`: all) or the route is outside its workspace limit (a limited token reaches a route only through a `{ws}` it
//! names, and its holder's own routes, kind `principal`). The statement API holds a token without the scope `write` to
//! statements that only read: it runs them in a session that only reads, and refuses to cancel one that may write. The
//! checker then decides with the holder's grants, so a token never gets more than
//! both allow, and no checker has to remember the cap.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use axum::extract::rejection::RawPathParamsRejection;
use axum::extract::{RawPathParams, Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use krishiv_platform_types::{ApiError, ErrorCode, PlatformId, WorkspaceId};

use crate::audited::Recorder;
use crate::caller::{Caller, CallerSession, CapScope, Restricted, TOKEN_SCOPE, TokenCap};
use crate::denials::{Denials, Refuser};
use crate::respond::{HttpError, answered_error};
use crate::route::{
    Audit, Credential, Method, RouteEntry, SECOND_FACTOR_REQUIRED, SESSION_REQUIRED, Stage,
};

/// The future an [`AccessCheck`] answers with.
pub type CheckFuture<'a> = Pin<Box<dyn Future<Output = Result<(), ApiError>> + Send + 'a>>;

/// The decision for one request (the access module's `decide`).
pub trait AccessCheck: Send + Sync + 'static {
    /// `Ok` when `caller` holds `verb` on the object of kind `resource_kind` that `params` (the path's parameters,
    /// by name, percent-decoded; an action's without its `:verb` suffix) name under `entry`. The handler parses the
    /// same parameters again; when names resolve (TN1-1), the resolved object should pass from the decision to the
    /// handler, so a rename between the two reads cannot split them.
    ///
    /// # Errors
    /// `403 permission_denied` with its chain, or `404 not_found` when the caller may not see the object.
    fn check<'a>(
        &'a self,
        caller: &'a Caller,
        verb: &'static str,
        resource_kind: &'static str,
        entry: &'static RouteEntry,
        params: &'a [(String, String)],
    ) -> CheckFuture<'a>;
}

/// The future a [`HoldsCheck`] answers with.
pub type HoldsFuture<'a> = Pin<Box<dyn Future<Output = Result<bool, ApiError>> + Send + 'a>>;

/// A handler's question about what its caller holds (not recorded). Unlike [`AccessCheck`] it makes no decision
/// for the request: it writes no audit record and no denial, and counts toward no cap. A handler uses it to shape
/// an answer the route's own decision already allowed (the usage route: every query for an admin, else the
/// caller's own).
pub trait HoldsCheck: Send + Sync + 'static {
    /// Whether `caller` holds `verb` on the object of kind `resource_kind` that `params` name (as
    /// [`AccessCheck::check`] takes them). `Ok(false)` when it does not, or may not see the object.
    ///
    /// # Errors
    /// Any error when the question could not be answered (the store refused): the handler's answer.
    fn holds<'a>(
        &'a self,
        caller: &'a Caller,
        verb: &'static str,
        resource_kind: &'static str,
        params: &'a [(String, String)],
    ) -> HoldsFuture<'a>;
}

impl fmt::Debug for dyn HoldsCheck {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("HoldsCheck")
    }
}

impl fmt::Debug for dyn AccessCheck {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AccessCheck")
    }
}

/// The stage check in front of every public entry: a restricted session ([`Restricted`]) on a `Needs` entry of
/// [`Stage::Full`] is `403` with class [`SECOND_FACTOR_REQUIRED`], before the decision; on a public entry it
/// counts as no session, so its [`Caller`] is removed. A full session or a token passes untouched.
pub(crate) async fn stage(
    State((entry, denials)): State<(&'static RouteEntry, Option<Denials>)>,
    params: Result<RawPathParams, RawPathParamsRejection>,
    mut request: Request,
    next: Next,
) -> Response {
    if request.extensions().get::<Restricted>().is_some() {
        match (entry.credential, entry.stage) {
            (Credential::Needs { .. }, Stage::Full) => {
                let refused = ApiError::new(
                    ErrorCode::PermissionDenied,
                    "Add a passkey or an authenticator app first.",
                )
                .with_class(SECOND_FACTOR_REQUIRED, None)
                .with_hint("Finish setting up a second sign-in step, then try again.");
                let recorder = Recorder::of(request.extensions(), request.headers());
                let audit = entry.audit_of(request.uri());
                let params = params.map(|p| pairs(&p)).unwrap_or_default();
                return refuse(
                    denials.as_ref(),
                    &recorder,
                    (entry, audit),
                    &params,
                    refused,
                )
                .await;
            }
            (Credential::Needs { .. }, Stage::Enrol) => {}
            _ => {
                request.extensions_mut().remove::<Caller>();
            }
        }
    }
    next.run(request).await
}

/// The path's parameters, by name.
fn pairs(params: &RawPathParams) -> Vec<(String, String)> {
    params
        .iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

/// The answer for a refusal before the handler, once its audit record is written ([`Denials`]).
async fn refuse(
    denials: Option<&Denials>,
    recorder: &Recorder,
    entry: (&'static RouteEntry, Audit),
    params: &[(String, String)],
    refused: ApiError,
) -> Response {
    let recorded = match denials {
        Some(denials) => {
            denials
                .record(recorder, entry, params, (Refuser::Gate, &refused))
                .await
        }
        None => Ok(()),
    };
    HttpError(recorded.err().unwrap_or(refused)).into_response()
}

/// The state of the check in front of one `Needs` entry.
#[derive(Clone)]
pub(crate) struct Gate {
    pub(crate) entry: &'static RouteEntry,
    pub(crate) check: Arc<dyn AccessCheck>,
    /// The records of refused calls; `None` on a router without a store.
    pub(crate) denials: Option<Denials>,
}

/// The check: a caller, then the decision, then the handler. A refusal of any of them is recorded before it is sent.
pub(crate) async fn gate(
    State(gate): State<Gate>,
    params: Result<RawPathParams, RawPathParamsRejection>,
    request: Request,
    next: Next,
) -> Response {
    let Some(caller) = request.extensions().get::<Caller>().copied() else {
        return HttpError(ApiError::new(
            ErrorCode::Unauthenticated,
            "Sign in to continue.",
        ))
        .into_response();
    };
    let Credential::Needs {
        verb,
        resource_kind,
    } = gate.entry.credential
    else {
        // Mounted only for `Needs` entries; any other is refused rather than passed.
        return HttpError(ApiError::not_found()).into_response();
    };
    // A path whose parameters do not decode (not UTF-8) is refused here and never handed to the checker as "no
    // parameters", which a checker could read as "nothing to check".
    let params: Vec<(String, String)> = match params {
        Ok(p) => pairs(&p),
        Err(_) => {
            return HttpError(
                ApiError::new(
                    ErrorCode::InvalidRequest,
                    "The request's path does not decode.",
                )
                .with_cause("the path's parameters do not decode"),
            )
            .into_response();
        }
    };
    let recorder = Recorder::of(request.extensions(), request.headers());
    let recorded = (gate.entry, gate.entry.audit_of(request.uri()));
    let denials = gate.denials.as_ref();
    if let Some(cap) = request.extensions().get::<TokenCap>()
        && let Some(refused) = capped(cap, gate.entry, verb, resource_kind, &params)
    {
        return refuse(denials, &recorder, recorded, &params, refused).await;
    }
    let decided = gate
        .check
        .check(&caller, verb, resource_kind, gate.entry, &params)
        .await;
    if let Err(refused) = decided {
        return refuse(denials, &recorder, recorded, &params, refused).await;
    }
    // Here and not only in the handler: a stored answer under an `Idempotency-Key` is sent without the handler.
    if gate.entry.session_only && request.extensions().get::<CallerSession>().is_none() {
        return refuse(denials, &recorder, recorded, &params, session_required()).await;
    }
    let response = next.run(request).await;
    let recorded_by_handler =
        |e: &ApiError| e.code() == ErrorCode::PermissionDenied && gate.entry.records_own_denials;
    let refused = answered_error(&response)
        .filter(|e| !recorded_by_handler(e))
        .cloned();
    let (Some(refused), Some(denials)) = (refused, denials) else {
        return response;
    };
    // The handler's own response goes out, with the headers that were put on it.
    match denials
        .record(&recorder, recorded, &params, (Refuser::Handler, &refused))
        .await
    {
        Ok(()) => response,
        Err(unrecorded) => HttpError(unrecorded).into_response(),
    }
}

/// The refusal of a token where only a console session is served.
#[must_use]
pub fn session_required() -> ApiError {
    ApiError::new(
        ErrorCode::PermissionDenied,
        "Do this in Krishiv in your browser; a token cannot.",
    )
    .with_class(SESSION_REQUIRED, None)
}

/// Why `cap` does not cover `entry` (its `verb` on `resource_kind`, the path's `params`); `None` when it does. The gate
/// asks this before the decision; a report of what a caller may do asks the same.
#[must_use]
pub fn capped(
    cap: &TokenCap,
    entry: &RouteEntry,
    verb: &str,
    resource_kind: &str,
    params: &[(String, String)],
) -> Option<ApiError> {
    // The statement routes ask the workspace, and RUN on the compute in the handler, so they are named here. The
    // handler reads the cap too: a statement of a token without the scope `write` gets a session that only reads,
    // and such a token cancels no open statement that may write.
    let reads = entry.method == Method::Get
        || matches!(entry.audit, Audit::Action("compute.run" | "query.cancel"));
    let in_scope = match cap.scope {
        CapScope::Write => true,
        CapScope::Run => {
            reads
                || (verb == "run" && resource_kind == "job")
                // The job routes ask the workspace, and RUN on the job in the handler, so they are named here.
                || matches!(entry.audit, Audit::Action("job.run" | "run.cancel"))
        }
        CapScope::Read => reads,
    };
    if !in_scope {
        return Some(refusal(
            "This token's scope does not cover this request.",
            "Use a token with a wider scope, or the console.",
        ));
    }
    if cap.workspaces.is_empty() || resource_kind == "principal" {
        return None;
    }
    let named = params
        .iter()
        .find(|(name, _)| name == "ws")
        .and_then(|(_, text)| text.parse::<WorkspaceId>().ok())
        .is_some_and(|ws| cap.workspaces.contains(&ws.as_uuid()));
    (!named).then(|| {
        refusal(
            "This token is limited to other workspaces.",
            "Use a token of this workspace, or one without a workspace limit.",
        )
    })
}

fn refusal(message: &str, hint: &str) -> ApiError {
    ApiError::new(ErrorCode::PermissionDenied, message)
        .with_class(TOKEN_SCOPE, None)
        .with_hint(hint)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    const USE_WS: Credential = Credential::Needs {
        verb: "use",
        resource_kind: "workspace",
    };

    static READ_WS: RouteEntry = RouteEntry::new(
        Method::Get,
        "/api/v1/w/{ws}/x",
        USE_WS,
        Audit::ReadNotRecorded,
    );
    static POST_WS: RouteEntry = RouteEntry::new(
        Method::Post,
        "/api/v1/w/{ws}/x",
        USE_WS,
        Audit::Action("x.make"),
    );
    static RUN_STATEMENT: RouteEntry = RouteEntry::new(
        Method::Post,
        "/api/v1/w/{ws}/statements",
        USE_WS,
        Audit::Action("compute.run"),
    );
    static CANCEL_STATEMENT: RouteEntry = RouteEntry::new(
        Method::Post,
        "/api/v1/w/{ws}/statements/{statement}:cancel",
        USE_WS,
        Audit::Action("query.cancel"),
    );
    static RUN_JOB: RouteEntry = RouteEntry::new(
        Method::Post,
        "/api/v1/w/{ws}/x:run",
        USE_WS,
        Audit::Action("job.run"),
    );
    static ORG: RouteEntry = RouteEntry::new(
        Method::Get,
        "/api/v1/org",
        Credential::Needs {
            verb: "use",
            resource_kind: "organization",
        },
        Audit::ReadNotRecorded,
    );

    fn cap(scope: CapScope, workspaces: &[uuid::Uuid]) -> TokenCap {
        TokenCap {
            scope,
            workspaces: Arc::from(workspaces),
        }
    }

    fn ws(id: uuid::Uuid) -> Vec<(String, String)> {
        vec![("ws".to_owned(), WorkspaceId::from_uuid(id).to_string())]
    }

    #[test]
    fn the_scope_caps_by_method_and_only_run_adds_job_runs() {
        let here = ws(uuid::Uuid::from_u128(7));
        for scope in [CapScope::Read, CapScope::Run, CapScope::Write] {
            assert!(capped(&cap(scope, &[]), &READ_WS, "use", "workspace", &here).is_none());
        }
        for scope in [CapScope::Read, CapScope::Run] {
            let refused = capped(&cap(scope, &[]), &POST_WS, "use", "workspace", &here);
            assert_eq!(refused.map(|e| e.code()), Some(ErrorCode::PermissionDenied));
        }
        assert!(
            capped(
                &cap(CapScope::Write, &[]),
                &POST_WS,
                "use",
                "workspace",
                &here
            )
            .is_none()
        );
        assert!(
            capped(
                &cap(CapScope::Run, &[]),
                &RUN_JOB,
                "use",
                "workspace",
                &here
            )
            .is_none()
        );
        assert!(
            capped(
                &cap(CapScope::Read, &[]),
                &RUN_JOB,
                "use",
                "workspace",
                &here
            )
            .is_some()
        );
        assert!(capped(&cap(CapScope::Run, &[]), &POST_WS, "run", "job", &here).is_none());
        assert!(capped(&cap(CapScope::Read, &[]), &POST_WS, "run", "job", &here).is_some());
        assert!(capped(&cap(CapScope::Run, &[]), &POST_WS, "run", "compute", &here).is_some());
    }

    #[test]
    fn every_scope_runs_and_cancels_statements_in_the_tokens_workspaces() {
        let mine = uuid::Uuid::from_u128(7);
        let other = uuid::Uuid::from_u128(8);
        for scope in [CapScope::Read, CapScope::Run, CapScope::Write] {
            let limited = cap(scope, &[mine]);
            for entry in [&RUN_STATEMENT, &CANCEL_STATEMENT] {
                assert!(capped(&limited, entry, "use", "workspace", &ws(mine)).is_none());
                assert!(capped(&limited, entry, "use", "workspace", &ws(other)).is_some());
            }
        }
    }

    #[test]
    fn a_limited_token_reaches_only_its_workspaces_and_its_own_principal() {
        let mine = uuid::Uuid::from_u128(7);
        let other = uuid::Uuid::from_u128(8);
        let limited = cap(CapScope::Write, &[mine]);
        assert!(capped(&limited, &READ_WS, "use", "workspace", &ws(mine)).is_none());
        assert!(capped(&limited, &READ_WS, "use", "workspace", &ws(other)).is_some());
        let garbled = vec![("ws".to_owned(), "nope".to_owned())];
        assert!(capped(&limited, &READ_WS, "use", "workspace", &garbled).is_some());
        // An organization route names no workspace.
        assert!(capped(&limited, &ORG, "use", "organization", &[]).is_some());
        assert!(capped(&cap(CapScope::Write, &[]), &ORG, "use", "organization", &[]).is_none());
        // The holder's own routes.
        assert!(capped(&limited, &READ_WS, "use", "principal", &[]).is_none());
    }
}
