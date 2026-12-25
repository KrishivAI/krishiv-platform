// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A workspace's quotas of people and service principals ([`krishiv_platform_store::quotas`]):
//! `GET /api/v1/w/{ws}/quotas` and `PUT /api/v1/w/{ws}/quotas/{quota}/{holder}`.
//!
//! The one quota is `personal_storage`. Anyone who sees the workspace reads the default and their own; an
//! organization admin or the workspace's admin reads every holder's and sets them. `PUT` of the holder `default`
//! sets the row that overrides the setting `schema.personal_quota_bytes`. The `ETag` is the row's version, `0`
//! without one.

use axum::Extension;
use axum::extract::{FromRef, Path, State};
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::{ApiJson, ApiRouter, Caller, ETag, HttpError, IfMatch, MountError};
use krishiv_platform_identity::tenancy::{
    WORKSPACE_QUOTA_PUT, WORKSPACE_QUOTAS, WorkspaceQuota, WorkspaceQuotaValue, WorkspaceQuotas,
};
use krishiv_platform_store::quotas::{self, PERSONAL_STORAGE, State as Use};
use krishiv_platform_store::records::audit::{Change, Object, RecordTable};
use krishiv_platform_store::{Store, TenantTx};
use krishiv_platform_types::{ApiError, FieldProblem, PersonId, PlatformId, ServicePrincipalId};
use sqlx::Row as _;
use uuid::Uuid;

use crate::common::{caller, not_found, out_of_range, sql_error, store_error};
use crate::settings::workspace_for;
use crate::workspaces::standing;

/// Mounts the two entries on `router`.
///
/// # Errors
/// [`MountError`] when an entry is not in the router's table or is mounted already.
pub(crate) fn mount<S>(router: ApiRouter<S>) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
    Store: FromRef<S>,
{
    router
        .mount(&WORKSPACE_QUOTAS, list)
        .and_then(|r| r.mount(&WORKSPACE_QUOTA_PUT, put))
}

/// `default` (`None`), or the id of a principal.
fn holder_of(text: &str) -> Option<Option<Uuid>> {
    if text == "default" {
        return Some(None);
    }
    text.parse::<PersonId>()
        .map(|id| id.as_uuid())
        .or_else(|_| text.parse::<ServicePrincipalId>().map(|id| id.as_uuid()))
        .ok()
        .map(Some)
}

fn holder_text(id: Uuid, kind: &str) -> String {
    if kind == "person" {
        PersonId::from_uuid(id).to_string()
    } else {
        ServicePrincipalId::from_uuid(id).to_string()
    }
}

/// The holder's own row: its limit and version. `lock` holds it until the transaction ends.
async fn own(
    tx: &mut TenantTx,
    holder: Option<Uuid>,
    lock: bool,
) -> Result<Option<(Option<i64>, i64)>, HttpError> {
    let tail = if lock { " FOR UPDATE" } else { "" };
    let sql = format!(
        "SELECT limit_value, version FROM quotas \
         WHERE quota = $1 AND holder_id IS NOT DISTINCT FROM $2{tail}"
    );
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(PERSONAL_STORAGE)
        .bind(holder)
        .fetch_optional(&mut **tx)
        .await
        .map_err(sql_error)?
        .map(|row| Ok((row.try_get("limit_value")?, row.try_get("version")?)))
        .transpose()
        .map_err(sql_error)
}

/// The quota of one holder, `kind` its principal's; `None` is the default.
async fn quota_of(
    tx: &mut TenantTx,
    holder: Option<(Uuid, String)>,
) -> Result<WorkspaceQuota, HttpError> {
    let version = own(tx, holder.as_ref().map(|(id, _)| *id), false)
        .await?
        .map_or(0, |(_, version)| version);
    let (holder, holder_kind, limit, used) = match holder {
        None => {
            let limit = quotas::default_limit(tx).await.map_err(sql_error)?;
            ("default".to_owned(), None, limit, None)
        }
        Some((id, kind)) => {
            let limit = quotas::limit_of(tx, id).await.map_err(sql_error)?;
            let used = quotas::in_use(tx, id).await.map_err(sql_error)?;
            (holder_text(id, &kind), Some(kind), limit, Some(used))
        }
    };
    Ok(WorkspaceQuota {
        quota: PERSONAL_STORAGE.to_owned(),
        holder,
        holder_kind,
        limit,
        unit: "bytes".to_owned(),
        in_use: used,
        state: used.map(|used| Use::of(used, limit).name().to_owned()),
        version,
    })
}

/// The kind of a principal that can hold a quota.
async fn kind_of(tx: &mut TenantTx, id: Uuid) -> Result<Option<String>, HttpError> {
    let row = sqlx::query("SELECT kind FROM principals WHERE id = $1 AND kind <> 'team'")
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(sql_error)?;
    row.map(|row| row.try_get("kind"))
        .transpose()
        .map_err(sql_error)
}

/// `GET /api/v1/w/{ws}/quotas`.
async fn list(
    State(store): State<Store>,
    who: Option<Extension<Caller>>,
    Path(ws): Path<String>,
) -> Result<Response, HttpError> {
    let caller = caller(who)?;
    let standing = standing(&store, caller, &ws)
        .await?
        .filter(|s| s.row.live())
        .ok_or_else(not_found)?;
    let mut tx = store
        .workspace(caller.org_id, standing.row.id)
        .await
        .map_err(store_error)?;
    // A holder is one with a limit of its own or a personal schema; the caller is listed either way.
    let holders = sqlx::query(
        "SELECT p.id, p.kind FROM principals p WHERE p.kind <> 'team' AND p.id IN ( \
             SELECT holder_id FROM quotas WHERE quota = $1 AND holder_id IS NOT NULL \
             UNION SELECT personal_of FROM schemas WHERE personal_of IS NOT NULL AND deleted_at IS NULL \
             UNION SELECT $2::uuid) \
         AND ($3 OR p.id = $2) ORDER BY p.id",
    )
    .bind(PERSONAL_STORAGE)
    .bind(caller.principal_id)
    .bind(standing.manages())
    .fetch_all(&mut *tx)
    .await
    .map_err(sql_error)?;
    let mut listed = vec![quota_of(&mut tx, None).await?];
    for row in holders {
        let holder = (
            row.try_get("id").map_err(sql_error)?,
            row.try_get("kind").map_err(sql_error)?,
        );
        listed.push(quota_of(&mut tx, Some(holder)).await?);
    }
    tx.rollback().await.map_err(store_error)?;
    Ok(ApiJson(WorkspaceQuotas { quotas: listed }).into_response())
}

fn answer(quota: WorkspaceQuota) -> Result<Response, HttpError> {
    let tag = ETag(u64::try_from(quota.version).map_err(out_of_range)?);
    Ok((tag, ApiJson(quota)).into_response())
}

/// `PUT /api/v1/w/{ws}/quotas/{quota}/{holder}`.
async fn put(
    State(store): State<Store>,
    who: Option<Extension<Caller>>,
    Path((ws, quota, holder)): Path<(String, String, String)>,
    recorder: Recorder,
    if_match: IfMatch,
    ApiJson(body): ApiJson<WorkspaceQuotaValue>,
) -> Result<Response, HttpError> {
    let caller = caller(who)?;
    if quota != PERSONAL_STORAGE {
        return Err(not_found());
    }
    let holder_id = holder_of(&holder).ok_or_else(not_found)?;
    if body.limit.is_some_and(|v| v < 0) {
        return Err(HttpError(ApiError::invalid_fields(
            "A limit is zero or more.",
            vec![FieldProblem {
                field: "limit".to_owned(),
                problem: "It is zero or more.".to_owned(),
            }],
        )));
    }
    let row = workspace_for(&store, caller, &ws, true).await?;
    let tx = store
        .workspace(caller.org_id, row.id)
        .await
        .map_err(store_error)?;
    let mut attempt = Attempt::begin(tx).await?;
    let made = put_in(
        attempt.tx(),
        (caller.org_id, row.id),
        (holder_id, &holder),
        &if_match,
        body.limit,
        &recorder,
    )
    .await;
    let on = Changed {
        table: RecordTable::Workspace,
        object: Object {
            kind: "quota",
            id: Some(&holder),
            name: Some(PERSONAL_STORAGE),
        },
        changes: &[],
        details: &[],
        compute_id: None,
    };
    attempt
        .end(&recorder, &WORKSPACE_QUOTA_PUT, &on, made)
        .await
}

/// The change, in its transaction. The limit the holder's own row has already writes nothing and leaves no
/// record.
async fn put_in(
    tx: &mut TenantTx,
    (org, workspace): (Uuid, Uuid),
    (holder, holder_name): (Option<Uuid>, &str),
    if_match: &IfMatch,
    limit: Option<i64>,
    recorder: &Recorder,
) -> Result<Response, HttpError> {
    let kind = match holder {
        None => None,
        Some(id) => {
            let kind = kind_of(tx, id).await?.ok_or_else(not_found)?;
            // The id's prefix is the principal's kind's.
            if holder_text(id, &kind) != holder_name {
                return Err(not_found());
            }
            Some(kind)
        }
    };
    let row = own(tx, holder, true).await?;
    let version = row.map_or(0, |(_, version)| version);
    if_match.check(u64::try_from(version).map_err(out_of_range)?)?;
    let whose = holder.zip(kind);
    if row.is_some_and(|(before, _)| before == limit) {
        return answer(quota_of(tx, whose).await?);
    }
    // The version is checked again: without a row there was nothing to lock.
    sqlx::query(
        "INSERT INTO quotas (org_id, workspace_id, id, quota, holder_kind, holder_id, limit_value, unit) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, 'bytes') \
         ON CONFLICT (org_id, workspace_id, quota, holder_id) DO UPDATE \
         SET limit_value = EXCLUDED.limit_value, version = quotas.version + 1 \
         WHERE quotas.version = $8 \
         RETURNING version",
    )
    .bind(org)
    .bind(workspace)
    .bind(Uuid::now_v7())
    .bind(PERSONAL_STORAGE)
    .bind(whose.as_ref().map(|(_, kind)| kind.as_str()))
    .bind(holder)
    .bind(limit)
    .bind(version)
    .fetch_optional(&mut **tx)
    .await
    .map_err(sql_error)?
    .ok_or_else(|| HttpError(ApiError::stale_version()))?;
    // The stored states follow the new limit: the holder's own, or for the default everyone's.
    let used: Vec<Uuid> = sqlx::query_scalar(
        "SELECT holder_id FROM quota_usage WHERE quota = $1 AND ($2::uuid IS NULL OR holder_id = $2) \
         ORDER BY holder_id",
    )
    .bind(PERSONAL_STORAGE)
    .bind(holder)
    .fetch_all(&mut **tx)
    .await
    .map_err(sql_error)?;
    for id in used {
        quotas::record(tx, id).await.map_err(sql_error)?;
    }
    let text = |v: Option<i64>| v.map(|v| v.to_string());
    let (old, new) = (text(row.and_then(|(before, _)| before)), text(limit));
    recorder
        .record(
            tx,
            &WORKSPACE_QUOTA_PUT,
            &Changed {
                table: RecordTable::Workspace,
                object: Object {
                    kind: "quota",
                    id: Some(holder_name),
                    name: Some(PERSONAL_STORAGE),
                },
                changes: &[Change {
                    field: "limit",
                    before: old.as_deref(),
                    after: new.as_deref(),
                    secret: false,
                }],
                details: &[],
                compute_id: None,
            },
        )
        .await?;
    answer(quota_of(tx, whose).await?)
}
