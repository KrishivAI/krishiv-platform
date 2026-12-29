// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The tokens a `registered` compute reports its own queries with.
//!
//! All three routes need `MANAGE` on the compute, by any credential that holds it. A compute the platform runs has no
//! such token (`409`): its records are read from its members, and a second path would count them twice.
//!
//! The create's answer holds the token's text, once; the store keeps its hash, and no replay of the call is stored. At
//! most [`MAX_LIVE`] tokens of a compute are live at a time, so a new one can be put in place before the old one is
//! revoked. A revoke counts from its commit: a report that is being written then is finished first. The audit records
//! name the token's id and never its text.

use axum::Extension;
use axum::body::Bytes;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use jiff::Timestamp;
use krishiv_platform_api::audited::{Attempt, Recorder};
use krishiv_platform_api::{ApiJson, Caller, HttpError};
use krishiv_platform_store::{TenantTx, report_token};
use krishiv_platform_types::{
    ApiError, ComputeId, ErrorCode, PlatformId as _, ReportTokenId, Secret, WorkspaceId,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::audit::{attempted, record};
use super::create::bad_field;
use super::edit::{lock, managed};
use super::read::{no_store, workspace};
use super::{ComputeApi, caller, during, internal, invalid, object_body};
use crate::claims::ComputeKey;

/// How many tokens of a compute may be live at a time.
const MAX_LIVE: i64 = 3;
/// How many tokens a list answers: the live ones first, then the newest. Only expired ones that nobody revoked can
/// pass it.
const MAX_LISTED: i64 = 100;

/// The body of a create.
#[derive(Debug, Clone, Default, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateReportToken {
    /// When the token stops working, an RFC 3339 time with an offset. It works until it is revoked without one.
    #[serde(default)]
    pub expires_at: Option<String>,
}

/// A token a compute reports with, without its text.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ReportToken {
    /// The token's id.
    pub id: String,
    /// When it was made (RFC 3339).
    pub created_at: String,
    /// When it stops working; `null` for one that works until it is revoked.
    pub expires_at: Option<String>,
    /// The last report made with it, to the minute; `null` before the first.
    pub last_used_at: Option<String>,
}

/// What a compute reported so far.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ReportsSeen {
    /// The path of the server the engine posts its events to.
    pub path: String,
    /// The last report that was taken (RFC 3339); `null` before the first.
    pub last_report_at: Option<String>,
    /// The records taken in this UTC day.
    pub taken_today: i64,
    /// The records of this UTC day that were not taken: a line that cannot be read, or one the platform keeps for its
    /// own computes.
    pub not_taken_today: i64,
    /// How often a report started after the end of the one before it, so events between them were lost.
    pub gaps: i64,
    /// The bytes lost in those gaps, as far as known.
    pub lost_bytes: i64,
}

/// The tokens of a compute that were not revoked, the live ones first, and what it reported.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ReportTokens {
    /// The tokens; an expired one stays here until it is revoked.
    pub items: Vec<ReportToken>,
    /// What the compute reported so far.
    pub reports: ReportsSeen,
}

/// A token just made: its text is in this answer once, and never again.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct CreatedReportToken {
    /// The token.
    pub token: ReportToken,
    /// The text the engine sends, shown once.
    pub secret: Secret,
}

struct Row {
    id: Uuid,
    created_us: i64,
    expires_us: Option<i64>,
    last_used_us: Option<i64>,
}

impl Row {
    fn shown(&self) -> Result<ReportToken, HttpError> {
        Ok(ReportToken {
            id: ReportTokenId::from_uuid(self.id).to_string(),
            created_at: time(self.created_us)?,
            expires_at: self.expires_us.map(time).transpose()?,
            last_used_at: self.last_used_us.map(time).transpose()?,
        })
    }
}

fn time(us: i64) -> Result<String, HttpError> {
    Timestamp::from_microsecond(us)
        .map(|t| t.to_string())
        .map_err(internal)
}

/// What the compute reported. Its counts of an earlier day are zero today.
async fn seen(tx: &mut TenantTx, key: &ComputeKey) -> Result<ReportsSeen, HttpError> {
    let state = sqlx::query!(
        "SELECT (extract(epoch FROM last_report_at) * 1000000)::bigint AS last_us, \
                CASE WHEN day = (now() AT TIME ZONE 'UTC')::date THEN rows_today ELSE 0 END AS \"taken!\", \
                CASE WHEN day = (now() AT TIME ZONE 'UTC')::date THEN not_taken ELSE 0 END AS \"not_taken!\" \
         FROM compute_report_state WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(internal)?;
    let lost = sqlx::query!(
        "SELECT coalesce(sum(gaps), 0)::bigint AS \"gaps!\", coalesce(sum(lost_bytes), 0)::bigint AS \"bytes!\" \
         FROM compute_report_positions WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(internal)?;
    Ok(ReportsSeen {
        path: format!(
            "/api/v1/w/{}/computes/{}/events:report",
            WorkspaceId::from_uuid(key.workspace_id),
            ComputeId::from_uuid(key.compute_id)
        ),
        last_report_at: state
            .as_ref()
            .and_then(|s| s.last_us)
            .map(time)
            .transpose()?,
        taken_today: state.as_ref().map_or(0, |s| s.taken),
        not_taken_today: state.as_ref().map_or(0, |s| s.not_taken),
        gaps: lost.gaps,
        lost_bytes: lost.bytes,
    })
}

/// `409` for a compute the platform runs.
fn registered_only(backend: &str) -> Result<(), HttpError> {
    if backend == "registered" {
        return Ok(());
    }
    Err(HttpError(ApiError::new(
        ErrorCode::Conflict,
        "Only a registered compute reports its own queries: the platform reads this one's records itself.",
    )))
}

/// The end a create asks for, in microseconds: a time after now.
fn end_of(body: &CreateReportToken, now: Timestamp) -> Result<Option<i64>, HttpError> {
    let Some(text) = body.expires_at.as_deref() else {
        return Ok(None);
    };
    let at: Timestamp = text.parse().map_err(|_| {
        bad_field(
            "expires_at",
            "`expires_at` is not an RFC 3339 time with an offset, such as 2027-01-31T00:00:00Z.",
        )
    })?;
    if at <= now {
        return Err(bad_field("expires_at", "`expires_at` is in the past."));
    }
    Ok(Some(at.as_microsecond()))
}

/// The compute the path names, for a caller who manages it.
async fn compute_of(
    api: &ComputeApi,
    caller: &Caller,
    ws: &str,
    name: &str,
) -> Result<ComputeKey, HttpError> {
    let workspace_id = workspace(ws)?;
    let compute_id = managed(api, caller, workspace_id, name).await?;
    Ok(ComputeKey {
        org_id: caller.org_id,
        workspace_id,
        compute_id,
    })
}

/// `GET /api/v1/w/{ws}/computes/{compute}/report-tokens`.
pub(super) async fn list(
    State(api): State<ComputeApi>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<(String, String)>, PathRejection>,
) -> Result<Response, HttpError> {
    let caller = caller(caught)?;
    let Path((ws, name)) = path.map_err(|r| invalid(r.body_text()))?;
    let key = compute_of(&api, &caller, &ws, &name).await?;
    let mut tx = api
        .store
        .workspace(key.org_id, key.workspace_id)
        .await
        .map_err(internal)?;
    let backend = sqlx::query_scalar!(
        "SELECT backend FROM computes WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND deleted_at IS NULL",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .fetch_optional(&mut *tx)
    .await
    .map_err(internal)?
    .ok_or_else(|| HttpError(ApiError::not_found()))?;
    registered_only(&backend)?;
    let rows = sqlx::query_as!(
        Row,
        "SELECT id, (extract(epoch FROM created_at) * 1000000)::bigint AS \"created_us!\", \
                (extract(epoch FROM expires_at) * 1000000)::bigint AS expires_us, \
                (extract(epoch FROM date_trunc('minute', last_used_at)) * 1000000)::bigint AS last_used_us \
         FROM compute_report_tokens \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND revoked_at IS NULL \
         ORDER BY (expires_at IS NULL OR expires_at > now()) DESC, created_at DESC, id DESC LIMIT $4",
        key.org_id,
        key.workspace_id,
        key.compute_id,
        MAX_LISTED,
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(internal)?;
    let items = rows.iter().map(Row::shown).collect::<Result<_, _>>()?;
    let reports = seen(&mut tx, &key).await?;
    Ok(no_store(
        ApiJson(ReportTokens { items, reports }).into_response(),
    ))
}

/// `POST /api/v1/w/{ws}/computes/{compute}/report-tokens`.
pub(super) async fn create(
    State(api): State<ComputeApi>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<(String, String)>, PathRejection>,
    recorder: Recorder,
    body: Bytes,
) -> Result<Response, HttpError> {
    let caller = caller(caught)?;
    let Path((ws, name)) = path.map_err(|r| invalid(r.body_text()))?;
    let body: CreateReportToken = object_body(&body, "a report token")?;
    let end = end_of(&body, Timestamp::now())?;
    let key = compute_of(&api, &caller, &ws, &name).await?;
    let made =
        tokio::spawn(
            async move { write_create(&api, &recorder, &key, caller.principal_id, end).await },
        )
        .await
        .map_err(|e| internal(during("the report token create's handler: ", &e)))??;
    Ok(no_store(
        (StatusCode::CREATED, ApiJson(made)).into_response(),
    ))
}

async fn write_create(
    api: &ComputeApi,
    recorder: &Recorder,
    key: &ComputeKey,
    principal_id: Uuid,
    end: Option<i64>,
) -> Result<CreatedReportToken, HttpError> {
    let tx = api
        .store
        .workspace(key.org_id, key.workspace_id)
        .await
        .map_err(internal)?;
    let id = ComputeId::from_uuid(key.compute_id).to_string();
    let mut attempt = Attempt::begin(tx).await?;
    let made = write_create_in(attempt.tx(), recorder, key, principal_id, end).await;
    attempt
        .end(
            recorder,
            &super::REPORT_TOKEN_CREATE,
            &attempted(Some(&id), None),
            made,
        )
        .await
}

/// The create, in its transaction. The compute's lock makes two creates at once count each other.
async fn write_create_in(
    tx: &mut TenantTx,
    recorder: &Recorder,
    key: &ComputeKey,
    principal_id: Uuid,
    end: Option<i64>,
) -> Result<CreatedReportToken, HttpError> {
    registered_only(&lock(tx, key).await?.backend)?;
    let live = sqlx::query_scalar!(
        "SELECT count(*) AS \"live!\" FROM compute_report_tokens \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND revoked_at IS NULL \
           AND (expires_at IS NULL OR expires_at > clock_timestamp())",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(internal)?;
    if live >= MAX_LIVE {
        return Err(HttpError(ApiError::new(
            ErrorCode::Conflict,
            format!(
                "This compute has {MAX_LIVE} live report tokens, the most it can have: revoke one first."
            ),
        )));
    }
    let (secret, hash) = report_token::fresh(key.org_id).map_err(internal)?;
    let row = sqlx::query_as!(
        Row,
        "INSERT INTO compute_report_tokens \
             (org_id, workspace_id, compute_id, id, token_hash, created_by, expires_at) \
         VALUES ($1, $2, $3, $4, $5, $6, to_timestamp($7::bigint / 1000000.0)) \
         RETURNING id, (extract(epoch FROM created_at) * 1000000)::bigint AS \"created_us!\", \
                   (extract(epoch FROM expires_at) * 1000000)::bigint AS expires_us, NULL::bigint AS last_used_us",
        key.org_id,
        key.workspace_id,
        key.compute_id,
        Uuid::now_v7(),
        hash.as_slice(),
        principal_id,
        end,
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(internal)?;
    let token = row.shown()?;
    record(
        recorder,
        tx,
        &super::REPORT_TOKEN_CREATE,
        key,
        &[],
        &[("token", &token.id)],
    )
    .await?;
    Ok(CreatedReportToken { token, secret })
}

/// `DELETE /api/v1/w/{ws}/computes/{compute}/report-tokens/{token}`.
pub(super) async fn revoke(
    State(api): State<ComputeApi>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<(String, String, String)>, PathRejection>,
    recorder: Recorder,
) -> Result<StatusCode, HttpError> {
    let caller = caller(caught)?;
    let Path((ws, name, token)) = path.map_err(|r| invalid(r.body_text()))?;
    let key = compute_of(&api, &caller, &ws, &name).await?;
    // Text that is no token's id names no token.
    let token = token
        .parse::<ReportTokenId>()
        .map_err(|_| HttpError(ApiError::not_found()))?;
    tokio::spawn(async move { write_revoke(&api, &recorder, &key, token).await })
        .await
        .map_err(|e| internal(during("the report token revoke's handler: ", &e)))??;
    Ok(StatusCode::NO_CONTENT)
}

async fn write_revoke(
    api: &ComputeApi,
    recorder: &Recorder,
    key: &ComputeKey,
    token: ReportTokenId,
) -> Result<(), HttpError> {
    let tx = api
        .store
        .workspace(key.org_id, key.workspace_id)
        .await
        .map_err(internal)?;
    let id = ComputeId::from_uuid(key.compute_id).to_string();
    let mut attempt = Attempt::begin(tx).await?;
    let made = write_revoke_in(attempt.tx(), recorder, key, token).await;
    attempt
        .end(
            recorder,
            &super::REPORT_TOKEN_REVOKE,
            &attempted(Some(&id), None),
            made,
        )
        .await
}

/// The revoke, in its transaction: the compute's lock, then the token's row, in a delivery's order.
async fn write_revoke_in(
    tx: &mut TenantTx,
    recorder: &Recorder,
    key: &ComputeKey,
    token: ReportTokenId,
) -> Result<(), HttpError> {
    registered_only(&lock(tx, key).await?.backend)?;
    let revoked = sqlx::query!(
        "UPDATE compute_report_tokens SET revoked_at = clock_timestamp() \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND id = $4 AND revoked_at IS NULL",
        key.org_id,
        key.workspace_id,
        key.compute_id,
        token.as_uuid(),
    )
    .execute(&mut **tx)
    .await
    .map_err(internal)?;
    if revoked.rows_affected() == 0 {
        return Err(HttpError(ApiError::not_found()));
    }
    record(
        recorder,
        tx,
        &super::REPORT_TOKEN_REVOKE,
        key,
        &[],
        &[("token", &token.to_string())],
    )
    .await
}

#[cfg(test)]
mod tests {
    use jiff::{SignedDuration, Timestamp};

    use super::{CreateReportToken, end_of, registered_only};

    #[test]
    fn an_end_is_a_later_time_with_an_offset() {
        let now = Timestamp::UNIX_EPOCH + SignedDuration::from_hours(24);
        let end = |text: Option<&str>| {
            end_of(
                &CreateReportToken {
                    expires_at: text.map(str::to_owned),
                },
                now,
            )
            .map_err(|_| ())
        };
        assert_eq!(end(None), Ok(None));
        assert_eq!(
            end(Some("1970-01-02T01:00:00+00:30")),
            Ok(Some((24 * 3600 + 1800) * 1_000_000))
        );
        for refused in [
            "1970-01-02T00:00:00Z",
            "1970-01-01T00:00:00Z",
            "1970-01-03T00:00:00",
            "1970-01-03",
            "epoch",
            "",
        ] {
            assert_eq!(end(Some(refused)), Err(()), "{refused}");
        }
    }

    #[test]
    fn only_a_registered_compute_has_report_tokens() {
        assert!(registered_only("registered").is_ok());
        for backend in ["process", "docker", "kubernetes"] {
            assert!(registered_only(backend).is_err(), "{backend}");
        }
    }
}
