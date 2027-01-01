// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! What a copy builds: the datasets that differ from production with everything that reads them, or
//! the ones its owner chose, each in a schema of the copy.
//!
//! The copy's files name the same datasets as its source. The engine makes the graph of those files
//! as if they were the source's next version, so it is the engine that says what changed. The
//! graph's definition is then rewritten: what the copy builds gets the copy's names, everything else
//! is read from production. That is done for every deploy and check of a copy, not only the first.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use krishiv_platform_api::Caller;
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{ApiError, ErrorCode};
use serde::{Deserialize, Serialize};
use serde_json::{Map, json};
use sqlx::Row as _;
use uuid::Uuid;

use super::diff::{Copied, CopiedDataset};
use super::names::schema_name;
use crate::checks::{internal, sql_error};
use crate::deploy::{DEPLOY_UNAVAILABLE, Deploys, subject_of};
use crate::pipelines::{Pipelines, by_id};
use crate::plan::supported;
use crate::project::{Files, move_storage};
use crate::rewrite::{self, Refusal, SqlParser, TableName};
use crate::seams::{
    CopyGraphs, CopyTargets, DatasetClass, DatasetKind, DryRun, GraphProblem, Member,
    RegisteredGraph, Subject,
};
use crate::storage::StorageUri;

/// The class of a copy whose datasets cannot all be built apart from production.
pub const NOT_COPYABLE: &str = "KRISHIV_PIPELINE_NOT_COPYABLE";
/// The class of a deploy of a copy that would build nothing.
pub const NOTHING_TO_BUILD: &str = "KRISHIV_PIPELINE_COPY_EMPTY";
/// The most bytes of a graph's definition that is rewritten.
const MAX_GRAPH_BYTES: usize = 32 << 20;

/// What rewrites the definition of a graph: where it comes from and goes to, and what reads its SQL.
#[derive(Clone)]
pub(crate) struct Copying {
    pub(crate) graphs: Arc<dyn CopyGraphs>,
    pub(crate) parser: Arc<dyn SqlParser + Send + Sync>,
    pub(crate) targets: Arc<dyn CopyTargets>,
}

/// The datasets a copy builds, as they were chosen.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Selection {
    /// Names, each with a `+` at its end for everything that reads it too. None: what differs from production.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) datasets: Vec<String>,
    /// Every dataset.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) full: bool,
}

impl Selection {
    /// Whether the datasets are those that differ from production.
    pub(crate) fn is_changes(&self) -> bool {
        self.datasets.is_empty() && !self.full
    }
}

/// How much of each production table a copy reads.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Sampled {
    pub(crate) percent: f64,
}

/// What a copy was made from.
pub(crate) struct Origin {
    source: Subject,
    label: String,
    selection: Selection,
    sampled: Option<Sampled>,
}

/// Where the pipeline `id` was copied from, `None` for one that is no copy.
pub(crate) async fn origin(
    tx: &mut TenantTx,
    subject: &Subject,
) -> Result<Option<Origin>, ApiError> {
    let row =
        sqlx::query("SELECT copy_of, copy_label, selection, sampled FROM pipelines WHERE id = $1")
            .bind(subject.pipeline_id)
            .fetch_one(&mut **tx)
            .await
            .map_err(sql_error)?;
    let Some(of) = row
        .try_get::<Option<Uuid>, _>("copy_of")
        .map_err(sql_error)?
    else {
        return Ok(None);
    };
    let source = by_id(tx, of).await?;
    let selection: sqlx::types::Json<Selection> = row.try_get("selection").map_err(sql_error)?;
    let sampled: Option<sqlx::types::Json<Sampled>> = row.try_get("sampled").map_err(sql_error)?;
    Ok(Some(Origin {
        source: subject_of(subject.org_id, subject.workspace_id, &source),
        label: row.try_get("copy_label").map_err(sql_error)?,
        selection: selection.0,
        sampled: sampled.map(|sampled| sampled.0),
    }))
}

impl Pipelines {
    /// These pipelines with what rewrites the graph of a copy. Without it no copy can be made.
    #[must_use]
    pub fn with_copying(
        mut self,
        graphs: Arc<dyn CopyGraphs>,
        parser: Arc<dyn SqlParser + Send + Sync>,
        targets: Arc<dyn CopyTargets>,
    ) -> Self {
        self.copying = Some(Copying {
            graphs,
            parser,
            targets,
        });
        self
    }

    pub(crate) fn copying(&self) -> Result<&Copying, ApiError> {
        self.copying.as_ref().ok_or_else(|| {
            ApiError::new(
                ErrorCode::Conflict,
                "This installation cannot copy pipelines yet.",
            )
            .with_class(DEPLOY_UNAVAILABLE, None)
        })
    }

    /// The dry run of the copy `subject` with `files`: only what it builds, under the copy's names, and how that
    /// stands to production.
    pub(crate) async fn copy_run(
        &self,
        deploys: &Deploys,
        caller: &Caller,
        subject: &Subject,
        files: &Files,
        origin: &Origin,
    ) -> Result<(DryRun, Copied), ApiError> {
        let Copying { graphs, parser, .. } = self.copying()?;
        let mut own = files.clone();
        let folder = StorageUri::parse(&origin.source.storage)
            .map_err(|_| internal("the folder of a pipeline is not a storage address"))?;
        move_storage(&mut own, &folder)?;
        let mut whole = deploys.engine.dry_run(caller, &origin.source, &own).await?;
        supported(&whole)?;
        // A check file may name any dataset of the pipeline, also one that the copy does not build.
        crate::expectations::attach(&own, &mut whole.members)?;
        let graph = graphs
            .registered(caller, &origin.source, &whole.graph)
            .await?;
        if graph.commands.iter().map(Vec::len).sum::<usize>() > MAX_GRAPH_BYTES {
            return Err(refused(&[problem(
                None,
                "The pipeline's definition is too large to copy.",
            )]));
        }
        let built = chosen(&whole.members, &origin.selection, &graph)?;
        let datasets: Vec<(TableName, TableName)> = built
            .iter()
            .map(|member| {
                let name = full(&member.name, &graph)?;
                let schema = schema_name(&name.schema, &origin.label, origin.source.pipeline_id);
                let copy = TableName::new(&name.catalog, &schema, &name.table);
                Ok((name, copy))
            })
            .collect::<Result<_, ApiError>>()?;
        let mut checks: BTreeMap<TableName, Vec<crate::Check>> = datasets
            .iter()
            .zip(&built)
            .map(|((_, copy), member)| (copy.key(), member.checks.clone()))
            .collect();
        let mut origins: BTreeMap<TableName, (String, DatasetClass)> = datasets
            .iter()
            .zip(&built)
            .map(|((_, copy), member)| (copy.key(), (member.name.clone(), member.class)))
            .collect();
        let mut stands: Vec<CopiedDataset> = whole
            .members
            .iter()
            // `has_table` says no for every removed dataset.
            .filter(|member| {
                member.class == DatasetClass::Removed
                    && matches!(
                        member.kind,
                        DatasetKind::MaterializedView | DatasetKind::StreamingTable
                    )
            })
            .map(|member| CopiedDataset {
                name: None,
                of: member.name.clone(),
                change: member.class,
            })
            .collect();
        let ask = rewrite::Ask {
            catalog: graph.catalog.clone(),
            schema: graph.schema.clone(),
            datasets,
            sample: origin
                .sampled
                .as_ref()
                .map(|sampled| sampled.percent / 100.0),
            allow_code: false,
        };
        let (commands, parser) = (graph.commands.clone(), Arc::clone(parser));
        let copied = tokio::task::spawn_blocking(move || rewrite::copy(&commands, &ask, &*parser))
            .await
            .map_err(|_| internal("the rewrite of a pipeline's definition ended early"))?
            .map_err(|refusals| refused(&refusals.iter().map(of_refusal).collect::<Vec<_>>()))?;
        let mut run = graphs.register(caller, subject, &copied.commands).await?;
        supported(&run)?;
        for member in &mut run.members {
            if member.class == DatasetClass::Removed {
                continue;
            }
            // The last look before anything is written: a copy writes to its own tables and nowhere else.
            let outside = member.kind == DatasetKind::Sink || !member.connections.is_empty();
            let own = if member.has_table() {
                let key = full(&member.name, &graph)?.key();
                if let Some((of, change)) = origins.remove(&key) {
                    stands.push(CopiedDataset {
                        name: Some(member.name.clone()),
                        of,
                        change,
                    });
                }
                checks.remove(&key)
            } else {
                Some(Vec::new())
            };
            match own {
                Some(own) if !outside => member.checks = own,
                _ => return Err(internal("the graph of a copy writes outside the copy")),
            }
        }
        if !checks.is_empty() {
            return Err(internal("the graph of a copy misses a dataset"));
        }
        stands.sort_by(|a, b| a.of.cmp(&b.of));
        let copied = Copied {
            compared_with: whole.compared_with,
            datasets: stands,
        };
        Ok((run, copied))
    }
}

/// The schemas that `run` writes to, each as its catalog and its name.
pub(crate) fn schemas(run: &DryRun) -> Result<BTreeSet<(String, String)>, ApiError> {
    run.members
        .iter()
        .filter(|member| member.has_table())
        .map(|member| {
            TableName::parse(&member.name)
                .map(|name| (name.catalog, name.schema))
                .ok_or_else(|| internal("a dataset of a copy has no full name"))
        })
        .collect()
}

/// The full name that `name` means in the graph.
fn full(name: &str, graph: &RegisteredGraph) -> Result<TableName, ApiError> {
    TableName::within(name, &graph.catalog, &graph.schema)
        .ok_or_else(|| internal("a dataset has a name that is no table's"))
}

fn problem(dataset: Option<&str>, message: impl Into<String>) -> GraphProblem {
    GraphProblem {
        message: message.into(),
        class: None,
        file: None,
        line: None,
        column: None,
        dataset: dataset.map(str::to_owned),
    }
}

fn of_refusal(refusal: &Refusal) -> GraphProblem {
    match &refusal.dataset {
        Some(name) => {
            let name = name.to_string();
            problem(
                Some(&name),
                format!("The dataset `{name}` {}.", refusal.reason),
            )
        }
        None => problem(
            None,
            format!("The pipeline cannot be copied: {}.", refusal.reason),
        ),
    }
}

fn refused(problems: &[GraphProblem]) -> ApiError {
    let message = match problems {
        [only] => only.message.clone(),
        _ => format!("{} datasets cannot be built in a copy.", problems.len()),
    };
    let mut facts = Map::new();
    facts.insert("problems".to_owned(), json!(problems));
    ApiError::unprocessable(message)
        .with_class(NOT_COPYABLE, None)
        .with_hint("Choose the datasets to build with `select`, without the ones named here.")
        .with_facts(facts)
}

/// The members that the copy builds, in the order of the graph.
fn chosen<'a>(
    members: &'a [Member],
    selection: &Selection,
    graph: &RegisteredGraph,
) -> Result<Vec<&'a Member>, ApiError> {
    let members: Vec<&Member> = members
        .iter()
        .filter(|member| member.class != DatasetClass::Removed)
        .collect();
    let mut at = BTreeMap::new();
    for (index, member) in members.iter().enumerate() {
        at.insert(full(&member.name, graph)?.key(), index);
    }
    // What each member reads of the graph, and what reads it.
    let mut inputs = vec![BTreeSet::new(); members.len()];
    let mut readers = vec![BTreeSet::new(); members.len()];
    for (index, member) in members.iter().enumerate() {
        for read in &member.reads {
            let name = TableName::within(read, &graph.catalog, &graph.schema);
            if let Some(&input) = name.and_then(|name| at.get(&name.key())) {
                inputs[index].insert(input);
                readers[input].insert(index);
            }
        }
    }

    let mut taken = BTreeSet::new();
    let mut spread = Vec::new();
    if selection.full {
        taken.extend(0..members.len());
    } else if selection.datasets.is_empty() {
        spread.extend((0..members.len()).filter(|&i| members[i].class != DatasetClass::Unchanged));
    } else {
        for text in &selection.datasets {
            let (name, with_readers) = match text.strip_suffix('+') {
                Some(name) => (name, true),
                None => (text.as_str(), false),
            };
            let index = named(name, &members, graph)?;
            if with_readers {
                spread.push(index);
            } else {
                taken.insert(index);
            }
        }
    }
    let mut seen = BTreeSet::new();
    while let Some(index) = spread.pop() {
        if seen.insert(index) {
            spread.extend(&readers[index]);
        }
    }
    taken.extend(seen);
    taken.retain(|&index| members[index].has_table());
    if taken.is_empty() {
        return Err(ApiError::new(
            ErrorCode::Conflict,
            "This copy has nothing to build: no dataset differs from production.",
        )
        .with_class(NOTHING_TO_BUILD, None)
        .with_hint("Change a dataset, or choose datasets with `select` when you make the copy."));
    }

    let mut problems = Vec::new();
    for &index in &taken {
        if let Some(why) = outward(index, &members, &inputs) {
            let name = &members[index].name;
            problems.push(problem(Some(name), format!("The dataset `{name}` {why}.")));
        }
    }
    if !problems.is_empty() {
        return Err(refused(&problems));
    }
    Ok(taken.into_iter().map(|index| members[index]).collect())
}

/// Why the member at `index` can reach past the copy, by itself or through a view that it reads.
fn outward(index: usize, members: &[&Member], inputs: &[BTreeSet<usize>]) -> Option<&'static str> {
    let mut seen = BTreeSet::new();
    let mut open = vec![index];
    while let Some(index) = open.pop() {
        if !seen.insert(index) {
            continue;
        }
        if !members[index].connections.is_empty() {
            return Some("uses a connection, and a copy may use none");
        }
        if members[index].user_code {
            return Some(
                "runs code that the platform cannot look into, which could change production",
            );
        }
        open.extend(
            inputs[index]
                .iter()
                .filter(|&&input| members[input].kind == DatasetKind::TemporaryView),
        );
    }
    None
}

/// The place of the one member that `text` names: in full, as the graph has it, or by its last part.
fn named(text: &str, members: &[&Member], graph: &RegisteredGraph) -> Result<usize, ApiError> {
    let whole = TableName::within(text, &graph.catalog, &graph.schema).map(|name| name.key());
    let mut short = Vec::new();
    for (index, member) in members.iter().enumerate() {
        let name = full(&member.name, graph)?.key();
        if whole.as_ref() == Some(&name) {
            return Ok(index);
        }
        if name.table == text.to_lowercase() {
            short.push(index);
        }
    }
    let why = match short.as_slice() {
        [only] => return Ok(*only),
        [] => format!("The pipeline has no dataset `{text}`."),
        _ => format!("More than one dataset is called `{text}`: give its full name."),
    };
    Err(ApiError::unprocessable(why.clone())
        .with_class(NOT_COPYABLE, None)
        .with_facts({
            let mut facts = Map::new();
            facts.insert("problems".to_owned(), json!([problem(Some(text), why)]));
            facts
        }))
}

#[cfg(test)]
mod tests {
    use proptest::collection::vec;
    use proptest::prelude::*;

    use super::*;

    fn graph() -> RegisteredGraph {
        RegisteredGraph {
            commands: Vec::new(),
            catalog: "main".to_owned(),
            schema: "sales".to_owned(),
        }
    }

    /// The dataset `d<index>`, which reads the ones before it that `reads` names.
    fn member(index: usize, view: bool, class: DatasetClass, reads: &[bool]) -> Member {
        Member {
            name: format!("main.sales.d{index}"),
            kind: if view {
                DatasetKind::TemporaryView
            } else {
                DatasetKind::MaterializedView
            },
            class,
            operators_match: true,
            reasons: Vec::new(),
            lints: Vec::new(),
            columns: Vec::new(),
            // Names as a file may give them: in full, or in the graph's own schema and any case.
            reads: (0..index)
                .filter(|&input| reads.get(input).copied().unwrap_or_default())
                .map(|input| match input % 3 {
                    0 => format!("main.sales.d{input}"),
                    1 => format!("d{input}"),
                    _ => format!("SALES.D{input}"),
                })
                .chain(["main.raw.other".to_owned()])
                .collect(),
            user_code: false,
            check_actions: Vec::new(),
            checks: Vec::new(),
            auto_cdc: false,
            connections: Vec::new(),
        }
    }

    prop_compose! {
        /// A graph without a cycle, and which datasets of it differ from production.
        fn members()(
            all in vec((any::<bool>(), any::<bool>(), vec(prop::bool::weighted(0.3), 12)), 1..12)
        ) -> Vec<Member> {
            all.iter()
                .enumerate()
                .map(|(index, (view, changed, reads))| {
                    let class = if *changed {
                        DatasetClass::DefinitionChanged
                    } else {
                        DatasetClass::Unchanged
                    };
                    member(index, *view, class, reads)
                })
                .collect()
        }
    }

    /// Whether what `reader` is made from has `from` in it, looked up the plain way: from the reader back.
    fn comes_from(members: &[Member], reader: usize, from: usize) -> bool {
        reader == from
            || (0..reader).any(|input| {
                let ends = format!("d{input}");
                members[reader]
                    .reads
                    .iter()
                    .any(|read| read.to_lowercase().rsplit('.').next() == Some(ends.as_str()))
                    && comes_from(members, input, from)
            })
    }

    fn names(built: &[&Member]) -> Vec<String> {
        built.iter().map(|member| member.name.clone()).collect()
    }

    /// The tables of `members` for which `built` holds.
    fn tables(members: &[Member], built: impl Fn(usize) -> bool) -> Vec<String> {
        members
            .iter()
            .enumerate()
            .filter(|(index, member)| member.has_table() && built(*index))
            .map(|(_, member)| member.name.clone())
            .collect()
    }

    /// `chosen` answers `expected`, or that there is nothing to build where that is empty.
    fn check(members: &[Member], selection: &Selection, expected: &[String]) {
        match chosen(members, selection, &graph()) {
            Ok(built) => assert_eq!(names(&built), expected),
            Err(error) => {
                assert_eq!(error.class(), Some(NOTHING_TO_BUILD));
                assert!(expected.is_empty(), "not built: {expected:?}");
            }
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::default() })]

        #[test]
        fn a_copy_builds_what_changed_and_everything_after_it(members in members()) {
            let changed: Vec<usize> = (0..members.len())
                .filter(|&index| members[index].class != DatasetClass::Unchanged)
                .collect();
            let expected = tables(&members, |index| {
                changed.iter().any(|&from| comes_from(&members, index, from))
            });
            check(&members, &Selection::default(), &expected);
        }

        #[test]
        fn a_choice_builds_what_it_names(members in members(), at in any::<prop::sample::Index>()) {
            let at = at.index(members.len());
            for (text, after) in [(format!("d{at}"), false), (format!("main.sales.D{at}+"), true)] {
                let selection = Selection { datasets: vec![text], full: false };
                let expected = tables(&members, |index| {
                    index == at || (after && comes_from(&members, index, at))
                });
                check(&members, &selection, &expected);
            }
            let full = Selection { datasets: Vec::new(), full: true };
            check(&members, &full, &tables(&members, |_| true));
        }

        #[test]
        fn a_change_that_no_dataset_sees_builds_nothing(members in members()) {
            let same: Vec<Member> = members
                .into_iter()
                .map(|member| Member { class: DatasetClass::Unchanged, ..member })
                .collect();
            check(&same, &Selection::default(), &[]);
        }
    }
}
