// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
#![expect(clippy::expect_used, reason = "tests")]

use serde_json::json;

use super::*;

/// A plan with nothing left open, in which the given fields are replaced.
fn plan(fields: &Value) -> String {
    let mut plan = json!({
        "schema_version": PLAN_VERSION,
        "statement_class": "query",
        "explain": null,
        "partial": false,
        "securables": [],
        "output_schema": [],
        "lineage": [],
        "filters": [],
        "warnings": [],
    });
    for (key, value) in fields.as_object().expect("an object") {
        plan[key] = value.clone();
    }
    plan.to_string()
}

fn reads(fields: &Value) -> ViewReads {
    ViewReads::from_plan(&plan(fields)).expect("a plan")
}

fn securable(kind: &str, name: &[&str]) -> ViewReads {
    reads(&json!({"securables": [
        {"kind": kind, "name": name, "display": name.join("."), "privilege": "SELECT", "columns": []},
    ]}))
}

fn volume(prefix: &str) -> ViewReads {
    ViewReads {
        volumes: BTreeMap::from([(
            Name::new("main", "sales", "files"),
            BTreeSet::from([prefix.to_owned()]),
        )]),
        ..ViewReads::default()
    }
}

fn open(gap: Gap) -> ViewReads {
    ViewReads {
        gap: Some(gap),
        ..ViewReads::default()
    }
}

#[test]
fn tables_and_views_are_read_by_their_folded_names() {
    let read = reads(&json!({"securables": [
        {"kind": "namespace", "name": ["main", "sales"]},
        {"kind": "table", "name": ["Main", "Sales", "Orders"]},
        {"kind": "column", "name": ["main", "sales", "orders", "id"]},
        {"kind": "view", "name": ["main", "sales", "V1"]},
        {"kind": "table", "name": ["main", "sales", "v1"]},
    ]}));
    assert_eq!(
        read.relations,
        BTreeMap::from([
            (Name::new("main", "sales", "orders"), false),
            (Name::new("main", "sales", "v1"), true),
        ])
    );
    assert_eq!(read.gap, None);
}

#[test]
fn an_expanded_view_is_read_from_the_columns_and_the_filters() {
    let source = |view: Value| json!({"table": ["main", "sales", "orders"], "column": "id", "via_view": view});
    let read = reads(&json!({
        "lineage": [{"ordinal": 0, "output": "id", "transform": "identity",
                     "sources": [source(Value::Null), source(json!(["main", "sales", "v1"]))]}],
        "filters": [{"kind": "where", "table": ["main", "sales", "orders"], "column": "id",
                     "via_view": ["main", "sales", "v2"]}],
    }));
    assert_eq!(
        read.relations,
        BTreeMap::from([
            (Name::new("main", "sales", "v1"), true),
            (Name::new("main", "sales", "v2"), true),
        ])
    );
    assert_eq!(read.gap, None);
    let short = reads(&json!({"filters": [{"via_view": ["v1"]}]}));
    assert_eq!(short, open(Gap::Partial));
}

#[test]
fn a_path_in_a_volume_is_the_volume() {
    for path in [
        "/Volumes/main/sales/files/in/a.csv",
        "dbfs:/Volumes/main/sales/files/in/a.csv",
        "dbfs:///Volumes/main/sales/files//in/a.csv",
        "vol://main.sales.files/in/a.csv",
    ] {
        assert_eq!(securable("path", &[path]), volume("in/a.csv"), "{path}");
    }
    for path in ["/Volumes/main/sales/files", "vol://main.sales.files"] {
        assert_eq!(securable("path", &[path]), volume(""), "{path}");
    }
}

#[test]
fn a_volume_path_that_names_no_volume_leaves_the_view_open() {
    for path in [
        "/Volumes/main/sales",
        "/Volumes/main/sales/files/../other",
        "vol://main.sales/in",
        "vol://main..files/in",
        "vol://main.sales.files.more/in",
        "vol://main.sales.files/../other",
    ] {
        assert_eq!(securable("path", &[path]), open(Gap::Partial), "{path}");
    }
}

#[test]
fn another_path_stays_a_path() {
    for path in ["s3://bucket/Volumes/a/b/c", "/data/in", "Volumes/a/b/c"] {
        let read = securable("path", &[path]);
        assert_eq!(read.paths, BTreeSet::from([path.to_owned()]), "{path}");
        assert_eq!((read.volumes.len(), read.gap), (0, None), "{path}");
    }
}

#[test]
fn only_the_engines_own_functions_are_known() {
    for name in [
        &["upper"][..],
        &["system", "builtin", "upper"],
        &["SYSTEM", "Session", "f"],
    ] {
        assert_eq!(
            securable("function", name),
            ViewReads::default(),
            "{name:?}"
        );
    }
    for name in [
        &["main", "sales", "f"][..],
        &["system", "ai", "f"],
        &["s", "f"],
    ] {
        assert_eq!(securable("function", name), open(Gap::Function), "{name:?}");
    }
}

#[test]
fn what_is_not_known_leaves_the_view_open() {
    for (kind, name) in [
        ("connection", &["crm"][..]),
        ("secret", &["scope", "key"]),
        ("system", &["system", "ai", "agent_activity"]),
        ("something new", &["x"]),
        ("table", &["sales", "orders"]),
        ("view", &["v1"]),
        ("path", &["a", "b"]),
    ] {
        assert_eq!(securable(kind, name), open(Gap::Partial), "{kind}");
    }
    assert_eq!(reads(&json!({"partial": true})), open(Gap::Partial));
    for (warning, gap) in [
        ("VIEW_NOT_EXPANDED", Some(Gap::Partial)),
        ("UNSUPPORTED_READ_SHAPE", Some(Gap::Partial)),
        ("LINEAGE_OPAQUE_UDF", Some(Gap::Function)),
        ("USER_CODE_RAN_AT_ANALYSIS", None),
    ] {
        assert_eq!(reads(&json!({"warnings": [warning]})).gap, gap, "{warning}");
    }
    // The first of the reasons is kept, in either order.
    let both = json!({"partial": true, "warnings": ["LINEAGE_OPAQUE_UDF"]});
    assert_eq!(reads(&both), open(Gap::Function));
}

#[test]
fn only_a_whole_plan_of_the_known_version_is_read() {
    assert!(matches!(
        ViewReads::from_plan("== Physical Plan =="),
        Err(PlanError::Json(_))
    ));
    for (document, version) in [
        (json!({}), ""),
        (
            json!({"schema_version": "krishiv.analyze.v2"}),
            "krishiv.analyze.v2",
        ),
    ] {
        let error = ViewReads::from_plan(&document.to_string()).expect_err("no plan");
        assert!(
            matches!(&error, PlanError::Version(v) if v == version),
            "{error}"
        );
    }
    for field in ["partial", "securables", "lineage", "filters", "warnings"] {
        let mut document: Value = serde_json::from_str(&plan(&json!({}))).expect("JSON");
        document.as_object_mut().expect("an object").remove(field);
        assert!(
            matches!(
                ViewReads::from_plan(&document.to_string()),
                Err(PlanError::Json(_))
            ),
            "{field}"
        );
    }
}

#[test]
fn the_wait_doubles_up_to_a_day() {
    let waits: Vec<f64> = [i32::MIN, 1, 2, 3, 11, i32::MAX].map(backoff).to_vec();
    assert_eq!(
        waits,
        [120.0, 120.0, 240.0, 480.0, DAY_SECONDS, DAY_SECONDS]
    );
}
