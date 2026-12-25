// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The accept transaction of a deployment (design note "Deploy", step 1): a stored plan becomes a deployment that is
//! `applying`, with one row for each change, which the apply loop then takes in order.
//!
//! In one transaction: the plan is read and the target's row locked (the plan's base still current, nothing
//! applying); the deployer's rights are checked again and every object's managed version compared with the plan's;
//! each object that does not change is confirmed; then the workspace's lock is taken, the plan read again, room made
//! for the deployment's charge, and the deployment, its rows and the target's pointer written, and the plan removed.
//! The `Idempotency-Key` is the route's: its middleware answers a repeat before this runs.

use std::collections::{BTreeMap, BTreeSet};

use krishiv_platform_api::access::HoldsCheck;
use krishiv_platform_api::project_kind::ProjectKind;
use krishiv_platform_api::{Caller, store_error};
use krishiv_platform_store::records::audit::{
    AuditRecord, Object, Outcome, RecordTable, write_record,
};
use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_types::{ApiError, ErrorCode, PlatformId, ProjectDeploymentId};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use crate::apply;
use crate::by::By;
use crate::compare::{ABSENT, Action, Change, Drift};
use crate::order;
use crate::plan::{self, Kinds};
use crate::planned::NotStored;
use crate::room::{Hash, Limits, Want, make_room};
use crate::stored;

/// The action of the record of an accepted deployment.
pub const ACCEPT: &str = "project_deployment.create";

/// The action of the record of a deployment someone asked to cancel.
pub const CANCEL: &str = "project_deployment.cancel";

/// The action of the record of a deployment that lost its files and resources, for good.
pub const LOSE: &str = "project_deployment.lose_files";

/// The class of the `409` of a plan that is gone: deployed, expired, replaced, or taken to make room.
pub const PLAN_GONE: &str = "KRISHIV_PROJECT_PLAN_GONE";

/// The class of the `409` of a target that moved since the plan: another deployment, or one applying.
pub const TARGET_MOVED: &str = "KRISHIV_PROJECT_TARGET_MOVED";

/// The class of the `409` of an object that moved since the plan.
pub const OBJECT_MOVED: &str = "KRISHIV_PROJECT_OBJECT_MOVED";

/// The class of the `409` of a cancel of a deployment that has ended.
pub const ENDED: &str = "KRISHIV_PROJECT_DEPLOYMENT_ENDED";

/// What a deployment is accepted from.
#[derive(Debug, Clone, Copy)]
pub struct Accept<'a> {
    /// The organization.
    pub org: Uuid,
    /// The workspace.
    pub workspace: Uuid,
    /// The workspace as the path names it, for the rights.
    pub ws: &'a str,
    /// The target's row, as the caller may see it.
    pub target: Uuid,
    /// The plan.
    pub plan: Uuid,
}

/// The stored plan, as [`crate::planned::store`] wrote it.
#[derive(Debug, Clone, sqlx::FromRow)]
struct PlanRow {
    base_deployment_id: Option<Uuid>,
    bundle_hash: Vec<u8>,
    resolved_hash: Vec<u8>,
    rollback_to_id: Option<Uuid>,
    run_as: Option<Uuid>,
    changes: Value,
    drift: Value,
    made_by: Uuid,
}

/// The `changes` JSON of a stored plan: [`crate::plan::stored_changes`].
#[derive(Debug, Deserialize)]
struct Stored {
    changes: Vec<Change>,
    same: Vec<StoredSame>,
    /// What a rollback leaves although its version does not declare it, by address.
    #[serde(default)]
    kept: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct StoredSame {
    address: String,
    kind: String,
    object_id: Uuid,
    seen: String,
}

/// Accepts the plan of `at` for the caller of `by`, in `tx`, and answers the new deployment's id. The caller commits.
///
/// # Errors
/// `409` when the plan is gone, the target or an object moved; `403` for a missing right; [`NotStored::Full`] at
/// a limit.
pub async fn accept(
    tx: &mut TenantTx,
    (kinds, holds): (&Kinds, &dyn HoldsCheck),
    by: By,
    at: Accept<'_>,
    limits: Limits,
) -> Result<Uuid, NotStored> {
    let caller = &by.caller;
    let deployer = caller.principal_id;
    let Some(plan) = read_plan(tx, at).await? else {
        return Err(plan_gone().into());
    };
    if plan.made_by != deployer && plan.run_as.is_none_or(|id| id == plan.made_by) {
        return Err(ApiError::permission_denied(
            "Only who made this plan may deploy it: its jobs run as them.",
            Value::Array(Vec::new()),
        )
        .with_hint("Make a plan of your own, then deploy it.")
        .into());
    }
    let (current, applying): (Option<Uuid>, bool) = sqlx::query_as(
        "SELECT current_deployment_id, EXISTS (SELECT 1 FROM project_deployments d \
           WHERE d.target_id = t.id AND d.outcome = 'applying') \
         FROM project_targets t WHERE id = $1 FOR UPDATE",
    )
    .bind(at.target)
    .fetch_one(&mut **tx)
    .await
    .map_err(refused)?;
    if applying {
        return Err(target_moved("A deployment of this target is applying.").into());
    }
    if current != plan.base_deployment_id {
        return Err(target_moved("The target was deployed since this plan was made.").into());
    }
    let stored: Stored = serde_json::from_value(plan.changes.clone())
        .map_err(|_| store_error(plan::odd("a plan whose changes are not JSON it wrote")))?;
    let missing = missing_rights(holds, caller, at.ws, kinds, &stored.changes).await?;
    if !missing.is_empty() {
        return Err(ApiError::permission_denied(
            "You may not make every change of this plan; nothing was deployed.",
            Value::Array(missing),
        )
        .into());
    }
    for change in &stored.changes {
        let kind = kind_of(kinds, &change.kind)?;
        let now = match change.object_id {
            Some(id) => kind.read(tx, id).await?.map(|object| object.version),
            None => kind
                .named(tx, name_of(&change.address))
                .await?
                .map(|_| String::new()),
        };
        if now.as_deref().unwrap_or(ABSENT) != change.seen {
            return Err(object_moved(&change.address).into());
        }
    }
    for same in &stored.same {
        let kind = kind_of(kinds, &same.kind)?;
        // Held to the commit, which writes `hold = 'declared'`: a hand edit cannot fall between.
        kind.lock(tx, same.object_id).await?;
        let now = kind.read(tx, same.object_id).await?;
        if now.map(|object| object.version).as_deref() != Some(same.seen.as_str()) {
            return Err(object_moved(&same.address).into());
        }
        kind.confirm(tx, same.object_id, deployer, plan.run_as)
            .await?;
    }

    hold(tx, at.target, &stored, &plan.resolved_hash, kinds).await?;

    stored::lock(tx, at.org, at.workspace)
        .await
        .map_err(store_error)?;
    let mut storage = stored::read(tx).await.map_err(store_error)?;
    let Some(charged) = storage.plans.get(&at.plan).cloned() else {
        // An upload removed it meanwhile without the target's row, or it expired.
        return Err(plan_gone().into());
    };
    let bundle = hash_of(&plan.bundle_hash)?;
    let resolved = hash_of(&plan.resolved_hash)?;
    let (Some(&bundle_size), Some(&resolved_size)) =
        (storage.blobs.get(&bundle), storage.blobs.get(&resolved))
    else {
        return Err(plan_gone().into());
    };
    let rollback = plan.rollback_to_id.is_some();
    let own_plan = if charged.principal == deployer && !rollback {
        resolved_size
    } else {
        0
    };
    let want = Want {
        principal: deployer,
        charge: bundle_size
            .saturating_add(resolved_size)
            .saturating_sub(own_plan),
        own_limit: !rollback,
        store: BTreeMap::new(),
        names: BTreeSet::from([bundle, resolved]),
        instead_of: None,
    };
    let removed = make_room(&mut storage, &want, limits).map_err(NotStored::Full)?;
    stored::write(tx, &removed).await.map_err(store_error)?;
    lost(tx, &removed.lost, "deploy", Some(by)).await?;

    let id = Uuid::now_v7();
    let ends = stored.changes.is_empty();
    sqlx::query(
        "INSERT INTO project_deployments (org_id, workspace_id, id, target_id, bundle_hash, resolved_hash, run_as, \
           previous_deployment_id, rollback_to_id, outcome, deployed_by, ended_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, \
                 CASE WHEN $10 THEN 'done' ELSE 'applying' END, $11, \
                 CASE WHEN $10 THEN clock_timestamp() END)",
    )
    .bind(at.org)
    .bind(at.workspace)
    .bind(id)
    .bind(at.target)
    .bind(bundle.as_slice())
    .bind(resolved.as_slice())
    .bind(plan.run_as)
    .bind(plan.base_deployment_id)
    .bind(plan.rollback_to_id)
    .bind(ends)
    .bind(deployer)
    .execute(&mut **tx)
    .await
    .map_err(refused)?;
    sqlx::query("UPDATE project_targets SET current_deployment_id = $2 WHERE id = $1")
        .bind(at.target)
        .bind(id)
        .execute(&mut **tx)
        .await
        .map_err(refused)?;
    let drift: Vec<Drift> = serde_json::from_value(plan.drift)
        .map_err(|_| store_error(plan::odd("a plan whose drift is not JSON it wrote")))?;
    for (turn, change) in turns(&stored.changes)?.into_iter().enumerate() {
        let shown: Vec<&Drift> = drift
            .iter()
            .filter(|d| d.address == change.address)
            .collect();
        let shown = serde_json::to_value(shown)
            .map_err(|_| store_error(plan::odd("a drift list that is not JSON")))?;
        // A create's id is chosen now, before the first try, so that a retry takes what an earlier try made.
        let object = change.object_id.unwrap_or_else(Uuid::now_v7);
        sqlx::query(
            "INSERT INTO project_deployment_resources (org_id, workspace_id, deployment_id, address, turn, action, \
               object_id, seen_version, drift) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(at.org)
        .bind(at.workspace)
        .bind(id)
        .bind(&change.address)
        .bind(i32::try_from(turn).unwrap_or(i32::MAX))
        .bind(action_text(change.action))
        .bind(object)
        .bind(&change.seen)
        .bind(&shown)
        .execute(&mut **tx)
        .await
        .map_err(refused)?;
    }
    sqlx::query("DELETE FROM project_plans WHERE id = $1")
        .bind(at.plan)
        .execute(&mut **tx)
        .await
        .map_err(refused)?;
    let record_id = ProjectDeploymentId::from_uuid(id).to_string();
    let signature = by.signature(tx).await?;
    let mut record = AuditRecord::new(
        Uuid::new_v4(),
        RecordTable::Workspace,
        ACCEPT,
        Outcome::Allowed,
    );
    record.object = Some(Object {
        kind: "project_deployment",
        id: Some(&record_id),
        name: None,
    });
    signature.sign(&mut record);
    write_record(tx, &record).await.map_err(store_error)?;
    Ok(id)
}

/// What the deployment records of objects it does not change (design note "Accept"): a declared one is held as
/// `declared` with the declared fields as last applied, and one that a rollback leaves is held as `kept`. The loop
/// writes the objects it changes.
async fn hold(
    tx: &mut TenantTx,
    target: Uuid,
    stored: &Stored,
    resolved: &[u8],
    kinds: &Kinds,
) -> Result<(), ApiError> {
    if !stored.same.is_empty() {
        let declared = apply::declared(tx, resolved).await?;
        for same in &stored.same {
            let kind = kind_of(kinds, &same.kind)?;
            let fields = declared
                .get(&same.address)
                .and_then(|spec| kind.check(name_of(&same.address), spec).ok())
                .ok_or_else(plan_gone)?;
            sqlx::query(
                "UPDATE managed_objects SET hold = 'declared', applied = $3 WHERE target_id = $1 AND address = $2",
            )
            .bind(target)
            .bind(&same.address)
            .bind(Value::Object(fields.into_iter().collect()))
            .execute(&mut **tx)
            .await
            .map_err(refused)?;
        }
    }
    sqlx::query(
        "UPDATE managed_objects SET hold = 'kept' WHERE target_id = $1 AND address = ANY($2)",
    )
    .bind(target)
    .bind(&stored.kept)
    .execute(&mut **tx)
    .await
    .map_err(refused)?;
    Ok(())
}

/// Asks the loop to cancel the deployment `id` of the target row `target` (design note "Cancel"): the resource in
/// progress finishes, the others are marked not run. A deployment that waits after a failed step stops waiting, so the
/// cancel takes effect at the next pass. Asking again changes nothing and writes no second record.
///
/// # Errors
/// `404` if the target has no such deployment, `409` ([`ENDED`]) if it has ended; the store refused.
pub async fn cancel(tx: &mut TenantTx, by: By, target: Uuid, id: Uuid) -> Result<(), ApiError> {
    let row: Option<(String, bool)> = sqlx::query_as(
        "SELECT outcome, cancel_asked_at IS NOT NULL FROM project_deployments \
         WHERE target_id = $1 AND id = $2 FOR UPDATE",
    )
    .bind(target)
    .bind(id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(refused)?;
    let (outcome, asked) = row.ok_or_else(ApiError::not_found)?;
    if outcome != "applying" {
        return Err(ApiError::new(
            ErrorCode::Conflict,
            format!("This deployment has ended: it is `{outcome}`."),
        )
        .with_class(ENDED, None)
        .with_hint("What it applied stays; plan again to change it."));
    }
    if asked {
        return Ok(());
    }
    // The lease of a deployment with failed steps is a wait. A holder that still works on it is fenced by its number.
    sqlx::query(
        "UPDATE project_deployments SET cancel_asked_at = now(), \
           lease_holder = CASE WHEN step_failures > 0 THEN NULL ELSE lease_holder END, \
           lease_until = CASE WHEN step_failures > 0 THEN NULL ELSE lease_until END \
         WHERE id = $1",
    )
    .bind(id)
    .execute(&mut **tx)
    .await
    .map_err(refused)?;
    let text = ProjectDeploymentId::from_uuid(id).to_string();
    let signature = by.signature(tx).await?;
    let mut record = AuditRecord::new(
        Uuid::new_v4(),
        RecordTable::Workspace,
        CANCEL,
        Outcome::Allowed,
    );
    record.object = Some(Object {
        kind: "project_deployment",
        id: Some(&text),
        name: None,
    });
    signature.sign(&mut record);
    write_record(tx, &record).await.map_err(store_error)?;
    Ok(())
}

/// Writes the record of each deployment of `ids` that lost its files and resources, with `cause`: the request that
/// needed the room (`upload`, `plan`, `deploy`), the removal of a target, or the loop. `by` is who made that request;
/// the loop has nobody to name.
///
/// # Errors
/// The store refused.
pub async fn lost(
    tx: &mut TenantTx,
    ids: &BTreeSet<Uuid>,
    cause: &str,
    by: Option<By>,
) -> Result<(), ApiError> {
    let signature = match by {
        Some(by) if !ids.is_empty() => Some(by.signature(tx).await?),
        _ => None,
    };
    for id in ids {
        let text = ProjectDeploymentId::from_uuid(*id).to_string();
        let details = [("cause", cause)];
        let mut record = AuditRecord::new(
            Uuid::new_v4(),
            RecordTable::Workspace,
            LOSE,
            Outcome::Allowed,
        );
        record.object = Some(Object {
            kind: "project_deployment",
            id: Some(&text),
            name: None,
        });
        record.details = &details;
        if let Some(signature) = &signature {
            signature.sign(&mut record);
        }
        write_record(tx, &record).await.map_err(store_error)?;
    }
    Ok(())
}

/// Each right that a change of `changes` needs and `caller` does not hold, as the `403` names it.
///
/// # Errors
/// The access check failed.
pub async fn missing_rights(
    holds: &dyn HoldsCheck,
    caller: &Caller,
    ws: &str,
    kinds: &Kinds,
    changes: &[Change],
) -> Result<Vec<Value>, ApiError> {
    let mut missing = Vec::new();
    for change in changes {
        let Some(kind) = kinds.get(change.kind.as_str()) else {
            continue;
        };
        let name = name_of(&change.address);
        for right in kind.rights(ws, plan::kind_action(change.action), name) {
            if !holds
                .holds(caller, right.verb, right.resource_kind, &right.params)
                .await?
            {
                missing.push(serde_json::json!({
                    "address": change.address,
                    "verb": right.verb,
                    "resource_kind": right.resource_kind,
                }));
            }
        }
    }
    Ok(missing)
}

/// The changes in the order of [`order::turn`]; the plan's order among changes of one turn.
fn turns(changes: &[Change]) -> Result<Vec<&Change>, ApiError> {
    let mut ranked = changes
        .iter()
        .enumerate()
        .map(|(at, change)| {
            order::turn(&change.kind, change.action)
                .map(|turn| (turn, at, change))
                .ok_or_else(|| store_error(plan::odd("a change of a kind this build has not")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    ranked.sort_by_key(|(turn, at, _)| (*turn, *at));
    Ok(ranked.into_iter().map(|(_, _, change)| change).collect())
}

async fn read_plan(tx: &mut TenantTx, at: Accept<'_>) -> Result<Option<PlanRow>, ApiError> {
    sqlx::query_as(
        "SELECT base_deployment_id, bundle_hash, resolved_hash, rollback_to_id, run_as, changes, drift, made_by \
         FROM project_plans WHERE id = $1 AND target_id = $2 AND expires_at > clock_timestamp()",
    )
    .bind(at.plan)
    .bind(at.target)
    .fetch_optional(&mut **tx)
    .await
    .map_err(refused)
}

fn kind_of<'a>(kinds: &'a Kinds, kind: &str) -> Result<&'a dyn ProjectKind, ApiError> {
    kinds
        .get(kind)
        .map(AsRef::as_ref)
        .ok_or_else(|| store_error(plan::odd("a change of a kind this build has not")))
}

/// The name of `address`: what follows its kind.
fn name_of(address: &str) -> &str {
    address.split_once('/').map_or("", |(_, name)| name)
}

fn action_text(action: Action) -> &'static str {
    match action {
        Action::Create => "create",
        Action::Update => "update",
        Action::Delete => "delete",
    }
}

fn hash_of(bytes: &[u8]) -> Result<Hash, ApiError> {
    Hash::try_from(bytes).map_err(|_| store_error(plan::odd("a hash that is not 32 bytes")))
}

pub(crate) fn plan_gone() -> ApiError {
    ApiError::new(ErrorCode::Conflict, "This plan is no longer there.")
        .with_class(PLAN_GONE, None)
        .with_hint("Plan again, then deploy the new plan.")
}

fn target_moved(message: &str) -> ApiError {
    ApiError::new(ErrorCode::Conflict, message)
        .with_class(TARGET_MOVED, None)
        .with_hint("Plan again, and look at what changed.")
}

fn object_moved(address: &str) -> ApiError {
    ApiError::new(
        ErrorCode::Conflict,
        format!("`{address}` changed since this plan was made."),
    )
    .with_class(OBJECT_MOVED, None)
    .with_hint("Plan again, and look at what changed.")
}

fn refused(e: sqlx::Error) -> ApiError {
    store_error(StoreError::from(e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(address: &str, kind: &str, action: Action) -> Change {
        Change {
            address: address.to_owned(),
            kind: kind.to_owned(),
            action,
            object_id: None,
            seen: ABSENT.to_owned(),
            fields: Vec::new(),
        }
    }

    #[test]
    fn turns_put_creates_by_kind_and_deletes_last_in_reverse() {
        let changes = [
            change("job/a", "job", Action::Create),
            change("job/old", "job", Action::Delete),
            change("secret/s", "secret", Action::Create),
            change("schema/old", "schema", Action::Delete),
            change("job/b", "job", Action::Update),
        ];
        let order: Vec<&str> = turns(&changes)
            .unwrap_or_default()
            .into_iter()
            .map(|c| c.address.as_str())
            .collect();
        assert_eq!(
            order,
            ["secret/s", "job/a", "job/b", "job/old", "schema/old"]
        );
    }

    #[test]
    fn turns_refuse_a_kind_this_build_has_not() {
        let changes = [change("lake/x", "lake", Action::Create)];
        assert!(turns(&changes).is_err());
    }

    #[test]
    fn name_of_takes_what_follows_the_kind() {
        assert_eq!(name_of("job/nightly/load"), "nightly/load");
        assert_eq!(name_of("job"), "");
    }

    #[test]
    fn action_text_is_the_column_value() {
        assert_eq!(action_text(Action::Create), "create");
        assert_eq!(action_text(Action::Update), "update");
        assert_eq!(action_text(Action::Delete), "delete");
    }

    #[test]
    fn hash_of_wants_32_bytes() {
        assert!(hash_of(&[0; 32]).is_ok());
        assert!(hash_of(&[0; 31]).is_err());
    }
}
