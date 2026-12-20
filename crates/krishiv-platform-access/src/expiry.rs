// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The end of time-bound grants, made known (ID1): [`ExpiredGrants`], a piece of work in the one housekeeping loop.
//!
//! No decision waits for it. The database hides a grant from the application's role from its `expires_at` on, so
//! the right is gone on time even when this work is down. What comes with the sweep is what a revocation writes:
//! the `grant.revoked` events, the raised versions and one `grant.expire` audit record per grant.
//!
//! A step takes one workspace and at most [`OBJECTS_A_STEP`] of its objects. It finds them in the loop's own
//! transaction, whose role reads every organization and sees the lapsed rows, and writes in a transaction of the
//! application's role for that workspace. A worker that lost its claim does no harm there: `grants_lapse` removes
//! only rows past their end, under the object's lock, so each row is removed and recorded once.

use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::{CrossOrgTx, Store, StoreError, TenantTx};
use uuid::Uuid;

use crate::write::{
    EXPIRY_ACTOR, On, lapse, permissions_event, raise_object, raise_permissions, record_lapsed,
};

/// The most objects one step locks: many grants that end at the same moment must not hold their objects and the
/// workspace's permission version, which every grant write needs, in one long transaction.
pub const OBJECTS_A_STEP: i64 = 100;

/// This crate's work, registered by every process that runs the loop.
#[must_use]
pub fn access_work(store: &Store) -> Vec<Arc<dyn Work>> {
    vec![Arc::new(ExpiredGrants::new(store.clone()))]
}

/// Removes the grants past their end, every minute, and writes what a revocation writes.
#[derive(Debug, Clone)]
pub struct ExpiredGrants {
    store: Store,
    batch: i64,
}

impl ExpiredGrants {
    /// The work on `store`.
    #[must_use]
    pub fn new(store: Store) -> Self {
        Self {
            store,
            batch: OBJECTS_A_STEP,
        }
    }

    /// With at most `batch` objects a step (at least 1).
    #[must_use]
    pub fn batch(mut self, batch: i64) -> Self {
        self.batch = batch.max(1);
        self
    }

    /// One step: one workspace's objects with lapsed grants.
    async fn step(&self, tx: &mut CrossOrgTx) -> Result<Step, StoreError> {
        // The database's clock decides, as in the policy and in `grants_lapse`; the loop's is not compared with it.
        let first: Option<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT org_id, workspace_id FROM grants WHERE expires_at <= statement_timestamp() \
             ORDER BY expires_at, org_id, workspace_id LIMIT 1",
        )
        .fetch_optional(&mut **tx)
        .await?;
        let Some((org, workspace)) = first else {
            return Ok(Step::Done);
        };
        let (types, ids): (Vec<String>, Vec<String>) = sqlx::query_as::<_, (String, String)>(
            "SELECT object_type, object_id FROM grants \
             WHERE org_id = $1 AND workspace_id = $2 AND expires_at <= statement_timestamp() \
             GROUP BY object_type, object_id ORDER BY min(expires_at), object_type, object_id LIMIT $3",
        )
        .bind(org)
        .bind(workspace)
        .bind(self.batch)
        .fetch_all(&mut **tx)
        .await?
        .into_iter()
        .unzip();

        let mut own = self.store.workspace(org, workspace).await?;
        let removed = sweep(&mut own, workspace, &types, &ids).await?;
        own.commit().await?;
        // A step that removed nothing (another writer was first) ends the run: asking again could spin.
        Ok(if removed { Step::More } else { Step::Done })
    }
}

/// Removes and records the lapsed grants of the objects; whether there was any.
async fn sweep(
    tx: &mut TenantTx,
    workspace: Uuid,
    types: &[String],
    ids: &[String],
) -> Result<bool, StoreError> {
    // Every object's lock, in one order, and all of them before the permission version, as a grant write takes
    // them: a step that took object, version, object would deadlock with a writer of the second object.
    sqlx::query(
        "SELECT v.version FROM grant_versions v \
         JOIN unnest($2::text[], $3::text[]) AS o (object_type, object_id) \
         ON v.object_type = o.object_type AND v.object_id = o.object_id \
         WHERE v.workspace_id = $1 ORDER BY v.object_type, v.object_id FOR UPDATE OF v",
    )
    .bind(workspace)
    .bind(types)
    .bind(ids)
    .execute(&mut **tx)
    .await?;

    let mut removed = false;
    let mut told = false;
    for (object_type, object_id) in types.iter().zip(ids) {
        let on = On {
            workspace,
            object_type,
            object_id,
        };
        // Tests the time again, now under the lock: an end moved later by a writer who was first is respected.
        let lapsed = lapse(tx, &on).await?;
        if lapsed.is_empty() {
            continue;
        }
        removed = true;
        // No version row: the object is gone, so its rows go without an event and no version is made for it.
        if let Some(version) = raise_object(tx, &on).await? {
            record_lapsed(tx, &on, &lapsed, version).await?;
            told = true;
        }
    }
    if told {
        let permission_version = raise_permissions(tx, workspace).await?;
        let data = serde_json::json!({});
        permissions_event(tx, workspace, EXPIRY_ACTOR, permission_version, &data).await?;
    }
    Ok(removed)
}

impl Work for ExpiredGrants {
    fn name(&self) -> &'static str {
        "access.expired_grants"
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_mins(1)
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        _now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(self.step(tx))
    }
}
