// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! What a workspace stores, between the database and [`crate::room`]: [`lock`], then [`read`], then [`write`], in
//! one transaction.
//!
//! The lock is the last of the crate's lock order (the project's row, the target name's, the target's, this one),
//! and everything that changes what is stored or charged holds it. Hold it briefly: hash and check before it.

use std::collections::{BTreeMap, BTreeSet};

use krishiv_platform_store::{StoreError, TenantTx};
use uuid::Uuid;

use crate::room::{Deployment, Hash, Keeps, Plan, Removed, Storage, Upload};

/// Takes the workspace's storage lock in `tx`, until `tx` ends.
///
/// # Errors
/// The database refused.
pub async fn lock(tx: &mut TenantTx, org: Uuid, workspace: Uuid) -> Result<(), StoreError> {
    // The update changes nothing: it locks the row that is there.
    sqlx::query(
        "INSERT INTO project_storage (org_id, workspace_id) VALUES ($1, $2) \
         ON CONFLICT (org_id, workspace_id) DO UPDATE SET created_at = project_storage.created_at",
    )
    .bind(org)
    .bind(workspace)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// How a deployment ended, if it did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// It has not.
    Applying,
    /// Every resource was applied.
    Done,
    /// Some were not, or it was cancelled.
    Short,
}

/// One deployment of a target's history, as the default rollback is worked out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Past {
    /// The deployment.
    pub id: Uuid,
    /// How it ended.
    pub outcome: Outcome,
    /// Its resolved set.
    pub resolved: Hash,
    /// Who its jobs run as, if it named one.
    pub run_as: Option<Uuid>,
    /// Whether it still has its resources.
    pub stored: bool,
}

/// The deployments of `history` (one target's, newest first) that a rollback without `to` takes, if `current` ended
/// as `outcome`: the newest before it that ended done and still has its resources. If `current` ended done, those
/// with its resources and its `run_as` are stepped over, since going back to them changes nothing.
#[must_use]
pub fn default_rollback(history: &[Past], current: Uuid, outcome: Outcome) -> Option<Uuid> {
    let at = history.iter().position(|d| d.id == current)?;
    let (now, earlier) = history.get(at..)?.split_first()?;
    earlier
        .iter()
        .filter(|d| d.outcome == Outcome::Done && d.stored)
        .find(|d| {
            outcome != Outcome::Done || (&d.resolved, d.run_as) != (&now.resolved, now.run_as)
        })
        .map(|d| d.id)
}

/// The deployments of one target whose bytes are never taken: the current one and its default rollback. While the
/// current one is applying its outcome is open, so each that could become the default counts.
#[must_use]
pub fn protected(history: &[Past], current: Uuid) -> BTreeSet<Uuid> {
    let Some(now) = history.iter().find(|d| d.id == current) else {
        return BTreeSet::new();
    };
    let open = [Outcome::Done, Outcome::Short];
    let outcomes: &[Outcome] = match &now.outcome {
        Outcome::Applying => &open,
        ended => std::slice::from_ref(ended),
    };
    outcomes
        .iter()
        .filter_map(|o| default_rollback(history, current, *o))
        .chain([current])
        .collect()
}

#[derive(sqlx::FromRow)]
struct UploadRow {
    id: Uuid,
    uploaded_by: Uuid,
    project_name: String,
    hash: Vec<u8>,
    at: i64,
    fresh: bool,
}

#[derive(sqlx::FromRow)]
struct PlanRow {
    id: Uuid,
    made_by: Uuid,
    project: String,
    bundle_hash: Vec<u8>,
    resolved_hash: Vec<u8>,
    at: i64,
    rollback_to_id: Option<Uuid>,
}

#[derive(sqlx::FromRow)]
struct DeploymentRow {
    id: Uuid,
    target_id: Uuid,
    current_deployment_id: Option<Uuid>,
    deployed_by: Uuid,
    bundle_hash: Vec<u8>,
    resolved_hash: Vec<u8>,
    at: i64,
    storage: String,
    outcome: String,
    run_as: Option<Uuid>,
}

/// Reads everything the workspace of `tx` stores. Call it after [`lock`]: what it reads is then true until `tx`
/// ends. Plans that expired are removed first, so that none is left to need a hash.
///
/// # Errors
/// The database refused, or a row is not one this build can have written.
pub async fn read(tx: &mut TenantTx) -> Result<Storage, StoreError> {
    sqlx::query("DELETE FROM project_plans WHERE expires_at <= clock_timestamp()")
        .execute(&mut **tx)
        .await?;
    let blobs: Vec<(Vec<u8>, i64)> = sqlx::query_as("SELECT hash, size FROM project_blobs")
        .fetch_all(&mut **tx)
        .await?;
    let uploads: Vec<UploadRow> = sqlx::query_as(
        "SELECT id, uploaded_by, project_name, hash, (extract(epoch FROM uploaded_at) * 1000000)::bigint AS at, \
                uploaded_at > clock_timestamp() - interval '10 minutes' AS fresh \
         FROM project_bundles",
    )
    .fetch_all(&mut **tx)
    .await?;
    let plans: Vec<PlanRow> = sqlx::query_as(
        "SELECT l.id, l.made_by, p.name AS project, l.bundle_hash, l.resolved_hash, l.rollback_to_id, \
                (extract(epoch FROM l.made_at) * 1000000)::bigint AS at \
         FROM project_plans l \
         JOIN project_targets t ON (t.org_id, t.workspace_id, t.id) = (l.org_id, l.workspace_id, l.target_id) \
         JOIN project_target_names n \
           ON (n.org_id, n.workspace_id, n.id) = (t.org_id, t.workspace_id, t.target_name_id) \
         JOIN projects p ON (p.org_id, p.workspace_id, p.id) = (n.org_id, n.workspace_id, n.project_id)",
    )
    .fetch_all(&mut **tx)
    .await?;
    let deployments: Vec<DeploymentRow> = sqlx::query_as(
        "SELECT d.id, d.target_id, t.current_deployment_id, d.deployed_by, d.bundle_hash, d.resolved_hash, \
                d.storage, d.outcome, d.run_as, (extract(epoch FROM d.created_at) * 1000000)::bigint AS at \
         FROM project_deployments d \
         JOIN project_targets t \
           ON (t.org_id, t.workspace_id, t.id) = (d.org_id, d.workspace_id, d.target_id) \
         ORDER BY d.target_id, d.created_at DESC, d.id DESC",
    )
    .fetch_all(&mut **tx)
    .await?;

    let mut storage = Storage::default();
    for (hash, size) in blobs {
        let size = u64::try_from(size).map_err(|_| odd("a negative size"))?;
        storage.blobs.insert(hash_of(&hash)?, size);
    }
    for u in uploads {
        let upload = Upload {
            principal: u.uploaded_by,
            project: u.project_name,
            hash: hash_of(&u.hash)?,
            at: u.at,
            fresh: u.fresh,
        };
        storage.uploads.insert(u.id, upload);
    }
    for p in plans {
        let plan = Plan {
            principal: p.made_by,
            project: p.project,
            bundle: hash_of(&p.bundle_hash)?,
            resolved: hash_of(&p.resolved_hash)?,
            at: p.at,
            back_to: p.rollback_to_id,
        };
        storage.plans.insert(p.id, plan);
    }
    let mut kept = BTreeSet::new();
    let mut targets: BTreeMap<Uuid, (Option<Uuid>, Vec<Past>)> = BTreeMap::new();
    for d in &deployments {
        let target = targets
            .entry(d.target_id)
            .or_insert_with(|| (d.current_deployment_id, Vec::new()));
        target.1.push(Past {
            id: d.id,
            outcome: outcome_of(&d.outcome)?,
            resolved: hash_of(&d.resolved_hash)?,
            run_as: d.run_as,
            stored: d.storage != "lost",
        });
    }
    for (current, history) in targets.values() {
        if let Some(current) = current {
            kept.extend(protected(history, *current));
        }
    }
    for d in deployments {
        let keeps = match d.storage.as_str() {
            "held" => Keeps::Held,
            "uncharged" => Keeps::Uncharged,
            "lost" => continue,
            _ => return Err(odd("a deployment's storage")),
        };
        let deployment = Deployment {
            principal: d.deployed_by,
            bundle: hash_of(&d.bundle_hash)?,
            resolved: hash_of(&d.resolved_hash)?,
            at: d.at,
            keeps,
            protected: kept.contains(&d.id),
        };
        storage.deployments.insert(d.id, deployment);
    }
    Ok(storage)
}

/// Writes what [`crate::room::make_room`] took. The caller holds the [`lock`] and writes an audit record for each of
/// `removed.lost`.
///
/// # Errors
/// The database refused.
pub async fn write(tx: &mut TenantTx, removed: &Removed) -> Result<(), StoreError> {
    // The plans and the uploads refer to the bytes, so the bytes go last.
    for (sql, ids) in [
        (
            "DELETE FROM project_plans WHERE id = ANY($1)",
            &removed.plans,
        ),
        (
            "DELETE FROM project_bundles WHERE id = ANY($1)",
            &removed.uploads,
        ),
        (
            "UPDATE project_deployments SET storage = 'uncharged' WHERE id = ANY($1)",
            &removed.uncharged,
        ),
        (
            "UPDATE project_deployments SET storage = 'lost' WHERE id = ANY($1)",
            &removed.lost,
        ),
    ] {
        if !ids.is_empty() {
            let ids: Vec<Uuid> = ids.iter().copied().collect();
            sqlx::query(sql).bind(ids).execute(&mut **tx).await?;
        }
    }
    if !removed.blobs.is_empty() {
        let hashes: Vec<Vec<u8>> = removed.blobs.iter().map(|h| h.to_vec()).collect();
        sqlx::query("DELETE FROM project_blobs WHERE hash = ANY($1)")
            .bind(hashes)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

fn hash_of(bytes: &[u8]) -> Result<Hash, StoreError> {
    Hash::try_from(bytes).map_err(|_| odd("a hash that is not 32 bytes"))
}

fn outcome_of(text: &str) -> Result<Outcome, StoreError> {
    match text {
        "applying" => Ok(Outcome::Applying),
        "done" => Ok(Outcome::Done),
        "partial" | "cancelled" => Ok(Outcome::Short),
        _ => Err(odd("a deployment's outcome")),
    }
}

/// A row that the table's checks do not allow.
fn odd(what: &str) -> StoreError {
    StoreError::Refused(format!("the stored project deployments hold {what}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    /// Deployment `n` with the resources `resolved`.
    fn past(n: u128, outcome: Outcome, resolved: u8) -> Past {
        Past {
            id: id(n),
            outcome,
            resolved: [resolved; 32],
            run_as: None,
            stored: true,
        }
    }

    fn ids(of: &[u128]) -> BTreeSet<Uuid> {
        of.iter().map(|n| id(*n)).collect()
    }

    #[test]
    fn the_same_deploy_twice_goes_back_to_the_one_before_both() {
        use Outcome::Done;
        let history = [past(3, Done, 2), past(2, Done, 2), past(1, Done, 1)];
        assert_eq!(default_rollback(&history, id(3), Done), Some(id(1)));
        assert_eq!(protected(&history, id(3)), ids(&[1, 3]));
    }

    #[test]
    fn the_same_resources_as_another_identity_are_a_change() {
        use Outcome::Done;
        let mut history = [past(2, Done, 1), past(1, Done, 1)];
        assert_eq!(default_rollback(&history, id(2), Done), None);
        history[1].run_as = Some(id(9));
        assert_eq!(default_rollback(&history, id(2), Done), Some(id(1)));
    }

    #[test]
    fn after_a_partial_one_the_last_done_is_the_default_also_with_the_same_resources() {
        use Outcome::{Done, Short};
        let history = [past(3, Short, 1), past(2, Done, 1), past(1, Done, 2)];
        assert_eq!(protected(&history, id(3)), ids(&[2, 3]));
    }

    #[test]
    fn while_applying_both_that_could_become_the_default_are_protected() {
        use Outcome::{Applying, Done, Short};
        let history = [
            past(5, Applying, 1),
            past(4, Short, 3),
            past(3, Done, 1),
            past(2, Done, 2),
            past(1, Done, 3),
        ];
        assert_eq!(protected(&history, id(5)), ids(&[2, 3, 5]));
    }

    #[test]
    fn one_that_lost_its_resources_is_no_default() {
        use Outcome::Done;
        let mut history = [past(3, Done, 3), past(2, Done, 2), past(1, Done, 1)];
        history[1].stored = false;
        assert_eq!(default_rollback(&history, id(3), Done), Some(id(1)));
        assert_eq!(protected(&history, id(7)), BTreeSet::new());
    }
}
