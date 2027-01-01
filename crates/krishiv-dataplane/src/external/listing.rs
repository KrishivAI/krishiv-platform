// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! One listing of a database: the schemas, tables and columns that the connection's user may read, for the catalog that
//! shows them, and the report of it, which a listing of an Iceberg catalog has as well. Their names go to `platformd`
//! and nowhere else: none is logged, and no type here has a `Debug`.

use std::time::Duration;

use axum::body::Bytes;
use krishiv_platform_external_postgres::listing::{Column, Schema, Table, TableKind, list};
use krishiv_platform_types::log::Cause;
use serde::Serialize;

use super::iceberg::{self, Names};
use super::platformd::Target;
use super::probe::{Found, Rules, during, goodbye, open};

/// The most that one statement may take, when the connection allows more. A session that is left can run its statement
/// to the end on the server, and the task's place stays taken for 10 seconds after the deadline: so nothing of this
/// listing runs beside the next task.
const STATEMENT_LIMIT: Duration = Duration::from_secs(10);

/// The most bytes of a report that `platformd` takes.
const BODY_LIMIT: usize = 32 * 1024 * 1024;

/// `program_limit_exceeded`: what is told for a listing that is too large to be sent.
const TOO_LARGE: &str = "54000";

/// Why there is no listing: our word, and the SQLSTATE of the server's refusal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Refused {
    reason: &'static str,
    sqlstate: Option<String>,
}

/// What a listing read.
pub(super) enum Tree {
    /// All there is, with its columns.
    Full(Vec<Schema>),
    /// The names alone.
    Names(Names),
}

/// What a listing ended with.
pub(super) type Listed = Result<Tree, Refused>;

/// Lists the database into `tree`, and writes into `found` how far it came: the caller may end this at any moment,
/// which closes the session. Then either `tree` has all of it or `found` has the reason.
pub(super) async fn read(
    target: &Target,
    rules: &Rules,
    found: &mut Found,
    tree: &mut Option<Tree>,
) {
    let Some((client, mut session)) = open(target, rules, found).await else {
        return;
    };
    let (over, listed) = during(&mut session, list(&client, statement_timeout(target))).await;
    // Before the goodbye, which may use up the time.
    match listed {
        Ok(read) => *tree = Some(Tree::Full(read)),
        Err(reason) => found.fail_reading(&reason),
    }
    goodbye(client, session, over).await;
}

/// The connection's own bound on a statement, or the limit here when that is shorter.
fn statement_timeout(target: &Target) -> Duration {
    Duration::from_secs(target.statement_timeout_seconds).min(STATEMENT_LIMIT)
}

/// What to tell: what was read, or the first thing that failed.
pub(super) fn outcome(read: Option<Tree>, found: &Found) -> Listed {
    read.ok_or_else(|| {
        let (reason, sqlstate) = found.failure().unwrap_or(("worker_lost", None));
        Refused { reason, sqlstate }
    })
}

/// One line for the log: the task, and our word and the SQLSTATE when it failed.
pub(super) fn log(listed: &Listed, task: &str) {
    let mut cause = Cause::new("task ").plain(task);
    if let Err(refused) = listed {
        cause = cause.words(": ").words(refused.reason);
        if refused.sqlstate.is_some() {
            cause = cause.words(" ").sqlstate(refused.sqlstate.as_deref());
        }
    }
    tracing::info!(cause = %cause, "a connection was listed");
}

#[derive(Serialize)]
struct Report<'a> {
    instance: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    schemas: Option<Vec<WireSchema<'a>>>,
    /// Whether whole schemas were left out. Told only then: a database's listing never has it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sqlstate: Option<&'a str>,
}

#[derive(Serialize)]
struct WireSchema<'a> {
    name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    comment: Option<&'a str>,
    truncated: bool,
    tables: Vec<WireTable<'a>>,
}

#[derive(Serialize)]
struct WireTable<'a> {
    name: &'a str,
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    comment: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    estimated_rows: Option<u64>,
    primary_key: &'a [String],
    /// Left out when they were not read, which is not the same as none.
    #[serde(skip_serializing_if = "Option::is_none")]
    columns: Option<Vec<WireColumn<'a>>>,
}

#[derive(Serialize)]
struct WireColumn<'a> {
    name: &'a str,
    data_type: &'a str,
    nullable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    comment: Option<&'a str>,
}

impl<'a> From<&'a Schema> for WireSchema<'a> {
    fn from(schema: &'a Schema) -> Self {
        Self {
            name: &schema.name,
            comment: schema.comment.as_deref(),
            truncated: schema.truncated,
            tables: schema.tables.iter().map(WireTable::from).collect(),
        }
    }
}

impl<'a> From<&'a Table> for WireTable<'a> {
    fn from(table: &'a Table) -> Self {
        Self {
            name: &table.name,
            kind: match table.kind {
                TableKind::Table => "table",
                TableKind::Partitioned => "partitioned",
                TableKind::View => "view",
                TableKind::MaterializedView => "materialized_view",
                TableKind::Foreign => "foreign",
            },
            comment: table.comment.as_deref(),
            estimated_rows: table.estimated_rows,
            primary_key: &table.primary_key,
            columns: Some(table.columns.iter().map(WireColumn::from).collect()),
        }
    }
}

impl<'a> From<&'a iceberg::Namespace> for WireSchema<'a> {
    fn from(namespace: &'a iceberg::Namespace) -> Self {
        Self {
            name: &namespace.name,
            comment: None,
            truncated: namespace.truncated,
            tables: namespace.tables.iter().map(WireTable::from).collect(),
        }
    }
}

impl<'a> From<&'a iceberg::Entry> for WireTable<'a> {
    fn from(entry: &'a iceberg::Entry) -> Self {
        Self {
            name: &entry.name,
            kind: if entry.view { "view" } else { "table" },
            comment: None,
            estimated_rows: None,
            primary_key: &[],
            columns: None,
        }
    }
}

impl<'a> From<&'a Column> for WireColumn<'a> {
    fn from(column: &'a Column) -> Self {
        Self {
            name: &column.name,
            data_type: &column.data_type,
            nullable: column.nullable,
            comment: column.comment.as_deref(),
        }
    }
}

/// The body of the report. A listing that `platformd` would not take is told as a failure, so that nobody waits for it
/// until the deadline.
pub(super) fn body(instance: &str, listed: &Listed) -> Result<Bytes, serde_json::Error> {
    body_within(instance, listed, BODY_LIMIT)
}

fn body_within(instance: &str, listed: &Listed, limit: usize) -> Result<Bytes, serde_json::Error> {
    let failed = |reason, sqlstate| {
        let report = Report {
            instance,
            schemas: None,
            truncated: false,
            reason: Some(reason),
            sqlstate,
        };
        serde_json::to_vec(&report).map(Bytes::from)
    };
    match listed {
        Ok(tree) => {
            let (schemas, truncated) = match tree {
                Tree::Full(all) => (all.iter().map(WireSchema::from).collect(), false),
                Tree::Names(read) => (
                    read.namespaces.iter().map(WireSchema::from).collect(),
                    read.truncated,
                ),
            };
            let report = Report {
                instance,
                schemas: Some(schemas),
                truncated,
                reason: None,
                sqlstate: None,
            };
            let body = serde_json::to_vec(&report)?;
            if body.len() > limit {
                return failed("server_error", Some(TOO_LARGE));
            }
            Ok(body.into())
        }
        Err(refused) => failed(refused.reason, refused.sqlstate.as_deref()),
    }
}

#[cfg(test)]
mod tests {
    #![expect(clippy::expect_used, reason = "tests")]

    use serde_json::{Value, json};

    use super::*;

    fn told(listed: &Listed, limit: usize) -> Value {
        let body = body_within("i1", listed, limit).expect("a body");
        serde_json::from_slice(&body).expect("JSON")
    }

    fn sales() -> Vec<Schema> {
        let column = |name: &str, nullable, comment: Option<&str>| Column {
            name: name.to_owned(),
            data_type: "bigint".to_owned(),
            nullable,
            comment: comment.map(str::to_owned),
        };
        vec![Schema {
            name: "Sales".to_owned(),
            comment: None,
            truncated: true,
            tables: vec![
                Table {
                    name: "orders".to_owned(),
                    kind: TableKind::Partitioned,
                    comment: Some("all orders".to_owned()),
                    estimated_rows: Some(7),
                    primary_key: vec!["id".to_owned()],
                    columns: vec![column("id", false, None), column("n", true, Some("count"))],
                },
                Table {
                    name: "totals".to_owned(),
                    kind: TableKind::MaterializedView,
                    comment: None,
                    estimated_rows: None,
                    primary_key: Vec::new(),
                    columns: Vec::new(),
                },
            ],
        }]
    }

    #[test]
    fn a_listing_is_told_as_platformd_reads_it() {
        let expected = json!({
            "instance": "i1",
            "schemas": [{
                "name": "Sales",
                "truncated": true,
                "tables": [
                    {
                        "name": "orders", "kind": "partitioned", "comment": "all orders", "estimated_rows": 7,
                        "primary_key": ["id"],
                        "columns": [
                            {"name": "id", "data_type": "bigint", "nullable": false},
                            {"name": "n", "data_type": "bigint", "nullable": true, "comment": "count"},
                        ],
                    },
                    {"name": "totals", "kind": "materialized_view", "primary_key": [], "columns": []},
                ],
            }],
        });
        assert_eq!(told(&Ok(Tree::Full(sales())), BODY_LIMIT), expected);
        // A database without a schema for this user is an empty listing, not a failure.
        let empty = told(&Ok(Tree::Full(Vec::new())), BODY_LIMIT);
        assert_eq!(empty, json!({"instance": "i1", "schemas": []}));
    }

    #[test]
    fn a_listing_of_names_says_that_columns_are_not_read_and_what_was_left_out() {
        let names = Names {
            namespaces: vec![iceberg::Namespace {
                name: "a.b".to_owned(),
                truncated: false,
                tables: vec![
                    iceberg::Entry {
                        name: "orders".to_owned(),
                        view: false,
                    },
                    iceberg::Entry {
                        name: "totals".to_owned(),
                        view: true,
                    },
                ],
            }],
            truncated: true,
        };
        let expected = json!({
            "instance": "i1",
            "truncated": true,
            "schemas": [{
                "name": "a.b",
                "truncated": false,
                "tables": [
                    {"name": "orders", "kind": "table", "primary_key": []},
                    {"name": "totals", "kind": "view", "primary_key": []},
                ],
            }],
        });
        assert_eq!(told(&Ok(Tree::Names(names)), BODY_LIMIT), expected);
    }

    #[test]
    fn a_listing_that_is_too_large_is_told_as_a_failure() {
        let expected = json!({"instance": "i1", "reason": "server_error", "sqlstate": "54000"});
        assert_eq!(told(&Ok(Tree::Full(sales())), 64), expected);
    }

    #[test]
    fn the_first_failure_is_the_reason() {
        let mut found = Found::default();
        found.out_of_time();
        let listed = outcome(None, &found);
        let expected = json!({"instance": "i1", "reason": "tcp_timeout"});
        assert_eq!(told(&listed, BODY_LIMIT), expected);
    }

    #[test]
    fn the_stricter_bound_on_a_statement_holds() {
        for (setting, bound) in [(3, 3), (10, 10), (300, 10)] {
            let target = Target {
                statement_timeout_seconds: setting,
                ..super::super::probe::tests::target("db.invalid", "verify-full", None)
            };
            assert_eq!(statement_timeout(&target), Duration::from_secs(bound));
        }
    }
}
