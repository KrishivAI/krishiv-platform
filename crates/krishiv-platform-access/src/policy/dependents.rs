// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Finds the datasets of pipelines that hold rows of a table which a row filter or a mask now reaches, and blocks them
//! (design `platform-0.3-mv-streaming-tables.md` section 7.2).
//!
//! The rows of a dataset are read without the policies of its sources, so a policy that reaches a source later would
//! not hold on the copy. The write that brings the policy therefore blocks each such dataset in the same transaction
//! ([`super::blocks`]). The writes are a new policy, a tag put on an object or a column, a changed value, a tag taken
//! off, because the assignment above it then holds, and a table that is made in or moved to a place with a tag.
//!
//! A pipeline that was made before all its sources were recorded (`pipelines.sources_complete` is false) refuses the
//! write with a `409`: what reads the table through a temporary view or another dataset of it is not known, and a later
//! deploy does not tell what its tables hold already. It refuses until it is deleted and its tables are gone, from the
//! trash too ([`super::blocks`]). So does a dataset with a table and no row to write a block on.
//!
//! **What counts** is a row of `dataset_sources`, retired and indirect ones too, whose table is the one the policy
//! reaches or whose path is that table's location, above it or below it, and then each dataset with a source that such
//! a dataset fills or filled, to any depth. What a dataset reads through a temporary view of its pipeline has a row. In
//! a pipeline whose sources are not all recorded, each other dataset counts as a reader of the table of each dataset.
//!
//! **The lock.** A write to a tag with a policy takes [`LOCATIONS`] for the organization until the transaction ends. A
//! deploy and the start of a run take the same key shared (`pg_advisory_xact_lock_shared`) before they check their
//! sources and write their rows. So either they come first and are found here, or the policy does and they see it. A
//! run that started before the policy does not commit: its hold on the dataset is older than the block.

use std::collections::BTreeSet;

use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{ApiError, ErrorCode};
use uuid::Uuid;

use crate::policy::blocks::{self, Hit};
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

/// What a write would bring a policy to.
#[derive(Debug, Default)]
pub(crate) struct Would {
    /// The blocks it would write.
    pub hits: BTreeSet<Hit>,
    /// The tables a policy would reach and did not reach before.
    pub tables: BTreeSet<Uuid>,
}

impl Watch {
    /// Before a policy is added to `tag`.
    pub(crate) async fn policy(tx: &mut TenantTx, tag: Uuid) -> Result<Self, ApiError> {
        lock(tx).await?;
        let before = Some(reached(tx, Some(tag), None).await?);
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

    /// After the write: what a policy now reaches and did not reach before.
    pub(crate) async fn hits(self, tx: &mut TenantTx) -> Result<BTreeSet<Hit>, ApiError> {
        let Some(before) = self.before else {
            return Ok(BTreeSet::new());
        };
        let after = reached(tx, Some(self.tag), None).await?;
        Ok(after.difference(&before).map(hit).collect())
    }

    /// The tables the tag's policies reach now, for [`Self::would`].
    pub(crate) async fn tables(
        tx: &mut TenantTx,
        tag: Uuid,
    ) -> Result<BTreeSet<(Uuid, Uuid, String)>, ApiError> {
        tables(tx, tag).await
    }

    /// After a write that is taken back: what it would have done, with the tables `reached` before it. Refused where the
    /// write would be.
    pub(crate) async fn would(
        self,
        tx: &mut TenantTx,
        reached: &BTreeSet<(Uuid, Uuid, String)>,
    ) -> Result<Would, ApiError> {
        let tables = tables(tx, self.tag)
            .await?
            .difference(reached)
            .map(|t| t.1)
            .collect();
        let hits = self.hits(tx).await?;
        match blocks::refusing(tx, &hits).await? {
            0 => Ok(Would { hits, tables }),
            n => Err(refused(n)),
        }
    }

    /// After the write of the principal `by`: blocks every dataset with a source that a policy now reaches and did not
    /// reach before.
    pub(crate) async fn block(self, tx: &mut TenantTx, by: Uuid) -> Result<(), ApiError> {
        let hits = self.hits(tx).await?;
        block(tx, by, &hits).await
    }
}

const fn hit(reached: &Reached) -> Hit {
    Hit {
        dataset: reached.0,
        policy: reached.1,
        source: reached.2,
    }
}

async fn block(tx: &mut TenantTx, by: Uuid, hits: &BTreeSet<Hit>) -> Result<(), ApiError> {
    match blocks::block(tx, by, hits).await? {
        0 => Ok(()),
        n => Err(refused(n)),
    }
}

/// Before the table `table` moves to another schema: takes the lock on table locations and answers the policies that
/// reach it now, for [`placed`].
///
/// # Errors
/// The store failed.
pub async fn leaving(tx: &mut TenantTx, table: Uuid) -> Result<Vec<Uuid>, ApiError> {
    lock(tx).await?;
    let now: BTreeSet<Uuid> = reached(tx, None, Some(table))
        .await?
        .iter()
        .map(|r| r.1)
        .collect();
    Ok(now.into_iter().collect())
}

/// After the principal `by` made the table `table` or moved it: blocks every dataset that holds rows of it and that a
/// policy now reaches through it, but for the policies `before`, which reached it where it was. A table that is made
/// takes the lock here, before its row is seen by others.
///
/// # Errors
/// The store failed, or a dataset has no row to block: a `409`.
pub async fn placed(
    tx: &mut TenantTx,
    by: Uuid,
    table: Uuid,
    before: &[Uuid],
) -> Result<(), ApiError> {
    lock(tx).await?;
    let hits = reached(tx, None, Some(table))
        .await?
        .iter()
        .filter(|r| !before.contains(&r.1))
        .map(hit)
        .collect();
    block(tx, by, &hits).await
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
        "A pipeline made with a development version before 0.2 has to be deleted together with its tables, renamed ones \
         and those in the trash too, and made again. Or put the filter or mask on a table that no pipeline reads.",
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

/// `held`: each table that a policy reaches, with the policy and the column of a mask (`''` for a filter). A filter
/// goes by the nearest assignment on the table, its schema or its catalog, a mask by an assignment on a column
/// ([`crate::policy::applying`]). `$1` is a tag and `$2` a table; either null for all.
macro_rules! held {
    ($rest:literal) => {
        concat!(
            "\
        WITH RECURSIVE governed AS ( \
            SELECT DISTINCT tag_id FROM tag_policies WHERE $1::uuid IS NULL OR tag_id = $1 \
        ), carried AS ( \
            SELECT o.id AS object_id, a.tag_id, a.value, a.column_name \
            FROM governed g JOIN tag_assignments a ON a.tag_id = g.tag_id \
            JOIN objects o ON o.id::text = a.object_id \
            WHERE a.column_name <> '' AND ($2::uuid IS NULL OR o.id = $2) \
            UNION ALL \
            SELECT o.id, g.tag_id, near.value, '' \
            FROM objects o JOIN schemas s ON s.id = o.schema_id CROSS JOIN governed g \
            CROSS JOIN LATERAL ( \
                SELECT a.value FROM tag_assignments a \
                WHERE a.tag_id = g.tag_id AND a.column_name = '' \
                  AND a.object_id IN (o.id::text, s.id::text, s.catalog_id::text) \
                ORDER BY CASE a.object_id WHEN o.id::text THEN 0 WHEN s.id::text THEN 1 ELSE 2 END LIMIT 1 \
            ) near \
            WHERE $2::uuid IS NULL OR o.id = $2 \
        ), held AS ( \
            SELECT c.object_id, c.column_name, p.id AS policy_id \
            FROM carried c JOIN tag_policies p \
              ON p.tag_id = c.tag_id AND (p.kind = 'mask') = (c.column_name <> '') \
             AND (p.value IS NULL OR p.value = c.value) \
        ) ",
            $rest
        )
    };
}

/// The tables that a policy of `tag` reaches: (policy, table, column of a mask).
async fn tables(tx: &mut TenantTx, tag: Uuid) -> Result<BTreeSet<(Uuid, Uuid, String)>, ApiError> {
    let rows: Vec<(Uuid, Uuid, String)> =
        sqlx::query_as(held!("SELECT policy_id, object_id, column_name FROM held"))
            .bind(Some(tag))
            .bind(None::<Uuid>)
            .fetch_all(&mut **tx)
            .await
            .map_err(db)?;
    Ok(rows.into_iter().collect())
}

/// Every dataset with a source that a policy reaches, through other datasets too. Only the policies of `tag` and only
/// the table `table` when given.
async fn reached(
    tx: &mut TenantTx,
    tag: Option<Uuid>,
    table: Option<Uuid>,
) -> Result<BTreeSet<Reached>, ApiError> {
    const REACHED: &str = held!(
        ", placed AS ( \
            SELECT h.*, rtrim(t.location, '/') || '/' AS location \
            FROM held h JOIN tables t ON t.object_id = h.object_id \
        ), paths AS ( \
            SELECT dataset_id, rtrim(source_path, '/') || '/' AS path \
            FROM dataset_sources WHERE source_path IS NOT NULL \
        ), made AS ( \
            SELECT dataset_id, target_table_id AS table_id FROM dataset_sources WHERE target_table_id IS NOT NULL \
            UNION SELECT id, table_id FROM pipeline_datasets WHERE table_id IS NOT NULL \
            UNION SELECT id, unnest(former_table_ids) FROM pipeline_datasets \
        ), members AS ( \
            SELECT id, pipeline_id FROM pipeline_datasets \
            UNION SELECT dataset_id, pipeline_id FROM dataset_sources \
        ), walk AS ( \
            SELECT * FROM ( \
                SELECT d.dataset_id, h.policy_id, h.object_id, h.column_name \
                FROM held h JOIN dataset_sources d ON d.source_table_id = h.object_id \
                UNION \
                SELECT d.dataset_id, p.policy_id, p.object_id, p.column_name \
                FROM placed p JOIN paths d ON starts_with(d.path, p.location) OR starts_with(p.location, d.path) \
                UNION \
                SELECT other.id, h.policy_id, h.object_id, h.column_name \
                FROM held h JOIN made m ON m.table_id = h.object_id \
                JOIN members own ON own.id = m.dataset_id JOIN members other \
                  ON other.pipeline_id = own.pipeline_id AND other.id <> own.id \
                JOIN pipelines p ON p.id = own.pipeline_id AND NOT p.sources_complete \
            ) first \
            UNION \
            SELECT d.dataset_id, w.policy_id, w.object_id, w.column_name \
            FROM walk w JOIN made m ON m.dataset_id = w.dataset_id \
            JOIN dataset_sources d ON d.source_table_id = m.table_id \
        ) \
        SELECT dataset_id, policy_id, object_id, column_name FROM walk"
    );
    let rows: Vec<Reached> = sqlx::query_as(REACHED)
        .bind(tag)
        .bind(table)
        .fetch_all(&mut **tx)
        .await
        .map_err(db)?;
    Ok(rows.into_iter().collect())
}
