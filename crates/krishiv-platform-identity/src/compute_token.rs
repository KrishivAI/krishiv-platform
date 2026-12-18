// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The handlers of the workspace audience's two short tokens (section 3a rules 4 and 4a, ID1-8): `POST
//! /api/v1/w/{ws}/computes/{compute}/tokens` ([`workspace::COMPUTE_TOKEN`]) and `POST
//! /api/v1/w/{ws}/computes/{compute}/statement-tokens` ([`workspace::STATEMENT_TOKEN`]).
//!
//! **Who may ask.** A console session or a token of scope `write`: the signed token names no scope, so it carries all
//! its holder's rights, and a `read` or `run` token must not be turned into one ([`own::may_change`]; the frame's
//! access gate refuses it first). Then the caller needs `RUN` on the compute the path names, which [`ComputeRun`]
//! answers: this crate depends neither on the compute manager nor on the access decision, so `platformd` gives one.
//!
//! **The order.** The decision first, then the signer, so a compute the caller does not see is `404` whether or not
//! this `platformd` can sign. The audit record commits before the token is answered; a token that cannot be recorded
//! is not given.
//!
//! **No signer yet.** The key is loaded in the background, once the install exists ([`SignerSlot`]); until then, and on
//! an install without an authority directory or computes, the answer is `503`.
//!
//! The handle-bound form of a statement token needs a space, and no space exists yet: it answers the one `404` of rule
//! 4a, after the body was read.

use std::fmt;
use std::net::SocketAddr;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::SystemTime;

use axum::Extension;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::rejection::PathRejection;
use axum::extract::{FromRef, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::workspace_token::Subject;
use krishiv_platform_api::{ApiJson, ApiRouter, Caller, HttpError, MountError, RouteEntry};
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use krishiv_platform_types::{
    ApiError, ComputeId, ErrorCode, PlatformId as _, SupportId, WorkspaceId,
};
use uuid::Uuid;

use crate::authn::Signed;
use crate::authority::AuthorityError;
use crate::own::{self, Context};
use crate::routes::{AuthApi, commit, internal, store_failure};
use crate::signer::{Minted, Signer};
use crate::workspace::{self, ComputeToken, StatementTokenRequest};

/// `RUN` on a compute, as `platformd` answers it over the access decision.
pub trait ComputeRun: Send + Sync + fmt::Debug {
    /// The id of the compute of `workspace_id` that `compute`, its name in the path, names, when `caller` holds `RUN`
    /// on it.
    ///
    /// # Errors
    /// `404` when there is none or the caller does not see it, one answer for both; `403` with the decision's chain,
    /// already recorded under `support`, when the caller sees it and does not hold `RUN`.
    fn run<'a>(
        &'a self,
        caller: &'a Caller,
        support: Option<&'a str>,
        workspace_id: Uuid,
        compute: &'a str,
    ) -> BoxFuture<'a, Result<Uuid, ApiError>>;
}

/// The place the `platform` signer is put once it is loaded and its public key is published. Clones share it.
#[derive(Debug, Clone, Default)]
pub struct SignerSlot(Arc<RwLock<Option<Arc<Signer>>>>);

impl SignerSlot {
    /// Puts `signer` in place, for every later mint. Only a signer whose key is published goes here: a verifier must
    /// find the key of a token it is shown.
    pub fn put(&self, signer: Arc<Signer>) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = Some(signer);
    }

    /// The signer, once there is one.
    #[must_use]
    pub fn get(&self) -> Option<Arc<Signer>> {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// The entries [`mount`] mounts.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![&workspace::COMPUTE_TOKEN, &workspace::STATEMENT_TOKEN]
}

/// Mounts [`entries`]; the state's [`AuthApi`] needs [`AuthApi::with_compute_tokens`], else both answer `503`.
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount<S>(router: ApiRouter<S>) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
    AuthApi: FromRef<S>,
{
    router
        .mount(&workspace::COMPUTE_TOKEN, compute_token)?
        .mount(&workspace::STATEMENT_TOKEN, statement_token)
}

/// `POST /api/v1/w/{ws}/computes/{compute}/tokens`.
async fn compute_token(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    support: Option<Extension<SupportId>>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    path: Result<Path<(String, String)>, PathRejection>,
    headers: HeaderMap,
) -> Result<Response, HttpError> {
    let context = Context::new(own::signed(signed_in)?, &headers, peer, support);
    let place = place(&context, path)?;
    answer(
        &api,
        &context,
        &place,
        &workspace::COMPUTE_TOKEN,
        |signer, subject, _compute, now| signer.compute_token(subject, now),
    )
    .await
}

/// `POST /api/v1/w/{ws}/computes/{compute}/statement-tokens`.
async fn statement_token(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    support: Option<Extension<SupportId>>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    path: Result<Path<(String, String)>, PathRejection>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<StatementTokenRequest>,
) -> Result<Response, HttpError> {
    let context = Context::new(own::signed(signed_in)?, &headers, peer, support);
    let place = place(&context, path)?;
    if body.statement.is_some() || body.space.is_some() {
        return Err(HttpError(ApiError::not_found()));
    }
    answer(
        &api,
        &context,
        &place,
        &workspace::STATEMENT_TOKEN,
        Signer::statement_token,
    )
    .await
}

/// What the path names.
struct Place {
    workspace: WorkspaceId,
    compute: String,
}

/// The path's parts for a caller who may ask for a token at all.
fn place(
    context: &Context,
    path: Result<Path<(String, String)>, PathRejection>,
) -> Result<Place, HttpError> {
    own::may_change(&context.signed)?;
    let absent = || HttpError(ApiError::not_found());
    let Path((workspace, compute)) = path.map_err(|_| absent())?;
    Ok(Place {
        workspace: workspace.parse().map_err(|_| absent())?,
        compute,
    })
}

/// Decides, mints with `mint`, records the mint under `entry` and answers the token.
async fn answer(
    api: &AuthApi,
    context: &Context,
    place: &Place,
    entry: &'static RouteEntry,
    mint: impl FnOnce(&Signer, Subject, Uuid, SystemTime) -> Result<Minted, AuthorityError>,
) -> Result<Response, HttpError> {
    let (run, slot) = api.compute_tokens().ok_or_else(no_signer)?;
    let caller = Caller {
        org_id: context.signed.org_id,
        principal_id: context.signed.principal_id,
    };
    let workspace_id = place.workspace.as_uuid();
    let compute_id = run
        .run(
            &caller,
            context.support.as_deref(),
            workspace_id,
            &place.compute,
        )
        .await
        .map_err(HttpError)?;
    let signer = slot.get().ok_or_else(no_signer)?;
    let subject = Subject {
        org_id: caller.org_id,
        workspace_id: place.workspace,
        principal_id: caller.principal_id,
    };
    let minted = mint(&signer, subject, compute_id, SystemTime::from(api.now()))
        .map_err(|_| internal("a token of the workspace audience could not be signed"))?;
    let mut tx = api
        .store()
        .workspace(caller.org_id, workspace_id)
        .await
        .map_err(|e| store_failure(&e))?;
    context
        .record_on_compute(
            &mut tx,
            entry,
            &ComputeId::from_uuid(compute_id).to_string(),
        )
        .await?;
    commit(tx).await?;
    let token = ComputeToken {
        token: minted.token,
        expires_at: minted.expires_at.to_string(),
    };
    Ok((StatusCode::CREATED, ApiJson(token)).into_response())
}

fn no_signer() -> HttpError {
    HttpError(
        ApiError::new(
            ErrorCode::Unavailable,
            "This server cannot sign tokens for a compute now.",
        )
        .with_hint("Retry later. If it stays so, computes are not set up on this install."),
    )
}
