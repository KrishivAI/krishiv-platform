// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The organization's quotas (`tenancy.md` section 7, `org_quotas`): `GET /api/v1/org/quotas` for anyone of the
//! organization, `PUT` for an organization admin of the open edition. Elsewhere the limits are the plan's, which the
//! provider sets, so an admin cannot raise their own.
//!
//! The one quota today is `compute_vcpus`, the vCPUs running at once. `null` is no limit. The `ETag` is the row's
//! version, `0` without one; removing a limit keeps the row, so that a version is never used twice.

use axum::Extension;
use axum::extract::{FromRef, State};
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::{ApiJson, ApiRouter, Caller, ETag, HttpError, IfMatch, MountError};
use krishiv_platform_identity::tenancy::{ORG_QUOTAS, ORG_QUOTAS_PUT, OrgQuotaValues, OrgQuotas};
use krishiv_platform_store::records::audit::{Change, Object, RecordTable};
use krishiv_platform_store::{Store, TenantTx};
use krishiv_platform_types::{ApiError, FieldProblem, OrgId, PlatformId};
use uuid::Uuid;

use crate::common::{caller, denied, is_org_admin, out_of_range, sql_error, store_error};

/// Mounts `GET` and `PUT /api/v1/org/quotas` on `router`.
///
/// # Errors
/// [`MountError`] when an entry is not in the router's table or is mounted already.
pub(crate) fn mount<S>(router: ApiRouter<S>) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
    Store: FromRef<S>,
{
    router
        .mount(&ORG_QUOTAS, get)
        .and_then(|r| r.mount(&ORG_QUOTAS_PUT, put))
}

/// The stored limit and its version; `(None, 0)` without a row. `lock` holds the row until the transaction ends.
async fn read(tx: &mut TenantTx, lock: bool) -> Result<(Option<i64>, i64), HttpError> {
    let row = if lock {
        sqlx::query!(
            "SELECT limit_value, version FROM org_quotas \
             WHERE quota = 'compute_vcpus' AND holder_id IS NULL FOR UPDATE",
        )
        .fetch_optional(&mut **tx)
        .await
        .map_err(sql_error)?
        .map(|r| (r.limit_value, r.version))
    } else {
        sqlx::query!(
            "SELECT limit_value, version FROM org_quotas \
             WHERE quota = 'compute_vcpus' AND holder_id IS NULL",
        )
        .fetch_optional(&mut **tx)
        .await
        .map_err(sql_error)?
        .map(|r| (r.limit_value, r.version))
    };
    Ok(row.unwrap_or((None, 0)))
}

fn answer(compute_vcpus: Option<i64>, version: i64) -> Result<Response, HttpError> {
    let tag = ETag(u64::try_from(version).map_err(out_of_range)?);
    let body = OrgQuotas {
        compute_vcpus,
        version,
    };
    Ok((tag, ApiJson(body)).into_response())
}

/// `GET /api/v1/org/quotas`.
async fn get(
    State(store): State<Store>,
    who: Option<Extension<Caller>>,
) -> Result<Response, HttpError> {
    let caller = caller(who)?;
    let mut tx = store
        .organization(caller.org_id)
        .await
        .map_err(store_error)?;
    let (limit, version) = read(&mut tx, false).await?;
    tx.rollback().await.map_err(store_error)?;
    answer(limit, version)
}

/// `PUT /api/v1/org/quotas`.
async fn put(
    State(store): State<Store>,
    who: Option<Extension<Caller>>,
    recorder: Recorder,
    if_match: IfMatch,
    ApiJson(body): ApiJson<OrgQuotaValues>,
) -> Result<Response, HttpError> {
    let caller = caller(who)?;
    if body.compute_vcpus.is_some_and(|v| v < 0) {
        return Err(HttpError(ApiError::invalid_fields(
            "A limit is zero or more.",
            vec![FieldProblem {
                field: "compute_vcpus".to_owned(),
                problem: "It is zero or more.".to_owned(),
            }],
        )));
    }
    let tx = store
        .organization(caller.org_id)
        .await
        .map_err(store_error)?;
    let org = OrgId::from_uuid(caller.org_id).to_string();
    let mut attempt = Attempt::begin(tx).await?;
    let made = put_in(
        attempt.tx(),
        caller,
        &if_match,
        body.compute_vcpus,
        &recorder,
    )
    .await;
    let on = Changed {
        table: RecordTable::Organization,
        object: Object {
            kind: "organization",
            id: Some(&org),
            name: None,
        },
        changes: &[],
        details: &[],
        compute_id: None,
    };
    attempt.end(&recorder, &ORG_QUOTAS_PUT, &on, made).await
}

/// The change, in its transaction. The limit it has already writes nothing and leaves no record.
async fn put_in(
    tx: &mut TenantTx,
    caller: Caller,
    if_match: &IfMatch,
    limit: Option<i64>,
    recorder: &Recorder,
) -> Result<Response, HttpError> {
    if !is_org_admin(tx, caller.principal_id).await? {
        return Err(denied("set the organization's quotas"));
    }
    let plan = sqlx::query_scalar!(
        "SELECT plan FROM organizations WHERE id = $1",
        caller.org_id,
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)?;
    if plan != "open" {
        return Err(denied("set the quotas of a plan"));
    }
    let (before, version) = read(tx, true).await?;
    if_match.check(u64::try_from(version).map_err(out_of_range)?)?;
    if before == limit {
        return answer(before, version);
    }
    // The version is checked again: without a row there was nothing to lock.
    let after = sqlx::query_scalar!(
        "INSERT INTO org_quotas (org_id, id, quota, limit_value, unit) \
         VALUES ($1, $2, 'compute_vcpus', $3, 'vcpus') \
         ON CONFLICT (org_id, quota, holder_kind, holder_id) DO UPDATE \
         SET limit_value = EXCLUDED.limit_value, version = org_quotas.version + 1 \
         WHERE org_quotas.version = $4 \
         RETURNING version",
        caller.org_id,
        Uuid::now_v7(),
        limit,
        version,
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(sql_error)?
    .ok_or_else(|| HttpError(ApiError::stale_version()))?;
    let org = OrgId::from_uuid(caller.org_id).to_string();
    let text = |v: Option<i64>| v.map(|v| v.to_string());
    let (old, new) = (text(before), text(limit));
    recorder
        .record(
            tx,
            &ORG_QUOTAS_PUT,
            &Changed {
                table: RecordTable::Organization,
                object: Object {
                    kind: "organization",
                    id: Some(&org),
                    name: None,
                },
                changes: &[Change {
                    field: "compute_vcpus",
                    before: old.as_deref(),
                    after: new.as_deref(),
                    secret: false,
                }],
                details: &[],
                compute_id: None,
            },
        )
        .await?;
    answer(limit, after)
}
