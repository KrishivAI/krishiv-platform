// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Copies of a pipeline over a real store: who sees them, how long they last, and how they end.

#[expect(
    dead_code,
    reason = "tests/pipelines.rs uses the helpers this file does not"
)]
mod common;

use std::sync::Arc;

use axum::Router;
use axum::http::StatusCode;
use common::{Fallible, Scratch, Setup, Workspace, app, app_with, get, pipelines, send};
use krishiv_platform_api::Caller;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{PipelineId, PlatformId as _};
use serde_json::json;
use uuid::Uuid;

/// A workspace with the pipeline `orders`, and the schemas of its copies.
struct Orders {
    db: TestDb,
    place: Workspace,
    source: String,
    schemas: Arc<Scratch>,
}

/// One copy: its public id and its row's id.
struct Copy {
    text: String,
    id: Uuid,
}

impl Orders {
    async fn make() -> Fallible<Self> {
        let db = TestDb::new().await?;
        let place = Workspace::make(&db, "w").await?;
        let owner = app_with(&db, place.person(), &[])?;
        let made = send(
            &owner,
            "POST",
            &place.path(""),
            Some(&json!({"name": "orders"})),
        )
        .await?;
        assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
        Ok(Self {
            source: made.text("id")?,
            db,
            place,
            schemas: Arc::default(),
        })
    }

    fn setup(&self, holds: &'static [&'static str]) -> Setup {
        Setup {
            holds,
            copies: Some(self.schemas.clone()),
            ..Setup::default()
        }
    }

    fn app(&self, caller: Caller, holds: &'static [&'static str]) -> Fallible<Router> {
        app(&self.db, caller, self.setup(holds))
    }

    fn at(&self, pipeline: &str) -> String {
        self.place.path(&format!("/{pipeline}"))
    }

    /// A pipeline of `caller`, made a copy of `orders` that was made and updated `age` days ago
    /// and ends in `left` days.
    async fn copy(&self, caller: Caller, name: &str, age: i32, left: i32) -> Fallible<Copy> {
        let made = send(
            &self.app(caller, &[])?,
            "POST",
            &self.place.path(""),
            Some(&json!({ "name": name })),
        )
        .await?;
        assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
        let text = made.text("id")?;
        let id = text.parse::<PipelineId>()?.as_uuid();
        let mut tx = self
            .db
            .store
            .workspace(self.place.org, self.place.ws)
            .await?;
        sqlx::query(
            "UPDATE pipelines SET copy_of = $2, copy_kind = 'per_user', copy_label = 'asha_1a2b3c', selection = '{}', \
             base_version = (SELECT v.id FROM pipeline_versions v WHERE v.pipeline_id = $2 \
             ORDER BY v.number DESC LIMIT 1), \
             copied_at = now() - make_interval(days => $3), \
             last_update_at = now() - make_interval(days => $3), \
             expires_at = now() + make_interval(days => $4) WHERE id = $1",
        )
        .bind(id)
        .bind(self.source.parse::<PipelineId>()?.as_uuid())
        .bind(age)
        .bind(left)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Copy { text, id })
    }

    /// Whole days until each copy ends, by name.
    async fn days_left(&self) -> Fallible<Vec<String>> {
        self.place
            .texts(
                &self.db,
                "SELECT concat_ws(' ', name, round(extract(epoch FROM expires_at - now()) / 86400)::int) \
                 FROM pipelines WHERE copy_of IS NOT NULL ORDER BY name",
            )
            .await
    }

    async fn sql(&self, statement: &'static str, id: Uuid) -> Fallible {
        let mut tx = self
            .db
            .store
            .workspace(self.place.org, self.place.ws)
            .await?;
        let done = sqlx::query(statement).bind(id).execute(&mut *tx).await?;
        assert_eq!(done.rows_affected(), 1, "{statement}");
        tx.commit().await?;
        Ok(())
    }

    /// The records of what happened to copies, oldest first.
    async fn records(&self, about: &'static str) -> Fallible<Vec<String>> {
        self.place.texts(&self.db, about).await
    }
}

fn names(answer: &common::Answer) -> Vec<&str> {
    answer.body["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["name"].as_str())
        .collect()
}

#[tokio::test]
async fn the_copies_of_a_pipeline_are_listed_to_who_may_see_them() -> Fallible {
    let orders = Orders::make().await?;
    let (mine, other) = (orders.place.person(), orders.place.person());
    let first = orders.copy(mine, "orders_a", 0, 14).await?;
    orders.copy(other, "orders_b", 0, 14).await?;
    let at = orders.at(&orders.source);
    let list = format!("{at}/copies");

    let all = get(&orders.app(mine, &["read"])?, &list).await?;
    assert_eq!(all.status, StatusCode::OK, "{}", all.body);
    assert_eq!(names(&all), ["orders_b", "orders_a"], "newest first");
    let copy = &all.body["items"][1];
    assert_eq!(copy["id"], json!(first.text));
    assert_eq!(copy["copy"]["of"], json!(orders.source));
    assert_eq!(copy["copy"]["kind"], "per_user");
    assert!(copy["copy"]["expires_at"].is_string(), "{copy}");
    assert!(copy["copy"].get("sampled").is_none(), "{copy}");

    let page = get(
        &orders.app(mine, &["read"])?,
        &format!("{list}?page_size=1"),
    )
    .await?;
    assert_eq!(names(&page), ["orders_b"]);
    let token = page.text("next_page_token")?;
    let rest = format!("{list}?page_size=1&page_token={token}");
    let rest = get(&orders.app(mine, &["read"])?, &rest).await?;
    assert_eq!(names(&rest), ["orders_a"]);
    assert!(rest.body.get("next_page_token").is_none(), "{}", rest.body);

    // Somebody who may not read the pipeline does not learn that it has copies.
    let hidden = get(&orders.app(mine, &[])?, &list).await?;
    assert_eq!(hidden.status, StatusCode::NOT_FOUND, "{}", hidden.body);
    // Nor does another organization, or another workspace of this one, whatever they hold.
    let away = Workspace::make(&orders.db, "away").await?;
    let beside = Workspace::beside(&orders.db, orders.place.org, "beside").await?;
    for place in [away, beside] {
        let there = place.path(&format!("/{}/copies", orders.source));
        let there = get(&orders.app(place.person(), &["read"])?, &there).await?;
        assert_eq!(there.status, StatusCode::NOT_FOUND, "{}", there.body);
    }
    // A pipeline that is no copy says nothing about one.
    let source = get(&orders.app(mine, &["read"])?, &at).await?;
    assert!(source.body.get("copy").is_none(), "{}", source.body);
    Ok(())
}

#[tokio::test]
async fn a_copy_is_kept_longer_by_hand_up_to_ninety_days() -> Fallible {
    let orders = Orders::make().await?;
    let owner = orders.place.person();
    let app = orders.app(owner, &[])?;
    let new = orders.copy(owner, "orders_a", 0, 14).await?;
    let old = orders.copy(owner, "orders_b", 80, 4).await?;
    let extend = |copy: &str| format!("{}:extend", orders.at(copy));

    let longer = send(&app, "POST", &extend(&new.text), None).await?;
    assert_eq!(longer.status, StatusCode::OK, "{}", longer.body);
    assert!(longer.body["copy"]["expires_at"].is_string());
    let last = send(&app, "POST", &extend(&old.text), None).await?;
    assert_eq!(last.status, StatusCode::OK, "{}", last.body);
    assert_eq!(orders.days_left().await?, ["orders_a 28", "orders_b 10"]);
    let no_more = send(&app, "POST", &extend(&old.text), None).await?;
    assert_eq!(no_more.status, StatusCode::CONFLICT, "{}", no_more.body);
    assert!(
        no_more.message().contains("at most 90 days"),
        "{}",
        no_more.message()
    );

    let reader = orders.app(orders.place.person(), &["read", "write"])?;
    let refused = send(&reader, "POST", &extend(&new.text), None).await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    let manager = orders.app(orders.place.person(), common::ALL)?;
    let plain = send(&manager, "POST", &extend(&orders.source), None).await?;
    assert_eq!(plain.status, StatusCode::CONFLICT, "{}", plain.body);
    assert_eq!(orders.days_left().await?, ["orders_a 28", "orders_b 10"]);
    assert_eq!(
        orders
            .records(
                "SELECT outcome FROM audit_records WHERE action = 'pipeline.copy_extend' \
                 ORDER BY at, insert_order"
            )
            .await?,
        ["allowed", "allowed", "failed", "denied", "failed"]
    );
    Ok(())
}

#[tokio::test]
async fn an_update_gives_a_copy_fourteen_days_and_takes_none_away() -> Fallible {
    let orders = Orders::make().await?;
    let owner = orders.place.person();
    let app = orders.app(owner, &[])?;
    for (name, age, left) in [("near", 12, 2), ("extended", 5, 25), ("old", 85, 1)] {
        let copy = orders.copy(owner, name, age, left).await?;
        let saved = send(
            &app,
            "PATCH",
            &orders.at(&copy.text),
            Some(&json!({"description": "changed"})),
        )
        .await?;
        assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    }
    assert_eq!(
        orders.days_left().await?,
        ["extended 25", "near 14", "old 5"]
    );
    Ok(())
}

#[tokio::test]
async fn a_deleted_copy_takes_its_schemas_along_and_brings_them_back() -> Fallible {
    let orders = Orders::make().await?;
    let owner = orders.place.person();
    let app = orders.app(owner, &[])?;
    let copy = orders.copy(owner, "orders_a", 80, 3).await?;
    let at = orders.at(&copy.text);
    let gone = send(&app, "DELETE", &at, None).await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
    assert_eq!(orders.schemas.calls(), [("drop", copy.id)]);

    // Meanwhile its owner made another copy: only one of the two can be live.
    let newer = orders.copy(owner, "orders_b", 0, 14).await?;
    let blocked = send(&app, "POST", &format!("{at}:undelete"), None).await?;
    assert_eq!(blocked.status, StatusCode::CONFLICT, "{}", blocked.body);
    assert!(
        blocked.message().contains("orders_b"),
        "{}",
        blocked.message()
    );
    let removed = send(&app, "DELETE", &orders.at(&newer.text), None).await?;
    assert_eq!(removed.status, StatusCode::NO_CONTENT, "{}", removed.body);

    let back = send(&app, "POST", &format!("{at}:undelete"), None).await?;
    assert_eq!(back.status, StatusCode::OK, "{}", back.body);
    assert_eq!(
        orders.schemas.calls(),
        [("drop", copy.id), ("drop", newer.id), ("restore", copy.id)]
    );
    assert_eq!(
        orders.days_left().await?,
        ["orders_a 14", "orders_b 14"],
        "a copy that comes back starts again"
    );

    // The pipeline it was made from has no schemas of a copy.
    let manager = orders.app(orders.place.person(), common::ALL)?;
    let source = send(&manager, "DELETE", &orders.at(&orders.source), None).await?;
    assert_eq!(source.status, StatusCode::NO_CONTENT, "{}", source.body);
    assert_eq!(orders.schemas.calls().len(), 3);
    Ok(())
}

#[tokio::test]
async fn a_copy_past_its_end_date_goes_once_and_no_other_pipeline_does() -> Fallible {
    let orders = Orders::make().await?;
    let owner = orders.place.person();
    let over = orders.copy(owner, "orders_a", 20, -1).await?;
    orders
        .copy(orders.place.person(), "orders_b", 13, 1)
        .await?;
    let first = pipelines(&orders.db, &orders.setup(&[]));
    let second = pipelines(&orders.db, &orders.setup(&[]));
    // Two servers look at the same time.
    let (one, two) = tokio::join!(first.sweep_copies(), second.sweep_copies());
    let (one, two) = (one?, two?);
    assert_eq!((&one.skipped, &two.skipped), (&Vec::new(), &Vec::new()));
    assert_eq!([one.ended, two.ended].concat(), [over.id]);
    assert_eq!(orders.schemas.calls(), [("drop", over.id)]);
    assert_eq!(
        orders
            .records("SELECT name FROM pipelines WHERE deleted_at IS NULL ORDER BY name")
            .await?,
        ["orders", "orders_b"]
    );
    assert_eq!(
        orders
            .records(
                "SELECT concat_ws(' ', object_name, outcome) FROM audit_records \
                 WHERE action = 'pipeline.copy_expire'"
            )
            .await?,
        ["orders_a allowed"]
    );
    let again = first.sweep_copies().await?;
    assert!(again.ended.is_empty(), "{again:?}");

    // Its owner finds it in the trash and can take it back.
    let back = send(
        &orders.app(owner, &[])?,
        "POST",
        &format!("{}:undelete", orders.at(&over.text)),
        None,
    )
    .await?;
    assert_eq!(back.status, StatusCode::OK, "{}", back.body);
    assert_eq!(orders.days_left().await?, ["orders_a 14", "orders_b 1"]);
    Ok(())
}

#[tokio::test]
async fn a_copy_past_its_end_date_waits_for_its_open_run() -> Fallible {
    let orders = Orders::make().await?;
    let over = orders
        .copy(orders.place.person(), "orders_a", 20, -1)
        .await?;
    orders
        .sql(
            "INSERT INTO updates (org_id, workspace_id, id, pipeline_id, job_run_id, trigger_kind, requested_by, \
             request_id, state, queued_at) SELECT org_id, workspace_id, gen_random_uuid(), id, gen_random_uuid(), \
             'manual', gen_random_uuid(), gen_random_uuid(), 'running', now() FROM pipelines WHERE id = $1",
            over.id,
        )
        .await?;
    let server = pipelines(&orders.db, &orders.setup(&[]));
    let waits = server.sweep_copies().await?;
    assert!(waits.ended.is_empty(), "{waits:?}");
    assert!(waits.skipped.is_empty(), "{waits:?}");
    assert!(orders.schemas.calls().is_empty());

    orders
        .sql(
            "UPDATE updates SET state = 'completed', ended_at = now() WHERE pipeline_id = $1",
            over.id,
        )
        .await?;
    assert_eq!(server.sweep_copies().await?.ended, [over.id]);
    assert_eq!(orders.schemas.calls(), [("drop", over.id)]);
    Ok(())
}

#[tokio::test]
async fn a_copy_deleted_more_than_seven_days_ago_does_not_come_back() -> Fallible {
    let orders = Orders::make().await?;
    let owner = orders.place.person();
    let app = orders.app(owner, &[])?;
    let copy = orders.copy(owner, "orders_a", 0, 14).await?;
    let at = orders.at(&copy.text);
    let gone = send(&app, "DELETE", &at, None).await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
    orders
        .sql(
            "UPDATE pipelines SET deleted_at = now() - interval '8 days' WHERE id = $1",
            copy.id,
        )
        .await?;
    let late = send(&app, "POST", &format!("{at}:undelete"), None).await?;
    assert_eq!(late.status, StatusCode::CONFLICT, "{}", late.body);
    assert!(late.message().contains("7 days"), "{}", late.message());
    assert_eq!(orders.schemas.calls(), [("drop", copy.id)]);
    Ok(())
}

#[tokio::test]
async fn a_copy_whose_schemas_cannot_go_stays() -> Fallible {
    let orders = Orders::make().await?;
    let over = orders
        .copy(orders.place.person(), "orders_a", 20, -1)
        .await?;
    // No catalog behind this server.
    let swept = pipelines(&orders.db, &Setup::default())
        .sweep_copies()
        .await?;
    assert!(swept.ended.is_empty(), "{swept:?}");
    assert_eq!(swept.skipped.len(), 1, "{swept:?}");
    assert_eq!(swept.skipped[0].0, over.id);
    assert_eq!(
        orders
            .records("SELECT name FROM pipelines WHERE copy_of IS NOT NULL AND deleted_at IS NULL")
            .await?,
        ["orders_a"]
    );
    Ok(())
}
