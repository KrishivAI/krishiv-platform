// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The handler of the page's statement token (HQ14-1): `POST /api/v1/w/{ws}/computes/{compute}/statement-tokens`
//! ([`workspace::STATEMENT_TOKEN`]). The token's audience is the compute's own (`krishiv:cmp:<ws>/<cmp>`), it lives
//! 10 minutes ([`crate::signer::STATEMENT_TOKEN_LIFE`]) and never past the credential that asked for it, and the page
//! holds it in memory for that one compute.
//!
//! **The order.**
//! 1. The credential: a console session or a token of scope `write` (`own::may_change`, as the compute token: the
//!    minted token carries no scope, so a `read` or `run` token must not become one). `403`.
//! 2. The path: the compute is named by its id (`cmp_...`), since the limits below count it; anything else is `404`.
//! 3. The limits ([`crate::throttle::StatementLimits`]): per principal and compute, then per principal. `429` with `Retry-After`.
//!    They count before the body is read and the compute is looked up, so a malformed body or a hidden or refused
//!    compute costs a try as a token does.
//! 4. The body: absent, empty or `{}`. The handle-bound form (`statement` and `space`, HQ2a) is `400` until it is
//!    served; any other body is `400`.
//! 5. `RUN` on the compute, then its statement surface ([`StatementCompute`]): `404` when hidden, `403` without
//!    `RUN`, `409 KRISHIV_STATEMENTS_UNAVAILABLE` when the compute serves no statements to a page.
//! 6. The signer (`503` until it is loaded), the audit record (`token.statement`, on the compute), then `201`.
//!
//! **No compute serves statements yet**: no member reports a statement surface, so `platformd`'s
//! [`StatementCompute`] answers `409` after the access checks and the console keeps `platformd`'s statement routes.

use std::fmt;
use std::net::SocketAddr;
use std::time::SystemTime;

use axum::Extension;
use axum::body::Bytes;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::rejection::PathRejection;
use axum::extract::{FromRef, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::{Changed, Recorder};
use krishiv_platform_api::workspace_token::Subject;
use krishiv_platform_api::{ApiJson, ApiRouter, Caller, HttpError, MountError, RouteEntry};
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use krishiv_platform_store::records::audit::{Object, RecordTable};
use krishiv_platform_types::{
    ApiError, ComputeId, ErrorCode, FieldProblem, PlatformId as _, WorkspaceId,
};
use uuid::Uuid;

use crate::authn::Signed;
use crate::own::{self, Context};
use crate::routes::{AuthApi, internal};
use crate::workspace::{self, StatementToken, StatementTokenRequest};

/// `RUN` on a compute and its statement surface, as `platformd` answers them over the access decision and the
/// compute's members.
pub trait StatementCompute: Send + Sync + fmt::Debug {
    /// Where the statement routes of compute `compute_id` of `workspace_id` answer, when `caller` holds `RUN` on it
    /// and it serves statements to a page.
    ///
    /// # Errors
    /// `404` when there is no such compute or the caller does not see it, one answer for both; `403` with the
    /// decision's chain, already recorded by `recorder`, when the caller sees it and does not hold `RUN`; `409`
    /// `KRISHIV_STATEMENTS_UNAVAILABLE` with `facts.reason` when it serves no statements to a page.
    fn surface<'a>(
        &'a self,
        caller: &'a Caller,
        recorder: &'a Recorder,
        workspace_id: Uuid,
        compute_id: Uuid,
    ) -> BoxFuture<'a, Result<String, ApiError>>;
}

/// The entries [`mount`] mounts.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![&workspace::STATEMENT_TOKEN]
}

/// Mounts [`entries`]; the state's [`AuthApi`] needs [`AuthApi::with_statement_tokens`], else the route answers
/// `503`.
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount<S>(router: ApiRouter<S>) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
    AuthApi: FromRef<S>,
{
    router.mount(&workspace::STATEMENT_TOKEN, statement_token)
}

/// `POST /api/v1/w/{ws}/computes/{compute}/statement-tokens`.
async fn statement_token(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    path: Result<Path<(String, String)>, PathRejection>,
    recorder: Recorder,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, HttpError> {
    let context = Context::new(own::signed(signed_in)?, &headers, peer, recorder);
    own::may_change(&context.signed)?;
    let (workspace, compute) = place(path)?;
    if let Err(refused) = api
        .statement_limits()
        .mint(context.signed.principal_id, compute.as_uuid())
    {
        // The `429` with its `Retry-After` header, which an `HttpError` does not carry.
        return Ok(refused.into_response());
    }
    read_body(&body)?;
    answer(&api, &context, workspace, compute).await
}

/// The workspace and the compute's id the path names; `404` for anything else, as for a compute that is not there.
fn place(
    path: Result<Path<(String, String)>, PathRejection>,
) -> Result<(WorkspaceId, ComputeId), HttpError> {
    let absent = || HttpError(ApiError::not_found());
    let Path((workspace, compute)) = path.map_err(|_| absent())?;
    Ok((
        workspace.parse().map_err(|_| absent())?,
        compute.parse().map_err(|_| absent())?,
    ))
}

/// Reads the body: absent, empty or `{}`. The handle-bound form is refused until it is served, never ignored.
fn read_body(body: &[u8]) -> Result<(), HttpError> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(());
    }
    let refused = || {
        HttpError(ApiError::invalid_fields(
            "The body is absent, {} or names statement and space.",
            vec![FieldProblem {
                field: "body".to_owned(),
                problem: "is not {} or an object with statement and space".to_owned(),
            }],
        ))
    };
    // An object only: serde would take `[]` as a struct of absent fields.
    let request: StatementTokenRequest = match serde_json::from_slice(body) {
        Ok(serde_json::Value::Object(fields)) => {
            serde_json::from_value(serde_json::Value::Object(fields)).map_err(|_| refused())?
        }
        _ => return Err(refused()),
    };
    if request.statement.is_some() {
        return Err(HttpError(ApiError::invalid_fields(
            "A token bound to one statement is not served yet.",
            vec![FieldProblem {
                field: "statement".to_owned(),
                problem: "is not served yet; send {} for the page's token".to_owned(),
            }],
        )));
    }
    Ok(())
}

/// Decides, mints, records the mint and answers the token. A failure after the decision (the `409` of a compute that
/// serves no statements, a signer that is not loaded) leaves the action's `failed` record on the compute; the
/// refusals of the decision leave theirs, or none for a compute that is not there
/// ([`Attempt::failed`](krishiv_platform_api::audited::Attempt::failed)).
async fn answer(
    api: &AuthApi,
    context: &Context,
    workspace: WorkspaceId,
    compute: ComputeId,
) -> Result<Response, HttpError> {
    let made = mint(api, context, workspace, compute).await;
    let workspace_id = workspace.as_uuid();
    let mut attempt = context.attempt_in_workspace(api, workspace_id).await?;
    let id = compute.to_string();
    let made = match made {
        Ok(token) => context
            .record_on_compute(attempt.tx(), &workspace::STATEMENT_TOKEN, &id)
            .await
            .map(|()| token),
        Err(refused) => Err(refused),
    };
    let on = Changed {
        table: RecordTable::Workspace,
        object: Object {
            kind: "compute",
            id: Some(&id),
            name: None,
        },
        changes: &[],
        details: &[],
        compute_id: Some(&id),
    };
    let token = attempt
        .end(&context.recorder, &workspace::STATEMENT_TOKEN, &on, made)
        .await?;
    Ok((StatusCode::CREATED, ApiJson(token)).into_response())
}

/// Decides and mints, recording nothing but the decision.
async fn mint(
    api: &AuthApi,
    context: &Context,
    workspace: WorkspaceId,
    compute: ComputeId,
) -> Result<StatementToken, HttpError> {
    let (surface, slot) = api.statement_tokens().ok_or_else(no_signer)?;
    let caller = Caller {
        org_id: context.signed.org_id,
        principal_id: context.signed.principal_id,
    };
    let endpoint = surface
        .surface(
            &caller,
            &context.recorder,
            workspace.as_uuid(),
            compute.as_uuid(),
        )
        .await
        .map_err(HttpError)?;
    let signer = slot.get().ok_or_else(no_signer)?;
    let subject = Subject {
        org_id: caller.org_id,
        workspace_id: workspace,
        principal_id: caller.principal_id,
    };
    let minted = signer
        .statement_token(
            subject,
            compute,
            SystemTime::from(api.now()),
            context.signed.expires_at,
        )
        .map_err(|_| internal("a statement token could not be signed"))?;
    Ok(StatementToken {
        token: minted.token,
        expires_at: minted.expires_at.to_string(),
        compute: compute.to_string(),
        endpoint,
    })
}

fn no_signer() -> HttpError {
    HttpError(
        ApiError::new(
            ErrorCode::Unavailable,
            "This server cannot sign tokens for a compute now.",
        )
        .with_hint("Try again in a minute. If it keeps happening, computes are not set up on this install."),
    )
}

#[cfg(test)]
mod tests {
    use super::read_body;

    #[test]
    fn a_body_is_absent_or_empty() {
        for ok in ["", "  \n", "{}", " { } "] {
            assert!(read_body(ok.as_bytes()).is_ok(), "{ok:?}");
        }
        for bad in [
            r#"{"statement": "x", "space": "y"}"#,
            r#"{"statement": "x"}"#,
            "[]",
            "null",
            // An unclosed opening brace, escaped so the source's braces stay balanced for the store's call-site scan.
            "\u{7b}",
            r#"{"space": null}"#,
            r#"{"other": 1}"#,
        ] {
            assert!(read_body(bad.as_bytes()).is_err(), "{bad:?}");
        }
    }
}
