// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! The graph of the deployed version of a pipeline, as far as the caller may see it.

use std::collections::BTreeSet;

use krishiv_platform_api::{Caller, store_error};
use krishiv_platform_types::ApiError;
use uuid::Uuid;

use crate::{
    api::{GraphDataset, GraphRead, PipelineGraph},
    checks::internal,
    deploy::subject_of,
    pipelines::{Pipelines, Which},
    runs::live_plan,
    seams::{DatasetClass, Member},
};

/// The graph of `members`. `seen` names the datasets that the caller may see, `None` for every one. Someone who does
/// not see every dataset is not told the names of the tables outside the pipeline either.
fn drawn(version: u32, members: &[Member], seen: Option<&BTreeSet<String>>) -> PipelineGraph {
    let live: Vec<&Member> = members
        .iter()
        .filter(|m| m.class != DatasetClass::Removed)
        .collect();
    let known: BTreeSet<&str> = live.iter().map(|m| m.name.as_str()).collect();
    let shown = |name: &str| seen.is_none_or(|seen| seen.contains(name));
    let mut hidden = false;
    let mut datasets = Vec::with_capacity(live.len());
    for member in &live {
        if !shown(&member.name) {
            hidden = true;
            continue;
        }
        let mut reads = Vec::with_capacity(member.reads.len());
        for name in &member.reads {
            let dataset = known.contains(name.as_str());
            if if dataset { shown(name) } else { seen.is_none() } {
                reads.push(GraphRead {
                    name: name.clone(),
                    dataset,
                });
            } else {
                hidden = true;
            }
        }
        datasets.push(GraphDataset {
            name: member.name.clone(),
            kind: member.kind,
            reads,
        });
    }
    PipelineGraph {
        version,
        datasets,
        hidden,
    }
}

impl Pipelines {
    /// The graph of what is deployed.
    pub(crate) async fn graph(
        &self,
        caller: &Caller,
        ws: Uuid,
        pipeline: &str,
    ) -> Result<PipelineGraph, ApiError> {
        let mut tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let row = self
            .readable(&mut tx, caller, ws, pipeline, Which::Live)
            .await?;
        let (version, plan) = live_plan(&mut tx, row.id).await?;
        let changes = self.may(caller, "write", ws, row.owner).await?
            || self.holds(caller, "manage", ws).await?;
        let seen = if changes {
            None
        } else if let Ok(deploys) = self.deploys() {
            let names: Vec<String> = plan.run.members.iter().map(|m| m.name.clone()).collect();
            let subject = subject_of(caller.org_id, ws, &row);
            let seen = deploys
                .tables
                .visible(&mut tx, caller, &subject, &names)
                .await?;
            Some(seen.into_iter().collect())
        } else {
            Some(BTreeSet::new())
        };
        tx.rollback().await.map_err(store_error)?;
        let number = u32::try_from(version.number)
            .map_err(|_| internal("a pipeline version has a number below zero"))?;
        Ok(drawn(number, &plan.run.members, seen.as_ref()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::seams::DatasetKind;

    fn member(name: &str, class: DatasetClass, reads: &[&str]) -> Member {
        Member {
            name: name.to_owned(),
            kind: DatasetKind::MaterializedView,
            class,
            operators_match: true,
            reasons: Vec::new(),
            lints: Vec::new(),
            columns: Vec::new(),
            reads: reads.iter().map(|read| (*read).to_owned()).collect(),
            user_code: false,
            check_actions: Vec::new(),
            checks: Vec::new(),
            auto_cdc: false,
            connections: Vec::new(),
            changes: Vec::new(),
        }
    }

    fn members() -> Vec<Member> {
        vec![
            member("raw", DatasetClass::Unchanged, &["lake.sales.orders"]),
            member("daily", DatasetClass::Unchanged, &["raw", "lake.hr.people"]),
            member("gone", DatasetClass::Removed, &["raw"]),
        ]
    }

    fn lines(graph: &PipelineGraph) -> Vec<(&str, Vec<(&str, bool)>)> {
        graph
            .datasets
            .iter()
            .map(|d| {
                let reads = d.reads.iter().map(|r| (r.name.as_str(), r.dataset));
                (d.name.as_str(), reads.collect())
            })
            .collect()
    }

    #[test]
    fn the_whole_graph_leaves_out_what_was_removed() {
        let graph = drawn(3, &members(), None);
        assert_eq!(graph.version, 3);
        assert!(!graph.hidden);
        assert_eq!(
            lines(&graph),
            [
                ("raw", vec![("lake.sales.orders", false)]),
                ("daily", vec![("raw", true), ("lake.hr.people", false)]),
            ]
        );
    }

    #[test]
    fn a_reader_sees_neither_hidden_datasets_nor_sources() {
        let seen = BTreeSet::from(["daily".to_owned()]);
        let graph = drawn(3, &members(), Some(&seen));
        assert!(graph.hidden);
        assert_eq!(lines(&graph), [("daily", vec![])]);
    }
}
