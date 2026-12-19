// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The removal of old table statistics (OP2-2): after 7 days a row stays for each table and hour, after 90 days
//! none but a table's last 30, in steps of a bounded size.

use std::error::Error;

use jiff::Timestamp;
use krishiv_platform_store::queue::housekeeping::{Step, Work};
use krishiv_platform_store::table_stats::StatsRetention;
use krishiv_platform_testkit::TestDb;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

#[tokio::test]
async fn old_rows_are_thinned_then_removed_in_batches() -> TestResult {
    let db = TestDb::new().await?;
    let (org, ws) = (Uuid::new_v4(), Uuid::new_v4());
    let (stream, quiet) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'a', 'a')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', 'a')")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'a', 'a', 'a', 'local')",
    )
    .bind(org)
    .bind(ws)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    // `rows` commits a minute apart, from the start of the hour `days` ago.
    let mut tx = db.store.workspace(org, ws).await?;
    for (table, days, first_seq, rows) in [
        (stream, 10, 1, 180),
        (stream, 1, 181, 40),
        (quiet, 100, 1, 40),
    ] {
        sqlx::query(
            "INSERT INTO table_commit_stats (org_id, workspace_id, table_id, seq, at, snapshot_id, format_version) \
             SELECT $1, $2, $3, $5 + g, \
                    date_trunc('hour', now() - make_interval(days => $4), 'UTC') + make_interval(mins => g), g, 2 \
             FROM generate_series(0, $6 - 1) AS g",
        )
        .bind(org)
        .bind(ws)
        .bind(table)
        .bind(days)
        .bind(i64::from(first_seq))
        .bind(rows)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;

    let work = StatsRetention { batch: 50 };
    let mut steps = 0;
    loop {
        let mut tx = db.store.cross_organization().await?;
        let step = work.run(&mut tx, Timestamp::now()).await?;
        tx.commit().await?;
        steps += 1;
        assert!(steps < 20, "the removal does not end");
        if step == Step::Done {
            break;
        }
    }
    // 177 rows of the stream and 10 of the quiet table, 50 a step.
    assert_eq!(steps, 4);

    let mut tx = db.store.workspace(org, ws).await?;
    let left: Vec<(Uuid, i64)> = sqlx::query_as("SELECT table_id, seq FROM table_commit_stats")
        .fetch_all(&mut *tx)
        .await?;
    let of = |table| {
        let mut seqs: Vec<i64> = left
            .iter()
            .filter(|(t, _)| *t == table)
            .map(|(_, s)| *s)
            .collect();
        seqs.sort_unstable();
        seqs
    };
    let hourly: Vec<i64> = [60, 120, 180].into_iter().chain(181..=220).collect();
    assert_eq!(of(stream), hourly);
    assert_eq!(of(quiet), (11..=40).collect::<Vec<i64>>());
    Ok(())
}
