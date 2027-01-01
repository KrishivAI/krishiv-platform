// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
use serde_json::json;

use super::*;
use crate::seams::{DatasetClass, DatasetColumn, DatasetKind};

fn member(name: &str, kind: DatasetKind) -> Member {
    Member {
        name: name.to_owned(),
        kind,
        class: DatasetClass::Added,
        operators_match: true,
        reasons: Vec::new(),
        lints: Vec::new(),
        columns: ["Amount", "status"]
            .map(|column| DatasetColumn {
                name: column.to_owned(),
                data_type: json!("long"),
                doc: None,
            })
            .into(),
        reads: Vec::new(),
        user_code: false,
        check_actions: Vec::new(),
        checks: Vec::new(),
        auto_cdc: false,
        connections: Vec::new(),
        changes: Vec::new(),
    }
}

fn graph() -> Vec<Member> {
    vec![
        member("main.sales.orders", DatasetKind::MaterializedView),
        member("main.sales.lines", DatasetKind::StreamingTable),
        member("main.old.lines", DatasetKind::StreamingTable),
        member("main.sales.paid", DatasetKind::TemporaryView),
    ]
}

fn files(dataset: &str, checks: &str) -> Files {
    [(
        "checks/a.yml".to_owned(),
        format!("dataset: {dataset}\nchecks:\n{checks}"),
    )]
    .into()
}

fn check(name: &str, expr: &str, action: &str) -> String {
    format!("  - {{name: {name}, expr: \"{expr}\", action: {action}}}\n")
}

/// The datasets that have checks.
fn checked(members: &[Member]) -> usize {
    members.iter().filter(|m| !m.checks.is_empty()).count()
}

#[test]
fn a_file_of_checks_is_attached_to_its_dataset() -> Result<(), ApiError> {
    for dataset in ["orders", "main.sales.orders"] {
        let mut members = graph();
        attach(
            &files(dataset, &check("positive", "amount > 0", WARN)),
            &mut members,
        )?;
        assert_eq!(
            members[0].checks,
            [Check {
                name: "positive".to_owned(),
                expr: "(`amount` > 0)".to_owned(),
                action: WARN.to_owned(),
            }]
        );
        assert_eq!(checked(&members), 1);
    }
    Ok(())
}

#[test]
fn files_outside_checks_are_not_read() -> Result<(), ApiError> {
    let mut members = graph();
    let files: Files = [
        ("conf/checks.yml".to_owned(), "nonsense".to_owned()),
        ("checks/readme.sql".to_owned(), "SELECT 1".to_owned()),
    ]
    .into();
    attach(&files, &mut members)?;
    assert_eq!(checked(&members), 0);
    Ok(())
}

#[test]
fn what_cannot_be_carried_out_is_refused_by_its_class() {
    for action in ["drop", "fail", "quarantine"] {
        let got = attach(
            &files("orders", &check("c", "amount > 0", action)),
            &mut graph(),
        );
        assert_eq!(
            got.err().and_then(|e| e.class().map(str::to_owned)),
            Some(crate::CHECK_ACTION_UNSUPPORTED.to_owned()),
            "{action}"
        );
    }
}

#[test]
fn a_file_that_cannot_be_used_is_refused() {
    let good = check("c", "amount > 0", WARN);
    let many: String = (0..=MAX_PER_DATASET)
        .map(|n| check(&format!("c{n}"), "amount > 0", WARN))
        .collect();
    let long = "n".repeat(MAX_NAME + 1);
    for (dataset, checks) in [
        ("absent", good.clone()),
        ("lines", good.clone()),
        ("paid", good.clone()),
        ("\"ord`ers\"", good.clone()),
        ("orders", format!("{good}{good}")),
        ("orders", many),
        ("orders", check("c", "nope > 0", WARN)),
        ("orders", check("c", "sum(amount) > 0", WARN)),
        ("orders", check("c", "amount > 0", "ignore")),
        ("orders", check("'a b'", "amount > 0", WARN)),
        ("orders", check(&long, "amount > 0", WARN)),
        ("orders", "  - {name: c, expr: \"amount > 0\"}\n".to_owned()),
        ("orders", format!("{good}owner: me\n")),
    ] {
        let got = attach(&files(dataset, &checks), &mut graph());
        assert_eq!(
            got.err().and_then(|e| e.class().map(str::to_owned)),
            Some(DEFINITION_INVALID.to_owned()),
            "{dataset}: {checks}"
        );
    }
}
