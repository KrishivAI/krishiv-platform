// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! OpenLineage export (LI-3a): one finished run as OpenLineage `RunEvent`s.
//!
//! This is the mapping only. The caller (`platformd`'s `lineage_export`) reads the run's edges, resolves each node to a [`Dataset`] (from the
//! catalog) and gives the job's name; [`run_events`] makes the JSON to send. Nothing here reads or sends.
//!
//! A run is only known at its end, so a `START` and one terminal event are made together, each with its own time.

use jiff::Timestamp;
use serde_json::{Map, Value, json};
use sha1::{Digest as _, Sha1};
use uuid::Uuid;

/// The namespace of [`run_id`]: the version 5 UUID of `https://krishiv.ai/ns/lineage-run/v1` in the URL namespace.
/// The engine uses the same, so a receiver sees one run.
pub const RUN_NAMESPACE: Uuid = Uuid::from_u128(0x0e5b_ae87_1e95_552d_8e61_0eb3_0f69_3133);

const PRODUCER: &str = "https://github.com/KrishivAI/krishiv-platform";
const EVENT_SCHEMA: &str = "https://openlineage.io/spec/2-0-2/OpenLineage.json";
const PARENT_SCHEMA: &str = "https://openlineage.io/spec/facets/1-2-0/ParentRunFacet.json";
const SCHEMA_SCHEMA: &str = "https://openlineage.io/spec/facets/1-2-0/SchemaDatasetFacet.json";
const SYMLINKS_SCHEMA: &str = "https://openlineage.io/spec/facets/1-0-1/SymlinksDatasetFacet.json";
const SQL_SCHEMA: &str = "https://openlineage.io/spec/facets/1-1-0/SQLJobFacet.json";

/// The `runId` of the run that `key` names: the version 5 UUID of `key` under [`RUN_NAMESPACE`]. A statement's key
/// is `<session id>/<query id>`.
#[must_use]
pub fn run_id(key: &str) -> Uuid {
    // UUIDv5 is SHA-1 by definition (RFC 9562 section 5.5): a name-based identifier, not a security hash.
    // nosemgrep: rust.lang.security.insecure-hashes.insecure-hashes
    let mut hash = Sha1::new();
    hash.update(RUN_NAMESPACE.as_bytes());
    hash.update(key.as_bytes());
    let digest = hash.finalize();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    uuid::Builder::from_sha1_bytes(bytes).into_uuid()
}

/// A job: its name in the export's namespace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    /// The namespace.
    pub namespace: String,
    /// The name.
    pub name: String,
}

/// The run that another run is a part of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parent {
    /// Its `runId`.
    pub run_id: Uuid,
    /// Its job.
    pub job: Job,
}

/// How a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// It finished.
    Complete,
    /// It failed. Its outputs are not sent: nothing says they were written.
    Fail,
    /// It was cancelled. Its outputs are not sent.
    Abort,
}

impl Outcome {
    fn event_type(self) -> &'static str {
        match self {
            Self::Complete => "COMPLETE",
            Self::Fail => "FAIL",
            Self::Abort => "ABORT",
        }
    }
}

/// One column of a dataset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    /// The name.
    pub name: String,
    /// The type, as the catalog writes it.
    pub data_type: String,
}

/// A dataset as OpenLineage names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dataset {
    /// The namespace: a bucket, or the catalog's public URI.
    pub namespace: String,
    /// The name in it.
    pub name: String,
    /// The catalog name of a table whose primary name is its location.
    pub table: Option<TableSymlink>,
    /// The columns; empty when the catalog does not say.
    pub columns: Vec<Column>,
}

/// The catalog's name of a table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableSymlink {
    /// The public catalog URI, as Spark users configure it.
    pub namespace: String,
    /// `{namespace}.{table}`.
    pub name: String,
}

/// An Iceberg table: named by its location, split into bucket and path, with its catalog name as a symlink.
/// `None` when the location is not `<scheme>://<bucket>/<path>`.
#[must_use]
pub fn table_dataset(
    location: &str,
    catalog_uri: &str,
    table_name: &str,
    columns: Vec<Column>,
) -> Option<Dataset> {
    let (scheme, rest) = location.split_once("://")?;
    let (bucket, path) = rest.split_once('/')?;
    let path = path.trim_matches('/');
    if scheme.is_empty() || bucket.is_empty() || path.is_empty() {
        return None;
    }
    Some(Dataset {
        namespace: format!("{scheme}://{bucket}"),
        name: path.to_owned(),
        table: Some(TableSymlink {
            namespace: catalog_uri.to_owned(),
            name: table_name.to_owned(),
        }),
        columns,
    })
}

/// A view, which has no location: `{warehouse}/{namespace}.{view}` in the public catalog URI.
#[must_use]
pub fn view_dataset(
    catalog_uri: &str,
    warehouse: &str,
    view_name: &str,
    columns: Vec<Column>,
) -> Dataset {
    Dataset {
        namespace: catalog_uri.to_owned(),
        name: format!("{warehouse}/{view_name}"),
        table: None,
        columns,
    }
}

/// One run that has ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    /// The `runId`, from [`run_id`].
    pub run_id: Uuid,
    /// The job.
    pub job: Job,
    /// The job run it is a part of.
    pub parent: Option<Parent>,
    /// When it started.
    pub started_at: Timestamp,
    /// When it ended.
    pub ended_at: Timestamp,
    /// How it ended.
    pub outcome: Outcome,
    /// What it read.
    pub inputs: Vec<Dataset>,
    /// What it wrote.
    pub outputs: Vec<Dataset>,
    /// The SQL text, only when the workspace's settings say to send it.
    pub sql: Option<String>,
}

/// The `START` event and the terminal event of a run, in the order to send them.
#[must_use]
pub fn run_events(run: &Run) -> [Value; 2] {
    let outputs: &[Dataset] = match run.outcome {
        Outcome::Complete => &run.outputs,
        Outcome::Fail | Outcome::Abort => &[],
    };
    [
        event(run, "START", run.started_at, outputs),
        event(run, run.outcome.event_type(), run.ended_at, outputs),
    ]
}

fn event(run: &Run, event_type: &str, at: Timestamp, outputs: &[Dataset]) -> Value {
    let mut run_facets = Map::new();
    if let Some(parent) = &run.parent {
        run_facets.insert(
            "parent".to_owned(),
            facet(
                PARENT_SCHEMA,
                [
                    ("run", json!({"runId": parent.run_id})),
                    ("job", job_name(&parent.job)),
                ],
            ),
        );
    }
    let mut job = job_name(&run.job);
    if let (Some(query), Some(job)) = (&run.sql, job.as_object_mut()) {
        let sql = facet(SQL_SCHEMA, [("query", json!(query))]);
        job.insert("facets".to_owned(), json!({"sql": sql}));
    }
    json!({
        "eventType": event_type,
        "eventTime": at.to_string(),
        "producer": PRODUCER,
        "schemaURL": EVENT_SCHEMA,
        "run": {"runId": run.run_id, "facets": run_facets},
        "job": job,
        "inputs": run.inputs.iter().map(dataset).collect::<Vec<_>>(),
        "outputs": outputs.iter().map(dataset).collect::<Vec<_>>(),
    })
}

fn job_name(job: &Job) -> Value {
    json!({"namespace": job.namespace, "name": job.name})
}

fn facet<const N: usize>(schema: &str, body: [(&str, Value); N]) -> Value {
    let mut facet = Map::new();
    facet.insert("_producer".to_owned(), json!(PRODUCER));
    facet.insert("_schemaURL".to_owned(), json!(schema));
    for (key, value) in body {
        facet.insert(key.to_owned(), value);
    }
    Value::Object(facet)
}

fn dataset(dataset: &Dataset) -> Value {
    let mut facets = Map::new();
    if !dataset.columns.is_empty() {
        let fields: Vec<Value> = dataset
            .columns
            .iter()
            .map(|c| json!({"name": c.name, "type": c.data_type}))
            .collect();
        facets.insert(
            "schema".to_owned(),
            facet(SCHEMA_SCHEMA, [("fields", Value::Array(fields))]),
        );
    }
    if let Some(table) = &dataset.table {
        let identifiers =
            json!([{"namespace": table.namespace, "name": table.name, "type": "TABLE"}]);
        facets.insert(
            "symlinks".to_owned(),
            facet(SYMLINKS_SCHEMA, [("identifiers", identifiers)]),
        );
    }
    json!({"namespace": dataset.namespace, "name": dataset.name, "facets": facets})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(outcome: Outcome) -> Run {
        let out = table_dataset(
            "s3://lake/wh/sales/orders/",
            "https://catalog.example",
            "sales.orders",
            vec![Column {
                name: "id".to_owned(),
                data_type: "long".to_owned(),
            }],
        );
        Run {
            run_id: run_id("s/q"),
            job: Job {
                namespace: "krishiv://main".to_owned(),
                name: "nightly.load".to_owned(),
            },
            parent: None,
            started_at: Timestamp::UNIX_EPOCH,
            ended_at: Timestamp::UNIX_EPOCH,
            outcome,
            inputs: vec![view_dataset(
                "https://catalog.example",
                "wh",
                "sales.raw",
                Vec::new(),
            )],
            outputs: out.into_iter().collect(),
            sql: None,
        }
    }

    #[test]
    fn the_run_id_is_the_one_the_engine_makes() {
        let key = "0193f5a0-0000-7000-8000-000000000001/0193f5a0-0000-7000-8000-000000000002";
        assert_eq!(
            run_id(key).to_string(),
            "74996136-5c7c-56cc-8025-f81559163384"
        );
    }

    #[test]
    fn a_table_is_named_by_its_location() {
        let [start, end] = run_events(&run(Outcome::Complete));
        assert_eq!(start["eventType"], "START");
        assert_eq!(end["eventType"], "COMPLETE");
        assert_eq!(end["outputs"][0]["namespace"], "s3://lake");
        assert_eq!(end["outputs"][0]["name"], "wh/sales/orders");
        let link = &end["outputs"][0]["facets"]["symlinks"]["identifiers"][0];
        assert_eq!(link["name"], "sales.orders");
        assert_eq!(link["type"], "TABLE");
        assert_eq!(end["inputs"][0]["name"], "wh/sales.raw");
        assert!(end["job"].get("facets").is_none());
    }

    #[test]
    fn a_run_that_did_not_finish_sends_no_outputs() {
        for outcome in [Outcome::Fail, Outcome::Abort] {
            for event in run_events(&run(outcome)) {
                assert_eq!(event["outputs"], json!([]));
                assert_eq!(event["inputs"].as_array().map(Vec::len), Some(1));
            }
        }
    }

    #[test]
    fn the_text_and_the_parent_are_sent_only_when_given() {
        let mut with = run(Outcome::Complete);
        with.sql = Some("SELECT 1".to_owned());
        with.parent = Some(Parent {
            run_id: run_id("job/1"),
            job: Job {
                namespace: "krishiv://main".to_owned(),
                name: "nightly".to_owned(),
            },
        });
        let [start, _] = run_events(&with);
        assert_eq!(start["job"]["facets"]["sql"]["query"], "SELECT 1");
        assert_eq!(start["run"]["facets"]["parent"]["job"]["name"], "nightly");
    }

    #[test]
    fn a_location_without_a_bucket_and_a_path_has_no_name() {
        for location in ["/tmp/t", "s3://lake", "s3://lake/", "s3:///t"] {
            assert_eq!(
                table_dataset(location, "c", "a.b", Vec::new()),
                None,
                "{location}"
            );
        }
    }
}
