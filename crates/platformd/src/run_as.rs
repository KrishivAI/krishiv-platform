// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The run-as decision as `platformd` wires it: the access module's [`RunAsCheck`] with the owner of a compute read
//! from the computes tables, which the access module does not read. [`run_as`] is what a module that keeps work for
//! later (a job) is handed.

use std::sync::Arc;

use krishiv_platform_access::run_as::{ComputeOwner, OwnerFuture, RunAsCheck};
use krishiv_platform_api::run_as::RunAs;
use krishiv_platform_store::{StoreError, TenantTx};
use uuid::Uuid;

/// The run-as decision for the modules that ask it.
#[must_use]
pub fn run_as() -> Arc<dyn RunAs> {
    Arc::new(RunAsCheck::new(Arc::new(StoredComputes)))
}

/// Owners from the `computes` table.
struct StoredComputes;

impl ComputeOwner for StoredComputes {
    fn owner<'a>(&'a self, tx: &'a mut TenantTx, compute: Uuid) -> OwnerFuture<'a> {
        Box::pin(compute_owner(tx, compute))
    }
}

/// The owner of a live compute of the transaction's workspace, the row held until the transaction ends.
pub(crate) async fn compute_owner(
    tx: &mut TenantTx,
    compute: Uuid,
) -> Result<Option<Uuid>, StoreError> {
    sqlx::query_scalar(
        "SELECT owner_principal FROM computes WHERE id = $1 AND deleted_at IS NULL FOR SHARE",
    )
    .bind(compute)
    .fetch_optional(&mut **tx)
    .await
    .map_err(StoreError::Database)
}

#[cfg(test)]
mod tests {
    use krishiv_platform_api::run_as::RunAsRefused;

    use super::*;

    /// The stored owner of a live compute may run on it; a deleted compute has no owner and takes no work.
    #[tokio::test]
    async fn the_stored_owner_may_run_until_the_compute_is_deleted()
    -> Result<(), Box<dyn std::error::Error>> {
        let db = krishiv_platform_testkit::TestDb::new().await?;
        let (org, ws, sp) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let mut tx = db.store.organization(org).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
            .bind(org)
            .execute(&mut *tx)
            .await?;
        let label = format!("w{}", ws.simple());
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
            .bind(&label)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, $3, $3, $3, 'local')",
        )
        .bind(org)
        .bind(ws)
        .bind(&label)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES ($1, $2, 'service', 's', 's')",
        )
        .bind(org)
        .bind(sp)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        let mut tx = db.store.workspace(org, ws).await?;
        sqlx::query(
            "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) \
             VALUES ($1, $2, gen_random_uuid(), 'workspace', $2::text, 'USE', '', $3, $3)",
        )
        .bind(org)
        .bind(ws)
        .bind(sp)
        .execute(&mut *tx)
        .await?;
        let mut computes = Vec::new();
        for (name, label, owner) in [
            ("own", "aaaaaaaaaaaaaaaaaaaaaaaaaa", sp),
            ("far", "bbbbbbbbbbbbbbbbbbbbbbbbbb", Uuid::new_v4()),
        ] {
            let id: Uuid = sqlx::query_scalar(
                "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
                 backend, spark_version, owner_principal, created_by) \
                 VALUES ($1, $2, gen_random_uuid(), $3, $3, $4, 'shared', 'small', 'sql', 'local', '4.1', $5, $5) \
                 RETURNING id",
            )
            .bind(org)
            .bind(ws)
            .bind(name)
            .bind(label)
            .bind(owner)
            .fetch_one(&mut *tx)
            .await?;
            computes.push(id);
        }
        let (own, far) = (computes[0], computes[1]);
        let check = run_as();
        assert_eq!(compute_owner(&mut tx, own).await?, Some(sp));
        check.still(&mut tx, sp, Some(own)).await?;
        let refused = check.still(&mut tx, sp, Some(far)).await;
        assert!(
            matches!(refused, Err(RunAsRefused::NotAllowed("no_run"))),
            "{refused:?}"
        );
        sqlx::query(
            "UPDATE computes SET deleted_at = now(), start_refusal = 'deleted' WHERE id = $1",
        )
        .bind(own)
        .execute(&mut *tx)
        .await?;
        assert_eq!(compute_owner(&mut tx, own).await?, None);
        let refused = check.still(&mut tx, sp, Some(own)).await;
        assert!(
            matches!(refused, Err(RunAsRefused::NotAllowed("no_compute"))),
            "{refused:?}"
        );
        Ok(())
    }
}
