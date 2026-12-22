// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The workspace's compute policies: `GET` and `POST /compute-policies`, `GET`, `PATCH` and
//! `DELETE /compute-policies/{policy}`, all `manage` on the workspace. One policy per team or principal; what
//! several of them allow together is [`crate::policy`]'s. The `ETag` is the row's version.

use axum::Extension;
use axum::body::Bytes;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, RawQuery, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::idempotency::{self, IdempotentRequest, StoredAnswer};
use krishiv_platform_api::{ApiJson, ApiQuery, Caller, ETag, HttpError, IfMatch, RouteEntry, page};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::records::audit::{Change, Object, RecordTable};
use krishiv_platform_types::{
    ApiError, ComputePolicyId, ErrorCode, Page, PageSize, PageToken, PersonId, PlatformId,
    ServicePrincipalId, TeamId,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use uuid::Uuid;

use super::create::{bad_field, present};
use super::read::workspace;
use super::{ComputeApi, caller, during, internal, invalid, object_body};
use crate::settings::Profile;

/// The most entries of `sizes_allowed`.
const SIZES_MAX: usize = 100;

/// A compute policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ComputePolicy {
    /// `cpl_…`.
    pub id: String,
    /// The team (`team_…`), person (`usr_…`) or service principal (`sp_…`) it is for.
    pub subject: String,
    /// The only sizes that may be chosen; `null` for any.
    pub sizes_allowed: Option<Vec<String>>,
    /// The largest size, by the order of `GET .../compute-sizes`.
    pub max_size: Option<String>,
    /// The shortest idle timeout, in seconds.
    pub idle_min: Option<u32>,
    /// The longest idle timeout, in seconds.
    pub idle_max: Option<u32>,
    /// Whether a compute may be left always on.
    pub never_allowed: bool,
    /// How many computes the subject may own at once; `null` for any number.
    pub max_computes: Option<u32>,
    /// The only workload profiles that may be chosen; `null` for any.
    pub profiles_allowed: Option<Vec<String>>,
    /// The `ETag`.
    pub version: i64,
}

/// A page of policies.
#[derive(Debug, Serialize, ToSchema)]
pub struct ComputePolicyList {
    /// The policies, oldest first.
    pub items: Vec<ComputePolicy>,
    /// Present when there are more.
    pub next_page_token: Option<String>,
}

/// The body of `POST /compute-policies`.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ComputePolicyCreate {
    /// `team_…`, `usr_…` or `sp_…`.
    pub subject: String,
    /// The only sizes that may be chosen.
    #[serde(default)]
    pub sizes_allowed: Option<Vec<String>>,
    /// The largest size.
    #[serde(default)]
    pub max_size: Option<String>,
    /// The shortest idle timeout, in seconds.
    #[serde(default)]
    pub idle_min: Option<u32>,
    /// The longest idle timeout, in seconds.
    #[serde(default)]
    pub idle_max: Option<u32>,
    /// Whether a compute may be left always on.
    #[serde(default)]
    pub never_allowed: bool,
    /// How many computes the subject may own at once.
    #[serde(default)]
    pub max_computes: Option<u32>,
    /// The only workload profiles that may be chosen.
    #[serde(default)]
    pub profiles_allowed: Option<Vec<String>>,
}

/// The body of `PATCH /compute-policies/{policy}`: a merge patch. `null` removes a restriction.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ComputePolicyPatch {
    /// The only sizes that may be chosen.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<Vec<String>>)]
    pub sizes_allowed: Option<Option<Vec<String>>>,
    /// The largest size.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>)]
    pub max_size: Option<Option<String>>,
    /// The shortest idle timeout.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<u32>)]
    pub idle_min: Option<Option<u32>>,
    /// The longest idle timeout.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<u32>)]
    pub idle_max: Option<Option<u32>>,
    /// Whether a compute may be left always on.
    #[serde(default)]
    pub never_allowed: Option<bool>,
    /// How many computes the subject may own at once.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<u32>)]
    pub max_computes: Option<Option<u32>>,
    /// The only workload profiles that may be chosen.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<Vec<String>>)]
    pub profiles_allowed: Option<Option<Vec<String>>>,
}

/// The query of the list.
#[derive(Debug, Deserialize)]
pub(super) struct ListQuery {
    page_size: Option<u32>,
    page_token: Option<PageToken>,
}

/// What a policy restricts, as its columns hold it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Values {
    sizes_allowed: Option<Vec<String>>,
    max_size: Option<String>,
    idle_min: Option<i32>,
    idle_max: Option<i32>,
    never_allowed: bool,
    max_computes: Option<i32>,
    profiles_allowed: Option<Vec<String>>,
}

struct Row {
    id: Uuid,
    subject_id: Uuid,
    subject_kind: String,
    sizes_allowed: Option<Vec<String>>,
    max_size: Option<String>,
    idle_min: Option<i32>,
    idle_max: Option<i32>,
    never_allowed: bool,
    max_computes: Option<i32>,
    profiles_allowed: Option<Vec<String>>,
    version: i64,
}

impl Row {
    fn values(&self) -> Values {
        Values {
            sizes_allowed: self.sizes_allowed.clone(),
            max_size: self.max_size.clone(),
            idle_min: self.idle_min,
            idle_max: self.idle_max,
            never_allowed: self.never_allowed,
            max_computes: self.max_computes,
            profiles_allowed: self.profiles_allowed.clone(),
        }
    }

    fn wire(self) -> Result<ComputePolicy, HttpError> {
        let subject = match self.subject_kind.as_str() {
            "team" => TeamId::from_uuid(self.subject_id).to_string(),
            "person" => PersonId::from_uuid(self.subject_id).to_string(),
            _ => ServicePrincipalId::from_uuid(self.subject_id).to_string(),
        };
        let unsigned = |v: Option<i32>| v.map(u32::try_from).transpose().map_err(internal);
        Ok(ComputePolicy {
            id: ComputePolicyId::from_uuid(self.id).to_string(),
            subject,
            idle_min: unsigned(self.idle_min)?,
            idle_max: unsigned(self.idle_max)?,
            max_computes: unsigned(self.max_computes)?,
            sizes_allowed: self.sizes_allowed,
            max_size: self.max_size,
            never_allowed: self.never_allowed,
            profiles_allowed: self.profiles_allowed,
            version: self.version,
        })
    }
}

/// The subject's id, from any of the three id forms. Which kind it is comes from its row, not from the prefix.
fn subject_id(text: &str) -> Result<Uuid, HttpError> {
    text.parse::<TeamId>()
        .map(|i| i.as_uuid())
        .or_else(|_| text.parse::<PersonId>().map(|i| i.as_uuid()))
        .or_else(|_| text.parse::<ServicePrincipalId>().map(|i| i.as_uuid()))
        .map_err(|_| bad_field("subject", "It is a team_, usr_ or sp_ id."))
}

/// Checks a policy against the install's rules and gives its columns.
fn checked(api: &ComputeApi, policy: &ComputePolicyCreate) -> Result<Values, HttpError> {
    let sizes = &api.rules.sizes;
    let size = |field: &str, name: &str| {
        if sizes.get(name).is_ok() {
            Ok(())
        } else {
            Err(bad_field(field, format!("There is no size {name:?}.")))
        }
    };
    if let Some(allowed) = &policy.sizes_allowed {
        if allowed.is_empty() || allowed.len() > SIZES_MAX {
            return Err(bad_field(
                "sizes_allowed",
                "It names 1 to 100 sizes, or is null.",
            ));
        }
        allowed
            .iter()
            .try_for_each(|name| size("sizes_allowed", name))?;
    }
    if let Some(name) = &policy.max_size {
        size("max_size", name)?;
    }
    if let Some(profiles) = &policy.profiles_allowed {
        if profiles.is_empty() || profiles.len() > Profile::ALL.len() {
            return Err(bad_field(
                "profiles_allowed",
                "It names each profile at most once, at least one, or is null.",
            ));
        }
        for word in profiles {
            Profile::parse(word)
                .map_err(|_| bad_field("profiles_allowed", format!("There is no {word:?}.")))?;
        }
    }
    let seconds = |field: &str, v: Option<u32>, least: u32| match v {
        Some(v) if v < least => Err(bad_field(field, format!("It is {least} or more."))),
        v => v
            .map(i32::try_from)
            .transpose()
            .map_err(|_| bad_field(field, "It is too large.")),
    };
    let idle_min = seconds("idle_min", policy.idle_min, 1)?;
    let idle_max = seconds("idle_max", policy.idle_max, 1)?;
    if idle_min.zip(idle_max).is_some_and(|(min, max)| min > max) {
        return Err(bad_field("idle_max", "It is not under idle_min."));
    }
    Ok(Values {
        sizes_allowed: policy.sizes_allowed.clone(),
        max_size: policy.max_size.clone(),
        idle_min,
        idle_max,
        never_allowed: policy.never_allowed,
        max_computes: seconds("max_computes", policy.max_computes, 0)?,
        profiles_allowed: policy.profiles_allowed.clone(),
    })
}

fn tag(version: i64) -> Result<ETag, HttpError> {
    Ok(ETag(u64::try_from(version).map_err(internal)?))
}

fn policy_id(text: &str) -> Result<Uuid, HttpError> {
    text.parse::<ComputePolicyId>()
        .map(|i| i.as_uuid())
        .map_err(|_| HttpError(ApiError::not_found()))
}

/// The policy `id` of the transaction's workspace; `lock` holds its row until the transaction ends.
async fn row(tx: &mut TenantTx, ws: Uuid, id: Uuid, lock: bool) -> Result<Row, HttpError> {
    let found = if lock {
        sqlx::query_as!(
            Row,
            "SELECT id, subject_id, subject_kind, sizes_allowed, max_size, idle_min, idle_max, never_allowed, \
                    max_computes, profiles_allowed, version \
             FROM compute_policies WHERE workspace_id = $1 AND id = $2 FOR UPDATE",
            ws,
            id,
        )
        .fetch_optional(&mut **tx)
        .await
    } else {
        sqlx::query_as!(
            Row,
            "SELECT id, subject_id, subject_kind, sizes_allowed, max_size, idle_min, idle_max, never_allowed, \
                    max_computes, profiles_allowed, version \
             FROM compute_policies WHERE workspace_id = $1 AND id = $2",
            ws,
            id,
        )
        .fetch_optional(&mut **tx)
        .await
    };
    found
        .map_err(internal)?
        .ok_or_else(|| HttpError(ApiError::not_found()))
}

/// The changed fields, for the record: what differs between `before` and `after`.
fn changes(
    before: Option<&Values>,
    after: Option<&Values>,
) -> Vec<(&'static str, Option<String>, Option<String>)> {
    let texts = |v: Option<&Values>| {
        [
            (
                "sizes_allowed",
                v.and_then(|v| v.sizes_allowed.as_ref().map(|l| l.join(","))),
            ),
            ("max_size", v.and_then(|v| v.max_size.clone())),
            (
                "idle_min",
                v.and_then(|v| v.idle_min.map(|n| n.to_string())),
            ),
            (
                "idle_max",
                v.and_then(|v| v.idle_max.map(|n| n.to_string())),
            ),
            ("never_allowed", v.map(|v| v.never_allowed.to_string())),
            (
                "max_computes",
                v.and_then(|v| v.max_computes.map(|n| n.to_string())),
            ),
            (
                "profiles_allowed",
                v.and_then(|v| v.profiles_allowed.as_ref().map(|l| l.join(","))),
            ),
        ]
    };
    texts(before)
        .into_iter()
        .zip(texts(after))
        .filter(|((_, old), (_, new))| old != new)
        .map(|((field, old), (_, new))| (field, old, new))
        .collect()
}

/// The record of a change of the policy `id`.
async fn record(
    recorder: &Recorder,
    tx: &mut TenantTx,
    entry: &'static RouteEntry,
    id: Uuid,
    changed: &[(&'static str, Option<String>, Option<String>)],
) -> Result<(), HttpError> {
    let id = ComputePolicyId::from_uuid(id).to_string();
    let changes: Vec<Change<'_>> = changed
        .iter()
        .map(|(field, before, after)| Change {
            field,
            before: before.as_deref(),
            after: after.as_deref(),
            secret: false,
        })
        .collect();
    let on = Changed {
        changes: &changes,
        ..attempted(Some(&id))
    };
    recorder.record(tx, entry, &on).await
}

/// What the record of a failed change names.
const fn attempted(id: Option<&str>) -> Changed<'_> {
    Changed {
        table: RecordTable::Workspace,
        object: Object {
            kind: "compute_policy",
            id,
            name: None,
        },
        changes: &[],
        details: &[],
        compute_id: None,
    }
}

/// `GET /api/v1/w/{ws}/compute-policies`: by id, which is the order they were made in.
pub(super) async fn list(
    State(api): State<ComputeApi>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<String>, PathRejection>,
    RawQuery(raw): RawQuery,
    ApiQuery(query): ApiQuery<ListQuery>,
) -> Result<Response, HttpError> {
    let caller = caller(caught)?;
    let Path(ws) = path.map_err(|r| invalid(r.body_text()))?;
    let ws = workspace(&ws)?;
    let size = PageSize::new(query.page_size)?.get();
    let filters = page::filters_of(raw.as_deref());
    let now = jiff::Timestamp::now();
    let after = match &query.page_token {
        Some(token) => page::decode(token, &filters, now)?
            .first()
            .and_then(Value::as_str)
            .and_then(|t| t.parse::<ComputePolicyId>().ok())
            .map(|i| i.as_uuid())
            .ok_or_else(|| invalid("The page token is not one of this list."))
            .map(Some)?,
        None => None,
    };
    let mut tx = api
        .store
        .workspace(caller.org_id, ws)
        .await
        .map_err(internal)?;
    let rows = sqlx::query_as!(
        Row,
        "SELECT id, subject_id, subject_kind, sizes_allowed, max_size, idle_min, idle_max, never_allowed, \
                max_computes, profiles_allowed, version \
         FROM compute_policies WHERE workspace_id = $1 AND ($2::uuid IS NULL OR id > $2) \
         ORDER BY id LIMIT $3",
        ws,
        after,
        i64::from(size) + 1,
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(internal)?;
    tx.rollback().await.map_err(internal)?;
    let size = usize::try_from(size).map_err(internal)?;
    let more = rows.len() > size;
    let items = rows
        .into_iter()
        .take(size)
        .map(Row::wire)
        .collect::<Result<Vec<_>, _>>()?;
    let next = items
        .last()
        .filter(|_| more)
        .map(|last| page::encode(vec![Value::from(last.id.clone())], &filters, now));
    let page = match next {
        Some(token) => Page::with_next(items, token),
        None => Page::last(items),
    };
    Ok(ApiJson(page).into_response())
}

/// `GET /api/v1/w/{ws}/compute-policies/{policy}`.
pub(super) async fn get(
    State(api): State<ComputeApi>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<(String, String)>, PathRejection>,
) -> Result<Response, HttpError> {
    let caller = caller(caught)?;
    let Path((ws, id)) = path.map_err(|r| invalid(r.body_text()))?;
    let ws = workspace(&ws)?;
    let id = policy_id(&id)?;
    let mut tx = api
        .store
        .workspace(caller.org_id, ws)
        .await
        .map_err(internal)?;
    let found = row(&mut tx, ws, id, false).await?;
    tx.rollback().await.map_err(internal)?;
    Ok((tag(found.version)?, ApiJson(found.wire()?)).into_response())
}

/// `POST /api/v1/w/{ws}/compute-policies`.
pub(super) async fn create(
    State(api): State<ComputeApi>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<String>, PathRejection>,
    recorder: Recorder,
    IdempotentRequest(reservation): IdempotentRequest,
    body: Bytes,
) -> Result<Response, HttpError> {
    let caller = caller(caught)?;
    let Path(ws) = path.map_err(|r| invalid(r.body_text()))?;
    let ws = workspace(&ws)?;
    let body: ComputePolicyCreate = object_body(&body, "a compute policy")?;
    let subject = subject_id(&body.subject)?;
    let values = checked(&api, &body)?;
    // The request's own task, so a dropped request cannot split the insert from its commit.
    tokio::spawn(async move {
        let tx = api
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(internal)?;
        let mut attempt = Attempt::begin(tx).await?;
        let made = create_in(
            attempt.tx(),
            (caller.org_id, ws, subject),
            &values,
            (&recorder, reservation.as_ref()),
        )
        .await;
        let answer = attempt
            .end(&recorder, &super::POLICY_CREATE, &attempted(None), made)
            .await?;
        Ok::<_, HttpError>(answer.into_response())
    })
    .await
    .map_err(|e| internal(during("the policy create's handler: ", &e)))?
}

async fn create_in(
    tx: &mut TenantTx,
    (org, ws, subject): (Uuid, Uuid, Uuid),
    values: &Values,
    (recorder, reservation): (&Recorder, Option<&idempotency::Reservation>),
) -> Result<StoredAnswer, HttpError> {
    let kind = sqlx::query_scalar!(
        "SELECT kind FROM principals WHERE org_id = $1 AND id = $2",
        org,
        subject,
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(internal)?
    .ok_or_else(|| bad_field("subject", "There is no such team or principal."))?;
    let found = sqlx::query_as!(
        Row,
        "INSERT INTO compute_policies (org_id, workspace_id, id, subject_id, subject_kind, sizes_allowed, max_size, \
                                       idle_min, idle_max, never_allowed, max_computes, profiles_allowed) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12) \
         ON CONFLICT (org_id, workspace_id, subject_id) DO NOTHING \
         RETURNING id, subject_id, subject_kind, sizes_allowed, max_size, idle_min, idle_max, never_allowed, \
                   max_computes, profiles_allowed, version",
        org,
        ws,
        Uuid::now_v7(),
        subject,
        kind,
        values.sizes_allowed.as_deref(),
        values.max_size,
        values.idle_min,
        values.idle_max,
        values.never_allowed,
        values.max_computes,
        values.profiles_allowed.as_deref(),
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(internal)?
    .ok_or_else(|| {
        HttpError(ApiError::new(
            ErrorCode::Conflict,
            "This team or principal has a compute policy in this workspace already.",
        ))
    })?;
    let id = found.id;
    record(
        recorder,
        tx,
        &super::POLICY_CREATE,
        id,
        &changes(None, Some(values)),
    )
    .await?;
    let etag = tag(found.version)?;
    let body = serde_json::to_value(found.wire()?).map_err(internal)?;
    let location = format!(
        "/api/v1/w/{}/compute-policies/{}",
        krishiv_platform_types::WorkspaceId::from_uuid(ws),
        ComputePolicyId::from_uuid(id)
    );
    let mut answer = StoredAnswer::new(StatusCode::CREATED, body).location(location);
    answer.etag = Some(format!("\"{}\"", etag.0));
    idempotency::store_answer(tx, reservation, &answer)
        .await
        .map_err(HttpError)?;
    Ok(answer)
}

/// `PATCH /api/v1/w/{ws}/compute-policies/{policy}`.
pub(super) async fn patch(
    State(api): State<ComputeApi>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<(String, String)>, PathRejection>,
    recorder: Recorder,
    if_match: IfMatch,
    body: Bytes,
) -> Result<Response, HttpError> {
    let caller = caller(caught)?;
    let Path((ws, id)) = path.map_err(|r| invalid(r.body_text()))?;
    let ws = workspace(&ws)?;
    let id = policy_id(&id)?;
    let patch: ComputePolicyPatch = object_body(&body, "a change of a compute policy")?;
    tokio::spawn(async move {
        let tx = api
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(internal)?;
        let name = ComputePolicyId::from_uuid(id).to_string();
        let mut attempt = Attempt::begin(tx).await?;
        let made = patch_in(attempt.tx(), &api, (ws, id), patch, (&recorder, &if_match)).await;
        let found = attempt
            .end(
                &recorder,
                &super::POLICY_PATCH,
                &attempted(Some(&name)),
                made,
            )
            .await?;
        Ok::<_, HttpError>((tag(found.version)?, ApiJson(found)).into_response())
    })
    .await
    .map_err(|e| internal(during("the policy change's handler: ", &e)))?
}

async fn patch_in(
    tx: &mut TenantTx,
    api: &ComputeApi,
    (ws, id): (Uuid, Uuid),
    patch: ComputePolicyPatch,
    (recorder, if_match): (&Recorder, &IfMatch),
) -> Result<ComputePolicy, HttpError> {
    let current = row(tx, ws, id, true).await?;
    if_match.check(u64::try_from(current.version).map_err(internal)?)?;
    let before = current.values();
    let old = current.wire()?;
    let after = checked(
        api,
        &ComputePolicyCreate {
            subject: old.subject.clone(),
            sizes_allowed: patch.sizes_allowed.unwrap_or(old.sizes_allowed.clone()),
            max_size: patch.max_size.unwrap_or(old.max_size.clone()),
            idle_min: patch.idle_min.unwrap_or(old.idle_min),
            idle_max: patch.idle_max.unwrap_or(old.idle_max),
            never_allowed: patch.never_allowed.unwrap_or(old.never_allowed),
            max_computes: patch.max_computes.unwrap_or(old.max_computes),
            profiles_allowed: patch
                .profiles_allowed
                .unwrap_or(old.profiles_allowed.clone()),
        },
    )?;
    if after == before {
        return Ok(old);
    }
    let found = sqlx::query_as!(
        Row,
        "UPDATE compute_policies SET sizes_allowed = $3, max_size = $4, idle_min = $5, idle_max = $6, \
                never_allowed = $7, max_computes = $8, profiles_allowed = $9, version = version + 1, \
                updated_at = now() \
         WHERE workspace_id = $1 AND id = $2 \
         RETURNING id, subject_id, subject_kind, sizes_allowed, max_size, idle_min, idle_max, never_allowed, \
                   max_computes, profiles_allowed, version",
        ws,
        id,
        after.sizes_allowed.as_deref(),
        after.max_size,
        after.idle_min,
        after.idle_max,
        after.never_allowed,
        after.max_computes,
        after.profiles_allowed.as_deref(),
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(internal)?;
    record(
        recorder,
        tx,
        &super::POLICY_PATCH,
        id,
        &changes(Some(&before), Some(&after)),
    )
    .await?;
    found.wire()
}

/// `DELETE /api/v1/w/{ws}/compute-policies/{policy}`.
pub(super) async fn delete(
    State(api): State<ComputeApi>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<(String, String)>, PathRejection>,
    recorder: Recorder,
    if_match: IfMatch,
) -> Result<StatusCode, HttpError> {
    let caller = caller(caught)?;
    let Path((ws, id)) = path.map_err(|r| invalid(r.body_text()))?;
    let ws = workspace(&ws)?;
    let id = policy_id(&id)?;
    tokio::spawn(async move {
        let tx = api
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(internal)?;
        let name = ComputePolicyId::from_uuid(id).to_string();
        let mut attempt = Attempt::begin(tx).await?;
        let made = delete_in(attempt.tx(), (ws, id), (&recorder, &if_match)).await;
        attempt
            .end(
                &recorder,
                &super::POLICY_DELETE,
                &attempted(Some(&name)),
                made,
            )
            .await
    })
    .await
    .map_err(|e| internal(during("the policy delete's handler: ", &e)))??;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_in(
    tx: &mut TenantTx,
    (ws, id): (Uuid, Uuid),
    (recorder, if_match): (&Recorder, &IfMatch),
) -> Result<(), HttpError> {
    let current = row(tx, ws, id, true).await?;
    if_match.check(u64::try_from(current.version).map_err(internal)?)?;
    sqlx::query!(
        "DELETE FROM compute_policies WHERE workspace_id = $1 AND id = $2",
        ws,
        id,
    )
    .execute(&mut **tx)
    .await
    .map_err(internal)?;
    let changed = changes(Some(&current.values()), None);
    record(recorder, tx, &super::POLICY_DELETE, id, &changed).await
}
