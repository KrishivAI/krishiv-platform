// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! LI-1c: the lineage graph and the impact of a change, as far as the reader may see.
//!
//! `lineage_walk` walks; here is what it walks over (`lineage_edges` and `lineage_view_edges`)
//! and the routes. Who sees what is asked of [`LineageSight`], which the server answers from the catalog and the
//! grants: this module does not depend on either.
//!
//! A node the reader may not see is in no answer: not its id, its name, or how many there are.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use axum::Extension;
use axum::extract::{Path, RawQuery};
use axum::response::IntoResponse;
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Audit, Caller, Credential, HttpError, Method, MountError,
    RouteEntry, TextParam, store_error, time_text,
};
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_types::ApiError;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::lineage::coverage;
use crate::lineage_walk::{Direction, Graph, Limits, Walked, walk};
use crate::queries::{bad_field, signed_in, workspace_of};
use crate::view_lineage::incomplete_views;

mod used_by;

pub use used_by::{
    LINEAGE_USED_BY, LineageIncompleteDefinition, LineageUse, LineageUsedByAnswer,
    LineageUsedByCoverage, UsedByQuery,
};

/// The depth of a graph when the request names none.
const DEFAULT_DEPTH: u32 = 3;
/// The deepest walk, and the depth of an impact answer.
const MAX_DEPTH: u32 = 10;
/// What every impact answer says.
const UNSEEN_NOTICE: &str = "There may be effects on objects you cannot see.";

/// An object of the catalog that lineage names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectKind {
    /// A table or a view: lineage does not tell them apart.
    Table,
    /// A volume.
    Volume,
}

/// A node to decide about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeRef {
    /// Its key, under which the answer names it.
    pub key: String,
    /// What it is.
    pub kind: ObjectKind,
    /// Its id in the catalog.
    pub id: Uuid,
}

/// What the reader is told of a node it may see.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    /// `table`, `view`, `materialized_view`, `streaming_table`, `metric_view` or `volume`.
    pub kind: String,
    /// Its full name now; none for a dropped object.
    pub name: Option<String>,
    /// Whether the object is gone.
    pub dropped: bool,
}

/// The answer of [`LineageSight`], to be awaited.
pub type SightFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, ApiError>> + Send + 'a>>;

/// Who may see which node, asked at the time of the read.
pub trait LineageSight: Send + Sync + 'static {
    /// Of `nodes`, those the caller may see, by key. A dropped object is seen by workspace admins only.
    fn nodes<'a>(
        &'a self,
        caller: Caller,
        workspace: Uuid,
        nodes: &'a [NodeRef],
    ) -> SightFuture<'a, BTreeMap<String, Seen>>;

    /// Of `views`, those whose definition the caller may read.
    fn definitions<'a>(
        &'a self,
        caller: Caller,
        workspace: Uuid,
        views: &'a [Uuid],
    ) -> SightFuture<'a, BTreeSet<Uuid>>;
}

/// A node's key, `<kind>:<id>[:<sha256>][@<branch>]`, read apart. A path or outside node has no object to decide
/// about, so it is nobody's to see.
fn node_ref(key: &str) -> Option<NodeRef> {
    let main = key.split('@').next().unwrap_or(key);
    let mut parts = main.split(':');
    let kind = match parts.next()? {
        "table" => ObjectKind::Table,
        "volume" => ObjectKind::Volume,
        _ => return None,
    };
    let id = parts.next()?.parse().ok()?;
    Some(NodeRef {
        key: key.to_owned(),
        kind,
        id,
    })
}

fn branch_of(key: &str) -> Option<&str> {
    key.split_once('@').map(|(_, branch)| branch)
}

/// Which edges a walk follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Walking {
    /// The graph as it is drawn. A view's definition edges are followed for a reader of the definition.
    Graph {
        /// Whether edges that only copies (`is_copy` runs) recorded are followed.
        copies: bool,
    },
    /// What a change would break: every definition edge, and no branch node.
    Impact,
}

/// An edge of `lineage_edges` or `lineage_view_edges`, with the names it was recorded under.
#[derive(sqlx::FromRow)]
struct EdgeRow {
    source_node: String,
    target_node: String,
    source_name: Option<String>,
    target_name: Option<String>,
}

/// The stored edges, as the walk reads them.
struct Stored<'a> {
    /// Each read has a transaction of its own: none is held while `sight` is asked, which reads for itself.
    store: &'a Store,
    sight: &'a dyn LineageSight,
    caller: Caller,
    workspace: Uuid,
    walking: Walking,
    /// What the reader is told of each node it may see.
    seen: BTreeMap<String, Seen>,
    /// The name each node was last recorded under, told for a dropped node.
    names: BTreeMap<String, String>,
}

impl Stored<'_> {
    async fn rows(
        &mut self,
        sql: &'static str,
        nodes: &[String],
    ) -> Result<Vec<EdgeRow>, ApiError> {
        let copies = matches!(
            self.walking,
            Walking::Graph { copies: true } | Walking::Impact
        );
        let mut tx = self
            .store
            .workspace(self.caller.org_id, self.workspace)
            .await
            .map_err(store_error)?;
        sqlx::query_as::<_, EdgeRow>(sql)
            .bind(self.caller.org_id)
            .bind(self.workspace)
            .bind(nodes)
            .bind(copies)
            .fetch_all(&mut *tx)
            .await
            .map_err(database_error)
    }

    async fn view_rows(
        &mut self,
        direction: Direction,
        nodes: &[String],
    ) -> Result<Vec<EdgeRow>, ApiError> {
        let query = match direction {
            Direction::Down => sqlx::query_as::<_, EdgeRow>(
                "SELECT source_node, 'table:' || view_id AS target_node, \
                        concat_ws('.', source_catalog, source_schema, source_object) AS source_name, \
                        NULL::text AS target_name \
                 FROM lineage_view_edges \
                 WHERE org_id = $1 AND workspace_id = $2 AND source_node = ANY($3)",
            )
            .bind(self.caller.org_id)
            .bind(self.workspace)
            .bind(nodes.to_vec()),
            Direction::Up => {
                // A view's node is its table key, without a branch.
                let views: Vec<Uuid> = nodes
                    .iter()
                    .filter(|key| branch_of(key).is_none())
                    .filter_map(|key| key.strip_prefix("table:")?.parse().ok())
                    .collect();
                if views.is_empty() {
                    return Ok(Vec::new());
                }
                sqlx::query_as::<_, EdgeRow>(
                    "SELECT source_node, 'table:' || view_id AS target_node, \
                            concat_ws('.', source_catalog, source_schema, source_object) AS source_name, \
                            NULL::text AS target_name \
                     FROM lineage_view_edges \
                     WHERE org_id = $1 AND workspace_id = $2 AND view_id = ANY($3)",
                )
                .bind(self.caller.org_id)
                .bind(self.workspace)
                .bind(views)
            }
        };
        let mut tx = self
            .store
            .workspace(self.caller.org_id, self.workspace)
            .await
            .map_err(store_error)?;
        let mut rows = query.fetch_all(&mut *tx).await.map_err(database_error)?;
        drop(tx);
        if let Walking::Graph { .. } = self.walking {
            let views: BTreeSet<Uuid> = rows
                .iter()
                .filter_map(|row| node_ref(&row.target_node).map(|node| node.id))
                .collect();
            if !views.is_empty() {
                let views: Vec<Uuid> = views.into_iter().collect();
                let read = self
                    .sight
                    .definitions(self.caller, self.workspace, &views)
                    .await?;
                rows.retain(|row| {
                    node_ref(&row.target_node).is_some_and(|node| read.contains(&node.id))
                });
            }
        }
        Ok(rows)
    }
}

impl Stored<'_> {
    /// Takes for each dropped node of `keys` the name it was last recorded under, from any edge of it, whichever way
    /// the request walks and whether it asks for copies: an edge the walk read may carry an older name. Returns the
    /// keys that an edge names: any id can be taken for a dropped object, so one that none names is unknown.
    async fn name_dropped(&mut self, keys: &[String]) -> Result<BTreeSet<String>, ApiError> {
        // A view's node is its table key, without a branch.
        let views: Vec<Uuid> = keys
            .iter()
            .filter(|key| branch_of(key).is_none())
            .filter_map(|key| key.strip_prefix("table:")?.parse().ok())
            .collect();
        let mut tx = self
            .store
            .workspace(self.caller.org_id, self.workspace)
            .await
            .map_err(store_error)?;
        let rows = sqlx::query_as::<_, (String, Option<String>)>(
            "SELECT DISTINCT ON (node) node, name FROM ( \
                 SELECT source_node AS node, source_name AS name, last_seen_at FROM lineage_edges \
                 WHERE org_id = $1 AND workspace_id = $2 AND source_node = ANY($3) \
                 UNION ALL \
                 SELECT target_node, target_name, last_seen_at FROM lineage_edges \
                 WHERE org_id = $1 AND workspace_id = $2 AND target_node = ANY($3) \
                 UNION ALL \
                 SELECT source_node, concat_ws('.', source_catalog, source_schema, source_object), NULL \
                 FROM lineage_view_edges WHERE org_id = $1 AND workspace_id = $2 AND source_node = ANY($3) \
                 UNION ALL \
                 SELECT 'table:' || view_id, NULL, NULL FROM lineage_view_edges \
                 WHERE org_id = $1 AND workspace_id = $2 AND view_id = ANY($4) \
             ) AS named \
             ORDER BY node, coalesce(name, '') = '', last_seen_at DESC NULLS LAST",
        )
        .bind(self.caller.org_id)
        .bind(self.workspace)
        .bind(keys)
        .bind(views)
        .fetch_all(&mut *tx)
        .await
        .map_err(database_error)?;
        let mut named = BTreeSet::new();
        for (node, name) in rows {
            if let Some(name) = name.filter(|name| !name.is_empty()) {
                self.names.insert(node.clone(), name);
            }
            named.insert(node);
        }
        Ok(named)
    }
}

impl Graph for Stored<'_> {
    async fn neighbours(
        &mut self,
        direction: Direction,
        nodes: &[String],
    ) -> Result<BTreeMap<String, BTreeSet<String>>, ApiError> {
        let sql = match direction {
            Direction::Down => {
                "SELECT source_node, target_node, source_name, target_name FROM lineage_edges \
                 WHERE org_id = $1 AND workspace_id = $2 AND source_node = ANY($3) AND ($4 OR has_original)"
            }
            Direction::Up => {
                "SELECT source_node, target_node, source_name, target_name FROM lineage_edges \
                 WHERE org_id = $1 AND workspace_id = $2 AND target_node = ANY($3) AND ($4 OR has_original)"
            }
        };
        let mut rows = self.rows(sql, nodes).await?;
        rows.extend(self.view_rows(direction, nodes).await?);
        let mut found: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for row in rows {
            if self.walking == Walking::Impact && branch_of(&row.target_node).is_some() {
                continue;
            }
            for (node, name) in [
                (&row.source_node, row.source_name),
                (&row.target_node, row.target_name),
            ] {
                if let Some(name) = name.filter(|name| !name.is_empty()) {
                    self.names.insert(node.clone(), name);
                }
            }
            let (from, to) = match direction {
                Direction::Down => (row.source_node, row.target_node),
                Direction::Up => (row.target_node, row.source_node),
            };
            found.entry(from).or_default().insert(to);
        }
        Ok(found)
    }

    async fn visible(&mut self, nodes: &[String]) -> Result<BTreeSet<String>, ApiError> {
        let refs: Vec<NodeRef> = nodes.iter().filter_map(|key| node_ref(key)).collect();
        if refs.is_empty() {
            return Ok(BTreeSet::new());
        }
        let seen = self.sight.nodes(self.caller, self.workspace, &refs).await?;
        let keys = seen.keys().cloned().collect();
        self.seen.extend(seen);
        Ok(keys)
    }
}

fn database_error(error: sqlx::Error) -> ApiError {
    store_error(StoreError::from(error))
}

/// A node of an answer.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct LineageGraphNode {
    /// The node's key, as `node` takes it.
    pub id: String,
    /// `table`, `view`, `materialized_view`, `streaming_table`, `metric_view` or `volume`.
    pub kind: String,
    /// Its full name; for a dropped object, the name it was last recorded under.
    pub name: Option<String>,
    /// The branch the node is of; absent for the main table.
    pub branch_id: Option<String>,
    /// Whether the object is gone.
    pub dropped: bool,
}

/// An edge of an answer: data goes from `source` to `target`.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct LineageGraphEdge {
    /// The id of the node the data comes from.
    pub source: String,
    /// The id of the node the data goes to.
    pub target: String,
}

/// A source of lineage that is recorded.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct LineageCoveredSource {
    /// `engine`, `pipeline`, `ingest`, `view` or `sync`.
    pub source: String,
    /// Since when it is recorded.
    pub since: String,
}

/// The graph around a node.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct LineageGraphAnswer {
    /// The nodes the reader may see, the one asked about among them.
    pub nodes: Vec<LineageGraphNode>,
    /// The edges between them.
    pub edges: Vec<LineageGraphEdge>,
    /// Pairs of nodes joined only through objects the reader cannot see.
    pub through_hidden: Vec<LineageGraphEdge>,
    /// Whether nodes the reader may see were left out because the answer was full.
    pub truncated: bool,
    /// What is recorded: an edge that is missing may be one that nothing records.
    pub coverage: Vec<LineageCoveredSource>,
}

/// The nodes of one kind that a change would reach.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct LineageImpactGroup {
    /// The kind of the nodes.
    pub kind: String,
    /// The nodes.
    pub nodes: Vec<LineageGraphNode>,
}

/// What a change to a node would reach. Advisory.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct LineageImpactAnswer {
    /// The downstream nodes the reader may see, by kind.
    pub groups: Vec<LineageImpactGroup>,
    /// That there may be effects on objects the reader cannot see. The same on every answer.
    pub notice: String,
    /// Whether nodes the reader may see were left out because the answer was full.
    pub truncated: bool,
    /// What is recorded.
    pub coverage: Vec<LineageCoveredSource>,
}

/// The query of the graph route.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GraphQuery {
    node: Option<String>,
    direction: Option<String>,
    depth: Option<u32>,
    copies: Option<bool>,
}

/// The query of the impact route.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImpactQuery {
    node: Option<String>,
    change: Option<String>,
    column: Option<String>,
}

/// The graph routes' resource.
#[derive(Clone)]
pub struct Lineage {
    store: Store,
    sight: Arc<dyn LineageSight>,
}

impl std::fmt::Debug for Lineage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lineage").finish_non_exhaustive()
    }
}

/// A walk's result with what the reader is told of its nodes.
struct Reached {
    walked: Walked,
    nodes: BTreeMap<String, LineageGraphNode>,
    coverage: Vec<LineageCoveredSource>,
}

impl Lineage {
    /// The routes over `store`, with `sight` to say who sees what.
    pub fn new(store: Store, sight: Arc<dyn LineageSight>) -> Self {
        Self { store, sight }
    }

    async fn reach(
        &self,
        caller: Caller,
        workspace: Uuid,
        start: &str,
        walking: Walking,
        directions: &[Direction],
        depth: u32,
    ) -> Result<Reached, ApiError> {
        let org = caller.org_id;
        let mut graph = Stored {
            store: &self.store,
            sight: self.sight.as_ref(),
            caller,
            workspace,
            walking,
            seen: BTreeMap::new(),
            names: BTreeMap::new(),
        };
        // A node the reader may not see is answered as one that does not exist.
        if !graph.visible(&[start.to_owned()]).await?.contains(start) {
            return Err(ApiError::not_found().with_cause("no visible node has the key asked for"));
        }
        let depth = usize::try_from(depth).unwrap_or(usize::MAX);
        let walked = walk(&mut graph, start, directions, depth, Limits::API).await?;
        // An admin is told of a dropped object, but only of one that lineage names.
        let dropped: Vec<String> = walked
            .nodes
            .iter()
            .map(String::as_str)
            .chain([start])
            .filter(|key| graph.seen.get(*key).is_some_and(|node| node.dropped))
            .map(str::to_owned)
            .collect();
        if !dropped.is_empty() {
            let named = graph.name_dropped(&dropped).await?;
            if dropped.iter().any(|key| key == start) && !named.contains(start) {
                return Err(
                    ApiError::not_found().with_cause("lineage does not name the dropped node")
                );
            }
        }
        let Stored {
            mut seen, names, ..
        } = graph;
        let nodes = walked
            .nodes
            .iter()
            .filter_map(|key| {
                let seen = seen.remove(key)?;
                let node = LineageGraphNode {
                    id: key.clone(),
                    kind: seen.kind,
                    name: seen.name.or_else(|| names.get(key).cloned()),
                    branch_id: branch_of(key).map(str::to_owned),
                    dropped: seen.dropped,
                };
                Some((key.clone(), node))
            })
            .collect();
        let mut tx = self
            .store
            .workspace(org, workspace)
            .await
            .map_err(store_error)?;
        let coverage = coverage(&mut tx, org, workspace)
            .await?
            .recorded
            .into_iter()
            .map(|covered| {
                Ok(LineageCoveredSource {
                    source: covered.source.as_str().to_owned(),
                    since: time_text(covered.since.as_microsecond())?,
                })
            })
            .collect::<Result<_, ApiError>>()?;
        Ok(Reached {
            walked,
            nodes,
            coverage,
        })
    }

    async fn graph(
        &self,
        caller: Caller,
        workspace: Uuid,
        query: GraphQuery,
    ) -> Result<LineageGraphAnswer, ApiError> {
        let node = query.node.ok_or_else(|| bad_field("node", "is required"))?;
        let directions: &[Direction] = match query.direction.as_deref() {
            None | Some("both") => &[Direction::Up, Direction::Down],
            Some("up") => &[Direction::Up],
            Some("down") => &[Direction::Down],
            Some(_) => return Err(bad_field("direction", "is `up`, `down` or `both`")),
        };
        let depth = query.depth.unwrap_or(DEFAULT_DEPTH);
        if !(1..=MAX_DEPTH).contains(&depth) {
            return Err(bad_field("depth", "is from 1 to 10"));
        }
        let walking = Walking::Graph {
            copies: query.copies.unwrap_or(false),
        };
        let reached = self
            .reach(caller, workspace, &node, walking, directions, depth)
            .await?;
        let edges = |pairs: BTreeSet<(String, String)>| {
            pairs
                .into_iter()
                .map(|(source, target)| LineageGraphEdge { source, target })
                .collect()
        };
        Ok(LineageGraphAnswer {
            nodes: reached.nodes.into_values().collect(),
            edges: edges(reached.walked.edges),
            through_hidden: edges(reached.walked.dashed),
            truncated: reached.walked.truncated,
            coverage: reached.coverage,
        })
    }

    async fn impact(
        &self,
        caller: Caller,
        workspace: Uuid,
        query: ImpactQuery,
    ) -> Result<LineageImpactAnswer, ApiError> {
        let node = query.node.ok_or_else(|| bad_field("node", "is required"))?;
        // Lineage holds no columns yet, so the three changes reach the same nodes.
        match (query.change.as_deref(), query.column.as_deref()) {
            (Some("drop" | "rename"), None) | (Some("drop_column"), Some(_)) => {}
            (Some("drop" | "rename"), Some(_)) => {
                return Err(bad_field("column", "goes with `change=drop_column` only"));
            }
            (Some("drop_column"), None) => {
                return Err(bad_field("column", "is required with `change=drop_column`"));
            }
            _ => return Err(bad_field("change", "is `drop`, `rename` or `drop_column`")),
        }
        let reached = self
            .reach(
                caller,
                workspace,
                &node,
                Walking::Impact,
                &[Direction::Down],
                MAX_DEPTH,
            )
            .await?;
        let mut groups: BTreeMap<String, Vec<LineageGraphNode>> = BTreeMap::new();
        for (key, found) in reached.nodes {
            if key != node {
                groups.entry(found.kind.clone()).or_default().push(found);
            }
        }
        Ok(LineageImpactAnswer {
            groups: groups
                .into_iter()
                .map(|(kind, nodes)| LineageImpactGroup { kind, nodes })
                .collect(),
            notice: UNSEEN_NOTICE.to_owned(),
            truncated: reached.walked.truncated,
            coverage: reached.coverage,
        })
    }
}

const WORKSPACE_USE: Credential = Credential::Needs {
    verb: "use",
    resource_kind: "workspace",
};

const NODE: TextParam = TextParam {
    name: "node",
    description: "The node's key: `table:<id>` or `volume:<id>`, as a lineage answer names it.",
    values: &[],
    format: None,
};

/// `GET /api/v1/w/{ws}/lineage/graph`.
pub static LINEAGE_GRAPH: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/lineage/graph",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(1)
.text_query(&[
    NODE,
    TextParam {
        name: "direction",
        description: "Which way to walk; absent, both.",
        values: &["up", "down", "both"],
        format: None,
    },
    TextParam {
        name: "depth",
        description: "How many edges to walk, 1 to 10; absent, 3.",
        values: &[],
        format: None,
    },
    TextParam {
        name: "copies",
        description: "`true` adds the edges that only copy pipelines recorded.",
        values: &["true", "false"],
        format: None,
    },
])
.doc(Doc {
    operation_id: "get_lineage_graph",
    summary: "The lineage around a node, as far as the caller may see it.",
    request: None,
    answers: &[Answer::json(
        200,
        "The graph.",
        schema::<LineageGraphAnswer>,
    )],
});

/// `GET /api/v1/w/{ws}/lineage/impact`.
pub static LINEAGE_IMPACT: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/lineage/impact",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(1)
.text_query(&[
    NODE,
    TextParam {
        name: "change",
        description: "The change being considered.",
        values: &["drop", "rename", "drop_column"],
        format: None,
    },
    TextParam {
        name: "column",
        description: "The column, with `change=drop_column` only.",
        values: &[],
        format: None,
    },
])
.doc(Doc {
    operation_id: "get_lineage_impact",
    summary: "What a change to a node would reach, as far as the caller may see it.",
    request: None,
    answers: &[Answer::json(
        200,
        "The downstream nodes by kind.",
        schema::<LineageImpactAnswer>,
    )],
});

/// The routes of this module.
#[must_use]
pub fn lineage_entries() -> Vec<&'static RouteEntry> {
    vec![&LINEAGE_GRAPH, &LINEAGE_IMPACT, &LINEAGE_USED_BY]
}

/// Mounts [`lineage_entries`] on `router`, answered from `lineage`. The router needs the access check
/// ([`ApiRouter::access`]).
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount_lineage<S>(router: ApiRouter<S>, lineage: &Lineage) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let graph = lineage.clone();
    let impact = lineage.clone();
    let used_by = lineage.clone();
    router
        .mount(
            &LINEAGE_GRAPH,
            move |caller: Option<Extension<Caller>>,
                  Path(ws): Path<String>,
                  ApiQuery(query): ApiQuery<GraphQuery>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                graph
                    .graph(caller, ws, query)
                    .await
                    .map(|answer| ApiJson(answer).into_response())
                    .map_err(HttpError)
            },
        )?
        .mount(
            &LINEAGE_IMPACT,
            move |caller: Option<Extension<Caller>>,
                  Path(ws): Path<String>,
                  ApiQuery(query): ApiQuery<ImpactQuery>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                impact
                    .impact(caller, ws, query)
                    .await
                    .map(|answer| ApiJson(answer).into_response())
                    .map_err(HttpError)
            },
        )?
        .mount(
            &LINEAGE_USED_BY,
            move |caller: Option<Extension<Caller>>,
                  Path(ws): Path<String>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(query): ApiQuery<UsedByQuery>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                used_by
                    .used_by(caller, ws, query, raw.as_deref())
                    .await
                    .map(|answer| ApiJson(answer).into_response())
                    .map_err(HttpError)
            },
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_catalog_objects_have_something_to_decide_about() {
        let id = Uuid::new_v4();
        let branch = Uuid::new_v4();
        for (key, kind) in [
            (format!("table:{id}"), ObjectKind::Table),
            (format!("table:{id}@{branch}"), ObjectKind::Table),
            (format!("volume:{id}:ab12"), ObjectKind::Volume),
        ] {
            let node = node_ref(&key);
            assert_eq!(node.map(|n| (n.kind, n.id)), Some((kind, id)), "{key}");
        }
        for key in ["path:ab12", &format!("outside:{id}:ab12"), "table:x", ""] {
            assert_eq!(node_ref(key), None, "{key}");
        }
    }
}
