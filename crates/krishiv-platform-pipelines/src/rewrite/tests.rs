// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Definitions built by hand, copied and read again.

#![expect(
    clippy::expect_used,
    reason = "tests: a failed expect is the test failing"
)]

use std::collections::BTreeMap;

use super::wire::{fields, message, put_number};
use super::{
    Ask, Copied, Defines, NoParser, Parsed, Refusal, Source, SqlParser, Statement, TableName,
    TextRead, TextReads, copy,
};

/// Finds the names after `FROM` and `JOIN`, the names of a `WITH`, and `CREATE ... VIEW name AS query;`.
struct Words;

/// The words of `text` with their places. A name in backticks with its dots is one word.
fn words(text: &str) -> Vec<(usize, &str)> {
    let mut found = Vec::new();
    let mut start = None;
    let mut quoted = false;
    for (at, c) in text.char_indices() {
        if c == '`' {
            quoted = !quoted;
        }
        let inside = quoted || c == '`' || c == '.' || c == '_' || c.is_alphanumeric();
        if inside {
            start.get_or_insert(at);
            continue;
        }
        if let Some(from) = start.take() {
            found.push((from, &text[from..at]));
        }
        if !c.is_whitespace() {
            found.push((at, &text[at..at + c.len_utf8()]));
        }
    }
    if let Some(from) = start {
        found.push((from, &text[from..]));
    }
    found
}

fn reads(text: &str, offset: usize) -> Result<TextReads, &'static str> {
    let words = words(text);
    let is = |index: usize, word: &str| {
        words
            .get(index)
            .is_some_and(|(_, found)| found.eq_ignore_ascii_case(word))
    };
    let mut local = Vec::new();
    for (index, pair) in words.windows(2).enumerate() {
        if (is(index, "WITH") || is(index, ",")) && is(index + 2, "AS") && is(index + 3, "(") {
            local.push(pair[1].1.to_lowercase());
        }
    }
    let mut tables = Vec::new();
    for (index, &(at, name)) in words.iter().enumerate().skip(1) {
        let after_from = is(index - 1, "FROM") || is(index - 1, "JOIN");
        if !after_from || name == "(" || local.contains(&name.to_lowercase()) {
            continue;
        }
        let parts = super::names::parts(name).map_err(|_| "a name cannot be read")?;
        let place = offset + at..offset + at + name.len();
        tables.push(TextRead {
            name: place.clone(),
            whole: place,
            parts,
            aliased: is(index + 1, "AS"),
        });
    }
    Ok(TextReads {
        tables,
        functions: Vec::new(),
    })
}

impl SqlParser for Words {
    fn script(&self, text: &str) -> Result<Vec<Statement>, &'static str> {
        let mut found = Vec::new();
        let mut start = 0;
        for statement in text.split_inclusive(';') {
            let words = words(statement);
            let view = words.iter().position(|(_, word)| *word == "VIEW");
            if let Some(view) = view {
                let (at, name) = words[view + 1];
                found.push(Statement::Definition {
                    span: start..start + statement.len(),
                    defines: if words[1].1 == "TEMPORARY" {
                        Defines::TemporaryView
                    } else {
                        Defines::Table
                    },
                    name: start + at..start + at + name.len(),
                    parts: super::names::parts(name).map_err(|_| "a name cannot be read")?,
                    properties: words
                        .windows(3)
                        .filter(|three| three[0].1 == "OPTIONS")
                        .map(|three| three[2].1.to_owned())
                        .collect(),
                    reads: reads(statement, start)?,
                });
            } else if let Some((_, first)) = words.first() {
                found.push(match *first {
                    "SET" => Statement::Set {
                        key: words[1].1.to_owned(),
                    },
                    other => Statement::Other(other.to_owned()),
                });
            }
            start += statement.len();
        }
        Ok(found)
    }

    fn query(&self, text: &str, _: &BTreeMap<String, String>) -> Result<Parsed, &'static str> {
        let writes = words(text)
            .iter()
            .any(|(_, word)| matches!(*word, "INSERT" | "DROP" | "USE"));
        if writes {
            return Ok(Parsed::Other);
        }
        reads(text, 0).map(Parsed::Query)
    }

    fn expression(&self, text: &str) -> Result<TextReads, &'static str> {
        reads(text, 0)
    }
}

fn joined(parts: &[Vec<u8>]) -> Vec<u8> {
    parts.concat()
}

fn string(number: u32, text: &str) -> Vec<u8> {
    message(number, text.as_bytes())
}

fn number(field: u32, value: u64) -> Vec<u8> {
    let mut out = Vec::new();
    put_number(&mut out, field, value);
    out
}

/// `spark.table(name)`, with a plan id.
fn table(name: &str) -> Vec<u8> {
    joined(&[
        message(1, &number(2, 7)),
        message(2, &message(1, &string(1, name))),
    ])
}

/// `spark.sql(text)`.
fn sql(text: &str) -> Vec<u8> {
    message(10, &string(1, text))
}

fn create() -> Vec<u8> {
    message(1, &joined(&[string(1, "main"), string(2, "sales")]))
}

fn output(name: &str, kind: u64) -> Vec<u8> {
    message(
        2,
        &joined(&[string(1, "graph"), string(2, name), number(3, kind)]),
    )
}

fn flow(target: &str, relation: &[u8]) -> Vec<u8> {
    message(
        3,
        &joined(&[
            string(1, "graph"),
            string(2, target),
            string(3, target),
            message(7, &message(1, relation)),
        ]),
    )
}

fn script(text: &str) -> Vec<u8> {
    message(
        6,
        &joined(&[string(1, "graph"), string(2, "a.sql"), string(3, text)]),
    )
}

fn production(table: &str) -> TableName {
    TableName::new("main", "sales", table)
}

fn copied(table: &str) -> TableName {
    TableName::new("main", "sales_copy", table)
}

fn ask(datasets: &[&str]) -> Ask {
    Ask {
        catalog: "main".to_owned(),
        schema: "default".to_owned(),
        datasets: datasets
            .iter()
            .map(|name| (production(name), copied(name)))
            .collect(),
        sample: None,
        allow_code: false,
    }
}

/// The definition of `orders` (a table) and `daily` (a view that `relation` defines).
fn daily(relation: &[u8]) -> Vec<Vec<u8>> {
    vec![
        create(),
        output("orders", 2),
        flow("orders", &table("raw.events")),
        output("daily", 1),
        flow("daily", relation),
    ]
}

/// Every text of field `path` in the commands, where each step of the path is a field's number.
fn texts(commands: &[Vec<u8>], path: &[u32]) -> Vec<String> {
    let mut found: Vec<Vec<u8>> = commands.to_vec();
    for step in path {
        found = found
            .iter()
            .flat_map(|bytes| {
                fields(bytes)
                    .expect("a message")
                    .into_iter()
                    .filter(|field| field.number == *step)
                    .map(|field| field.bytes().expect("bytes").to_vec())
                    .collect::<Vec<_>>()
            })
            .collect();
    }
    found
        .into_iter()
        .map(|bytes| String::from_utf8(bytes).expect("text"))
        .collect()
}

const TABLE_READ: &[u32] = &[3, 7, 1, 2, 1, 1];
const SQL_READ: &[u32] = &[3, 7, 1, 10, 1];

fn sources(copied: &Copied, dataset: usize) -> Vec<(String, Source)> {
    copied.datasets[dataset]
        .inputs
        .iter()
        .map(|input| (input.table.quoted(), input.source))
        .collect()
}

fn reason(result: Result<Copied, Vec<Refusal>>) -> String {
    let refusals = result.expect_err("a refusal");
    assert_eq!(refusals.len(), 1, "{refusals:?}");
    refusals[0].reason.clone()
}

#[test]
fn a_built_dataset_is_read_from_the_copy_and_any_other_from_production() {
    let both = copy(
        &daily(&table("orders")),
        &ask(&["orders", "daily"]),
        &NoParser,
    )
    .expect("a copy");
    assert_eq!(
        texts(&both.commands, TABLE_READ),
        ["`main`.`raw`.`events`", "`main`.`sales_copy`.`orders`"]
    );
    assert_eq!(
        texts(&both.commands, &[3, 3]),
        [
            "`main`.`sales_copy`.`orders`",
            "`main`.`sales_copy`.`daily`"
        ]
    );
    assert_eq!(
        texts(&both.commands, &[2, 2]),
        texts(&both.commands, &[3, 3])
    );

    let one = copy(&daily(&table("orders")), &ask(&["daily"]), &NoParser).expect("a copy");
    assert_eq!(
        sources(&one, 0),
        [("`main`.`sales`.`orders`".to_owned(), Source::Production)]
    );
    assert_eq!(
        texts(&one.commands, TABLE_READ),
        ["`main`.`sales`.`orders`"]
    );
    assert_eq!(
        texts(&one.commands, &[2, 2]),
        ["`main`.`sales_copy`.`daily`"],
        "a dataset that is not asked for is not created"
    );
}

#[test]
fn the_debug_output_of_a_copy_leaves_its_commands_out() {
    let copied = copy(&daily(&table("orders")), &ask(&["daily"]), &NoParser).expect("a copy");
    let shown = format!("{copied:?}");
    let count = copied.commands.len();
    assert!(count > 0);
    assert!(
        shown.starts_with(&format!("Copied {{ commands: {count}, datasets: [")),
        "{shown}"
    );
}

#[test]
fn a_name_means_the_same_dataset_however_it_is_written() {
    for name in [
        "orders",
        "ORDERS",
        "`orders`",
        "sales.orders",
        "`Main`.sales.`Orders`",
    ] {
        let made =
            copy(&daily(&table(name)), &ask(&["orders", "daily"]), &NoParser).expect("a copy");
        assert_eq!(
            sources(&made, 1),
            [("`main`.`sales_copy`.`orders`".to_owned(), Source::Copy)],
            "{name}"
        );
    }
}

#[test]
fn what_a_plan_says_beside_the_names_keeps_its_bytes() {
    let filtered = message(
        4,
        &joined(&[
            message(1, &table("orders")),
            message(2, &message(2, &string(1, "amount"))),
        ]),
    );
    let made = copy(&daily(&filtered), &ask(&["daily"]), &NoParser).expect("a copy");
    let expected = message(
        4,
        &joined(&[
            message(1, &table("`main`.`sales`.`orders`")),
            message(2, &message(2, &string(1, "amount"))),
        ]),
    );
    let flow = made.commands.last().expect("a flow");
    let flow = &fields(flow).expect("a message")[0];
    let details = fields(flow.bytes().expect("bytes")).expect("a message");
    let relation = details.last().expect("a plan").bytes().expect("bytes");
    assert_eq!(relation, message(1, &expected));
}

#[test]
fn sql_text_reads_the_copy_through_aliases_quotes_and_joins() {
    let text = "SELECT o.id FROM `orders` AS o JOIN raw.customers ON o.c = customers.id";
    let made = copy(&daily(&sql(text)), &ask(&["orders", "daily"]), &Words).expect("a copy");
    assert_eq!(
        texts(&made.commands, SQL_READ),
        [
            "SELECT o.id FROM `main`.`sales_copy`.`orders` AS o JOIN `main`.`raw`.`customers` \
             ON o.c = customers.id"
        ]
    );
    assert_eq!(
        sources(&made, 1),
        [
            ("`main`.`raw`.`customers`".to_owned(), Source::Production),
            ("`main`.`sales_copy`.`orders`".to_owned(), Source::Copy),
        ]
    );
}

#[test]
fn a_with_name_like_a_dataset_is_not_that_dataset() {
    let text = "WITH orders AS (SELECT * FROM raw.events) SELECT * FROM orders";
    let made = copy(&daily(&sql(text)), &ask(&["orders", "daily"]), &Words).expect("a copy");
    assert_eq!(
        texts(&made.commands, SQL_READ),
        ["WITH orders AS (SELECT * FROM `main`.`raw`.`events`) SELECT * FROM orders"]
    );
}

#[test]
fn a_data_frame_given_to_sql_text_is_not_a_table() {
    let frame = message(
        16,
        &joined(&[message(1, &table("raw.events")), string(2, "orders")]),
    );
    let with = message(
        41,
        &joined(&[
            message(1, &sql("SELECT * FROM orders JOIN daily_seed")),
            message(2, &frame),
        ]),
    );
    let made = copy(&daily(&with), &ask(&["orders", "daily"]), &Words).expect("a copy");
    assert_eq!(
        texts(&made.commands, &[3, 7, 1, 41, 1, 10, 1]),
        ["SELECT * FROM orders JOIN `main`.`sales`.`daily_seed`"]
    );
}

#[test]
fn without_a_parser_sql_text_that_may_read_is_refused() {
    let refused = copy(
        &daily(&sql("SELECT * FROM orders")),
        &ask(&["daily"]),
        &NoParser,
    );
    assert_eq!(reason(refused), "copies cannot read SQL text yet");

    // Text without a read needs none.
    let filtered = |text: &str| {
        message(
            4,
            &joined(&[
                message(1, &table("orders")),
                message(2, &message(4, &string(1, text))),
            ]),
        )
    };
    copy(&daily(&filtered("amount > 3")), &ask(&["daily"]), &NoParser).expect("a copy");
    let refused = copy(
        &daily(&filtered("id IN (SELECT id FROM orders)")),
        &ask(&["daily"]),
        &NoParser,
    );
    assert_eq!(reason(refused), "copies cannot read SQL text yet");
}

#[test]
fn a_plan_that_does_not_show_its_tables_is_refused() {
    let cached = message(37, &string(1, "id"));
    let files = message(2, &message(2, &string(1, "parquet")));
    let unknown = message(777, b"");
    let no_plan = message(3, &joined(&[string(2, "daily"), string(3, "daily")]));
    for (relation, expected) in [
        (
            cached,
            "it reads a data frame that was cached in the session",
        ),
        (
            files,
            "it reads files or another source directly, not a table",
        ),
        (
            unknown,
            "its plan has a relation that copies do not know (number 777)",
        ),
        (
            table("parquet.`/data/x`"),
            "it reads parquet files by their path",
        ),
        (
            table("orders.snapshots"),
            "it reads orders.snapshots, which may be the metadata of a dataset of this pipeline",
        ),
    ] {
        assert_eq!(
            reason(copy(&daily(&relation), &ask(&["daily"]), &NoParser)),
            expected
        );
        // Only the datasets of the copy count.
        copy(&daily(&relation), &ask(&["orders"]), &NoParser).expect("a copy");
    }
    let mut commands = daily(&table("orders"));
    commands.pop();
    commands.push(no_plan);
    assert_eq!(
        reason(copy(&commands, &ask(&["daily"]), &NoParser)),
        "a flow of it was registered without a plan, so its tables are not known"
    );
}

#[test]
fn a_temporary_view_keeps_its_name_and_passes_on_what_it_reads() {
    let commands = vec![
        create(),
        output("orders", 2),
        flow("orders", &table("raw.events")),
        output("recent", 3),
        flow("recent", &table("orders")),
        output("unused", 3),
        flow("unused", &message(37, b"")),
        output("daily", 1),
        flow("daily", &table("recent")),
    ];
    let made = copy(&commands, &ask(&["daily"]), &NoParser).expect("a copy");
    assert_eq!(
        texts(&made.commands, &[3, 3]),
        ["recent", "`main`.`sales_copy`.`daily`"]
    );
    assert_eq!(
        texts(&made.commands, TABLE_READ),
        ["`main`.`sales`.`orders`", "recent"]
    );
    assert_eq!(
        sources(&made, 0),
        [("`main`.`sales`.`orders`".to_owned(), Source::Production)]
    );

    let mut broken = commands;
    broken[4] = flow("recent", &message(37, b""));
    assert_eq!(
        reason(copy(&broken, &ask(&["daily"]), &NoParser)),
        "it reads the temporary view recent, and of that: it reads a data frame that was cached \
         in the session"
    );
}

#[test]
fn a_sample_takes_a_part_of_production_and_all_of_the_copy() {
    let mut sampled = ask(&["orders", "daily"]);
    sampled.sample = Some(0.1);
    let joined_text = "SELECT * FROM orders JOIN raw.customers";
    let made = copy(&daily(&sql(joined_text)), &sampled, &Words).expect("a copy");
    assert_eq!(
        texts(&made.commands, SQL_READ),
        [
            "SELECT * FROM `main`.`sales_copy`.`orders` JOIN (SELECT * FROM \
             `main`.`raw`.`customers` WHERE rand(42) < 0.1D) AS `customers`"
        ]
    );
    // Filter{input: the read, condition: rand(42) < 0.1}
    assert_eq!(
        texts(&made.commands, &[3, 7, 1, 4, 1, 2, 1, 1]),
        ["`main`.`raw`.`events`"]
    );
    assert_eq!(texts(&made.commands, &[3, 7, 1, 4, 2, 3, 1]), ["<"]);

    for part in [0.0, 1.0, f64::NAN] {
        sampled.sample = Some(part);
        assert_eq!(
            reason(copy(&daily(&table("orders")), &sampled, &NoParser)),
            "a sample is a part above 0 and below 1"
        );
    }
}

#[test]
fn auto_cdc_reads_its_source_and_is_not_sampled() {
    let changes = message(
        3,
        &joined(&[
            string(2, "daily"),
            string(3, "daily"),
            message(10, &string(1, "orders")),
        ]),
    );
    let mut commands = daily(&table("orders"));
    commands.pop();
    commands.push(changes);
    let made = copy(&commands, &ask(&["orders", "daily"]), &NoParser).expect("a copy");
    assert_eq!(
        texts(&made.commands, &[3, 10, 1]),
        ["`main`.`sales_copy`.`orders`"]
    );
    let mut sampled = ask(&["daily"]);
    sampled.sample = Some(0.5);
    assert_eq!(
        reason(copy(&commands, &sampled, &NoParser)),
        "it reads the changes of a table, which cannot be sampled"
    );
}

#[test]
fn a_sql_file_keeps_only_the_statements_of_the_copy() {
    let commands = vec![
        create(),
        script(
            "SET a.b = 1;\n\
             CREATE MATERIALIZED VIEW orders AS SELECT * FROM raw.events;\n\
             CREATE TEMPORARY VIEW recent AS SELECT * FROM orders;\n\
             CREATE MATERIALIZED VIEW daily AS SELECT * FROM recent;",
        ),
    ];
    let made = copy(&commands, &ask(&["daily"]), &Words).expect("a copy");
    assert_eq!(
        texts(&made.commands, &[6, 3]),
        ["SET a.b = 1;\
          \nCREATE TEMPORARY VIEW recent AS SELECT * FROM `main`.`sales`.`orders`;\
          \nCREATE MATERIALIZED VIEW `main`.`sales_copy`.`daily` AS SELECT * FROM recent;"]
    );
    let unknown = vec![create(), script("DROP TABLE orders;")];
    assert_eq!(
        reason(copy(&unknown, &ask(&[]), &Words)),
        "a SQL file of the pipeline has a statement that copies do not know: DROP"
    );
}

#[test]
fn a_setting_or_place_that_leads_to_production_is_refused() {
    let entry = |key: &str| joined(&[string(1, key), string(2, "x")]);
    let commands = vec![message(1, &message(5, &entry("spark.sql.defaultCatalog")))];
    assert_eq!(
        reason(copy(&commands, &ask(&[]), &NoParser)),
        "the setting spark.sql.defaultCatalog may change which tables or files it uses"
    );
    let mut commands = daily(&table("orders"));
    commands[3] = message(
        2,
        &joined(&[
            string(2, "daily"),
            number(3, 1),
            message(6, &message(1, &entry("write.data.path"))),
        ]),
    );
    assert_eq!(
        reason(copy(&commands, &ask(&["daily"]), &NoParser)),
        "its table property write.data.path sets where its files are, which production's table uses"
    );
}

#[test]
fn a_sink_is_left_out_and_named() {
    let mut commands = daily(&table("orders"));
    commands.push(output("alerts", 4));
    commands.push(flow("alerts", &table("daily")));
    let made = copy(&commands, &ask(&["daily"]), &NoParser).expect("a copy");
    assert_eq!(made.sinks, ["alerts"]);
    assert_eq!(texts(&made.commands, &[3, 3]).len(), 1);
}

#[test]
fn the_plan_says_where_code_runs() {
    let mapped = |function: Vec<u8>| {
        message(
            28,
            &joined(&[message(1, &table("orders")), message(2, &function)]),
        )
    };
    let python = joined(&[string(1, "f"), message(4, &string(2, "code"))]);
    let commands = daily(&mapped(python));
    assert_eq!(
        reason(copy(&commands, &ask(&["daily"]), &NoParser)),
        "it runs code that the platform cannot look into, which may read or write production"
    );
    let mut allowed = ask(&["daily"]);
    allowed.allow_code = true;
    let made = copy(&commands, &allowed, &NoParser).expect("a copy");
    assert!(made.datasets[0].has_code);
    let made = copy(&daily(&table("orders")), &ask(&["daily"]), &NoParser).expect("a copy");
    assert!(!made.datasets[0].has_code);
}

#[test]
fn a_copy_never_takes_a_name_of_the_pipeline() {
    let mut taken = ask(&["daily"]);
    taken.datasets[0].1 = TableName::new("main", "sales", "DAILY");
    assert_eq!(
        reason(copy(&daily(&table("orders")), &taken, &NoParser)),
        "the name of its copy is taken by another dataset"
    );
    assert_eq!(
        reason(copy(&daily(&table("orders")), &ask(&["other"]), &NoParser)),
        "the definition has no such dataset"
    );
}

/// The numbers of two relations in `Relation`.
const LIMIT: u32 = 8;
const WITH_RELATIONS: u32 = 41;

/// `orders` below `count` relations of the kind `number`, each with its input in field 1.
fn nested(number: u32, count: usize) -> Vec<u8> {
    (0..count).fold(table("orders"), |relation, _| {
        message(number, &message(1, &relation))
    })
}

#[test]
fn a_plan_as_deep_as_the_engine_allows_is_copied() {
    // `Limit` and `WithRelations`: 1,000 messages in each other.
    for number in [LIMIT, WITH_RELATIONS] {
        let copied = copy(&daily(&nested(number, 500)), &ask(&["daily"]), &NoParser);
        assert_eq!(copied.map(|copied| copied.datasets.len()), Ok(1));
    }
}

#[test]
fn a_plan_nested_without_end_is_refused() {
    for number in [LIMIT, WITH_RELATIONS] {
        assert_eq!(
            reason(copy(
                &daily(&nested(number, 5_000)),
                &ask(&["daily"]),
                &NoParser
            )),
            "its plan is nested too deeply"
        );
    }
}

#[test]
fn sql_that_is_not_a_query_is_refused() {
    for text in [
        "INSERT INTO sales.orders SELECT * FROM raw.events",
        "WITH e AS (SELECT * FROM raw.events) INSERT INTO sales.orders SELECT * FROM e",
        "DROP TABLE sales.orders",
        "USE sales",
    ] {
        assert_eq!(
            reason(copy(&daily(&sql(text)), &ask(&["daily"]), &Words)),
            "it runs SQL that is not a query, which could change production",
            "{text}"
        );
    }
}

#[test]
fn only_harmless_settings_of_the_engine_are_copied() {
    let entry = |key: &str| joined(&[string(1, key), string(2, "x")]);
    let in_graph = |key: &str| {
        let mut commands = daily(&table("orders"));
        commands[0] = message(1, &message(5, &entry(key)));
        commands
    };
    let in_flow = |key: &str| {
        let mut commands = daily(&table("orders"));
        commands[4] = message(
            3,
            &joined(&[
                string(2, "daily"),
                string(3, "daily"),
                message(4, &entry(key)),
                message(7, &message(1, &table("orders"))),
            ]),
        );
        commands
    };
    let in_file = |key: &str| {
        let mut commands = daily(&table("orders"));
        commands.push(script(&format!("SET {key} = x;")));
        commands
    };
    let mut wanted = ask(&["daily"]);
    wanted.schema = "sales".to_owned();
    for key in [
        "spark.sql.caseSensitive",
        "SPARK.SQL.CASESENSITIVE",
        "spark.sql.catalog.main",
        "spark.sql.warehouse.dir",
        "spark.sql.streaming.checkpointLocation",
        "krishiv.sql.defaultPath",
        "fs.s3a.endpoint",
    ] {
        for commands in [in_graph(key), in_flow(key), in_file(key)] {
            assert_eq!(
                reason(copy(&commands, &wanted, &Words)),
                format!("the setting {key} may change which tables or files it uses")
            );
        }
    }
    for key in [
        "spark.sql.shuffle.partitions",
        "spark.sql.adaptive.enabled",
        "my.own.key",
    ] {
        for commands in [in_graph(key), in_flow(key), in_file(key)] {
            copy(&commands, &wanted, &Words).expect("a copy");
        }
    }
}

#[test]
fn a_place_in_the_options_of_a_sql_file_is_refused() {
    let commands = vec![
        create(),
        script("CREATE MATERIALIZED VIEW daily OPTIONS (path 'x') AS SELECT * FROM raw.events;"),
    ];
    assert_eq!(
        reason(copy(&commands, &ask(&["daily"]), &Words)),
        "its table property path sets where its files are, which production's table uses"
    );
}

#[test]
fn a_reason_does_not_quote_the_text() {
    for (text, expected) in [
        (
            "SELECT * FROM parquet.`/data/key=hidden`",
            "it reads parquet files by their path",
        ),
        ("SELECT * FROM ${hidden}", "its SQL has a ${...} variable"),
        (
            "SELECT * FROM a.b.c.hidden",
            "a name in it has more than three parts",
        ),
    ] {
        assert_eq!(
            reason(copy(&daily(&sql(text)), &ask(&["daily"]), &Words)),
            expected
        );
    }
    assert_eq!(
        reason(copy(&daily(&table("`hidden")), &ask(&["daily"]), &NoParser)),
        "a name in it cannot be read"
    );
}

#[test]
fn a_definition_that_leaves_a_name_open_is_refused() {
    let mut twice = daily(&table("orders"));
    twice.push(create());
    assert_eq!(
        reason(copy(&twice, &ask(&["daily"]), &NoParser)),
        "the definition creates its graph twice"
    );
    let mut empty = daily(&table("orders"));
    empty[0] = message(1, &string(2, ""));
    assert_eq!(
        reason(copy(&empty, &ask(&["daily"]), &NoParser)),
        "the definition has an empty default catalog or schema"
    );
    let mut unnamed = ask(&["daily"]);
    unnamed.datasets[0].1 = TableName::new("main", "", "daily");
    assert_eq!(
        reason(copy(&daily(&table("orders")), &unnamed, &NoParser)),
        "the name of its copy is not complete"
    );
}

#[test]
fn a_plan_with_a_part_twice_or_an_unknown_one_is_refused() {
    let name = string(1, "orders");
    let named = message(1, &name);
    let unknown = message(
        4,
        &joined(&[message(1, &table("orders")), message(2, &message(777, b""))]),
    );
    for (relation, expected) in [
        (
            message(2, &joined(&[named.clone(), named])),
            "its registered plan gives a value twice",
        ),
        (
            message(2, &message(1, &joined(&[name.clone(), name]))),
            "its registered plan gives a value twice",
        ),
        (
            joined(&[table("orders"), table("daily")]),
            "its registered plan is not a valid message",
        ),
        (
            unknown,
            "its plan has a part that copies do not know (number 777)",
        ),
    ] {
        assert_eq!(
            reason(copy(&daily(&relation), &ask(&["daily"]), &NoParser)),
            expected
        );
    }
}

#[test]
fn bytes_that_are_no_message_are_refused() {
    let overlong = [&[0x08][..], &[0xff; 10], &[0x01]].concat();
    let too_large = [&[0x08][..], &[0xff; 9], &[0x02]].concat();
    for bytes in [
        &[0x80][..],         // a key that does not end
        &[0x08],             // a number that is missing
        &[0x08, 0x80],       // a number that does not end
        &overlong,           // more than ten bytes
        &too_large,          // more than 64 bits
        &[0x0a, 0x05, b'a'], // a length past the end
        &[0x09, 0, 0],       // a fixed number that is cut off
        &[0x0d, 0],
        &[0x0b, 0x0c], // a group
        &[0x02, 0x00], // the field number 0
    ] {
        assert!(fields(bytes).is_err(), "{bytes:?}");
    }
    let largest = [&[0x08][..], &[0xff; 9], &[0x01]].concat();
    assert!(fields(&largest).is_ok_and(|found| found.len() == 1));
}
