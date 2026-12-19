// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The transaction of a plan: the target's rows, which the first plan makes; what the target manages, as it is now;
//! and the stored plan, within the limits of [`crate::room`].
//!
//! Locks are taken in the crate's order: the project's row, the name's, the target's, then `project_storage`'s.

use std::collections::{BTreeMap, BTreeSet};

use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::store_error;
use krishiv_platform_store::records::audit::{
    AuditRecord, Object, Outcome, Party, PrincipalKind, RecordTable, write_record,
};
use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_types::{ApiError, ErrorCode, PersonId, PlatformId, ServicePrincipalId};
use serde_json::Value;
use uuid::Uuid;

use crate::compare::{Current, Held};
use crate::plan::{
    Kinds, LIVE_PLANS, PERSON_ROWS, PLAN_HOURS, PROJECTS, TARGET_NAMES, TARGET_TAKEN, odd,
};
use crate::reads::Sees;
use crate::room::{Full, Hash, Limits, Want, make_room};
use crate::stored;

/// The action of the record of a target that a plan made.
pub const TARGET_CREATE: &str = "project_target.create";

/// The action of the record of a per-person target name that a plan made.
pub const NAME_CREATE: &str = "project_target_name.create";

/// The target a plan is for, as the transaction holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// The target's row.
    pub id: Uuid,
    /// Its current deployment.
    pub current: Option<Uuid>,
}

/// The current deployment, as an unchanged plan is compared with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Base {
    /// The deployment.
    pub id: Uuid,
    /// Its bundle.
    pub bundle: Hash,
    /// Its resolved set.
    pub resolved: Hash,
    /// Its identity.
    pub run_as: Option<Uuid>,
    /// Who deployed it.
    pub by: Uuid,
    /// Whether it ended `done`.
    pub done: bool,
}

/// Who makes the plan, for the records of the rows it makes.
#[derive(Debug, Clone, Copy)]
pub struct Maker<'a> {
    /// What they may.
    pub sees: Sees,
    /// The organization.
    pub org: Uuid,
    /// The workspace.
    pub workspace: Uuid,
    /// The project's name.
    pub project: &'a str,
    /// The target's name.
    pub target: &'a str,
    /// The request's, whose support id and token the records of a plan name.
    pub recorder: &'a Recorder,
}

/// Locks the project, the name and the caller's row of the target, and makes those that are not there.
///
/// # Errors
/// `404` to whoever may not plan to it; `409` for a target of the other sharing, or a shared one that another owns
/// (with [`TARGET_TAKEN`] for someone who may make targets); `403` for an agent on a per-person target and at a limit
/// of their number.
pub async fn target(
    tx: &mut TenantTx,
    at: Maker<'_>,
    per_person: bool,
) -> Result<Target, ApiError> {
    let caller = at.sees.caller;
    let project = match lock_project(tx, at.project).await? {
        Some(id) => id,
        None => {
            if !at.sees.maker {
                return Err(ApiError::not_found());
            }
            at_most(tx, "SELECT count(*) FROM projects", PROJECTS, "projects").await?;
            sqlx::query(
                "INSERT INTO projects (org_id, workspace_id, id, name, created_by) VALUES ($1, $2, $3, $4, $5) \
                 ON CONFLICT (org_id, workspace_id, name) DO NOTHING",
            )
            .bind(at.org)
            .bind(at.workspace)
            .bind(Uuid::now_v7())
            .bind(at.project)
            .bind(caller)
            .execute(&mut **tx)
            .await
            .map_err(refused)?;
            lock_project(tx, at.project)
                .await?
                .ok_or_else(|| store_error(odd("a project that went at once")))?
        }
    };
    let name: Option<(Uuid, bool)> = sqlx::query_as(
        "SELECT id, per_person FROM project_target_names WHERE project_id = $1 AND name = $2 FOR UPDATE",
    )
    .bind(project)
    .bind(at.target)
    .fetch_optional(&mut **tx)
    .await
    .map_err(refused)?;
    let (name, made) = match name {
        Some((id, shared_or_not)) if shared_or_not == per_person => (id, false),
        Some((_, other)) => return Err(other_sharing(at.sees, other)),
        None => {
            if !at.sees.maker {
                return Err(ApiError::not_found());
            }
            at_most(
                tx,
                "SELECT count(*) FROM project_target_names",
                TARGET_NAMES,
                "target names",
            )
            .await?;
            let id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO project_target_names (org_id, workspace_id, id, project_id, name, per_person, \
                 created_by) VALUES ($1, $2, $3, $4, $5, $6, $7)",
            )
            .bind(at.org)
            .bind(at.workspace)
            .bind(id)
            .bind(project)
            .bind(at.target)
            .bind(per_person)
            .bind(caller)
            .execute(&mut **tx)
            .await
            .map_err(refused)?;
            if per_person {
                record(tx, at, NAME_CREATE, "project_target_name", id).await?;
            }
            (id, true)
        }
    };
    let row: Option<(Uuid, Uuid, Option<Uuid>)> = sqlx::query_as(
        "SELECT id, owner_id, current_deployment_id FROM project_targets \
         WHERE target_name_id = $1 AND (NOT per_person OR person_id = $2) FOR UPDATE",
    )
    .bind(name)
    .bind(caller)
    .fetch_optional(&mut **tx)
    .await
    .map_err(refused)?;
    if let Some((id, owner, current)) = row {
        if per_person || owner == caller || at.sees.admin {
            return Ok(Target { id, current });
        }
        return Err(if at.sees.maker {
            ApiError::new(
                ErrorCode::Conflict,
                "Another person owns this target.",
            )
            .with_class(TARGET_TAKEN, None)
            .with_hint("Plan to a target of another name, or ask an admin of the workspace to give this one to you.")
        } else {
            ApiError::not_found()
        });
    }
    if !per_person && !made && !at.sees.maker {
        return Err(ApiError::not_found());
    }
    if per_person {
        let kind: String = sqlx::query_scalar("SELECT kind FROM principals WHERE id = $1")
            .bind(caller)
            .fetch_one(&mut **tx)
            .await
            .map_err(refused)?;
        if kind == "agent" {
            return Err(ApiError::new(
                ErrorCode::PermissionDenied,
                "An agent cannot have a row of a target for each person.",
            ));
        }
        at_most(
            tx,
            "SELECT count(*) FROM project_targets WHERE per_person",
            PERSON_ROWS,
            "rows of targets for each person",
        )
        .await?;
    }
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO project_targets (org_id, workspace_id, id, target_name_id, per_person, person_id, owner_id) \
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(at.org)
    .bind(at.workspace)
    .bind(id)
    .bind(name)
    .bind(per_person)
    .bind(per_person.then_some(caller))
    .bind(caller)
    .execute(&mut **tx)
    .await
    .map_err(refused)?;
    record(tx, at, TARGET_CREATE, "project_target", id).await?;
    Ok(Target { id, current: None })
}

async fn lock_project(tx: &mut TenantTx, name: &str) -> Result<Option<Uuid>, ApiError> {
    sqlx::query_scalar("SELECT id FROM projects WHERE name = $1 FOR UPDATE")
        .bind(name)
        .fetch_optional(&mut **tx)
        .await
        .map_err(refused)
}

/// The refusal of a plan whose sharing is not the target's: `other` says whether the target is per person.
fn other_sharing(sees: Sees, other: bool) -> ApiError {
    // A shared target's name is no secret to someone who may make targets, as a job's name is not; a per-person
    // name is known to every member.
    if !(other || sees.maker) {
        return ApiError::not_found();
    }
    let (message, hint) = if other {
        (
            "This target has a row for each person.",
            "Set `isolate: per-user` on the target in krishiv.yaml.",
        )
    } else {
        (
            "This target is shared.",
            "Remove `isolate: per-user` from the target in krishiv.yaml, or use a target of another name.",
        )
    };
    ApiError::new(ErrorCode::Conflict, message).with_hint(hint)
}

/// Refuses when the workspace has `limit` of what `count` counts.
async fn at_most(
    tx: &mut TenantTx,
    count: &'static str,
    limit: i64,
    what: &str,
) -> Result<(), ApiError> {
    let n: i64 = sqlx::query_scalar(count)
        .fetch_one(&mut **tx)
        .await
        .map_err(refused)?;
    if n < limit {
        return Ok(());
    }
    let facts = serde_json::Map::from_iter([
        (
            "quota".to_owned(),
            Value::from(format!("project_{}", what.replace(' ', "_"))),
        ),
        ("limit".to_owned(), Value::from(limit)),
    ]);
    Err(ApiError::new(
        ErrorCode::QuotaExceeded,
        format!("The workspace has {limit} {what}, as many as it may have."),
    )
    .with_facts(facts)
    .with_hint("Remove targets or projects that nobody needs, or ask an admin of the workspace."))
}

/// The record of a row that the plan made.
async fn record(
    tx: &mut TenantTx,
    at: Maker<'_>,
    action: &'static str,
    kind: &'static str,
    id: Uuid,
) -> Result<(), ApiError> {
    let principal_kind: String = sqlx::query_scalar("SELECT kind FROM principals WHERE id = $1")
        .bind(at.sees.caller)
        .fetch_one(&mut **tx)
        .await
        .map_err(refused)?;
    let (party, principal) = match principal_kind.as_str() {
        "person" => (
            PrincipalKind::Person,
            PersonId::from_uuid(at.sees.caller).to_string(),
        ),
        "agent" => (
            PrincipalKind::Agent,
            ServicePrincipalId::from_uuid(at.sees.caller).to_string(),
        ),
        _ => (
            PrincipalKind::Service,
            ServicePrincipalId::from_uuid(at.sees.caller).to_string(),
        ),
    };
    let object = id.to_string();
    let details = [("project", at.project), ("target", at.target)];
    let mut record = AuditRecord::new(
        Uuid::new_v4(),
        RecordTable::Workspace,
        action,
        Outcome::Allowed,
    );
    record.principal = Some(Party {
        id: &principal,
        name: None,
        kind: party,
    });
    record.object = Some(Object {
        kind,
        id: Some(&object),
        name: Some(at.target),
    });
    record.details = &details;
    at.recorder.fill(&mut record);
    write_record(tx, &record)
        .await
        .map(|_| ())
        .map_err(store_error)
}

#[derive(sqlx::FromRow)]
struct HeldRow {
    object_kind: String,
    object_id: Uuid,
    address: String,
    hold: String,
    applied: Value,
}

/// What `target` manages, each object read by its kind.
///
/// # Errors
/// `503` (`unavailable`) for a managed object of a kind this platform does not serve: its plan cannot be worked out,
/// and the plan is not at fault.
pub async fn held(tx: &mut TenantTx, kinds: &Kinds, target: Uuid) -> Result<Vec<Held>, ApiError> {
    let rows: Vec<HeldRow> = sqlx::query_as(
        "SELECT object_kind, object_id, address, hold, applied FROM managed_objects WHERE target_id = $1 \
         ORDER BY address",
    )
    .bind(target)
    .fetch_all(&mut **tx)
    .await
    .map_err(refused)?;
    let mut held = Vec::with_capacity(rows.len());
    for row in rows {
        let Some(kind) = kinds.get(row.object_kind.as_str()) else {
            return Err(ApiError::new(
                ErrorCode::Unavailable,
                format!(
                    "The target manages `{}`, and this platform cannot read objects of its kind now.",
                    row.address
                ),
            ));
        };
        let applied = match row.applied {
            Value::Object(map) => map.into_iter().collect(),
            _ => return Err(store_error(odd("applied fields that are not an object"))),
        };
        let now = kind.read(tx, row.object_id).await?.map(|object| Current {
            version: object.version,
            fields: object.fields,
        });
        held.push(Held {
            address: row.address,
            kind: row.object_kind,
            id: row.object_id,
            declared: row.hold == "declared",
            applied,
            now,
        });
    }
    Ok(held)
}

/// The declared addresses whose name an object holds that the target does not manage under that address.
///
/// # Errors
/// What a kind answers.
pub async fn occupied(
    tx: &mut TenantTx,
    kinds: &Kinds,
    declared: &[crate::compare::Declared],
    held: &[Held],
) -> Result<BTreeSet<String>, ApiError> {
    let ours: BTreeMap<&str, Uuid> = held.iter().map(|h| (h.address.as_str(), h.id)).collect();
    let mut occupied = BTreeSet::new();
    for d in declared {
        let Some(kind) = kinds.get(d.kind.as_str()) else {
            continue;
        };
        let name = d.address.split_once('/').map_or("", |(_, name)| name);
        if let Some(id) = kind.named(tx, name).await?
            && ours.get(d.address.as_str()) != Some(&id)
        {
            occupied.insert(d.address.clone());
        }
    }
    Ok(occupied)
}

/// The current deployment of the target.
///
/// # Errors
/// The store refused.
pub async fn base(tx: &mut TenantTx, current: Option<Uuid>) -> Result<Option<Base>, ApiError> {
    let Some(current) = current else {
        return Ok(None);
    };
    let row: (Vec<u8>, Vec<u8>, Option<Uuid>, Uuid, String) = sqlx::query_as(
        "SELECT bundle_hash, resolved_hash, run_as, deployed_by, outcome FROM project_deployments WHERE id = $1",
    )
    .bind(current)
    .fetch_one(&mut **tx)
    .await
    .map_err(refused)?;
    let hash = |bytes: Vec<u8>| -> Result<Hash, ApiError> {
        bytes
            .try_into()
            .map_err(|_| store_error(odd("a hash that is not 32 bytes")))
    };
    Ok(Some(Base {
        id: current,
        bundle: hash(row.0)?,
        resolved: hash(row.1)?,
        run_as: row.2,
        by: row.3,
        done: row.4 == "done",
    }))
}

/// Whether the caller still has the upload of `bundle` to `project`. A plan names only its maker's own.
///
/// # Errors
/// The store refused.
pub async fn uploaded(
    tx: &mut TenantTx,
    project: &str,
    caller: Uuid,
    bundle: &Hash,
) -> Result<bool, ApiError> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM project_bundles WHERE project_name = $1 AND uploaded_by = $2 AND hash = $3)",
    )
    .bind(project)
    .bind(caller)
    .bind(bundle.as_slice())
    .fetch_one(&mut **tx)
    .await
    .map_err(refused)
}

/// A plan to store.
#[derive(Debug, Clone)]
pub struct NewPlan<'a> {
    /// Its id.
    pub id: Uuid,
    /// The target.
    pub target: &'a Target,
    /// Who makes it.
    pub maker: Uuid,
    /// The bundle it names.
    pub bundle: Hash,
    /// The resolved set, as stored.
    pub resolved: &'a [u8],
    /// The identity.
    pub run_as: Option<Uuid>,
    /// [`crate::plan::stored_changes`].
    pub changes: Value,
    /// The drift.
    pub drift: Value,
}

/// Why a plan was not stored.
#[derive(Debug, thiserror::Error)]
pub enum NotStored {
    /// No room is left that may be taken.
    #[error("no room is left at the limit of the {0:?}")]
    Full(Full),
    /// The answer.
    #[error(transparent)]
    Refused(#[from] ApiError),
}

/// Stores `plan` and its resolved set: the oldest live plan of the target goes at [`LIVE_PLANS`], and room is made
/// at the limits. Answers when it expires, as RFC 3339.
///
/// # Errors
/// [`NotStored`].
pub async fn store(
    tx: &mut TenantTx,
    (org, workspace): (Uuid, Uuid),
    plan: NewPlan<'_>,
    limits: Limits,
) -> Result<String, NotStored> {
    // The target's row is locked, so no other plan of it is made meanwhile.
    sqlx::query(
        "DELETE FROM project_plans WHERE id IN (SELECT id FROM project_plans WHERE target_id = $1 \
         ORDER BY made_at DESC, id DESC OFFSET $2)",
    )
    .bind(plan.target.id)
    .bind(LIVE_PLANS - 1)
    .execute(&mut **tx)
    .await
    .map_err(refused)?;
    stored::lock(tx, org, workspace)
        .await
        .map_err(store_error)?;
    let mut storage = stored::read(tx).await.map_err(store_error)?;
    let resolved = crate::bundles::hash(plan.resolved);
    let size = u64::try_from(plan.resolved.len()).unwrap_or(u64::MAX);
    let want = Want {
        principal: plan.maker,
        charge: size,
        own_limit: true,
        store: BTreeMap::from([(resolved, size)]),
        names: BTreeSet::from([plan.bundle]),
        instead_of: None,
    };
    let removed = make_room(&mut storage, &want, limits).map_err(NotStored::Full)?;
    stored::write(tx, &removed).await.map_err(store_error)?;
    // piece 3: each deployment that lost its files needs an audit record in this transaction. No route makes a
    // deployment yet; the deploy route (piece 3) replaces this check, a no-op in a release build, with the records.
    debug_assert!(
        removed.lost.is_empty(),
        "a plan took a deployment's files and wrote no record"
    );
    sqlx::query(
        "INSERT INTO project_blobs (org_id, workspace_id, hash, bytes, size) VALUES ($1, $2, $3, $4, $5) \
         ON CONFLICT (org_id, workspace_id, hash) DO NOTHING",
    )
    .bind(org)
    .bind(workspace)
    .bind(resolved.as_slice())
    .bind(plan.resolved)
    .bind(i64::try_from(size).unwrap_or(i64::MAX))
    .execute(&mut **tx)
    .await
    .map_err(refused)?;
    let expires: String = sqlx::query_scalar(
        "INSERT INTO project_plans (org_id, workspace_id, id, target_id, base_deployment_id, bundle_hash, \
         resolved_hash, run_as, changes, drift, made_by, made_at, expires_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, clock_timestamp(), \
                 clock_timestamp() + make_interval(hours => $12)) \
         RETURNING to_char(expires_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')",
    )
    .bind(org)
    .bind(workspace)
    .bind(plan.id)
    .bind(plan.target.id)
    .bind(plan.target.current)
    .bind(plan.bundle.as_slice())
    .bind(resolved.as_slice())
    .bind(plan.run_as)
    .bind(&plan.changes)
    .bind(&plan.drift)
    .bind(plan.maker)
    .bind(PLAN_HOURS)
    .fetch_one(&mut **tx)
    .await
    .map_err(refused)?;
    Ok(expires)
}

fn refused(e: sqlx::Error) -> ApiError {
    store_error(StoreError::from(e))
}
