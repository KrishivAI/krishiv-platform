// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The handlers of the caller's notices (`api.md` section 3): `GET /api/v1/me/notices` and `POST
//! /api/v1/me/notices/{notice}:dismiss` ([`me::NOTICES`], [`me::NOTICE_DISMISS`]). The rows are
//! [`krishiv_platform_store::notices`]'s, which the module that makes a change writes; [`credential_enrolled`] is
//! this crate's own.
//!
//! A notice is found by its person as well as its id, so another person's is the same `404` as none. Dismissing one
//! again is `204` and keeps the first time.

use std::net::SocketAddr;

use axum::Extension;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::rejection::PathRejection;
use axum::extract::{FromRef, Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::{ApiJson, ApiQuery, ApiRouter, HttpError, MountError};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::notices::{self, Kind, NewNotice};
use krishiv_platform_store::records::audit::Object;
use krishiv_platform_types::{ApiError, NoticeId, Page, PlatformId as _, WorkspaceId};

use crate::authn::Signed;
use crate::me;
use crate::own::{
    Context, ListQuery, Paging, may_change, next_token, not_theirs, open, paging, signed,
};
use crate::routes::{AuthApi, commit, store_failure};

/// Mounts the two routes.
pub(crate) fn mount_me<S>(router: ApiRouter<S>) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
    AuthApi: FromRef<S>,
{
    router
        .mount(&me::NOTICES, list_notices)?
        .mount(&me::NOTICE_DISMISS, dismiss_notice)
}

/// Tells the caller that `credential` (its id, as the API names it) was added to their account.
pub(crate) async fn credential_enrolled(
    tx: &mut TenantTx,
    signed: &Signed,
    credential: &str,
) -> Result<(), HttpError> {
    let actor = serde_json::json!({ "principal_id": signed.principal_id.to_string() }).to_string();
    let notice = NewNotice {
        kind: Kind::CredentialEnrolled,
        workspace: None,
        subject_kind: "credential",
        subject_id: credential,
        actor: &actor,
    };
    notices::write(tx, &notice, &[signed.principal_id])
        .await
        .map_err(|e| store_failure(&e))
}

fn wire(notice: notices::Notice) -> me::Notice {
    me::Notice {
        id: NoticeId::from_uuid(notice.id),
        kind: notice.kind,
        workspace: notice.workspace_id.map(WorkspaceId::from_uuid),
        subject_kind: notice.subject_kind,
        subject_id: notice.subject_id,
        created_at: notice.created_at,
        dismissed_at: notice.dismissed_at,
    }
}

/// `GET /api/v1/me/notices`: the caller's notices, newest first.
async fn list_notices(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    RawQuery(raw): RawQuery,
    ApiQuery(query): ApiQuery<ListQuery>,
) -> Result<ApiJson<Page<me::Notice>>, HttpError> {
    let signed = signed(signed_in)?;
    let Paging {
        size,
        after,
        filters,
    } = paging(&query, raw.as_deref())?;
    let after = after.as_ref().map(|(at, id)| (at.as_str(), *id));
    let size = usize::try_from(size).unwrap_or(usize::MAX);
    let limit = i64::try_from(size).unwrap_or(i64::MAX).saturating_add(1);
    let mut tx = open(&api, signed.org_id).await?;
    let mut rows = notices::list(&mut tx, signed.principal_id, after, limit)
        .await
        .map_err(|e| store_failure(&e))?;
    commit(tx).await?;
    let more = rows.len() > size;
    rows.truncate(size);
    let next = rows
        .last()
        .filter(|_| more)
        .map(|last| (last.created_at.clone(), last.id));
    Ok(ApiJson(Page {
        items: rows.into_iter().map(wire).collect(),
        next_page_token: next_token(next, &filters),
    }))
}

/// `POST /api/v1/me/notices/{notice}:dismiss`.
async fn dismiss_notice(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
) -> Result<StatusCode, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    may_change(&context.signed)?;
    let Path(text) = path.map_err(|_| HttpError(ApiError::not_found()))?;
    let id: NoticeId = text.parse().map_err(|_| HttpError(ApiError::not_found()))?;
    let id_text = id.to_string();
    let object = || Object {
        kind: "notice",
        id: Some(&id_text),
        name: None,
    };
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        let dismissed = notices::dismiss(tx, context.signed.principal_id, id.as_uuid())
            .await
            .map_err(|e| store_failure(&e))?;
        if !dismissed {
            return Err(not_theirs(
                tx,
                "SELECT EXISTS (SELECT 1 FROM notices WHERE org_id = $1 AND id = $2)",
                (context.signed.org_id, id.as_uuid()),
            )
            .await);
        }
        context.record(tx, &me::NOTICE_DISMISS, object(), &[]).await
    }
    .await;
    context
        .end(attempt, &me::NOTICE_DISMISS, object(), &[], made)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
