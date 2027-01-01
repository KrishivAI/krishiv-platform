// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! The check of a compute's deployed pipelines on its engine: what it finds, who may ask and what they see, and that a
//! pipeline that needs a decision starts no run on that engine.

use krishiv_platform_pipelines::seams::EngineOn;
use krishiv_platform_pipelines::{DECISION_REQUIRED, EngineChecks};

use crate::common::{COMPUTE, USE_COMPUTE};

use super::*;

/// The compute of [`on_compute`].
const ETL: Uuid = Uuid::from_u128(7);

const STORED: &str = "SELECT concat_ws(' ', engine_version, outcome) FROM pipeline_engine_checks ORDER BY engine_version";

fn engine(version: &str) -> EngineOn {
    EngineOn {
        member_id: Uuid::from_u128(70),
        version: version.to_owned(),
    }
}

/// A deployed pipeline on the compute `etl`, whose engine is version 2.
async fn on_compute() -> Fallible<Running> {
    let it = Running::new().await?;
    let place = it.case.place;
    let mut tx = it.case.db.store.workspace(place.org, place.ws).await?;
    sqlx::query(
        "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, backend, \
         spark_version, owner_principal, created_by) \
         VALUES ($1, $2, $3, 'etl', 'etl', 'abcdefghijklmnopqrstuvwxyz', 'shared', 'small', 'sql', 'local', '4.1', $4, $4)",
    )
    .bind(place.org)
    .bind(place.ws)
    .bind(ETL)
    .bind(it.case.maker.principal_id)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE pipelines SET compute_id = $1")
        .bind(ETL)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    it.case.fake.world().engine = Some(engine("2"));
    it.work.shop().engine_version = Some("2".to_owned());
    Ok(it)
}

/// The engine now reads the definition of `orders` in another way.
fn changes(it: &Running) {
    it.case.fake.world().members = vec![member("orders", DatasetClass::DefinitionChanged)];
}

async fn check(it: &Running, by: &Router) -> Fallible<Answer> {
    let ws = krishiv_platform_types::WorkspaceId::from_uuid(it.case.place.ws);
    let path = format!("/api/v1/w/{ws}/computes/etl:check-pipelines");
    send(by, "POST", &path, None).await
}

/// The one pipeline of a check by somebody who holds everything.
async fn found(it: &Running) -> Fallible<Value> {
    let answer = check(it, &it.other(ALL)?).await?;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    let pipelines = answer.body["pipelines"].as_array().ok_or("no pipelines")?;
    assert_eq!(pipelines.len(), 1, "{}", answer.body);
    Ok(pipelines[0].clone())
}

/// Asks for a run and takes it to its start.
async fn start_one(it: &Running) -> Fallible<Progress> {
    let job_run = it.queued().await?;
    assert_eq!(it.step(job_run).await?, Progress::Running, "resolved");
    it.step(job_run).await
}

#[tokio::test]
async fn a_pipeline_that_fits_is_unchanged_and_runs() -> Fallible {
    let it = on_compute().await?;
    let answer = check(&it, &it.other(ALL)?).await?;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert_eq!(
        answer.body,
        json!({
            "engine_version": "2",
            "pipelines": [
                { "id": it.case.id, "name": "Orders", "outcome": "unchanged", "datasets": [] },
            ],
        })
    );
    // It was asked as the owner, whose rights the runs use, and not as the caller.
    assert_eq!(
        it.case.fake.world().checked,
        [(it.case.maker.principal_id, engine("2"))]
    );
    assert_eq!(it.texts(STORED).await?, ["2 unchanged"]);
    assert_eq!(start_one(&it).await?, Progress::Running);
    Ok(())
}

#[tokio::test]
async fn a_pipeline_that_needs_a_decision_starts_no_run_until_it_is_deployed_again() -> Fallible {
    let it = on_compute().await?;
    changes(&it);
    let pipeline = found(&it).await?;
    assert_eq!(pipeline["outcome"], "needs_decision", "{pipeline}");
    assert_eq!(
        pipeline["datasets"],
        json!([{ "name": "orders" }]),
        "{pipeline}"
    );

    assert_eq!(start_one(&it).await?, failed(DECISION_REQUIRED));
    assert_eq!(it.last("class").await?, DECISION_REQUIRED);
    assert!(it.work.shop().asks.is_empty(), "the engine got no run");

    // Another deploy makes another version, which the old answer says nothing about.
    {
        let mut world = it.case.fake.world();
        world.fingerprint = "g2".to_owned();
        world.members = vec![member("orders", DatasetClass::Added)];
    }
    it.case.deployed().await?;
    assert_eq!(start_one(&it).await?, Progress::Running);
    Ok(())
}

#[tokio::test]
async fn a_decision_for_one_engine_version_stops_no_run_on_another() -> Fallible {
    let it = on_compute().await?;
    changes(&it);
    found(&it).await?;
    it.work.shop().engine_version = Some("1".to_owned());
    assert_eq!(start_one(&it).await?, Progress::Running);
    Ok(())
}

#[tokio::test]
async fn an_engine_that_does_not_answer_leaves_what_was_found_before() -> Fallible {
    let it = on_compute().await?;
    changes(&it);
    found(&it).await?;
    let id = it.pipeline().await?;
    it.case.fake.world().unaskable.insert(id);
    let pipeline = found(&it).await?;
    assert_eq!(pipeline["outcome"], "not_checked", "{pipeline}");
    assert_eq!(it.texts(STORED).await?, ["2 needs_decision"]);

    // So does an engine that compared the files with another version than the live one.
    let foreign = it.case.fake.foreign(9);
    {
        let mut world = it.case.fake.world();
        world.unaskable.clear();
        world.members = vec![member("orders", DatasetClass::Added)];
        world.live = Some(foreign);
    }
    let pipeline = found(&it).await?;
    assert_eq!(pipeline["outcome"], "not_checked", "{pipeline}");
    assert_eq!(it.texts(STORED).await?, ["2 needs_decision"]);
    Ok(())
}

#[tokio::test]
async fn a_compute_without_an_engine_checks_nothing() -> Fallible {
    let it = on_compute().await?;
    it.case.fake.world().engine = None;
    let answer = check(&it, &it.other(ALL)?).await?;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert_eq!(answer.body.get("engine_version"), None, "{}", answer.body);
    assert_eq!(
        answer.body["pipelines"][0]["outcome"], "not_checked",
        "{}",
        answer.body
    );
    assert!(it.texts(STORED).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_refused_definition_is_told_in_full_only_to_who_may_change_it() -> Fallible {
    let it = on_compute().await?;
    it.case.fake.world().problems = vec![krishiv_platform_pipelines::seams::GraphProblem {
        message: "no such function: secret_name".to_owned(),
        class: Some("UNRESOLVED_ROUTINE".to_owned()),
        file: None,
        line: None,
        column: None,
        dataset: None,
    }];
    let pipeline = found(&it).await?;
    assert_eq!(pipeline["outcome"], "refused", "{pipeline}");
    assert!(pipeline["message"].is_string(), "{pipeline}");
    assert_eq!(it.texts(STORED).await?, ["2 refused"]);

    let answer = check(&it, &it.other(&["read", COMPUTE])?).await?;
    let pipeline = &answer.body["pipelines"][0];
    assert_eq!(pipeline["outcome"], "refused", "{}", answer.body);
    assert_eq!(pipeline.get("message"), None, "{}", answer.body);
    Ok(())
}

#[tokio::test]
async fn a_caller_sees_only_the_pipelines_and_datasets_that_they_may_read() -> Fallible {
    let it = on_compute().await?;
    changes(&it);
    it.case.fake.world().hidden = vec!["orders".to_owned()];
    let reader = check(&it, &it.other(&["read", COMPUTE])?).await?;
    let pipeline = &reader.body["pipelines"][0];
    assert_eq!(pipeline["outcome"], "needs_decision", "{}", reader.body);
    assert_eq!(pipeline["datasets"], json!([]), "{}", reader.body);

    let asked = it.case.fake.world().checked.len();
    let stranger = check(&it, &it.other(&[COMPUTE])?).await?;
    assert_eq!(stranger.status, StatusCode::OK, "{}", stranger.body);
    assert_eq!(stranger.body["pipelines"], json!([]), "{}", stranger.body);
    assert_eq!(
        it.case.fake.world().checked.len(),
        asked,
        "a hidden pipeline is not asked about"
    );
    Ok(())
}

#[tokio::test]
async fn only_who_manages_the_compute_may_ask() -> Fallible {
    let it = on_compute().await?;
    let user = check(&it, &it.other(&["read", "write", "manage", USE_COMPUTE])?).await?;
    assert_eq!(user.status, StatusCode::FORBIDDEN, "{}", user.body);
    // The owner of the pipeline holds nothing on the compute.
    let owner = check(&it, &it.owner).await?;
    assert_eq!(owner.status, StatusCode::NOT_FOUND, "{}", owner.body);
    assert!(it.case.fake.world().checked.is_empty());
    Ok(())
}

#[tokio::test]
async fn nothing_is_asked_in_the_name_of_an_owner_who_has_not_agreed() -> Fallible {
    let it = on_compute().await?;
    it.case
        .change("UPDATE pipelines SET owner_unasked = true")
        .await?;
    let pipeline = found(&it).await?;
    assert_eq!(pipeline["outcome"], "not_checked", "{pipeline}");
    assert!(it.case.fake.world().checked.is_empty());
    Ok(())
}

#[tokio::test]
async fn the_check_before_an_upgrade_asks_the_engine_that_does_not_serve_yet() -> Fallible {
    let it = on_compute().await?;
    changes(&it);
    it.case.fake.world().engine = Some(engine("1"));
    let place = it.case.place;
    let counts = it
        .pipelines
        .check_before_upgrade(place.org, place.ws, ETL, &engine("3"))
        .await
        .map_err(|e| e.message().to_owned())?;
    assert_eq!(
        counts,
        EngineChecks {
            needs_decision: 1,
            ..EngineChecks::default()
        }
    );
    assert_eq!(
        it.case.fake.world().checked,
        [(it.case.maker.principal_id, engine("3"))]
    );
    assert_eq!(it.texts(STORED).await?, ["3 needs_decision"]);

    // The engine that serves keeps its own answer.
    it.case.fake.world().members = vec![member("orders", DatasetClass::Added)];
    it.case.fake.world().engine = Some(engine("2"));
    found(&it).await?;
    assert_eq!(it.texts(STORED).await?, ["2 unchanged", "3 needs_decision"]);
    Ok(())
}
