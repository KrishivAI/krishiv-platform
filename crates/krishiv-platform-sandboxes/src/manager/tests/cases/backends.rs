// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The install's record of what a backend can do.

use super::*;

/// The records so far, oldest first: whether the backend keeps users apart, and why not.
async fn records(bench: &Bench) -> Result<Vec<(String, Option<String>)>, Box<dyn Error>> {
    let mut admin = bench.db.connect_admin().await?;
    Ok(sqlx::query_as(
        "SELECT details->>'separates_customer_code', details->>'separation_limit' FROM install_audit_records \
         WHERE action = 'sandbox.backend.capability_changed' AND object_kind = 'sandbox_backend' \
         AND object_id = 'fake' ORDER BY at, id",
    )
    .fetch_all(&mut admin)
    .await?)
}

/// Opens the wall for `reason`, or closes it.
fn wall(bench: &Bench, reason: Option<&str>) {
    let caps = &mut bench.world.state().caps;
    caps.separates_customer_code = reason.is_none();
    caps.separation_limit = reason.map(str::to_owned);
}

#[tokio::test]
async fn a_wall_that_falls_is_recorded_once_with_its_reason() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let up = || ("true".to_owned(), None);
    let down = |reason: &str| ("false".to_owned(), Some(reason.to_owned()));
    manager.0.sweep().await;
    manager.0.sweep().await;
    assert_eq!(records(&bench).await?, [up()], "where it started, once");

    wall(&bench, Some("port 5432 is reached"));
    manager.0.sweep().await;
    manager.0.sweep().await;
    assert_eq!(records(&bench).await?, [up(), down("port 5432 is reached")]);

    wall(&bench, Some("the check could not run"));
    manager.0.sweep().await;
    wall(&bench, None);
    manager.0.sweep().await;
    let all = [
        up(),
        down("port 5432 is reached"),
        down("the check could not run"),
        up(),
    ];
    assert_eq!(records(&bench).await?, all, "another cause, and the return");

    // The next process, and a second one beside it, know what the install has recorded.
    let (next, beside) = (bench.manager(), bench.manager());
    tokio::join!(next.0.sweep(), beside.0.sweep());
    assert_eq!(records(&bench).await?, all);
    wall(&bench, Some("port 5432 is reached"));
    tokio::join!(next.0.sweep(), beside.0.sweep());
    assert_eq!(records(&bench).await?.len(), 5, "one record of one change");
    Ok(())
}

#[tokio::test]
async fn a_wall_that_falls_leaves_what_runs_alone() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let running = bench.start(&manager, bench.session()).await?;
    wall(&bench, Some("port 5432 is reached"));
    manager.0.sweep().await;
    assert_eq!(manager.get(running).await?.state, SandboxState::Running);
    Ok(())
}
