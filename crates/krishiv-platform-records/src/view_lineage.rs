// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the views read (LI-1e): `lineage_view_edges`, and whether the edges of a view can be trusted.
//!
//! A commit of a view, or of a name that a view reads, only marks the view incomplete; triggers of the database do
//! that. A loop then takes the views that are due ([`due`], [`claim`]), asks the engine for the plan of the stored
//! query, reads the plan ([`ViewReads::from_plan`]) and stores the answer ([`store_reads`], [`store_failure`]).
//!
//! A view is complete only when everything it reads is known: every name resolved to an object, every view among them
//! complete itself, and nothing in the plan that the engine could not name. Whoever decides something from the edges
//! must refuse while [`incomplete_views`] is not empty.
//!
//! An answer belongs to the generation of the view that was claimed. When a mark came in between, the answer is thrown
//! away. The names are resolved in the transaction that stores the edges, under locks on the objects, so that a rename
//! comes either before (and is seen) or after (and marks the edges). That transaction never waits for a lock, because
//! the marks take the same locks in the other order: when one is taken, it starts again.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use krishiv_platform_api::lineage::{LineageNode, LineageObject};
use krishiv_platform_api::store_error;
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_types::ApiError;
use krishiv_platform_types::names::name_key;
use serde::Deserialize;
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::lineage::{LineageSource, StoredNode, database_error, register_writer};

/// How long a claimed view is left alone. An analysis has to end well before.
pub const LEASE: Duration = Duration::from_mins(5);

/// How often the store step starts again when another transaction holds a lock.
const STORE_TRIES: u32 = 5;

/// The pause before the store step starts again.
const STORE_PAUSE: Duration = Duration::from_millis(200);

/// The version of the engine's plan document that [`ViewReads::from_plan`] understands.
const PLAN_VERSION: &str = "krishiv.analyze.v1";

/// A view that is due.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DueView {
    /// Its organisation.
    pub org_id: Uuid,
    /// Its workspace.
    pub workspace_id: Uuid,
    /// The object id of the view.
    pub view_id: Uuid,
}

/// A view that this process analyses, until [`LEASE`] ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimedView {
    /// Which view.
    pub view: DueView,
    /// The stored query, in the engine's dialect.
    pub query: String,
    /// The view's owner: the analysis runs with their rights.
    pub owner: Uuid,
    /// The view's catalog, where its short names are looked up.
    pub catalog: String,
    /// The view's schema, where its short names are looked up.
    pub schema: String,
    version: i64,
    generation: i64,
    attempts: i32,
    /// The database's clock at the claim, in microseconds.
    claimed_at: i64,
}

/// Why the lineage of a view is not known, as `lineage_views.reason`. Of several, the first in this order is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Gap {
    /// The view reads through a function of the catalog.
    Function,
    /// The engine could not name everything that the view reads.
    Partial,
    /// The catalog has no object of a name that the view reads.
    Unresolved,
    /// A view among the sources is incomplete itself.
    SourceView,
}

impl Gap {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Function => "function",
            Self::Partial => "partial",
            Self::Unresolved => "unresolved",
            Self::SourceView => "source_view",
        }
    }
}

/// What became of an analysis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stored {
    /// The edges are stored and cover the view.
    Complete,
    /// The edges that are known are stored; the view stays incomplete and is looked at again later.
    Incomplete(Gap),
    /// The view changed, or was claimed again, since the claim. Nothing was stored.
    Outdated,
    /// Other transactions held the locks. Nothing was stored; the view is due again when the claim ends.
    Busy,
}

/// The plan document is not one that is understood.
#[derive(Debug, thiserror::Error)]
pub enum PlanError {
    /// Not the expected JSON.
    #[error("the plan is not the expected JSON: {0}")]
    Json(#[from] serde_json::Error),
    /// Another version of the document.
    #[error("the plan has the version `{0}`, not `{PLAN_VERSION}`")]
    Version(String),
}

/// A name of three parts, in the folded form.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Name {
    catalog: String,
    schema: String,
    object: String,
}

impl Name {
    fn new(catalog: &str, schema: &str, object: &str) -> Self {
        Self {
            catalog: name_key(catalog),
            schema: name_key(schema),
            object: name_key(object),
        }
    }
}

/// Everything that a query reads, by name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ViewReads {
    /// The tables and views, and whether the engine took the name for a view.
    relations: BTreeMap<Name, bool>,
    /// The volumes, each with the prefixes read in it.
    volumes: BTreeMap<Name, BTreeSet<String>>,
    /// The paths outside the catalog.
    paths: BTreeSet<String>,
    /// What the plan itself leaves open.
    gap: Option<Gap>,
}

#[derive(Deserialize)]
struct Plan {
    partial: bool,
    securables: Vec<Securable>,
    lineage: Value,
    filters: Value,
    warnings: Vec<String>,
}

#[derive(Deserialize)]
struct Securable {
    kind: String,
    name: Vec<String>,
}

impl ViewReads {
    /// Reads the document of `EXPLAIN FORMAT JSON <query>`. What it does not know makes the answer incomplete, never
    /// shorter.
    ///
    /// # Errors
    ///
    /// When the text is not a plan document of the known version.
    pub fn from_plan(document: &str) -> Result<Self, PlanError> {
        let document: Value = serde_json::from_str(document)?;
        let version = document.get("schema_version").and_then(Value::as_str);
        if version != Some(PLAN_VERSION) {
            return Err(PlanError::Version(version.unwrap_or_default().to_owned()));
        }
        let plan: Plan = serde_json::from_value(document)?;
        let mut reads = Self::default();
        if plan.partial
            || plan
                .warnings
                .iter()
                .any(|w| matches!(w.as_str(), "VIEW_NOT_EXPANDED" | "UNSUPPORTED_READ_SHAPE"))
        {
            reads.leaves_open(Gap::Partial);
        }
        if plan.warnings.iter().any(|w| w == "LINEAGE_OPAQUE_UDF") {
            reads.leaves_open(Gap::Function);
        }
        for securable in &plan.securables {
            reads.securable(securable);
        }
        // A view that the engine expanded stands only here.
        reads.expanded_views(&plan.lineage);
        reads.expanded_views(&plan.filters);
        Ok(reads)
    }

    fn leaves_open(&mut self, gap: Gap) {
        self.gap = Some(self.gap.map_or(gap, |known| known.min(gap)));
    }

    fn securable(&mut self, securable: &Securable) {
        match (securable.kind.as_str(), securable.name.as_slice()) {
            ("table", [catalog, schema, object]) => {
                self.relations
                    .entry(Name::new(catalog, schema, object))
                    .or_insert(false);
            }
            ("view", [catalog, schema, object]) => {
                self.relations
                    .insert(Name::new(catalog, schema, object), true);
            }
            ("path", [path]) => self.path(path),
            // The parts of a name that is listed as well.
            ("namespace" | "column", _) => {}
            ("function", name) if is_built_in(name) => {}
            ("function", _) => self.leaves_open(Gap::Function),
            _ => self.leaves_open(Gap::Partial),
        }
    }

    fn path(&mut self, path: &str) {
        let parts: Vec<&str> = if let Some(inside) = path.strip_prefix("vol://") {
            // `vol://<catalog>.<schema>.<volume>/<path>`
            let (name, rest) = inside.split_once('/').unwrap_or((inside, ""));
            let name: Vec<&str> = name.split('.').collect();
            // An empty or a further part would shift the volume's name.
            if name.len() != 3 || name.contains(&"") {
                self.leaves_open(Gap::Partial);
                return;
            }
            name.into_iter().chain(rest.split('/')).collect()
        } else {
            let inside = path.strip_prefix("dbfs:").unwrap_or(path);
            let inside = inside.trim_start_matches('/').strip_prefix("Volumes/");
            let Some(inside) = inside.filter(|_| path.contains("/Volumes/")) else {
                self.paths.insert(path.to_owned());
                return;
            };
            inside.split('/').collect()
        };
        let parts: Vec<&str> = parts.into_iter().filter(|part| !part.is_empty()).collect();
        match parts.as_slice() {
            // `..` could lead into another volume.
            [catalog, schema, volume, rest @ ..] if !parts.contains(&"..") => {
                self.volumes
                    .entry(Name::new(catalog, schema, volume))
                    .or_default()
                    .insert(rest.join("/"));
            }
            _ => self.leaves_open(Gap::Partial),
        }
    }

    fn expanded_views(&mut self, value: &Value) {
        match value {
            Value::Array(items) => items.iter().for_each(|item| self.expanded_views(item)),
            Value::Object(fields) => {
                for (key, field) in fields {
                    if key != "via_view" {
                        self.expanded_views(field);
                    } else if !field.is_null() {
                        match serde_json::from_value::<[String; 3]>(field.clone()) {
                            Ok([catalog, schema, object]) => {
                                self.relations
                                    .insert(Name::new(&catalog, &schema, &object), true);
                            }
                            Err(_) => self.leaves_open(Gap::Partial),
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

/// Whether a function is one of the engine's own: it has no body that could read something.
fn is_built_in(name: &[String]) -> bool {
    match name {
        [_] => true,
        [catalog, schema, _] => {
            catalog.eq_ignore_ascii_case("system")
                && (schema.eq_ignore_ascii_case("builtin")
                    || schema.eq_ignore_ascii_case("session"))
        }
        _ => false,
    }
}

/// One source of a query, resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Edge {
    node: StoredNode,
    /// The name that led to it; a path has none.
    name: Option<Name>,
}

/// The objects that a query reads, and whether they are all of them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Resolved {
    edges: Vec<Edge>,
    /// The sources that are views.
    views: Vec<Uuid>,
    gap: Option<Gap>,
}

impl Resolved {
    /// The ids of the tables, views and volumes, sorted.
    #[must_use]
    pub fn objects(&self) -> Vec<Uuid> {
        let ids: BTreeSet<Uuid> = self.edges.iter().filter_map(|edge| edge.node.id).collect();
        ids.into_iter().collect()
    }

    /// What is missing; `None` when the answer covers all that the query reads.
    #[must_use]
    pub const fn gap(&self) -> Option<Gap> {
        self.gap
    }

    fn leaves_open(&mut self, gap: Gap) {
        self.gap = Some(self.gap.map_or(gap, |known| known.min(gap)));
    }

    fn add(&mut self, object: LineageObject, name: Option<&Name>) {
        self.edges.push(Edge {
            node: StoredNode::new(&LineageNode {
                object,
                branch_id: None,
                name_at_time: None,
            }),
            name: name.cloned(),
        });
    }
}

/// Resolves the names to the objects that have them now, in a transaction of the workspace. The objects, schemas and
/// catalogs stay locked against a rename or a drop until the transaction ends. The one resolver for the sources of a
/// stored query: a materialized view uses it too.
///
/// Whether the views among the sources are complete is not looked at.
///
/// # Errors
///
/// `55P03` (lock not available) when a row is being changed: roll back and start again. Else when the database fails.
pub async fn resolve(
    conn: &mut PgConnection,
    org: Uuid,
    workspace: Uuid,
    reads: &ViewReads,
) -> Result<Resolved, StoreError> {
    let mut resolved = Resolved {
        gap: reads.gap,
        ..Resolved::default()
    };
    for path in &reads.paths {
        resolved.add(
            LineageObject::Path {
                redacted_url: path.clone(),
            },
            None,
        );
    }
    let wanted: Vec<(&Name, &str)> = (reads.relations.keys().map(|name| (name, "relation")))
        .chain(reads.volumes.keys().map(|name| (name, "volume")))
        .collect();
    let column = |part: fn(&Name) -> &String| -> Vec<String> {
        wanted.iter().map(|(name, _)| part(name).clone()).collect()
    };
    let classes: Vec<String> = wanted
        .iter()
        .map(|(_, class)| (*class).to_owned())
        .collect();
    let rows = sqlx::query!(
        r#"SELECT n.place AS "place!", o.id, o.kind
           FROM unnest($3::text[], $4::text[], $5::text[], $6::text[])
                WITH ORDINALITY AS n (catalog, schema, object, class, place)
           JOIN catalogs c ON c.org_id = $1 AND c.workspace_id = $2 AND c.name_key = n.catalog
                AND c.deleted_at IS NULL
           JOIN schemas s ON s.org_id = $1 AND s.workspace_id = $2 AND s.catalog_id = c.id AND s.name_key = n.schema
                AND s.deleted_at IS NULL
           JOIN objects o ON o.org_id = $1 AND o.workspace_id = $2 AND o.schema_id = s.id AND o.name_key = n.object
                AND o.ns_class = n.class AND o.state = 'live' AND o.deleted_at IS NULL
           FOR SHARE OF c, s, o NOWAIT"#,
        org,
        workspace,
        &column(|name| &name.catalog),
        &column(|name| &name.schema),
        &column(|name| &name.object),
        &classes,
    )
    .fetch_all(&mut *conn)
    .await?;
    let mut found: BTreeMap<i64, (Uuid, String)> = rows
        .into_iter()
        .map(|row| (row.place, (row.id, row.kind)))
        .collect();
    for (place, (name, class)) in (1_i64..).zip(&wanted) {
        let Some((object_id, kind)) = found.remove(&place) else {
            resolved.leaves_open(Gap::Unresolved);
            continue;
        };
        if *class == "volume" {
            for prefix in reads.volumes.get(*name).into_iter().flatten() {
                resolved.add(
                    LineageObject::Volume {
                        object_id,
                        path_prefix: prefix.clone(),
                    },
                    Some(name),
                );
            }
            continue;
        }
        let is_view = matches!(kind.as_str(), "view" | "metric_view");
        // The name went from a view to a table, or back, since the engine looked: the plan is of the old one.
        if reads.relations.get(*name) != Some(&is_view) {
            resolved.leaves_open(Gap::Unresolved);
        }
        if is_view {
            resolved.views.push(object_id);
        }
        resolved.add(LineageObject::Table { object_id }, Some(name));
    }
    Ok(resolved)
}

/// Says that this install records what its views read, from the first start of a version that does.
///
/// # Errors
///
/// When the database fails.
pub async fn register(store: &Store) -> Result<(), ApiError> {
    let mut tx = store.cross_organization().await.map_err(store_error)?;
    register_writer(&mut tx, LineageSource::View).await?;
    tx.commit().await.map_err(store_error)
}

/// The views to look at now, the longest due first. Views of a workspace that has no running compute are left out: an
/// analysis never starts one.
///
/// # Errors
///
/// When the database fails.
pub async fn due(store: &Store, limit: i64) -> Result<Vec<DueView>, ApiError> {
    let mut tx = store.cross_organization().await.map_err(store_error)?;
    let views = sqlx::query_as!(
        DueView,
        "SELECT v.org_id, v.workspace_id, v.view_id
         FROM lineage_views v
         WHERE v.next_attempt_at <= clock_timestamp()
           AND EXISTS (SELECT 1 FROM computes c
                       WHERE c.org_id = v.org_id AND c.workspace_id = v.workspace_id
                         AND c.desired_state = 'running' AND c.deleted_at IS NULL AND c.workload IS NULL)
         ORDER BY v.next_attempt_at, v.view_id
         LIMIT $1",
        limit,
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(database_error)?;
    tx.commit().await.map_err(store_error)?;
    Ok(views)
}

/// The computes of the workspace that could run an analysis, the oldest first.
///
/// # Errors
///
/// When the database fails.
pub async fn running_computes(
    store: &Store,
    org: Uuid,
    workspace: Uuid,
) -> Result<Vec<Uuid>, ApiError> {
    let mut tx = store.workspace(org, workspace).await.map_err(store_error)?;
    let computes = sqlx::query_scalar!(
        "SELECT id FROM computes
         WHERE org_id = $1 AND workspace_id = $2 AND desired_state = 'running' AND deleted_at IS NULL
           AND workload IS NULL
         ORDER BY created_at, id",
        org,
        workspace,
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(database_error)?;
    tx.commit().await.map_err(store_error)?;
    Ok(computes)
}

/// Takes a view that is due for [`LEASE`]. `None` when there is nothing to analyse: another process has it, it is no
/// longer due, it is in the trash (then it is looked at a day later), or it has no text in the engine's dialect (then
/// it stays incomplete until it changes).
///
/// # Errors
///
/// When the database fails.
pub async fn claim(store: &Store, view: DueView) -> Result<Option<ClaimedView>, ApiError> {
    let DueView {
        org_id,
        workspace_id,
        view_id,
    } = view;
    let mut tx = store
        .workspace(org_id, workspace_id)
        .await
        .map_err(store_error)?;
    let Some(row) = sqlx::query!(
        r#"SELECT v.generation, v.attempts, w.version, w.dialects->>'spark' AS query, o.owner_id,
                  s.name AS schema, c.name AS catalog,
                  o.state = 'live' AND o.deleted_at IS NULL AND s.deleted_at IS NULL AND c.deleted_at IS NULL
                      AS "live!",
                  (extract(epoch FROM clock_timestamp()) * 1000000)::bigint AS "now!"
           FROM lineage_views v
           JOIN views w ON w.org_id = v.org_id AND w.workspace_id = v.workspace_id AND w.object_id = v.view_id
           JOIN objects o ON o.org_id = v.org_id AND o.workspace_id = v.workspace_id AND o.id = v.view_id
           JOIN schemas s ON s.org_id = v.org_id AND s.workspace_id = v.workspace_id AND s.id = o.schema_id
           JOIN catalogs c ON c.org_id = v.org_id AND c.workspace_id = v.workspace_id AND c.id = s.catalog_id
           WHERE v.org_id = $1 AND v.workspace_id = $2 AND v.view_id = $3 AND v.next_attempt_at <= clock_timestamp()
           FOR UPDATE OF v SKIP LOCKED"#,
        org_id,
        workspace_id,
        view_id,
    )
    .fetch_optional(&mut *tx)
    .await
    .map_err(database_error)?
    else {
        return Ok(None);
    };
    let attempts = row.attempts.saturating_add(1);
    let query = row.query.filter(|query| !query.trim().is_empty());
    let (wait, reason) = match (row.live, &query) {
        (false, _) => (Some(DAY_SECONDS), None),
        (true, None) => (None, Some("dialect")),
        (true, Some(_)) => (Some(LEASE.as_secs_f64()), None),
    };
    sqlx::query!(
        "UPDATE lineage_views
         SET attempts = $4, reason = coalesce($5, reason),
             next_attempt_at = clock_timestamp() + make_interval(secs => $6)
         WHERE org_id = $1 AND workspace_id = $2 AND view_id = $3",
        org_id,
        workspace_id,
        view_id,
        attempts,
        reason,
        wait,
    )
    .execute(&mut *tx)
    .await
    .map_err(database_error)?;
    tx.commit().await.map_err(store_error)?;
    Ok(query.filter(|_| row.live).map(|query| ClaimedView {
        view,
        query,
        owner: row.owner_id,
        catalog: row.catalog,
        schema: row.schema,
        version: row.version,
        generation: row.generation,
        attempts,
        claimed_at: row.now,
    }))
}

const DAY_SECONDS: f64 = 86_400.0;

/// The wait after the given number of attempts: from two minutes, doubled each time, to a day.
fn backoff(attempts: i32) -> f64 {
    (60.0 * 2_f64.powi(attempts.clamp(1, 11))).min(DAY_SECONDS)
}

/// Whether the claim still stands; locks the view's row when it does.
async fn still_claimed(conn: &mut PgConnection, claimed: &ClaimedView) -> Result<bool, StoreError> {
    let row = sqlx::query_scalar!(
        "SELECT generation FROM lineage_views
         WHERE org_id = $1 AND workspace_id = $2 AND view_id = $3 AND generation = $4 AND attempts = $5 AND incomplete
         FOR UPDATE NOWAIT",
        claimed.view.org_id,
        claimed.view.workspace_id,
        claimed.view.view_id,
        claimed.generation,
        claimed.attempts,
    )
    .fetch_optional(conn)
    .await?;
    Ok(row.is_some())
}

/// Stores what the claimed view reads, in place of its former edges.
///
/// # Errors
///
/// When the database fails.
pub async fn store_reads(
    store: &Store,
    claimed: &ClaimedView,
    reads: &ViewReads,
) -> Result<Stored, ApiError> {
    for _ in 0..STORE_TRIES {
        match try_store(store, claimed, reads).await {
            Err(error) if is_locked(&error) => tokio::time::sleep(STORE_PAUSE).await,
            done => return done.map_err(store_error),
        }
    }
    Ok(Stored::Busy)
}

/// Whether another transaction has a lock that was asked for.
fn is_locked(error: &StoreError) -> bool {
    matches!(error, StoreError::Database(sqlx::Error::Database(e))
        if matches!(e.code().as_deref(), Some("55P03" | "40P01")))
}

async fn try_store(
    store: &Store,
    claimed: &ClaimedView,
    reads: &ViewReads,
) -> Result<Stored, StoreError> {
    let DueView {
        org_id,
        workspace_id,
        view_id,
    } = claimed.view;
    let mut tx = store.workspace(org_id, workspace_id).await?;
    if !still_claimed(&mut tx, claimed).await? {
        return Ok(Stored::Outdated);
    }
    let mut resolved = resolve(&mut tx, org_id, workspace_id, reads).await?;
    // A source view that was analysed after the claim may have changed while the engine planned this one. Its row stays
    // locked, so that a mark of it finds the new edges.
    let known = sqlx::query_scalar!(
        "SELECT view_id FROM lineage_views
         WHERE org_id = $1 AND workspace_id = $2 AND view_id = ANY ($3) AND NOT incomplete
           AND (extract(epoch FROM analysed_at) * 1000000)::bigint <= $4
         FOR SHARE NOWAIT",
        org_id,
        workspace_id,
        &resolved.views,
        claimed.claimed_at,
    )
    .fetch_all(&mut *tx)
    .await?;
    if !resolved.views.iter().all(|view| known.contains(view)) {
        resolved.leaves_open(Gap::SourceView);
    }
    replace_edges(&mut tx, claimed, &resolved).await?;
    let gap = resolved.gap;
    sqlx::query!(
        "UPDATE lineage_views
         SET incomplete = $4, reason = $5, view_version = $6, analysed_at = clock_timestamp(),
             next_attempt_at = clock_timestamp() + make_interval(secs => $7)
         WHERE org_id = $1 AND workspace_id = $2 AND view_id = $3",
        org_id,
        workspace_id,
        view_id,
        gap.is_some(),
        gap.map(Gap::as_str),
        claimed.version,
        gap.map(|_| backoff(claimed.attempts)),
    )
    .execute(&mut *tx)
    .await?;
    if gap.is_none() {
        // The views that only waited for this one.
        sqlx::query!(
            "UPDATE lineage_views SET next_attempt_at = clock_timestamp()
             WHERE org_id = $1 AND workspace_id = $2 AND view_id IN (
                 SELECT v.view_id FROM lineage_views v
                 WHERE v.org_id = $1 AND v.workspace_id = $2 AND v.reason = 'source_view'
                   AND EXISTS (SELECT 1 FROM lineage_view_edges e
                               WHERE e.org_id = $1 AND e.workspace_id = $2 AND e.view_id = v.view_id
                                 AND e.source_id = $3)
                 FOR UPDATE SKIP LOCKED)",
            org_id,
            workspace_id,
            view_id,
        )
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(gap.map_or(Stored::Complete, Stored::Incomplete))
}

async fn replace_edges(
    conn: &mut PgConnection,
    claimed: &ClaimedView,
    resolved: &Resolved,
) -> Result<(), StoreError> {
    let DueView {
        org_id,
        workspace_id,
        view_id,
    } = claimed.view;
    sqlx::query!(
        "DELETE FROM lineage_view_edges WHERE org_id = $1 AND workspace_id = $2 AND view_id = $3",
        org_id,
        workspace_id,
        view_id,
    )
    .execute(&mut *conn)
    .await?;
    let edges = &resolved.edges;
    let nodes: Vec<String> = edges.iter().map(|edge| edge.node.node.clone()).collect();
    let kinds: Vec<String> = edges.iter().map(|edge| edge.node.kind.to_owned()).collect();
    let ids: Vec<Option<Uuid>> = edges.iter().map(|edge| edge.node.id).collect();
    let part = |part: fn(&Name) -> &String| -> Vec<Option<String>> {
        edges
            .iter()
            .map(|edge| edge.name.as_ref().map(|name| part(name).clone()))
            .collect()
    };
    // Two paths can be one node once their secrets are cut off.
    sqlx::query!(
        "INSERT INTO lineage_view_edges (org_id, workspace_id, view_id, view_version, source_node, source_kind,
                                         source_id, source_catalog, source_schema, source_object, incomplete)
         SELECT $1, $2, $3, $4, e.node, e.kind, e.id, e.catalog, e.schema, e.object, $5
         FROM unnest($6::text[], $7::text[], $8::uuid[], $9::text[], $10::text[], $11::text[])
              AS e (node, kind, id, catalog, schema, object)
         ON CONFLICT DO NOTHING",
        org_id,
        workspace_id,
        view_id,
        claimed.version,
        resolved.gap.is_some(),
        &nodes,
        &kinds,
        &ids as &[Option<Uuid>],
        &part(|name| &name.catalog) as &[Option<String>],
        &part(|name| &name.schema) as &[Option<String>],
        &part(|name| &name.object) as &[Option<String>],
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// Notes that the engine gave no usable answer for the claimed view. Its former edges stay, for a reader that only
/// shows them; the view stays incomplete and is looked at again later.
///
/// # Errors
///
/// When the database fails.
pub async fn store_failure(store: &Store, claimed: &ClaimedView) -> Result<(), ApiError> {
    let mut tx = store
        .workspace(claimed.view.org_id, claimed.view.workspace_id)
        .await
        .map_err(store_error)?;
    sqlx::query!(
        "UPDATE lineage_views
         SET reason = 'failed', next_attempt_at = clock_timestamp() + make_interval(secs => $6)
         WHERE org_id = $1 AND workspace_id = $2 AND view_id = $3 AND generation = $4 AND attempts = $5 AND incomplete",
        claimed.view.org_id,
        claimed.view.workspace_id,
        claimed.view.view_id,
        claimed.generation,
        claimed.attempts,
        backoff(claimed.attempts),
    )
    .execute(&mut *tx)
    .await
    .map_err(database_error)?;
    tx.commit().await.map_err(store_error)
}

/// Seconds until a view that found no compute is looked at again.
const NO_COMPUTE_PAUSE: f64 = 300.0;

/// Gives a claimed view back because no compute served that could plan it. That says nothing about the view, so the
/// attempt is not counted, the reason stays, and the pause does not grow.
///
/// A claim made after this one may get the same attempt number. An answer that a former holder then stores is still
/// of the same `generation`, so of the same view text and names.
///
/// # Errors
///
/// When the database fails.
pub async fn store_no_compute(store: &Store, claimed: &ClaimedView) -> Result<(), ApiError> {
    let mut tx = store
        .workspace(claimed.view.org_id, claimed.view.workspace_id)
        .await
        .map_err(store_error)?;
    sqlx::query!(
        "UPDATE lineage_views
         SET attempts = attempts - 1, next_attempt_at = clock_timestamp() + make_interval(secs => $6)
         WHERE org_id = $1 AND workspace_id = $2 AND view_id = $3 AND generation = $4 AND attempts = $5 AND incomplete",
        claimed.view.org_id,
        claimed.view.workspace_id,
        claimed.view.view_id,
        claimed.generation,
        claimed.attempts,
        NO_COMPUTE_PAUSE,
    )
    .execute(&mut *tx)
    .await
    .map_err(database_error)?;
    tx.commit().await.map_err(store_error)
}

/// The live views of a workspace whose edges cannot be trusted, in a transaction of that workspace. A view that was
/// never analysed is one of them. The list has no limit: a caller that refuses for these views needs all of them.
///
/// # Errors
///
/// When the database fails.
pub async fn incomplete_views(
    conn: &mut PgConnection,
    org: Uuid,
    workspace: Uuid,
) -> Result<Vec<Uuid>, ApiError> {
    sqlx::query_scalar!(
        "SELECT w.object_id
         FROM views w
         JOIN objects o ON o.org_id = w.org_id AND o.workspace_id = w.workspace_id AND o.id = w.object_id
         LEFT JOIN lineage_views v
                ON v.org_id = w.org_id AND v.workspace_id = w.workspace_id AND v.view_id = w.object_id
         WHERE w.org_id = $1 AND w.workspace_id = $2 AND o.state = 'live' AND o.deleted_at IS NULL
           AND coalesce(v.incomplete, true)
         ORDER BY w.object_id",
        org,
        workspace,
    )
    .fetch_all(conn)
    .await
    .map_err(database_error)
}

#[cfg(test)]
mod tests;
