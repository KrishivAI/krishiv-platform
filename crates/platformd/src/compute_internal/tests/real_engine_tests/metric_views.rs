// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! DI-2: metric views end to end on a real engine that was told the listener's metric view routes: created, read
//! with `measure()`, replaced and dropped by SQL, each step as far as the person's own grants allow. Every refusal
//! is followed by the grant it lacked and the same statement succeeding, so no refusal has another cause.

use uuid::Uuid;

use super::writes::{failure, succeeds, with_a_writer};
use super::{Lab, TestResult};

/// `CREATE <head> lab.n.<name>` over `lab.n.t`: the dimension `odd` and the measure `total`, computed by `measure`.
fn create(head: &str, name: &str, measure: &str) -> String {
    format!(
        "CREATE {head} lab.n.{name} WITH METRICS LANGUAGE YAML AS $$\nversion: 0.1\nsource: lab.n.t\n\
         dimensions:\n  - name: odd\n    expr: a % 2\nmeasures:\n  - name: total\n    expr: {measure}\n$$"
    )
}

/// Reads `lab.n.<name>` and checks the totals of the even and the odd rows.
fn totals(name: &str, even: i64, odd: i64) -> String {
    format!(
        "SELECT assert_true(count(*) = 2 AND sum(if(odd = 0, s, 0)) = {even} AND sum(if(odd = 1, s, 0)) = {odd}) \
         FROM (SELECT odd, measure(total) AS s FROM lab.n.{name} GROUP BY odd)"
    )
}

/// Runs `text` as `who`, who may not: it fails.
async fn refused(lab: &Lab, who: Uuid, text: &str) -> TestResult {
    let end = lab.writing(who, text).await?;
    failure(end).map_err(|e| format!("{text}: {e}\n{}", lab.log()))?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn a_metric_view_is_created_read_replaced_and_dropped_within_each_person_s_grants()
-> TestResult {
    let (lab, ben) = with_a_writer(Lab::started(&["lab"], false, true).await?).await?;
    let asha = lab.asha;
    succeeds(&lab, asha, "INSERT INTO lab.n.t VALUES (1), (2), (3)").await?;
    succeeds(&lab, asha, &create("VIEW", "mv", "sum(a)")).await?;
    succeeds(&lab, asha, &totals("mv", 2, 4)).await?;

    // Ben reads the source: what he lacks is the view.
    refused(&lab, ben, &totals("mv", 2, 4)).await?;
    lab.grant(ben, "READ", "metric_view", "mv").await?;
    succeeds(&lab, ben, &totals("mv", 2, 4)).await?;

    // Eve reads the view and not its source: asha's access to the source is not lent to her.
    let eve = lab.person("eve").await?;
    lab.grant(eve, "USE", "catalog", "lab").await?;
    lab.grant(eve, "USE", "schema", "n").await?;
    lab.grant(eve, "READ", "metric_view", "mv").await?;
    refused(&lab, eve, &totals("mv", 2, 4)).await?;
    lab.grant(eve, "READ", "table", "t").await?;
    succeeds(&lab, eve, &totals("mv", 2, 4)).await?;

    // A new view needs `CREATE VIEW` on the schema.
    refused(&lab, ben, &create("VIEW", "his", "max(a)")).await?;
    lab.grant(ben, "CREATE view", "schema", "n").await?;
    succeeds(&lab, ben, &create("VIEW", "his", "max(a)")).await?;
    succeeds(&lab, ben, &totals("his", 2, 3)).await?;

    // Another person's view needs `MANAGE`; a refused change changes nothing.
    let replace = create("OR REPLACE VIEW", "mv", "sum(a) * 10");
    refused(&lab, ben, &replace).await?;
    refused(&lab, ben, "DROP VIEW lab.n.mv").await?;
    succeeds(&lab, asha, &totals("mv", 2, 4)).await?;
    lab.grant(ben, "MANAGE", "metric_view", "mv").await?;
    succeeds(&lab, ben, &replace).await?;
    succeeds(&lab, asha, &totals("mv", 20, 40)).await?;
    succeeds(&lab, ben, "DROP VIEW lab.n.mv").await?;
    refused(&lab, asha, &totals("mv", 20, 40)).await?;
    succeeds(&lab, asha, &totals("his", 2, 3)).await
}
