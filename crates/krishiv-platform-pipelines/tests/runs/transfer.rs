// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Another owner for a pipeline: who may give it, to whom, and that nothing runs in the new owner's name before they
//! started it.

use krishiv_platform_pipelines::{OWNED_KINDS, RUN_ACTIVE};
use krishiv_platform_store::owned;
use krishiv_platform_types::{PersonId, PlatformId as _, ServicePrincipalId};

use super::*;

const OWNER_STATE: &str = "SELECT concat_ws(' ', owner_principal, engine_state) FROM pipelines";

/// Adds a principal that is a member of the workspace when `member` says so.
async fn someone(it: &Running, kind: &str, state: &str, member: bool) -> Fallible<Uuid> {
    let place = it.case.place;
    let id = Uuid::new_v4();
    let mut tx = it.case.db.store.workspace(place.org, place.ws).await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key, state) \
         SELECT $1, $2, $3, $2::text, $2::text, mail, mail, $4 \
         FROM (SELECT CASE WHEN $3 = 'person' THEN $2::text || '@example.com' END AS mail) m",
    )
    .bind(place.org)
    .bind(id)
    .bind(kind)
    .bind(state)
    .execute(&mut *tx)
    .await?;
    if member {
        sqlx::query(
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $3)",
        )
        .bind(place.org)
        .bind(place.ws)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(id)
}

fn person(id: Uuid) -> String {
    PersonId::from_uuid(id).to_string()
}

async fn give(it: &Running, by: &Router, to: &str) -> Fallible<Answer> {
    let body = json!({ "owner": to });
    send(by, "POST", &it.case.at(":transfer"), Some(&body)).await
}

/// The API as `principal`, who holds nothing but what they own.
fn as_owner(it: &Running, principal: Uuid) -> Fallible<Router> {
    let caller = Caller {
        org_id: it.case.place.org,
        principal_id: principal,
    };
    app(&it.case.db, caller, setup(&it.case, &it.work, &[]))
}

#[tokio::test]
async fn an_administrator_gives_a_pipeline_and_only_the_new_owner_starts_it() -> Fallible {
    let it = Running::new().await?;
    it.owned().await?;
    let ana = someone(&it, "person", "active", true).await?;
    let manager = it.other(ALL)?;
    let answer = give(&it, &manager, &person(ana)).await?;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert_eq!(answer.body["owner"]["id"], person(ana), "{}", answer.body);
    assert_eq!(answer.body["state"], "awaiting_owner", "{}", answer.body);

    let refused = send(&manager, "POST", &it.case.at(":run"), Some(&json!({}))).await?;
    assert_eq!(refused.class(), AWAITING_OWNER, "{}", refused.body);
    let refused = send(&manager, "POST", &it.case.at(":resume"), None).await?;
    assert_eq!(refused.class(), AWAITING_OWNER, "{}", refused.body);

    // The same call again changes nothing, and is no second record of a change.
    let version = it.texts("SELECT version::text FROM pipelines").await?;
    let again = give(&it, &manager, &person(ana)).await?;
    assert_eq!(again.status, StatusCode::OK, "{}", again.body);
    assert_eq!(
        it.texts("SELECT version::text FROM pipelines").await?,
        version
    );

    let resumed = send(&as_owner(&it, ana)?, "POST", &it.case.at(":resume"), None).await?;
    assert_eq!(resumed.body["state"], "active", "{}", resumed.body);
    let before = person(it.case.maker.principal_id);
    assert_eq!(
        it.texts(
            "SELECT concat_ws(' ', outcome, details->>'before', details->>'after') FROM audit_records \
             WHERE action = 'pipeline.transfer' ORDER BY insert_order",
        )
        .await?,
        [format!("allowed {before} {}", person(ana))]
    );
    Ok(())
}

#[tokio::test]
async fn a_transfer_needs_manage_and_an_owner_who_can_run_it() -> Fallible {
    let it = Running::new().await?;
    it.owned().await?;
    let kept = it.texts(OWNER_STATE).await?;
    let ana = person(someone(&it, "person", "active", true).await?);
    // Not even its owner may push it on somebody else.
    for caller in [
        as_owner(&it, it.case.maker.principal_id)?,
        it.other(&["read", "write"])?,
    ] {
        let refused = give(&it, &caller, &ana).await?;
        assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    }
    let unseen = give(&it, &it.other(&[])?, &ana).await?;
    assert_eq!(unseen.status, StatusCode::NOT_FOUND, "{}", unseen.body);

    let service = someone(&it, "service", "active", false).await?;
    let manager = it.other(ALL)?;
    for to in [
        person(someone(&it, "person", "active", false).await?),
        person(someone(&it, "person", "deactivated", true).await?),
        person(someone(&it, "agent", "active", true).await?),
        person(someone(&it, "team", "active", true).await?),
        person(Uuid::new_v4()),
        // A service principal by a person's id.
        person(service),
        "ana".to_owned(),
    ] {
        let refused = give(&it, &manager, &to).await?;
        assert_eq!(
            refused.status,
            StatusCode::BAD_REQUEST,
            "{to}: {}",
            refused.body
        );
    }
    assert_eq!(it.texts(OWNER_STATE).await?, kept);

    let to = ServicePrincipalId::from_uuid(service).to_string();
    let answer = give(&it, &manager, &to).await?;
    assert_eq!(answer.body["owner"]["id"], to, "{}", answer.body);
    Ok(())
}

#[tokio::test]
async fn a_transfer_waits_for_the_end_of_the_run() -> Fallible {
    let it = Running::new().await?;
    it.owned().await?;
    let ana = person(someone(&it, "person", "active", true).await?);
    let manager = it.other(ALL)?;
    let job_run = it.started().await?;
    let refused = give(&it, &manager, &ana).await?;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    assert_eq!(refused.class(), RUN_ACTIVE);

    it.stop().await?;
    it.work.says(0, "CANCELLED", vec![])?;
    assert_eq!(it.step(job_run).await?, CANCELLED);
    let given = give(&it, &manager, &ana).await?;
    assert_eq!(given.status, StatusCode::OK, "{}", given.body);
    Ok(())
}

#[tokio::test]
async fn a_pipeline_that_was_never_deployed_has_nothing_to_start_again() -> Fallible {
    let it = Running::over(Case::new().await?)?;
    it.owned().await?;
    let ana = someone(&it, "person", "active", true).await?;
    let given = give(&it, &it.other(ALL)?, &person(ana)).await?;
    assert_eq!(given.status, StatusCode::OK, "{}", given.body);
    assert_eq!(it.texts(OWNER_STATE).await?, [ana.to_string()]);
    Ok(())
}

/// What the deactivation of its owner does to a pipeline.
async fn moved(it: &Running, to: Uuid) -> Fallible {
    let place = it.case.place;
    let from = it.case.maker.principal_id;
    let mut tx = it.case.db.store.workspace(place.org, place.ws).await?;
    let moved = owned::reassign(&mut tx, OWNED_KINDS, place.org, place.ws, from, to).await?;
    assert_eq!(moved.len(), 1, "{moved:?}");
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn the_run_that_waited_when_its_owner_left_never_starts() -> Fallible {
    let it = Running::new().await?;
    it.owned().await?;
    let ana = someone(&it, "person", "active", true).await?;
    let job_run = it.queued().await?;
    moved(&it, ana).await?;
    assert_eq!(
        it.texts(OWNER_STATE).await?,
        [format!("{ana} awaiting_owner")]
    );
    assert_eq!(it.step(job_run).await?, CANCELLED);
    assert_eq!(it.last("state").await?, "cancelled");
    assert!(it.work.shop().asks.is_empty(), "the engine was asked");
    Ok(())
}

#[tokio::test]
async fn the_new_owner_does_not_start_the_run_that_waited_for_the_one_before() -> Fallible {
    let it = Running::new().await?;
    it.owned().await?;
    let ana = someone(&it, "person", "active", true).await?;
    let job_run = it.queued().await?;
    moved(&it, ana).await?;
    let resumed = send(&as_owner(&it, ana)?, "POST", &it.case.at(":resume"), None).await?;
    assert_eq!(resumed.body["state"], "active", "{}", resumed.body);
    assert_eq!(it.step(job_run).await?, CANCELLED);
    assert!(it.work.shop().asks.is_empty(), "the engine was asked");
    Ok(())
}
