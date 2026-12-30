// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! `GET /pipelines/{copy}/diff`: how what a copy built differs from production.
//!
//! A dataset is in it only for a reader who may read both its tables, and the answer always says so: it never tells
//! that something was left out. It holds names, types and row counts, never values.

use std::collections::BTreeMap;

use krishiv_platform_api::{Caller, store_error};
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{ApiError, ErrorCode, PipelineId, PlatformId as _};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::not_a_copy;
use crate::api::{ColumnChange, ColumnDiff, DatasetDiff, PipelineDiff, RowCounts};
use crate::checks::internal;
use crate::pipelines::{Pipelines, Which};
use crate::runs::{NOT_DEPLOYED, live_plan};
use crate::seams::{DatasetClass, DatasetColumn, Member, Tables};

/// What every diff says, whether or not something was left out of it.
const NOTE: &str = "Datasets you may not read are not listed.";

/// How the datasets of a copy's version stand to production's, as they were when that version was checked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Copied {
    /// The engine's version of the source that the files were compared with.
    pub(crate) compared_with: Option<u64>,
    /// The datasets with a table that the copy builds, and those that its files no longer have.
    pub(crate) datasets: Vec<CopiedDataset>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CopiedDataset {
    /// Its name in the copy; `None` for one that the copy's files no longer have.
    pub(crate) name: Option<String>,
    /// Its name in production.
    pub(crate) of: String,
    pub(crate) change: DatasetClass,
}

impl Pipelines {
    /// The differences between what the copy `pipeline` has deployed and what its source has.
    pub(crate) async fn diff(
        &self,
        caller: &Caller,
        ws: Uuid,
        pipeline: &str,
    ) -> Result<PipelineDiff, ApiError> {
        let mut tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let row = self
            .readable(&mut tx, caller, ws, pipeline, Which::Live)
            .await?;
        let Some(copy) = row.copy else {
            return Err(not_a_copy());
        };
        let tables = &*self.deploys()?.tables;
        let (_, mine) = live_plan(&mut tx, row.id).await?;
        let copied = mine
            .copied
            .ok_or_else(|| internal("a version of a copy does not say what it was copied from"))?;
        let (production, theirs) = live_plan(&mut tx, copy.of).await.map_err(|e| {
            if e.code() == ErrorCode::Conflict {
                ApiError::new(
                    ErrorCode::Conflict,
                    "The pipeline that this is a copy of is not deployed.",
                )
                .with_class(NOT_DEPLOYED, None)
            } else {
                e
            }
        })?;
        let (mine, theirs) = (by_name(&mine.run.members), by_name(&theirs.run.members));
        let sampled = copy.sample()?;
        let mut datasets = Vec::new();
        for dataset in &copied.datasets {
            let sides = Sides {
                copy: dataset.name.as_deref().and_then(|name| mine.get(name)),
                production: theirs.get(dataset.of.as_str()),
            };
            if let Some(found) = sides
                .compared(tables, &mut tx, caller, dataset, sampled.is_none())
                .await?
            {
                datasets.push(found);
            }
        }
        tx.rollback().await.map_err(store_error)?;
        Ok(PipelineDiff {
            of: PipelineId::from_uuid(copy.of).to_string(),
            production_moved: production.engine_version != copied.compared_with,
            sampled,
            note: NOTE.to_owned(),
            datasets,
        })
    }
}

fn by_name(members: &[Member]) -> BTreeMap<&str, &Member> {
    members
        .iter()
        .filter(|member| member.has_table() && member.class != DatasetClass::Removed)
        .map(|member| (member.name.as_str(), member))
        .collect()
}

/// One dataset in the copy and in production, `None` where it is not.
struct Sides<'a> {
    copy: Option<&'a &'a Member>,
    production: Option<&'a &'a Member>,
}

impl Sides<'_> {
    /// The difference, or `None` when there is no such dataset or `caller` may not read each table it has.
    async fn compared(
        &self,
        tables: &dyn Tables,
        tx: &mut TenantTx,
        caller: &Caller,
        dataset: &CopiedDataset,
        count: bool,
    ) -> Result<Option<DatasetDiff>, ApiError> {
        let names =
            [self.copy, self.production].map(|side| side.map(|member| member.name.as_str()));
        if names == [None, None] {
            return Ok(None);
        }
        for name in names.into_iter().flatten() {
            let rights = tables.rights(tx, caller, name).await?;
            if !rights.is_some_and(|rights| rights.select) {
                return Ok(None);
            }
        }
        let rows = if count {
            counted(tables, tx, caller, names).await?
        } else {
            None
        };
        let columns = match (self.copy, self.production) {
            (Some(copy), Some(production)) => columns(&copy.columns, &production.columns),
            _ => Vec::new(),
        };
        Ok(Some(DatasetDiff {
            name: dataset.of.clone(),
            copy: names[0].map(str::to_owned),
            change: dataset.change,
            columns,
            rows,
        }))
    }
}

/// The rows of each table in `names`, or nothing at all when one of them has no count for `caller`: a single number
/// beside a missing one would tell which table limits them.
async fn counted(
    tables: &dyn Tables,
    tx: &mut TenantTx,
    caller: &Caller,
    names: [Option<&str>; 2],
) -> Result<Option<RowCounts>, ApiError> {
    let mut counts = [None, None];
    for (count, name) in counts.iter_mut().zip(names) {
        if let Some(name) = name {
            *count = tables.rows(tx, caller, name).await?;
            if count.is_none() {
                return Ok(None);
            }
        }
    }
    let [copy, production] = counts;
    Ok(Some(RowCounts { copy, production }))
}

/// The columns that only one side has or that have another type, by name.
fn columns(copy: &[DatasetColumn], production: &[DatasetColumn]) -> Vec<ColumnDiff> {
    let mut sides: BTreeMap<&str, [Option<&DatasetColumn>; 2]> = BTreeMap::new();
    for column in copy {
        sides.entry(&column.name).or_default()[0] = Some(column);
    }
    for column in production {
        sides.entry(&column.name).or_default()[1] = Some(column);
    }
    sides
        .into_iter()
        .filter_map(|(name, sides)| {
            let [copy, production] = sides.map(|side| side.map(|column| column.data_type.clone()));
            let change = match (&copy, &production) {
                (Some(copy), Some(production)) if copy == production => return None,
                (_, None) => ColumnChange::Added,
                (None, _) => ColumnChange::Removed,
                _ => ColumnChange::TypeChanged,
            };
            Some(ColumnDiff {
                name: name.to_owned(),
                change,
                copy_type: copy,
                production_type: production,
            })
        })
        .collect()
}
