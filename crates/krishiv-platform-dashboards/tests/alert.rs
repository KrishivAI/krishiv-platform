// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The alert document and the module's sections of `krishiv.yaml`: what is refused, and the JSON forms.

use std::error::Error;

use krishiv_platform_dashboards::alert::{Alert, Condition, OnNoData, Operator, Reduce};
use krishiv_platform_dashboards::document::DocumentError;
use krishiv_platform_dashboards::project::ProjectObjects;
use serde_json::{Value, json};

type TestResult = Result<(), Box<dyn Error>>;

fn late_orders() -> Value {
    json!({
        "version": 1,
        "title": "Late orders",
        "saved_query": "late_orders",
        "condition": {
            "type": "threshold", "column": "n", "reduce": "first", "operator": "gt", "threshold": 100.0
        },
        "every_minutes": 5
    })
}

fn with(field: &str, value: Value) -> Result<Alert, serde_json::Error> {
    let mut document = late_orders();
    document[field] = value;
    serde_json::from_value(document)
}

#[test]
fn an_alert_reads_with_its_defaults_and_writes_back() -> TestResult {
    let alert: Alert = serde_json::from_value(late_orders())?;
    alert.validate()?;
    assert_eq!((alert.for_seconds, alert.on_no_data), (0, OnNoData::NoData));
    assert_eq!(
        alert.condition,
        Condition::Threshold {
            column: "n".to_owned(),
            reduce: Reduce::First,
            operator: Operator::Gt,
            threshold: 100.0
        }
    );
    let again: Alert = serde_json::from_value(serde_json::to_value(&alert)?)?;
    assert_eq!(again, alert);
    with("condition", json!({"type": "any_rows"}))?.validate()?;
    Ok(())
}

#[test]
fn an_alert_that_could_not_run_is_refused() -> TestResult {
    let refused = [
        ("version", json!(2)),
        ("title", json!("  ")),
        ("saved_query", json!("Late Orders")),
        ("parameters", json!({"Day": "1"})),
        (
            "condition",
            json!({"type": "threshold", "column": " ", "reduce": "max", "operator": "lt", "threshold": 1.0}),
        ),
        ("every_minutes", json!(0)),
        ("every_minutes", json!(1_441)),
        ("for_seconds", json!(86_401)),
        ("panel", json!({"dashboard": "sales", "panel": "No"})),
        ("destinations", json!(["ops", "ops"])),
        ("destinations", json!([""])),
        (
            "destinations",
            json!((0..11).map(|n| format!("d{n}")).collect::<Vec<_>>()),
        ),
    ];
    for (field, value) in refused {
        assert!(
            with(field, value.clone())?.validate().is_err(),
            "{field}: {value}"
        );
    }
    Ok(())
}

#[test]
fn who_it_runs_as_and_whether_it_is_on_are_no_fields_of_the_document() {
    for field in ["run_as", "enabled"] {
        assert!(with(field, json!(true)).is_err(), "{field}");
    }
    assert!(with("condition", json!({"type": "any_rows", "column": "n"})).is_err());
}

#[test]
fn a_project_names_every_problem_with_its_section() -> TestResult {
    let project: ProjectObjects = serde_json::from_value(json!({
        "queries": {"late_orders": {"version": 1, "title": "Late orders", "sql": "SELECT count(*) AS n FROM orders"}},
        "dashboards": {"Sales": {"version": 1, "title": "Sales"}, "empty": {"version": 1, "title": ""}},
        "alerts": {"late_orders": late_orders()}
    }))?;
    let problems = project.problems();
    assert_eq!(problems.len(), 2, "{problems:?}");
    assert_eq!(
        (problems[0].section, problems[0].name.as_str()),
        ("dashboards", "Sales")
    );
    assert_eq!(problems[1].problem, DocumentError::NoTitle);
    assert!(serde_json::from_value::<ProjectObjects>(json!({"dashboard": {}})).is_err());
    Ok(())
}
