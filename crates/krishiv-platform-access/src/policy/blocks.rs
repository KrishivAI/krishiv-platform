// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The blocks on views: a policy that reaches a source of a pipeline's dataset blocks every read of the dataset
//! (design `platform-0.3-mv-streaming-tables.md` section 7.2).
//!
//! A block is an entry of `pipeline_datasets.policy_block` with an id of its own, one for each source and policy,
//! written in the transaction that attaches the policy ([`super::dependents`]). It holds until a person with `MANAGE` on
//! the source releases it with a reason; the dataset opens when all its entries are released. A policy that reaches the
//! source again after a release writes a new entry, which the id of the old one does not release.
//!
//! **Who still reads** a blocked dataset is who reads all rows and columns of each blocked source as they are: `READ`
//! on it by a grant or as its owner, no policy that applies to them there, and, where the source is a dataset that is
//! blocked itself, the same for the sources of its blocks, to any depth. Being the dataset's owner or an admin of the
//! organization opens nothing.

use std::collections::BTreeSet;

use krishiv_platform_api::audited::{Changed, record_for};
use krishiv_platform_store::records::audit::{Object, RecordTable};
use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_types::{ApiError, PipelineId, PlatformId, TableId, TagPolicyId};
use uuid::Uuid;

use crate::check::workspace_node;
use crate::decision::{Kind as NodeKind, Node, Outcome, Verb};
use crate::read::read_in;
use crate::tag_routes::db;

/// One entry to write: the dataset, the policy, and the source it reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Hit {
    /// `pipeline_datasets.id`.
    pub dataset: Uuid,
    /// The policy.
    pub policy: Uuid,
    /// The table it reaches.
    pub source: Uuid,
}

/// How many of the datasets of `hits` cannot be blocked so that no copy stays open: those of a pipeline whose sources
/// are not all recorded yet (`pipelines.sources_complete`), because what else holds the rows is not known, and those with
/// a table and no row to write on. A temporary view of a pipeline has sources, no table and no row: what reads through
/// it is hit itself.
pub(crate) async fn refusing(tx: &mut TenantTx, hits: &BTreeSet<Hit>) -> Result<usize, ApiError> {
    if hits.is_empty() {
        return Ok(0);
    }
    let ids: BTreeSet<Uuid> = hits.iter().map(|h| h.dataset).collect();
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM unnest($1::uuid[]) AS h(id) WHERE EXISTS ( \
             SELECT 1 FROM pipelines p WHERE NOT p.sources_complete AND p.id IN ( \
                 SELECT s.pipeline_id FROM dataset_sources s WHERE s.dataset_id = h.id \
                 UNION SELECT d.pipeline_id FROM pipeline_datasets d WHERE d.id = h.id)) \
         OR (NOT EXISTS (SELECT 1 FROM pipeline_datasets d WHERE d.id = h.id) AND EXISTS ( \
             SELECT 1 FROM dataset_sources s WHERE s.dataset_id = h.id AND s.target_table_id IS NOT NULL))",
    )
    .bind(ids.into_iter().collect::<Vec<_>>())
    .fetch_one(&mut **tx)
    .await
    .map_err(db)?;
    Ok(usize::try_from(n).unwrap_or(usize::MAX))
}

/// Writes the entries of `hits` and their records, in the caller's transaction, which holds the lock on table
/// locations exclusive. Answers [`refusing`]: unless it is none, nothing is written and the caller refuses its write.
pub(crate) async fn block(
    tx: &mut TenantTx,
    by: Uuid,
    hits: &BTreeSet<Hit>,
) -> Result<usize, ApiError> {
    if hits.is_empty() {
        return Ok(0);
    }
    let refusing = refusing(tx, hits).await?;
    if refusing > 0 {
        return Ok(refusing);
    }
    let ids: BTreeSet<Uuid> = hits.iter().map(|h| h.dataset).collect();
    let asked: Vec<Uuid> = ids.into_iter().collect();
    let rows: Vec<(Uuid, Uuid, String, Option<Uuid>)> = sqlx::query_as(
        "SELECT id, pipeline_id, name, table_id FROM pipeline_datasets WHERE id = ANY($1) \
         ORDER BY id FOR UPDATE",
    )
    .bind(&asked)
    .fetch_all(&mut **tx)
    .await
    .map_err(db)?;
    for (dataset, pipeline, name, table) in rows {
        for hit in hits.iter().filter(|h| h.dataset == dataset) {
            // The time after the lock: a run that took its hold before this has an older one.
            let written = sqlx::query(
                "UPDATE pipeline_datasets SET policy_block = policy_block || jsonb_build_array(jsonb_build_object( \
                     'id', gen_random_uuid(), 'source', $2::uuid, 'policy', $3::uuid, 'since', clock_timestamp(), \
                     'released_at', NULL, 'released_by', NULL, 'reason', NULL)) \
                 WHERE id = $1 AND NOT EXISTS ( \
                     SELECT 1 FROM jsonb_array_elements(policy_block) e \
                     WHERE e->>'source' = $2::uuid::text AND e->>'policy' = $3::uuid::text \
                       AND e->>'released_at' IS NULL)",
            )
            .bind(dataset)
            .bind(hit.source)
            .bind(hit.policy)
            .execute(&mut **tx)
            .await
            .map_err(db)?;
            if written.rows_affected() > 0 {
                record(tx, by, (pipeline, &name, table), hit).await?;
            }
        }
    }
    Ok(0)
}

/// A block as its release names it.
pub(crate) struct Released {
    /// The dataset's pipeline.
    pub pipeline: Uuid,
    /// The dataset's name there.
    pub name: String,
    /// Its table.
    pub table: Option<Uuid>,
    /// The policy of the block.
    pub policy: Uuid,
}

/// The block that a release asks for.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Asked {
    /// `pipeline_datasets.id`.
    pub dataset: Uuid,
    /// The source, which the caller manages.
    pub source: Uuid,
    /// The block's own id.
    pub block: Uuid,
}

/// Releases the entry `asked` for the principal `by`; `None` when it is not open.
pub(crate) async fn release(
    tx: &mut TenantTx,
    by: Uuid,
    asked: &Asked,
    reason: &str,
) -> Result<Option<Released>, ApiError> {
    let row: Option<(Uuid, String, Option<Uuid>, Uuid)> = sqlx::query_as(
        "UPDATE pipeline_datasets SET policy_block = ( \
             SELECT jsonb_agg(CASE \
                 WHEN e->>'source' = $2::uuid::text AND e->>'id' = $3::uuid::text \
                      AND e->>'released_at' IS NULL \
                 THEN e || jsonb_build_object('released_at', clock_timestamp(), 'released_by', $4::uuid, \
                                              'reason', $5::text) \
                 ELSE e END ORDER BY at) \
             FROM jsonb_array_elements(policy_block) WITH ORDINALITY AS x(e, at)) \
         WHERE id = $1 AND EXISTS ( \
             SELECT 1 FROM jsonb_array_elements(policy_block) e \
             WHERE e->>'source' = $2::uuid::text AND e->>'id' = $3::uuid::text \
               AND e->>'released_at' IS NULL) \
         RETURNING pipeline_id, name, table_id, (SELECT (e->>'policy')::uuid \
             FROM jsonb_array_elements(policy_block) e WHERE e->>'id' = $3::uuid::text)",
    )
    .bind(asked.dataset)
    .bind(asked.source)
    .bind(asked.block)
    .bind(by)
    .bind(reason)
    .fetch_optional(&mut **tx)
    .await
    .map_err(db)?;
    Ok(row.map(|(pipeline, name, table, policy)| Released {
        pipeline,
        name,
        table,
        policy,
    }))
}

/// The audit object of a dataset: its table, or its pipeline while it has none.
pub(crate) fn audited(pipeline: Uuid, table: Option<Uuid>) -> (&'static str, String) {
    match table {
        Some(table) => ("table", TableId::from_uuid(table).to_string()),
        None => ("pipeline", PipelineId::from_uuid(pipeline).to_string()),
    }
}

async fn record(
    tx: &mut TenantTx,
    by: Uuid,
    (pipeline, name, table): (Uuid, &str, Option<Uuid>),
    hit: &Hit,
) -> Result<(), ApiError> {
    let (kind, id) = audited(pipeline, table);
    let source = TableId::from_uuid(hit.source).to_string();
    let policy = TagPolicyId::from_uuid(hit.policy).to_string();
    let details = [("policy", policy.as_str()), ("source", source.as_str())];
    let on = Changed {
        table: RecordTable::Workspace,
        object: Object {
            kind,
            id: Some(&id),
            name: Some(name),
        },
        changes: &[],
        details: &details,
        compute_id: None,
    };
    record_for(tx, by, "view.policy_blocked", &on).await
}

/// The open entries of the datasets that write or wrote the table at the end of `path`: (source, policy), each once.
/// None for any other object.
pub(crate) async fn open(
    tx: &mut TenantTx,
    path: &[Node],
) -> Result<BTreeSet<(Uuid, Uuid)>, StoreError> {
    let Some(table) = path
        .last()
        .filter(|n| n.kind == NodeKind::Table)
        .and_then(|n| Uuid::parse_str(&n.id).ok())
    else {
        return Ok(BTreeSet::new());
    };
    let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT (e->>'source')::uuid, (e->>'policy')::uuid \
         FROM pipeline_datasets d CROSS JOIN LATERAL jsonb_array_elements(d.policy_block) e \
         WHERE d.policy_block <> '[]'::jsonb AND (d.table_id = $1 OR $1 = ANY(d.former_table_ids)) \
           AND e->>'released_at' IS NULL",
    )
    .bind(table)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.into_iter().collect())
}

/// The path of the table `table` from the workspace down; `None` when it, its schema or its catalog is dropped.
pub(crate) async fn table_path(
    tx: &mut TenantTx,
    workspace: Uuid,
    table: Uuid,
) -> Result<Option<Vec<Node>>, StoreError> {
    let row: Option<(Uuid, Uuid, Uuid, Uuid, String, Uuid)> = sqlx::query_as(
        "SELECT o.owner_id, s.id, s.owner_id, c.id, c.kind, c.owner_id \
         FROM objects o JOIN schemas s ON s.id = o.schema_id JOIN catalogs c ON c.id = s.catalog_id \
         WHERE o.id = $1 AND o.kind = 'table' AND o.state = 'live' AND o.deleted_at IS NULL AND s.deleted_at IS NULL AND c.deleted_at IS NULL",
    )
    .bind(table)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.map(
        |(owner, schema, schema_owner, catalog, kind, catalog_owner)| {
            let node = |kind, id: Uuid, owner| Node {
                kind,
                id: id.to_string(),
                owner: Some(owner),
            };
            let catalog_kind = if kind == "foreign" {
                NodeKind::ForeignCatalog
            } else {
                NodeKind::Catalog
            };
            vec![
                workspace_node(workspace),
                node(catalog_kind, catalog, catalog_owner),
                node(NodeKind::Schema, schema, schema_owner),
                node(NodeKind::Table, table, owner),
            ]
        },
    ))
}

/// Whether a grant or ownership gives `principal` `READ` on the last object of `path`; being an admin of the
/// organization does not.
pub(crate) async fn granted(
    tx: &mut TenantTx,
    workspace: Uuid,
    principal: Uuid,
    path: &[Node],
) -> Result<bool, StoreError> {
    let mut read = read_in(tx, workspace, principal, &[path]).await?;
    read.subject.org_admin = false;
    Ok(read.decide(workspace, path, Verb::Read).outcome == Outcome::Allowed)
}
