// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! One run's lineage rows as an OpenLineage [`Run`].
//!
//! What is left out of a run: an object that no longer exists, an object in a person's own schema (unless the setting
//! takes them), a place that OpenLineage has no name for, and **a table's branch**: a write to a branch must not look
//! like a write to the table. A run with no output left is not sent. When anything was left out of a run, its SQL
//! text is not sent either, as the text would name it.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use jiff::Timestamp;
use krishiv_platform_records::openlineage::{
    Dataset, Job, Outcome, Parent, Run, run_id, table_dataset, view_dataset,
};
use krishiv_platform_store::{StoreError, TenantTx};
use uuid::Uuid;

use super::store::{EventRow, RunKey, Setting, run_part};

/// More parts than any run has: a part is 1,000 pairs.
const MAX_PARTS: u32 = 1000;

/// What became of reading a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Found {
    /// A run to send.
    Run(Box<Run>),
    /// Nothing of it is to be sent.
    Nothing,
    /// A part of it has a later position: it is sent when the cursor gets there.
    Later,
}

/// One end of an edge.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Node {
    kind: String,
    id: Option<Uuid>,
    branch: Option<Uuid>,
    text: Option<String>,
}

/// A table, view or volume of the catalog.
#[derive(Debug, Clone, sqlx::FromRow)]
struct Place {
    id: Uuid,
    name: String,
    schema: String,
    catalog: String,
    workspace: String,
    personal: bool,
    location: Option<String>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct Outside {
    id: Uuid,
    kind: String,
    servers: Option<String>,
    host: Option<String>,
    port: Option<String>,
    database: Option<String>,
}

/// A dataset and how the run's job calls it.
type Named = (Dataset, String);

/// Everything the nodes of a run refer to.
struct Places<'a> {
    catalog_uri: &'a str,
    personal: bool,
    objects: HashMap<Uuid, Place>,
    outside: HashMap<Uuid, Outside>,
}

/// Reads `run` and makes what to send. `catalog_uri` is the public address of the Iceberg catalog.
pub(crate) async fn load(
    tx: &mut TenantTx,
    (org, ws): (Uuid, Uuid),
    setting: &Setting,
    catalog_uri: &str,
    run: &RunKey,
) -> Result<Found, StoreError> {
    let mut sources = BTreeSet::new();
    let mut targets = BTreeSet::new();
    let mut first: Option<EventRow> = None;
    for part in 0..MAX_PARTS {
        let rows = run_part(tx, org, ws, run, part).await?;
        if rows.is_empty() {
            break;
        }
        for row in rows {
            if row.position.is_none_or(|position| position > run.last) {
                return Ok(Found::Later);
            }
            sources.insert(Node {
                kind: row.source_kind.clone(),
                id: row.source_id,
                branch: row.source_branch_id,
                text: row.source_text.clone(),
            });
            targets.insert(Node {
                kind: row.target_kind.clone(),
                id: row.target_id,
                branch: row.target_branch_id,
                text: row.target_text.clone(),
            });
            first.get_or_insert(row);
        }
    }
    // Its rows were deleted by the retention since the look.
    let Some(row) = first else {
        return Ok(Found::Nothing);
    };
    let places = places(tx, (org, ws), setting, catalog_uri, sources.union(&targets)).await?;
    let (inputs, inputs_left) = places.datasets(&sources);
    let (outputs, outputs_left) = places.datasets(&targets);
    let Some((_, target)) = outputs.first() else {
        return Ok(Found::Nothing);
    };
    let target = target.clone();
    let facts = facts(tx, (org, ws), &row).await?;
    let Ok(ended_at) = Timestamp::from_microsecond(row.at) else {
        return Ok(Found::Nothing);
    };
    let started_at = facts
        .started_at
        .and_then(|at| Timestamp::from_microsecond(at).ok())
        .map_or(ended_at, |at| at.min(ended_at));
    let job = |name: String| Job {
        namespace: setting.namespace.clone(),
        name,
    };
    let key = match (&row.session_id, &row.query_id) {
        (Some(session), Some(query)) if row.kind == "query" => format!("{session}/{query}"),
        _ => run.run_key.clone(),
    };
    Ok(Found::Run(Box::new(Run {
        run_id: run_id(&key),
        job: job(job_name(&row, &facts, &target)),
        parent: match (row.job_run_id, &facts.job_name) {
            (Some(run_id), Some(name)) => Some(Parent {
                run_id,
                job: job(name.clone()),
            }),
            _ => None,
        },
        started_at,
        ended_at,
        outcome: Outcome::Complete,
        inputs: inputs.into_iter().map(|(dataset, _)| dataset).collect(),
        outputs: outputs.into_iter().map(|(dataset, _)| dataset).collect(),
        sql: facts
            .statement
            .filter(|_| setting.include_sql && !inputs_left && !outputs_left),
    })))
}

/// A name that stays the same from one run of the same work to the next, as receivers join runs by it.
fn job_name(row: &EventRow, facts: &Facts, target: &str) -> String {
    if row.pipeline_id.is_some() {
        let pipeline = facts.pipeline.as_deref().unwrap_or("pipeline");
        return format!("{pipeline}.{target}");
    }
    match (&facts.job_name, &facts.task_key) {
        (Some(job), Some(task)) => format!("{job}.{task}"),
        _ if row.kind == "query" => format!("adhoc.{}", row.principal_kind),
        _ => format!("{}.{target}", row.kind),
    }
}

/// What the other tables say of a run.
#[derive(Debug, Default)]
struct Facts {
    pipeline: Option<String>,
    job_name: Option<String>,
    task_key: Option<String>,
    statement: Option<String>,
    started_at: Option<i64>,
}

async fn facts(
    tx: &mut TenantTx,
    (org, ws): (Uuid, Uuid),
    row: &EventRow,
) -> Result<Facts, StoreError> {
    let mut facts = Facts::default();
    if let Some(run) = row.job_run_id {
        facts.job_name = sqlx::query_scalar(
            "SELECT job_name FROM runs WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        )
        .bind(org)
        .bind(ws)
        .bind(run)
        .fetch_optional(&mut **tx)
        .await?;
    }
    if let Some(pipeline) = row.pipeline_id {
        facts.pipeline = sqlx::query_scalar(
            "SELECT name FROM pipelines WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        )
        .bind(org)
        .bind(ws)
        .bind(pipeline)
        .fetch_optional(&mut **tx)
        .await?;
        facts.started_at = sqlx::query_scalar(
            "SELECT (extract(epoch FROM started_at) * 1000000)::bigint FROM updates \
             WHERE org_id = $1 AND workspace_id = $2 AND pipeline_id = $3 AND job_run_id = $4 \
             ORDER BY started_at DESC NULLS LAST LIMIT 1",
        )
        .bind(org)
        .bind(ws)
        .bind(pipeline)
        .bind(row.job_run_id)
        .fetch_optional(&mut **tx)
        .await?
        .flatten();
    }
    if let (Some(session), Some(query)) = (&row.session_id, &row.query_id) {
        let told: Option<(Option<String>, Option<String>, Option<i64>)> = sqlx::query_as(
            "SELECT statement_text, task_key, \
                    (extract(epoch FROM coalesce(started_at, submitted_at)) * 1000000)::bigint \
             FROM query_history \
             WHERE org_id = $1 AND workspace_id = $2 AND query_id = $3 AND session_id = $4 LIMIT 1",
        )
        .bind(org)
        .bind(ws)
        .bind(query)
        .bind(session)
        .fetch_optional(&mut **tx)
        .await?;
        if let Some((statement, task_key, started_at)) = told {
            facts.statement = statement.filter(|_| row.kind == "query");
            facts.task_key = task_key;
            facts.started_at = facts.started_at.or(started_at);
        }
    }
    Ok(facts)
}

/// The rows that the nodes name. An object in the trash still counts: it was written when the run ended.
async fn places<'a>(
    tx: &mut TenantTx,
    (org, ws): (Uuid, Uuid),
    setting: &Setting,
    catalog_uri: &'a str,
    nodes: impl Iterator<Item = &Node>,
) -> Result<Places<'a>, StoreError> {
    let (outside, objects): (Vec<_>, Vec<_>) = nodes
        .filter_map(|node| Some((node.kind == "outside", node.id?)))
        .partition(|(outside, _)| *outside);
    let ids = |of: Vec<(bool, Uuid)>| of.into_iter().map(|(_, id)| id).collect::<Vec<_>>();
    let objects: Vec<Place> = sqlx::query_as(
        "SELECT o.id, o.name, s.name AS schema, c.name AS catalog, w.name AS workspace, \
                s.personal_of IS NOT NULL AS personal, coalesce(t.location, v.location) AS location \
         FROM objects o \
         JOIN schemas s ON s.org_id = o.org_id AND s.workspace_id = o.workspace_id AND s.id = o.schema_id \
         JOIN catalogs c ON c.org_id = s.org_id AND c.workspace_id = s.workspace_id AND c.id = s.catalog_id \
         JOIN workspaces w ON w.org_id = o.org_id AND w.id = o.workspace_id \
         LEFT JOIN tables t ON t.org_id = o.org_id AND t.workspace_id = o.workspace_id AND t.object_id = o.id \
         LEFT JOIN volumes v ON v.org_id = o.org_id AND v.workspace_id = o.workspace_id AND v.object_id = o.id \
         WHERE o.org_id = $1 AND o.workspace_id = $2 AND o.id = ANY($3)",
    )
    .bind(org)
    .bind(ws)
    .bind(ids(objects))
    .fetch_all(&mut **tx)
    .await?;
    let outside: Vec<Outside> = if outside.is_empty() {
        Vec::new()
    } else {
        sqlx::query_as(
            "SELECT id, kind, options->>'bootstrap_servers' AS servers, options->>'host' AS host, \
                    options->>'port' AS port, options->>'database' AS database \
             FROM connections WHERE org_id = $1 AND workspace_id = $2 AND id = ANY($3)",
        )
        .bind(org)
        .bind(ws)
        .bind(ids(outside))
        .fetch_all(&mut **tx)
        .await?
    };
    Ok(Places {
        catalog_uri,
        personal: setting.include_personal,
        objects: objects.into_iter().map(|p| (p.id, p)).collect(),
        outside: outside.into_iter().map(|o| (o.id, o)).collect(),
    })
}

impl Places<'_> {
    /// The datasets of `nodes`, each once and in a fixed order, and whether a node was left out.
    fn datasets(&self, nodes: &BTreeSet<Node>) -> (Vec<Named>, bool) {
        let mut found = BTreeMap::new();
        let mut left_out = false;
        for node in nodes {
            match self.dataset(node) {
                Some((dataset, label)) => {
                    found.insert(
                        (dataset.namespace.clone(), dataset.name.clone()),
                        (dataset, label),
                    );
                }
                None => left_out = true,
            }
        }
        (found.into_values().collect(), left_out)
    }

    fn dataset(&self, node: &Node) -> Option<Named> {
        if node.branch.is_some() {
            return None;
        }
        let text = node.text.as_deref();
        match node.kind.as_str() {
            "table" => {
                let place = self.object(node.id?)?;
                let name = format!("{}.{}", place.schema, place.name);
                let by_location = place.location.as_deref().and_then(|location| {
                    table_dataset(location, self.catalog_uri, &name, Vec::new())
                });
                // A view, or a table in a folder of the server: only the catalog names it.
                let dataset = by_location.unwrap_or_else(|| {
                    let warehouse = format!("{}/{}", place.workspace, place.catalog);
                    view_dataset(self.catalog_uri, &warehouse, &name, Vec::new())
                });
                Some((dataset, name))
            }
            "volume" => {
                let place = self.object(node.id?)?;
                let folder = place.location.as_deref()?.trim_end_matches('/');
                let under = text.unwrap_or_default().trim_matches('/');
                let dataset = path_dataset(&format!("{folder}/{under}"))?;
                Some((dataset, format!("{}.{}", place.schema, place.name)))
            }
            "outside" => outside_dataset(self.outside.get(&node.id?)?, text?),
            "path" => {
                let dataset = path_dataset(text?)?;
                let label = dataset.name.clone();
                Some((dataset, label))
            }
            _ => None,
        }
    }

    fn object(&self, id: Uuid) -> Option<&Place> {
        self.objects
            .get(&id)
            .filter(|place| self.personal || !place.personal)
    }
}

/// `<scheme>://<bucket>/<path>` as the dataset `<path>` of the bucket. A query or a fragment is never sent.
fn path_dataset(url: &str) -> Option<Dataset> {
    let url = url.split(['?', '#']).next()?;
    let (_, rest) = url.split_once("://")?;
    if rest.split('/').next()?.contains('@') {
        return None;
    }
    table_dataset(url, "", "", Vec::new()).map(|dataset| Dataset {
        table: None,
        ..dataset
    })
}

/// A topic or a table of another system, named as the OpenLineage specification names it.
fn outside_dataset(connection: &Outside, text: &str) -> Option<Named> {
    let (namespace, name) = match connection.kind.as_str() {
        "kafka" => {
            let server = connection.servers.as_deref()?.split(',').next()?.trim();
            (format!("kafka://{server}"), text.to_owned())
        }
        "postgres" | "postgresql" => {
            let host = connection.host.as_deref()?;
            let port = connection.port.as_deref().unwrap_or("5432");
            let database = connection.database.as_deref()?;
            (
                format!("postgres://{host}:{port}"),
                format!("{database}.{text}"),
            )
        }
        _ => return None,
    };
    let dataset = Dataset {
        namespace,
        name,
        table: None,
        columns: Vec::new(),
    };
    Some((dataset, text.to_owned()))
}

#[cfg(test)]
mod tests {
    #![expect(clippy::expect_used, reason = "tests")]

    use super::*;

    const TABLE: Uuid = Uuid::from_u128(1);
    const PERSONAL: Uuid = Uuid::from_u128(2);
    const VOLUME: Uuid = Uuid::from_u128(3);
    const TOPIC: Uuid = Uuid::from_u128(4);
    const DATABASE: Uuid = Uuid::from_u128(5);
    const VIEW: Uuid = Uuid::from_u128(6);

    fn place(id: Uuid, name: &str, location: Option<&str>) -> Place {
        Place {
            id,
            name: name.to_owned(),
            schema: "sales".to_owned(),
            catalog: "main".to_owned(),
            workspace: "prod".to_owned(),
            personal: id == PERSONAL,
            location: location.map(str::to_owned),
        }
    }

    fn outside(id: Uuid, kind: &str) -> Outside {
        Outside {
            id,
            kind: kind.to_owned(),
            servers: Some("b1:9092, b2:9092".to_owned()),
            host: Some("db".to_owned()),
            port: None,
            database: Some("shop".to_owned()),
        }
    }

    fn all(personal: bool) -> Places<'static> {
        let objects = [
            place(TABLE, "orders", Some("s3://lake/wh/orders")),
            place(PERSONAL, "draft", Some("s3://lake/wh/draft")),
            place(VOLUME, "files", Some("s3://lake/files/")),
            place(VIEW, "odd name", None),
        ];
        let outside = [outside(TOPIC, "kafka"), outside(DATABASE, "postgres")];
        Places {
            catalog_uri: "https://k.example/iceberg",
            personal,
            objects: objects.into_iter().map(|p| (p.id, p)).collect(),
            outside: outside.into_iter().map(|o| (o.id, o)).collect(),
        }
    }

    fn node(kind: &str, id: Option<Uuid>, text: Option<&str>) -> Node {
        Node {
            kind: kind.to_owned(),
            id,
            branch: None,
            text: text.map(str::to_owned),
        }
    }

    fn named(node: &Node) -> Option<(String, String)> {
        all(false)
            .dataset(node)
            .map(|(dataset, _)| (dataset.namespace, dataset.name))
    }

    #[test]
    fn every_kind_of_place_has_its_openlineage_name() {
        let cases = [
            (node("table", Some(TABLE), None), "s3://lake", "wh/orders"),
            (
                node("table", Some(VIEW), None),
                "https://k.example/iceberg",
                "prod/main/sales.odd name",
            ),
            (
                node("volume", Some(VOLUME), Some("/in/")),
                "s3://lake",
                "files/in",
            ),
            (
                node("outside", Some(TOPIC), Some("clicks")),
                "kafka://b1:9092",
                "clicks",
            ),
            (
                node("outside", Some(DATABASE), Some("public.users")),
                "postgres://db:5432",
                "shop.public.users",
            ),
            (
                node("path", None, Some("gs://b/a/b.csv?token=x#y")),
                "gs://b",
                "a/b.csv",
            ),
        ];
        for (node, namespace, name) in cases {
            let got = named(&node).expect("a name");
            assert_eq!(got, (namespace.to_owned(), name.to_owned()));
        }
    }

    #[test]
    fn what_has_no_name_is_left_out() {
        let mut on_branch = node("table", Some(TABLE), None);
        on_branch.branch = Some(Uuid::from_u128(9));
        for node in [
            on_branch,
            node("table", Some(Uuid::from_u128(99)), None),
            node("table", Some(PERSONAL), None),
            node("path", None, Some("s3://user:key@b/a")),
            node("path", None, Some("/tmp/a")),
            node("path", None, None),
        ] {
            assert_eq!(named(&node), None, "{node:?}");
        }
    }

    #[test]
    fn a_personal_table_is_sent_only_when_the_setting_says_so() {
        let nodes = BTreeSet::from([
            node("table", Some(TABLE), None),
            node("table", Some(PERSONAL), None),
        ]);
        let (kept, left_out) = all(false).datasets(&nodes);
        assert_eq!((kept.len(), left_out), (1, true));
        let (kept, left_out) = all(true).datasets(&nodes);
        assert_eq!((kept.len(), left_out), (2, false));
    }

    #[test]
    fn a_job_keeps_its_name_from_run_to_run() {
        let mut row = EventRow {
            position: Some(1),
            at: 0,
            kind: "query".to_owned(),
            source_kind: String::new(),
            source_id: None,
            source_branch_id: None,
            source_text: None,
            target_kind: String::new(),
            target_id: None,
            target_branch_id: None,
            target_text: None,
            session_id: None,
            query_id: None,
            principal_kind: "person".to_owned(),
            job_run_id: None,
            pipeline_id: None,
        };
        let mut facts = Facts::default();
        assert_eq!(job_name(&row, &facts, "s.t"), "adhoc.person");
        facts.job_name = Some("nightly".to_owned());
        facts.task_key = Some("load".to_owned());
        assert_eq!(job_name(&row, &facts, "s.t"), "nightly.load");
        row.pipeline_id = Some(TABLE);
        facts.pipeline = Some("clean".to_owned());
        assert_eq!(job_name(&row, &facts, "s.t"), "clean.s.t");
        row.pipeline_id = None;
        row.kind = "ingest".to_owned();
        assert_eq!(job_name(&row, &Facts::default(), "s.t"), "ingest.s.t");
    }
}
