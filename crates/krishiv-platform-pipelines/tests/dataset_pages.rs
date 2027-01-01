// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the pages of a materialized view or a streaming table are told: its state, its refreshes and its use, who may
//! read each of them, and the daily count they come from.
#[expect(
    dead_code,
    reason = "tests/pipelines.rs uses the helpers this file does not"
)]
mod common;
#[path = "common/deployed.rs"]
#[expect(
    dead_code,
    reason = "tests/deploy.rs uses the helpers this file does not"
)]
mod deployed;

use axum::http::StatusCode;
use common::{ALL, Answer, Fallible, Workspace, pipelines, send};
use deployed::Case;
use krishiv_platform_types::{PipelineUpdateId, PlatformId as _};
use serde_json::{Value, json};
use uuid::Uuid;

/// The path of one of the pages of `orders`.
fn page(case: &Case, rest: &str) -> String {
    let pipelines = case.place.path("");
    let workspace = pipelines.trim_end_matches("/pipelines");
    format!("{workspace}/datasets/main.sales.orders/{rest}")
}

async fn get(case: &Case, rest: &str) -> Fallible<Answer> {
    send(&case.owner, "GET", &page(case, rest), None).await
}

/// Adds a run of the pipeline that is over, `hours` ago, with its refresh of `orders`.
async fn refreshed(case: &Case, hours: i32, state: &str) -> Fallible<PipelineUpdateId> {
    let update = Uuid::now_v7();
    let mut tx = case
        .db
        .store
        .workspace(case.place.org, case.place.ws)
        .await?;
    sqlx::query(
        "INSERT INTO updates (org_id, workspace_id, id, pipeline_id, job_run_id, trigger_kind, requested_by,
                              request_id, state, queued_at, ended_at, settled_at)
         SELECT org_id, workspace_id, $1, id, gen_random_uuid(), 'manual', gen_random_uuid(), gen_random_uuid(),
                $2, now() - $3 * interval '1 hour', now(), now()
         FROM pipelines",
    )
    .bind(update)
    .bind(state)
    .bind(hours)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO table_refreshes (org_id, workspace_id, update_id, dataset_name, dataset_id, state, method)
         SELECT org_id, workspace_id, $1, name, id, $2, 'full' FROM pipeline_datasets WHERE name = 'orders'",
    )
    .bind(update)
    .bind(state)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(PipelineUpdateId::from_uuid(update))
}

/// Gives the table of `orders` its rows in the catalog, which is where the count finds its full name.
async fn in_the_catalog(case: &Case) -> Fallible<()> {
    let table = case.fake.world().tables["orders"];
    let person = Uuid::now_v7();
    let (org, ws) = (case.place.org, case.place.ws);
    let mut tx = case.db.store.workspace(org, ws).await?;
    let catalog: Uuid = sqlx::query_scalar(
        "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by)
         VALUES ($1, $2, gen_random_uuid(), 'main', 'main', 'managed', $3, $3) RETURNING id",
    )
    .bind(org)
    .bind(ws)
    .bind(person)
    .fetch_one(&mut *tx)
    .await?;
    let schema: Uuid = sqlx::query_scalar(
        "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by)
         VALUES ($1, $2, gen_random_uuid(), $3, 'sales', 'sales', $4, $4) RETURNING id",
    )
    .bind(org)
    .bind(ws)
    .bind(catalog)
    .bind(person)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, created_by)
         VALUES ($1, $2, $3, $4, 'materialized_view', 'relation', 'orders', 'orders', $5, $5)",
    )
    .bind(org)
    .bind(ws)
    .bind(table)
    .bind(schema)
    .bind(person)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Adds a statement of today. `None` is a statement whose tables the engine did not tell.
async fn statement(
    case: &Case,
    cpu_ms: Option<i64>,
    read: Option<&[&str]>,
    written: Option<&[&str]>,
) -> Fallible<()> {
    let mut tx = case
        .db
        .store
        .workspace(case.place.org, case.place.ws)
        .await?;
    sqlx::query(
        "INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, ended_at, member_id, state,
                                    ended_by, seq, cpu_ns, tables_read, tables_written)
         VALUES ($1, $2, 'c', 's', $3, now(), 'm', 'finished', 'engine', 1, $4, $5, $6)",
    )
    .bind(case.place.org)
    .bind(case.place.ws)
    .bind(Uuid::now_v7().to_string())
    .bind(cpu_ms.map(|ms| ms * 1_000_000))
    .bind(read)
    .bind(written)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn a_deployed_dataset_tells_its_state_and_its_pipeline() -> Fallible<()> {
    let case = Case::new().await?;
    case.deployed().await?;
    let answer = get(&case, "state").await?;
    assert_eq!(answer.status, StatusCode::OK, "{:?}", answer.body);
    assert_eq!(answer.text("full_name")?, "main.sales.orders");
    assert_eq!(answer.text("state")?, "not_filled");
    assert_eq!(answer.body["filled"], false);
    assert_eq!(answer.body["refreshing"], false);
    assert_eq!(answer.body["pipeline"]["id"], case.id.as_str());
    Ok(())
}

#[tokio::test]
async fn a_dataset_filled_with_auto_cdc_tells_its_type_keys_and_system_columns() -> Fallible<()> {
    let case = Case::new().await?;
    case.deployed().await?;
    assert_eq!(get(&case, "state").await?.body.get("auto_cdc"), None);
    for (scd_type, columns) in [
        (1_i16, json!(["__spark_autocdc_metadata"])),
        (
            2,
            json!(["__START_AT", "__END_AT", "__spark_autocdc_metadata"]),
        ),
    ] {
        let (org, ws) = (case.place.org, case.place.ws);
        let mut tx = case.db.store.workspace(org, ws).await?;
        sqlx::query(
            "UPDATE pipeline_datasets SET auto_cdc_type = $1, auto_cdc_keys = '{id}', auto_cdc_sequence = 'seq'",
        )
        .bind(scd_type)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        assert_eq!(
            get(&case, "state").await?.body["auto_cdc"],
            json!({"scd_type": scd_type, "keys": ["id"], "sequence_by": "seq", "system_columns": columns})
        );
    }
    Ok(())
}

#[tokio::test]
async fn the_state_needs_a_right_on_the_table_and_names_the_pipeline_only_to_its_readers()
-> Fallible<()> {
    let case = Case::new().await?;
    case.deployed().await?;
    let stranger = case.fake.app(&case.db, case.place.person(), &[])?;
    let path = page(&case, "state");

    case.fake.world().rights = Some((true, false, false));
    let seen = send(&stranger, "GET", &path, None).await?;
    assert_eq!(seen.status, StatusCode::OK, "{:?}", seen.body);
    assert_eq!(seen.body.get("pipeline"), None);

    case.fake.world().rights = Some((false, false, false));
    let refused = send(&stranger, "GET", &path, None).await?;
    assert_eq!(refused.status, StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
async fn the_refreshes_and_the_use_need_more_than_browse() -> Fallible<()> {
    let case = Case::new().await?;
    case.deployed().await?;
    let update = refreshed(&case, 1, "completed").await?;
    let reader = case.fake.app(&case.db, case.place.person(), &["read"])?;
    let one = format!("refreshes/{update}");

    for (rights, refreshes, usage) in [
        (
            (true, false, false),
            StatusCode::NOT_FOUND,
            StatusCode::NOT_FOUND,
        ),
        ((true, true, false), StatusCode::OK, StatusCode::NOT_FOUND),
        ((true, true, true), StatusCode::OK, StatusCode::OK),
    ] {
        case.fake.world().rights = Some(rights);
        for (rest, expected) in [
            ("refreshes", refreshes),
            (one.as_str(), refreshes),
            ("usage", usage),
        ] {
            let answer = send(&reader, "GET", &page(&case, rest), None).await?;
            assert_eq!(
                answer.status, expected,
                "{rest} with {rights:?}: {:?}",
                answer.body
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_table_that_is_hidden_unknown_or_no_dataset_is_not_found() -> Fallible<()> {
    let case = Case::new().await?;
    case.deployed().await?;
    let path = page(&case, "state");

    // A table of the catalog that no pipeline fills.
    case.fake
        .world()
        .tables
        .insert("plain".to_owned(), Uuid::now_v7());
    for name in ["main.sales.plain", "main.sales.missing"] {
        let answer = send(
            &case.owner,
            "GET",
            &path.replace("main.sales.orders", name),
            None,
        )
        .await?;
        assert_eq!(
            answer.status,
            StatusCode::NOT_FOUND,
            "{name}: {:?}",
            answer.body
        );
    }

    case.fake.world().hidden.push("orders".to_owned());
    assert_eq!(get(&case, "state").await?.status, StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
async fn the_refreshes_are_listed_newest_first_and_by_page() -> Fallible<()> {
    let case = Case::new().await?;
    case.deployed().await?;
    let old = refreshed(&case, 24 * 40, "completed").await?;
    let first = refreshed(&case, 3, "completed").await?;
    let second = refreshed(&case, 2, "failed").await?;
    let third = refreshed(&case, 1, "completed").await?;

    let ids = |body: &Value| -> Vec<String> {
        body["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|r| r["id"].as_str().map(str::to_owned))
            .collect()
    };
    let page_one = get(&case, "refreshes?page_size=2").await?;
    assert_eq!(page_one.status, StatusCode::OK, "{:?}", page_one.body);
    assert_eq!(ids(&page_one.body), [third.to_string(), second.to_string()]);
    let token = page_one.text("next_page_token")?;
    let page_two = get(&case, &format!("refreshes?page_size=2&page_token={token}")).await?;
    // The list goes back 30 days, so the refresh of 40 days ago is left out.
    assert_eq!(ids(&page_two.body), [first.to_string()]);

    let one = get(&case, &format!("refreshes/{second}")).await?;
    assert_eq!(one.text("state")?, "failed");
    assert_eq!(one.text("method")?, "full");
    assert_eq!(
        get(&case, &format!("refreshes/{old}")).await?.status,
        StatusCode::OK
    );
    let missing = get(
        &case,
        &format!("refreshes/{}", PipelineUpdateId::from_uuid(Uuid::now_v7())),
    )
    .await?;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
async fn a_views_own_refresh_is_not_counted_as_a_read() -> Fallible<()> {
    let case = Case::new().await?;
    case.deployed().await?;
    in_the_catalog(&case).await?;
    let orders: &[&str] = &["main.sales.orders"];
    statement(&case, Some(40), Some(&["main.sales.raw"]), Some(orders)).await?;
    // A refresh that keeps rows reads the view it writes.
    statement(&case, Some(60), Some(orders), Some(orders)).await?;
    statement(&case, Some(5), Some(orders), Some(&[])).await?;
    statement(&case, Some(5), Some(orders), Some(&[])).await?;
    statement(&case, Some(5), Some(&["main.sales.raw"]), Some(&[])).await?;

    let work = pipelines(&case.db, &case.fake.setup(&[]));
    let rolled = work.roll_usage().await?;
    assert!(rolled.skipped.is_empty(), "{:?}", rolled.skipped);
    let answer = get(&case, "usage").await?;
    assert_eq!(answer.status, StatusCode::OK, "{:?}", answer.body);
    let day = answer.body["usage"]
        .as_array()
        .and_then(|days| days.last())
        .ok_or("no day was counted")?;
    assert_eq!(day["reads"], 2);
    assert_eq!(day["refresh_compute_ms"], 100);
    assert!(day["last_read_at"].is_string(), "{day}");

    // Counting again changes nothing.
    assert_eq!(work.roll_usage().await?.days, 0);
    Ok(())
}

#[tokio::test]
async fn a_day_whose_tables_were_not_told_is_not_a_day_without_reads() -> Fallible<()> {
    let case = Case::new().await?;
    case.deployed().await?;
    in_the_catalog(&case).await?;
    statement(&case, Some(5), None, None).await?;
    pipelines(&case.db, &case.fake.setup(&[]))
        .roll_usage()
        .await?;
    let answer = get(&case, "usage").await?;
    assert_eq!(answer.status, StatusCode::OK, "{:?}", answer.body);
    for day in answer.body["usage"].as_array().ok_or("no usage")? {
        assert_eq!(day.get("reads"), None, "{day}");
        assert_eq!(day.get("refresh_compute_ms"), None, "{day}");
    }
    Ok(())
}

#[tokio::test]
async fn a_statement_that_tells_less_leaves_its_count_unknown() -> Fallible<()> {
    let orders: &[&str] = &["main.sales.orders"];
    let raw: &[&str] = &["main.sales.raw"];
    // Each with what stays known: the reads, and the milliseconds of refreshes.
    for (cpu_ms, read, written, reads, ms) in [
        (Some(5), None, None, None, None),
        (Some(5), Some(orders), None, None, None),
        (Some(5), None, Some(raw), None, Some(40)),
        (None, Some(raw), Some(orders), Some(0), None),
        (None, Some(orders), Some(raw), Some(1), Some(40)),
    ] {
        let case = Case::new().await?;
        case.deployed().await?;
        in_the_catalog(&case).await?;
        statement(&case, Some(40), Some(raw), Some(orders)).await?;
        statement(&case, cpu_ms, read, written).await?;
        pipelines(&case.db, &case.fake.setup(&[]))
            .roll_usage()
            .await?;
        let answer = get(&case, "usage").await?;
        let day = answer.body["usage"]
            .as_array()
            .and_then(|days| days.last())
            .ok_or("no day was counted")?;
        let count = |name| day.get(name).and_then(serde_json::Value::as_i64);
        assert_eq!(count("reads"), reads, "{day}");
        assert_eq!(count("refresh_compute_ms"), ms, "{day}");
    }
    Ok(())
}

#[tokio::test]
async fn the_use_is_asked_for_1_to_90_days() -> Fallible<()> {
    let case = Case::new().await?;
    case.deployed().await?;
    assert_eq!(get(&case, "usage").await?.body["days"], 30);
    for (days, expected) in [
        ("1", StatusCode::OK),
        ("90", StatusCode::OK),
        ("0", StatusCode::BAD_REQUEST),
        ("91", StatusCode::BAD_REQUEST),
    ] {
        let answer = get(&case, &format!("usage?days={days}")).await?;
        assert_eq!(answer.status, expected, "{days}: {:?}", answer.body);
    }
    Ok(())
}

#[tokio::test]
async fn another_organization_reads_no_page_of_a_dataset() -> Fallible<()> {
    let case = Case::new().await?;
    case.deployed().await?;
    let update = refreshed(&case, 1, "completed").await?;
    let other = Workspace::make(&case.db, "other").await?;
    // The catalog of this test knows the table for everyone, so only the organization stands between.
    let theirs = case.fake.app(&case.db, other.person(), ALL)?;
    let one = format!("refreshes/{update}");
    for rest in ["state", "refreshes", one.as_str(), "usage"] {
        let own = get(&case, rest).await?;
        assert_eq!(own.status, StatusCode::OK, "{rest}: {:?}", own.body);
        // By the address in their own workspace, and by the one in ours.
        let there = other.path("").replace("/pipelines", "/datasets");
        for path in [
            format!("{there}/main.sales.orders/{rest}"),
            page(&case, rest),
        ] {
            let read = send(&theirs, "GET", &path, None).await?;
            assert_eq!(
                read.status,
                StatusCode::NOT_FOUND,
                "{path}: {:?}",
                read.body
            );
        }
    }
    Ok(())
}
