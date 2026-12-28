// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Refuses a row filter or a mask on data that pipelines have already copied (design
//! `platform-0.3-mv-streaming-tables.md` section 7.2).
//!
//! The rows of a dataset are read without the policies of its sources, so a policy that reaches a source later would
//! not hold on the copy. A write that would bring a policy to such a table is therefore refused with the number of
//! datasets, never their names: the caller may not see them. The writes are a new policy, a tag put on an object or a
//! column, a changed value, and a tag taken off, because the assignment above it then holds.
//!
//! **What counts** is a row of `dataset_sources`, retired ones too, whose table is the one the policy reaches or whose
//! path is that table's location, above it or below it.
//!
//! **The lock.** A write to a tag with a policy takes [`LOCATIONS`] for the organization until the transaction ends. A deploy and the
//! start of a run take the same key shared (`pg_advisory_xact_lock_shared`) before they check their sources and write
//! their rows. So either they come first and are found here, or the policy does and they see it.

use std::collections::BTreeSet;

use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{ApiError, ErrorCode};
use uuid::Uuid;

use crate::tag_routes::db;

/// The key of an organization's advisory lock on table locations: this, then the organization's id as text, through
/// `hashtextextended(…, 0)`.
pub const LOCATIONS: &str = "table_locations:";

/// The class of the refusal.
pub const HAS_DEPENDENTS: &str = "KRISHIV_POLICY_HAS_DEPENDENT_DATASETS";

/// A dataset, the policy that reaches one of its sources, that source, and the column of a mask (`''` for a filter).
type Reached = (Uuid, Uuid, Uuid, String);

/// What the policies of one tag reach before a write to it.
#[derive(Debug)]
pub(crate) struct Watch {
    tag: Uuid,
    /// `None` when the tag has no policy and gets none, so that nothing can be reached.
    before: Option<BTreeSet<Reached>>,
}

impl Watch {
    /// Before a policy is added to `tag`.
    pub(crate) async fn policy(tx: &mut TenantTx, tag: Uuid) -> Result<Self, ApiError> {
        lock(tx).await?;
        let before = Some(reached(tx, tag).await?);
        Ok(Self { tag, before })
    }

    /// Before an assignment of `tag` changes. The caller holds the tag's row, so it gets no policy meanwhile.
    pub(crate) async fn assignment(tx: &mut TenantTx, tag: Uuid) -> Result<Self, ApiError> {
        let has: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM tag_policies WHERE tag_id = $1)")
                .bind(tag)
                .fetch_one(&mut **tx)
                .await
                .map_err(db)?;
        if has {
            Self::policy(tx, tag).await
        } else {
            Ok(Self { tag, before: None })
        }
    }

    /// After the write: a `409` when a policy now reaches a source of a dataset that it did not reach before.
    pub(crate) async fn check(self, tx: &mut TenantTx) -> Result<(), ApiError> {
        let Some(before) = self.before else {
            return Ok(());
        };
        let after = reached(tx, self.tag).await?;
        let datasets: BTreeSet<Uuid> = after.difference(&before).map(|r| r.0).collect();
        match datasets.len() {
            0 => Ok(()),
            n => Err(refused(n)),
        }
    }
}

fn refused(datasets: usize) -> ApiError {
    let (noun, verb) = if datasets == 1 {
        ("dataset", "holds")
    } else {
        ("datasets", "hold")
    };
    ApiError::new(
        ErrorCode::Conflict,
        format!(
            "{datasets} pipeline {noun} {verb} rows of a table that this would filter or mask, and the copies would \
             not be filtered or masked."
        ),
    )
    .with_class(HAS_DEPENDENTS, None)
    .with_hint(
        "Drop the tables of the datasets that read it, or put the filter or mask on a table that no pipeline reads.",
    )
}

/// Takes [`LOCATIONS`] for the organization shared, until `tx` ends: a deploy and the start of a run hold it while they
/// read which filters and masks apply to their sources, so that none is put on one in between.
///
/// # Errors
/// The store failed.
pub async fn share_locations(tx: &mut TenantTx) -> Result<(), ApiError> {
    sqlx::query(
        "SELECT pg_advisory_xact_lock_shared(hashtextextended($1::text || current_setting('krishiv.org_id'), 0))",
    )
    .bind(LOCATIONS)
    .execute(&mut **tx)
    .await
    .map_err(db)?;
    Ok(())
}

async fn lock(tx: &mut TenantTx) -> Result<(), ApiError> {
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended($1::text || current_setting('krishiv.org_id'), 0))",
    )
    .bind(LOCATIONS)
    .execute(&mut **tx)
    .await
    .map_err(db)?;
    Ok(())
}

/// Every dataset with a source that a policy of `tag` reaches: a filter by the nearest assignment on the table, its
/// schema or its catalog, a mask by an assignment on a column ([`crate::policy::applying`]).
async fn reached(tx: &mut TenantTx, tag: Uuid) -> Result<BTreeSet<Reached>, ApiError> {
    const REACHED: &str = "\
        WITH carried AS ( \
            SELECT o.id AS object_id, a.value, a.column_name \
            FROM tag_assignments a JOIN objects o ON o.id::text = a.object_id \
            WHERE a.tag_id = $1 AND a.column_name <> '' \
            UNION ALL \
            SELECT o.id, near.value, '' \
            FROM objects o JOIN schemas s ON s.id = o.schema_id \
            CROSS JOIN LATERAL ( \
                SELECT a.value FROM tag_assignments a \
                WHERE a.tag_id = $1 AND a.column_name = '' \
                  AND a.object_id IN (o.id::text, s.id::text, s.catalog_id::text) \
                ORDER BY CASE a.object_id WHEN o.id::text THEN 0 WHEN s.id::text THEN 1 ELSE 2 END LIMIT 1 \
            ) near \
        ), held AS ( \
            SELECT c.object_id, c.column_name, p.id AS policy_id \
            FROM carried c JOIN tag_policies p \
              ON p.tag_id = $1 AND (p.kind = 'mask') = (c.column_name <> '') \
             AND (p.value IS NULL OR p.value = c.value) \
        ), placed AS ( \
            SELECT h.*, rtrim(t.location, '/') || '/' AS location \
            FROM held h JOIN tables t ON t.object_id = h.object_id \
        ), paths AS ( \
            SELECT dataset_id, rtrim(source_path, '/') || '/' AS path \
            FROM dataset_sources WHERE source_path IS NOT NULL \
        ) \
        SELECT d.dataset_id, h.policy_id, h.object_id, h.column_name \
        FROM held h JOIN dataset_sources d ON d.source_table_id = h.object_id \
        UNION \
        SELECT d.dataset_id, p.policy_id, p.object_id, p.column_name \
        FROM placed p JOIN paths d ON starts_with(d.path, p.location) OR starts_with(p.location, d.path)";
    let rows: Vec<Reached> = sqlx::query_as(REACHED)
        .bind(tag)
        .fetch_all(&mut **tx)
        .await
        .map_err(db)?;
    Ok(rows.into_iter().collect())
}
