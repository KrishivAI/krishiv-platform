// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Compute policies at the doors: a create and a change of profile, idle stop or size ask [`crate::policy`] whether the
//! owner's policies allow the compute, and say why not. The decisions are `policy`'s; this reads the rows.

use std::collections::HashMap;

use axum::Extension;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::{ApiJson, Caller, HttpError};
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{ApiError, ComputeId, ErrorCode, PlatformId as _};
use serde::Serialize;
use sqlx::Row as _;
use utoipa::ToSchema;
use uuid::Uuid;

use super::create::refused_field;
use super::read::workspace;
use super::{ComputeApi, ComputePrincipal, caller, internal, invalid};
use crate::policy::{self, Facts, Idle, Policy, Subject, Violation};
use crate::settings::{IdleRule, Profile};

/// `KRISHIV_COMPUTE_POLICY_VIOLATION`: the owner's compute policy does not allow this.
pub(super) const KRISHIV_COMPUTE_POLICY_VIOLATION: &str = "KRISHIV_COMPUTE_POLICY_VIOLATION";

/// The idle stop a compute of `profile` with this column has, as a policy sees it.
#[must_use]
pub(super) fn idle_of(profile: Profile, column: Option<i32>) -> Idle {
    match (profile.shipped_idle(), column) {
        (Some(IdleRule::After(_)), Some(s)) => Idle::After(u32::try_from(s).unwrap_or(u32::MAX)),
        (Some(IdleRule::After(_)), None) => Idle::Never,
        _ => Idle::NotApplicable,
    }
}

/// The workspace's policies (the transaction's tenancy limits the rows to it).
pub(super) async fn load(tx: &mut TenantTx, workspace_id: Uuid) -> Result<Vec<Policy>, HttpError> {
    let rows = sqlx::query(
        "SELECT subject_id, subject_kind, sizes_allowed, max_size, idle_min, idle_max, never_allowed, \
                max_computes, profiles_allowed \
         FROM compute_policies WHERE workspace_id = $1 ORDER BY id",
    )
    .bind(workspace_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(internal)?;
    rows.iter()
        .map(|r| {
            let id: Uuid = r.try_get("subject_id").map_err(internal)?;
            let kind: String = r.try_get("subject_kind").map_err(internal)?;
            let subject = if kind == "team" {
                Subject::Team(id)
            } else {
                Subject::Person(id)
            };
            let unsigned = |name: &str| -> Result<Option<u32>, HttpError> {
                let v: Option<i32> = r.try_get(name).map_err(internal)?;
                v.map(u32::try_from).transpose().map_err(internal)
            };
            let words: Option<Vec<String>> = r.try_get("profiles_allowed").map_err(internal)?;
            let sizes: Option<Vec<String>> = r.try_get("sizes_allowed").map_err(internal)?;
            Ok(Policy {
                subject,
                sizes_allowed: sizes.map(|s| s.into_iter().collect()),
                max_size: r.try_get("max_size").map_err(internal)?,
                idle_min: unsigned("idle_min")?,
                idle_max: unsigned("idle_max")?,
                never_allowed: r.try_get("never_allowed").map_err(internal)?,
                max_computes: unsigned("max_computes")?,
                profiles_allowed: words.map(|w| {
                    w.iter()
                        .filter_map(|word| Profile::parse(word).ok())
                        .collect()
                }),
            })
        })
        .collect()
}

/// The teams `principal` belongs to.
pub(super) async fn teams_of(tx: &mut TenantTx, principal: Uuid) -> Result<Vec<Uuid>, HttpError> {
    sqlx::query_scalar::<_, Uuid>("SELECT team_id FROM team_members WHERE principal_id = $1")
        .bind(principal)
        .fetch_all(&mut **tx)
        .await
        .map_err(internal)
}

/// Whether `owner`'s policies allow a compute of `size`: what a job compute is held to.
pub(super) async fn size_allowed(
    tx: &mut TenantTx,
    api: &ComputeApi,
    workspace_id: Uuid,
    owner: Uuid,
    size: &str,
) -> Result<bool, HttpError> {
    let policies = load(tx, workspace_id).await?;
    if policies.is_empty() {
        return Ok(true);
    }
    let teams = teams_of(tx, owner).await?;
    let applicable = policy::applicable(&policies, owner, &teams);
    let sizes: Vec<&str> = api
        .rules
        .sizes
        .all()
        .iter()
        .map(|s| s.name.as_str())
        .collect();
    Ok(policy::allows_size(&applicable, size, &sizes))
}

/// The refusal for what `found` lists: `400` naming the first field.
fn refusal(found: &[Violation]) -> HttpError {
    let words: Vec<&str> = found.iter().map(|v| v.word()).collect();
    let field = match found.first() {
        Some(Violation::Size) => "size",
        Some(Violation::Profile) => "profile",
        _ => "idle_timeout",
    };
    refused_field(
        KRISHIV_COMPUTE_POLICY_VIOLATION,
        field,
        format!(
            "The compute policy of its owner does not allow this ({}).",
            words.join(", ")
        ),
    )
}

/// Refuses a compute that `owner`'s policies do not allow. `new` is a create: it is also held to `max_computes`.
pub(super) async fn check(
    tx: &mut TenantTx,
    api: &ComputeApi,
    workspace_id: Uuid,
    owner: Uuid,
    new: bool,
    compute: Facts<'_>,
) -> Result<(), HttpError> {
    let policies = load(tx, workspace_id).await?;
    if policies.is_empty() {
        return Ok(());
    }
    let teams = teams_of(tx, owner).await?;
    let applicable = policy::applicable(&policies, owner, &teams);
    if applicable.is_empty() {
        return Ok(());
    }
    let sizes: Vec<&str> = api
        .rules
        .sizes
        .all()
        .iter()
        .map(|s| s.name.as_str())
        .collect();
    let found = policy::violations(&applicable, compute, &sizes);
    if !found.is_empty() {
        return Err(refusal(&found));
    }
    if new && let Some(limit) = policy::max_computes(&applicable) {
        // One create of this owner at a time counts and inserts: under READ COMMITTED two could both count
        // `limit - 1`. The lock is held to the commit.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1::text || $2::text, 0))")
            .bind(workspace_id)
            .bind(owner)
            .execute(&mut **tx)
            .await
            .map_err(internal)?;
        let owned: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM computes \
             WHERE workspace_id = $1 AND owner_principal = $2 AND deleted_at IS NULL \
             AND job_run_id IS NULL",
        )
        .bind(workspace_id)
        .bind(owner)
        .fetch_one(&mut **tx)
        .await
        .map_err(internal)?;
        if owned >= i64::from(limit) {
            return Err(HttpError(
                ApiError::new(
                    ErrorCode::Conflict,
                    format!("The compute policy of its owner allows {limit} computes at once."),
                )
                .with_class(KRISHIV_COMPUTE_POLICY_VIOLATION, None),
            ));
        }
    }
    Ok(())
}

/// The same for a compute that exists and changes profile or idle stop (`profile`, `idle` column): its owner and size are read.
pub(super) async fn check_existing(
    tx: &mut TenantTx,
    api: &ComputeApi,
    key: &crate::claims::ComputeKey,
    (profile, idle): (Profile, Option<i32>),
) -> Result<(), HttpError> {
    let row = sqlx::query(
        "SELECT owner_principal, size FROM computes WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
    )
    .bind(key.org_id)
    .bind(key.workspace_id)
    .bind(key.compute_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(internal)?;
    let owner: Uuid = row.try_get("owner_principal").map_err(internal)?;
    let size: String = row.try_get("size").map_err(internal)?;
    let facts = Facts {
        size: &size,
        profile,
        idle: idle_of(profile, idle),
    };
    check(tx, api, key.workspace_id, owner, false, facts).await
}

/// The same for a compute that changes size: its owner, profile and idle stop are read, under the locks the ask and
/// the patch take (claim, then compute), so a change of profile cannot pass beside it. No check when `size` is the size it has, or for a compute that
/// is gone (the ask answers that).
pub(super) async fn check_resize(
    tx: &mut TenantTx,
    api: &ComputeApi,
    key: &crate::claims::ComputeKey,
    size: &str,
) -> Result<(), HttpError> {
    sqlx::query(
        "SELECT 1 FROM compute_claims WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 FOR UPDATE",
    )
    .bind(key.org_id)
    .bind(key.workspace_id)
    .bind(key.compute_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(internal)?;
    let row = sqlx::query(
        "SELECT owner_principal, size, profile, idle_timeout FROM computes \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(key.org_id)
    .bind(key.workspace_id)
    .bind(key.compute_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(internal)?;
    let Some(row) = row else {
        return Ok(());
    };
    let current: String = row.try_get("size").map_err(internal)?;
    if current == size {
        return Ok(());
    }
    let owner: Uuid = row.try_get("owner_principal").map_err(internal)?;
    let word: String = row.try_get("profile").map_err(internal)?;
    let profile = Profile::parse(&word).map_err(internal)?;
    let idle: Option<i32> = row.try_get("idle_timeout").map_err(internal)?;
    let facts = Facts {
        size,
        profile,
        idle: idle_of(profile, idle),
    };
    check(tx, api, key.workspace_id, owner, false, facts).await
}

/// A compute that breaks its owner's policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ComputeNonCompliance {
    /// The compute's id.
    pub compute_id: String,
    /// Its name.
    pub name: String,
    /// Its owner.
    pub owner_principal: ComputePrincipal,
    /// What it breaks: `size`, `profile`, `idle_too_short`, `idle_too_long` or `never_stops`.
    pub violations: Vec<String>,
}

/// The computes that break their owner's policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ComputeComplianceList {
    /// Oldest first.
    pub items: Vec<ComputeNonCompliance>,
}

/// `GET /api/v1/w/{ws}/compute-policies/compliance`: the workspace's live computes that do not meet their owner's
/// policies (a policy made after the compute, or a patch to the policy). Nothing is changed or stopped.
pub(super) async fn compliance(
    State(api): State<ComputeApi>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, HttpError> {
    let caller = caller(caught)?;
    let Path(ws) = path.map_err(|r| invalid(r.body_text()))?;
    let ws = workspace(&ws)?;
    let mut tx = api
        .store
        .workspace(caller.org_id, ws)
        .await
        .map_err(internal)?;
    let policies = load(&mut tx, ws).await?;
    let mut found_items = Vec::new();
    if !policies.is_empty() {
        let sizes: Vec<&str> = api
            .rules
            .sizes
            .all()
            .iter()
            .map(|s| s.name.as_str())
            .collect();
        let rows = sqlx::query(
            "SELECT id, name, size, profile, backend, idle_timeout, owner_principal FROM computes \
             WHERE workspace_id = $1 AND deleted_at IS NULL ORDER BY id",
        )
        .bind(ws)
        .fetch_all(&mut *tx)
        .await
        .map_err(internal)?;
        for r in &rows {
            let owner: Uuid = r.try_get("owner_principal").map_err(internal)?;
            let profile_word: String = r.try_get("profile").map_err(internal)?;
            let Ok(profile) = Profile::parse(&profile_word) else {
                continue;
            };
            let backend: String = r.try_get("backend").map_err(internal)?;
            let column: Option<i32> = r.try_get("idle_timeout").map_err(internal)?;
            let size: String = r.try_get("size").map_err(internal)?;
            let idle = if backend == "registered" {
                Idle::NotApplicable
            } else {
                idle_of(profile, column)
            };
            let teams = teams_of(&mut tx, owner).await?;
            let applicable = policy::applicable(&policies, owner, &teams);
            let found = policy::violations(
                &applicable,
                Facts {
                    size: &size,
                    profile,
                    idle,
                },
                &sizes,
            );
            if !found.is_empty() {
                let id: Uuid = r.try_get("id").map_err(internal)?;
                let name: String = r.try_get("name").map_err(internal)?;
                let words: Vec<String> = found.iter().map(|v| v.word().to_owned()).collect();
                found_items.push((id, name, owner, words));
            }
        }
    }
    drop(tx);
    let mut owners: HashMap<Uuid, ComputePrincipal> = HashMap::new();
    let mut items = Vec::with_capacity(found_items.len());
    for (id, name, owner, violations) in found_items {
        let owner_principal = match owners.get(&owner) {
            Some(p) => p.clone(),
            None => {
                let p = api
                    .access
                    .principal(caller.org_id, owner)
                    .await
                    .map_err(HttpError)?;
                owners.insert(owner, p.clone());
                p
            }
        };
        items.push(ComputeNonCompliance {
            compute_id: ComputeId::from_uuid(id).to_string(),
            name,
            owner_principal,
            violations,
        });
    }
    Ok(ApiJson(ComputeComplianceList { items }).into_response())
}
