// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Another owner for a pipeline: who may give it, to whom, and that nothing runs in the new owner's name before they
//! started it.

use krishiv_platform_pipelines::seams::DatasetClass;
use krishiv_platform_pipelines::{DEPLOY_RUNNING, OWNED_KINDS, PLAN_STALE, RUN_ACTIVE, Swept};
use krishiv_platform_store::owned;
use krishiv_platform_types::{PersonId, PlatformId as _, ServicePrincipalId};
use tokio::sync::Semaphore;

use crate::common::WORKSPACE;
use crate::deployed::{Fake, Gate, STOPPED_AFTER_BIND, member};

use super::supervisor::{at_work, claim, continuous, ended_with_checks, measured, runs, step};
use super::*;

const OWNER_STATE: &str = "SELECT concat_ws(' ', owner_principal, engine_state) FROM pipelines";

/// Adds a principal that is a member of the workspace when `member` says so.
pub(super) async fn someone(it: &Running, kind: &str, state: &str, member: bool) -> Fallible<Uuid> {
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

pub(super) fn person(id: Uuid) -> String {
    PersonId::from_uuid(id).to_string()
}

pub(super) async fn give(it: &Running, by: &Router, to: &str) -> Fallible<Answer> {
    let body = json!({ "owner": to });
    send(by, "POST", &it.case.at(":transfer"), Some(&body)).await
}

/// The API as `principal`, who holds nothing but what they own.
pub(super) fn as_owner(it: &Running, principal: Uuid) -> Fallible<Router> {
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
    let (it, ana) = given_undeployed(false).await?;
    assert_eq!(it.texts(OWNER_STATE).await?, [ana.to_string()]);
    Ok(())
}

/// A pipeline that got another owner before its first deploy: by a transfer, or because its owner `left`.
async fn given_undeployed(left: bool) -> Fallible<(Running, Uuid)> {
    let it = Running::over(Case::new().await?)?;
    it.owned().await?;
    let ana = someone(&it, "person", "active", true).await?;
    if left {
        moved(&it, ana).await?;
    } else {
        let given = give(&it, &it.other(ALL)?, &person(ana)).await?;
        assert_eq!(given.status, StatusCode::OK, "{}", given.body);
    }
    Ok((it, ana))
}

pub(super) async fn deploy(
    it: &Running,
    holds: &'static [&'static str],
    by: Uuid,
) -> Fallible<Answer> {
    let caller = Caller {
        org_id: it.case.place.org,
        principal_id: by,
    };
    let by = it.case.fake.app(&it.case.db, caller, holds)?;
    let answer = send(&by, "POST", &it.case.at(":deploy"), Some(&json!({}))).await?;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert_eq!(answer.text("state")?, "live");
    Ok(answer)
}

/// Nobody but `ana` deploys the pipeline or finishes its deploy, and no table is made.
async fn only_its_owner_deploys(it: &Running) -> Fallible {
    it.case.fake.world().made_as.clear();
    let (asked, state) = (it.case.fake.asked(), it.case.engine_state().await?);
    for verb in [":deploy", ":resume-deploy"] {
        let body = json!({});
        let body = (verb == ":deploy").then_some(&body);
        let refused = send(&it.other(ALL)?, "POST", &it.case.at(verb), body).await?;
        assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
        assert_eq!(refused.class(), AWAITING_OWNER, "{verb}: {}", refused.body);
    }
    assert!(it.case.fake.world().made_as.is_empty());
    assert_eq!(it.case.fake.asked(), asked, "the engine was asked");
    assert_eq!(it.case.engine_state().await?, state);
    Ok(())
}

#[tokio::test]
async fn nobody_else_deploys_a_pipeline_whose_new_owner_has_not_agreed() -> Fallible {
    for left in [false, true] {
        let (it, ana) = given_undeployed(left).await?;
        only_its_owner_deploys(&it).await?;
        deploy(&it, &[], ana).await?;
        assert_eq!(it.case.engine_state().await?, ["active"]);
        // They agreed, so others with the right deploy it again.
        deploy(&it, ALL, it.case.place.person().principal_id).await?;
        assert_eq!(it.case.fake.world().made_as.first(), Some(&ana));
        it.case
            .change("UPDATE pipelines SET engine_state = 'awaiting_owner'")
            .await?;
        only_its_owner_deploys(&it).await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_deploy_whose_owner_left_after_the_tables_were_made_is_not_live() -> Fallible {
    let gate = Arc::new(Gate {
        reached: Semaphore::new(0),
        go: Semaphore::new(0),
    });
    let mut fake = Fake::new();
    fake.made_gate = Some(gate.clone());
    let it = Running::over(Case::with(fake).await?)?;
    it.owned().await?;
    let ana = someone(&it, "person", "active", true).await?;
    let ask = json!({});
    let (deployed, meanwhile) = tokio::join!(it.case.deploy(&ask), async {
        gate.reached.acquire().await?.forget();
        let done = moved(&it, ana).await;
        gate.go.add_permits(100);
        done
    });
    meanwhile?;
    let deployed = deployed?;
    assert_eq!(deployed.class(), PLAN_STALE, "{}", deployed.body);
    assert_eq!(it.case.engine_state().await?, ["none"]);
    assert_eq!(it.case.states().await?, ["1 pending"]);

    let own = as_owner(&it, ana)?;
    let done = send(&own, "POST", &it.case.at(":resume-deploy"), None).await?;
    assert_eq!(done.status, StatusCode::OK, "{}", done.body);
    assert_eq!(it.case.fake.world().made_as.last(), Some(&ana));
    assert_eq!(it.case.engine_state().await?, ["active"]);
    Ok(())
}

#[tokio::test]
async fn the_new_owner_agrees_with_their_own_first_deploy() -> Fallible {
    let (it, ana) = given_undeployed(false).await?;
    deploy(&it, &[], ana).await?;
    assert_eq!(it.case.engine_state().await?, ["active"]);
    Ok(())
}

#[tokio::test]
async fn the_sweeper_makes_no_table_for_an_owner_who_has_not_agreed() -> Fallible {
    // Before its first deploy was over, and after one.
    for first in [true, false] {
        let (it, ana) = given_undeployed(false).await?;
        deploy(&it, &[], ana).await?;
        it.case.change(STOPPED_AFTER_BIND).await?;
        it.case
            .change(if first {
                "UPDATE pipelines SET engine_state = NULL, owner_unasked = true"
            } else {
                "UPDATE pipelines SET engine_state = 'awaiting_owner'"
            })
            .await?;
        let before = it.case.engine_state().await?;
        let id = it.pipeline().await?;
        {
            let mut world = it.case.fake.world();
            world.made_as.clear();
            // Not even the engine is asked in the name of the new owner.
            world.unaskable.insert(id);
        }
        let swept = it.case.fake.sweep(&it.case.db).await?;
        assert_eq!(swept, Swept::default(), "{first}");
        assert!(it.case.fake.world().made_as.is_empty(), "{first}");
        assert_eq!(it.case.engine_state().await?, before);
        assert_eq!(it.case.states().await?, ["1 pending"]);
        it.case.fake.world().unaskable.clear();

        let own = as_owner(&it, ana)?;
        if first {
            let done = send(&own, "POST", &it.case.at(":resume-deploy"), None).await?;
            assert_eq!(done.status, StatusCode::OK, "{}", done.body);
        } else {
            let resumed = send(&own, "POST", &it.case.at(":resume"), None).await?;
            assert_eq!(resumed.status, StatusCode::OK, "{}", resumed.body);
            assert_eq!(it.case.fake.sweep(&it.case.db).await?.finished, 1);
        }
        assert_eq!(it.case.fake.world().made_as, [ana], "{first}");
        assert_eq!(it.case.engine_state().await?, ["active"]);
        assert_eq!(it.case.states().await?, ["1 live"]);
    }
    Ok(())
}

#[tokio::test]
async fn a_deploy_asks_again_whose_the_pipeline_is_once_no_transfer_can_come() -> Fallible {
    let it = Running::over(Case::new().await?)?;
    it.owned().await?;
    let ana = someone(&it, "person", "active", true).await?;
    let asked = Arc::new((Semaphore::new(0), Semaphore::new(0)));
    let mut slow = it.case.fake.setup(ALL);
    slow.asked = Some(Arc::clone(&asked));
    let slow = app(&it.case.db, it.case.place.person(), slow)?;
    let (path, ask) = (it.case.at(":deploy"), json!({}));
    let (deployed, given) = tokio::join!(send(&slow, "POST", &path, Some(&ask)), async {
        // It has read the pipeline, and does not hold the deploy lock yet.
        asked.0.acquire().await?.forget();
        let given = give(&it, &it.other(ALL)?, &person(ana)).await;
        asked.1.add_permits(100);
        given
    });
    let (deployed, given) = (deployed?, given?);
    assert_eq!(given.status, StatusCode::OK, "{}", given.body);
    assert_eq!(deployed.class(), AWAITING_OWNER, "{}", deployed.body);
    assert!(it.case.fake.world().made_as.is_empty());
    assert_eq!(it.case.engine_state().await?, ["none"]);
    Ok(())
}

/// What is stored of checks that were not measured because the pipeline has another owner.
const NOT_MEASURED: [&str; 3] = ["done", "known owner_changed", "positive owner_changed"];

#[tokio::test]
async fn the_checks_of_the_run_before_never_read_with_the_new_owners_rights() -> Fallible {
    for left in [false, true] {
        let reader = Reader::answering(&[Ok(vec![5, 0, 0])]);
        let (it, lease) = ended_with_checks(&reader).await?;
        it.owned().await?;
        let ana = someone(&it, "person", "active", true).await?;
        if left {
            moved(&it, ana).await?;
        } else {
            let manager = it.other(ALL)?;
            let refused = give(&it, &manager, &person(ana)).await?;
            assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
            assert_eq!(refused.class(), RUN_ACTIVE);
            // Nobody measured them, and nobody can any more.
            it.sql("UPDATE updates SET ended_at = ended_at - interval '11 minutes'")
                .await?;
            let given = give(&it, &manager, &person(ana)).await?;
            assert_eq!(given.status, StatusCode::OK, "{}", given.body);
        }
        step(&it, &lease).await?;
        assert_eq!(measured(&it).await?, NOT_MEASURED, "{left}");
        assert!(reader.script().asked.is_empty(), "a table was read");
    }
    Ok(())
}

#[tokio::test]
async fn the_checks_of_a_run_that_was_open_when_its_owner_left_are_not_measured() -> Fallible {
    let reader = Reader::answering(&[Ok(vec![5, 0, 0])]);
    let it = checked(&reader).await?;
    it.owned().await?;
    let ana = someone(&it, "person", "active", true).await?;
    let job_run = it.started().await?;
    moved(&it, ana).await?;
    // Not even when the new owner has started the pipeline: they did not ask for this run.
    let resumed = send(&as_owner(&it, ana)?, "POST", &it.case.at(":resume"), None).await?;
    assert_eq!(resumed.body["state"], "active", "{}", resumed.body);
    // It was over before the stop reached it.
    it.work.says(0, "SUCCEEDED", vec![committed()])?;
    for _ in 0..3 {
        it.step(job_run).await?;
    }
    assert_eq!(it.last("state").await?, "completed");
    let recorded = it.work.shop().recorded.clone();
    let before = person(it.case.maker.principal_id);
    assert_eq!(recorded.len(), 1);
    assert_eq!(
        recorded[0].principal_id, before,
        "whose rights it read with"
    );
    assert_eq!(measured(&it).await?, NOT_MEASURED);
    assert!(reader.script().asked.is_empty(), "a table was read");
    Ok(())
}

#[tokio::test]
async fn an_owner_who_leaves_between_two_datasets_ends_the_reading() -> Fallible {
    let reader = Reader::answering(&[Ok(vec![5, 0, 0]), Ok(vec![5, 0, 0])]);
    let case = Case::new().await?;
    case.fake
        .world()
        .members
        .push(member("totals", DatasetClass::Added));
    let more = json!([
        { "path": "transformations/totals.sql", "content": "SELECT 1" },
        { "path": "checks/totals.yml", "content": CHECKS.replace("orders", "totals") },
    ]);
    let it = checked_in(case, &reader, more).await?;
    it.owned().await?;
    let ana = someone(&it, "person", "active", true).await?;
    let job_run = it.started().await?;
    let mut totals = committed();
    totals.name = "totals".to_owned();
    it.work.says(0, "SUCCEEDED", vec![committed(), totals])?;
    let held = Arc::new(Held::default());
    reader.script().held = Some(Arc::clone(&held));
    let steps = async {
        for _ in 0..3 {
            it.step(job_run).await?;
        }
        Fallible::Ok(())
    };
    let (steps, left) = tokio::join!(steps, async {
        held.asked.notified().await;
        let left = moved(&it, ana).await;
        held.let_go.notify_one();
        left
    });
    left?;
    steps?;
    assert_eq!(reader.script().asked.len(), 1, "the second was read");
    assert_eq!(
        it.texts(
            "SELECT concat_ws(' ', dataset_name, check_name, passed, failed, reason) FROM check_results \
             ORDER BY dataset_name, check_name",
        )
        .await?,
        [
            "orders known 5 0",
            "orders positive 5 0",
            "totals known owner_changed",
            "totals positive owner_changed",
        ]
    );
    Ok(())
}

#[tokio::test]
async fn an_owner_who_leaves_while_the_checks_are_read_together_has_none_read_alone() -> Fallible {
    let reader = Reader::answering(&[Err(Unmeasured::Error), Ok(vec![5, 0]), Ok(vec![5, 0])]);
    let (it, lease) = ended_with_checks(&reader).await?;
    it.owned().await?;
    let ana = someone(&it, "person", "active", true).await?;
    let held = Arc::new(Held::default());
    reader.script().held = Some(Arc::clone(&held));
    let (stepped, left) = tokio::join!(step(&it, &lease), async {
        held.asked.notified().await;
        let left = moved(&it, ana).await;
        held.let_go.notify_one();
        left
    });
    left?;
    stepped?;
    assert_eq!(reader.script().asked.len(), 1, "a check was read alone");
    assert_eq!(measured(&it).await?, NOT_MEASURED);
    Ok(())
}

/// The new owner starts the pipeline.
pub(super) async fn resumed_by(it: &Running, owner: Uuid) -> Fallible {
    let resumed = send(&as_owner(it, owner)?, "POST", &it.case.at(":resume"), None).await?;
    assert_eq!(resumed.body["state"], "active", "{}", resumed.body);
    Ok(())
}

fn may_not() -> Result<(), String> {
    Err(RUN_STALE.to_owned())
}

#[tokio::test]
async fn the_run_of_an_owner_who_left_commits_nothing_and_is_stopped() -> Fallible {
    for resumes in [false, true] {
        let it = Running::new().await?;
        it.owned().await?;
        let ana = someone(&it, "person", "active", true).await?;
        let job_run = it.started().await?;
        let token = it.token().await?;
        assert_eq!(it.may_commit(token).await?, Ok(()));
        moved(&it, ana).await?;
        if resumes {
            resumed_by(&it, ana).await?;
        }
        assert_eq!(it.may_commit(token).await?, may_not(), "{resumes}");
        assert_eq!(it.step(job_run).await?, Progress::Running);
        assert_eq!(it.work.shop().stops, ["run-1"], "{resumes}");
        it.work.says(0, "CANCELLED", vec![])?;
        assert_eq!(it.step(job_run).await?, CANCELLED);
        assert_eq!(it.last("state").await?, "cancelled");
    }
    Ok(())
}

#[tokio::test]
async fn the_continuous_run_of_an_owner_who_left_is_followed_by_one_of_the_new_owner() -> Fallible {
    let it = continuous().await?;
    it.owned().await?;
    let ana = someone(&it, "person", "active", true).await?;
    let lease = claim(&it).await?;
    at_work(&it, &lease).await?;
    let token = it.token().await?;
    moved(&it, ana).await?;
    resumed_by(&it, ana).await?;
    assert_eq!(it.may_commit(token).await?, may_not());
    step(&it, &lease).await?;
    assert_eq!(it.work.shop().stops, ["run-1"]);
    it.work.says(0, "CANCELLED", vec![])?;
    step(&it, &lease).await?;
    assert_eq!(runs(&it).await?, ["manual cancelled"]);
    it.sql("UPDATE updates SET ended_at = ended_at - interval '6 minutes'")
        .await?;
    at_work(&it, &lease).await?;
    assert_eq!(
        it.texts("SELECT owner_principal::text FROM updates WHERE ended_at IS NULL")
            .await?,
        [ana.to_string()]
    );
    Ok(())
}

#[tokio::test]
async fn a_run_whose_owner_left_while_the_engine_started_it_is_stopped() -> Fallible {
    for resumes in [false, true] {
        let it = Running::new().await?;
        it.owned().await?;
        let ana = someone(&it, "person", "active", true).await?;
        let job_run = it.queued().await?;
        assert_eq!(it.step(job_run).await?, Progress::Running, "resolved");
        // The ask is stored and the lock is free; the engine has not answered.
        let held = Arc::new(Held::default());
        it.work.shop().held = Some(Arc::clone(&held));
        let (started, meanwhile) = tokio::join!(it.step(job_run), async {
            held.asked.notified().await;
            let done = async {
                let token = it.token().await?;
                assert_eq!(it.may_commit(token).await?, Ok(()));
                moved(&it, ana).await?;
                if resumes {
                    resumed_by(&it, ana).await?;
                }
                assert_eq!(it.may_commit(token).await?, may_not(), "{resumes}");
                Fallible::Ok(token)
            }
            .await;
            held.let_go.notify_one();
            done
        });
        let token = meanwhile?;
        started?;
        assert_eq!(it.may_commit(token).await?, may_not(), "{resumes}");
        it.step(job_run).await?;
        assert_eq!(it.work.shop().stops, ["run-1"], "{resumes}");
        it.work.says(0, "CANCELLED", vec![])?;
        assert_eq!(it.step(job_run).await?, CANCELLED);
        assert_eq!(it.work.shop().asks.len(), 1);
    }
    Ok(())
}

#[tokio::test]
async fn a_start_that_was_lost_is_not_sent_again_for_an_owner_who_left() -> Fallible {
    let it = Running::new().await?;
    it.owned().await?;
    let ana = someone(&it, "person", "active", true).await?;
    let job_run = it.queued().await?;
    it.step(job_run).await?;
    it.work.shop().late = true;
    assert_eq!(it.step(job_run).await?, UNCONFIRMED);
    moved(&it, ana).await?;
    resumed_by(&it, ana).await?;
    it.work.shop().stopped = true;
    assert_eq!(it.step(job_run).await?, CANCELLED);
    assert_eq!(it.work.shop().asks.len(), 1);
    Ok(())
}

/// What the deactivation of its owner does to a pipeline.
pub(super) async fn moved(it: &Running, to: Uuid) -> Fallible {
    reassigned(it, it.case.maker.principal_id, to).await
}

pub(super) async fn reassigned(it: &Running, from: Uuid, to: Uuid) -> Fallible {
    let place = it.case.place;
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

#[tokio::test]
async fn a_run_whose_owner_left_while_its_compute_was_found_is_not_sent() -> Fallible {
    // Before the step, and in the middle of it; and the new owner's start does not bring it back.
    for (within, resumes) in [(false, false), (true, false), (true, true)] {
        let it = Running::new().await?;
        it.owned().await?;
        let ana = someone(&it, "person", "active", true).await?;
        let job_run = it.queued().await?;
        assert_eq!(it.step(job_run).await?, Progress::Running, "resolved");
        assert_eq!(it.last("state").await?, "resolving");
        if within {
            let held = Arc::new(Held::default());
            it.work.shop().held_place = Some(Arc::clone(&held));
            let meanwhile = async {
                held.asked.notified().await;
                let done = async {
                    moved(&it, ana).await?;
                    if resumes {
                        let own = as_owner(&it, ana)?;
                        let resumed = send(&own, "POST", &it.case.at(":resume"), None).await?;
                        assert_eq!(resumed.body["state"], "active", "{}", resumed.body);
                    }
                    Fallible::Ok(())
                }
                .await;
                held.let_go.notify_one();
                done
            };
            let (step, meanwhile) = tokio::join!(it.step(job_run), meanwhile);
            meanwhile?;
            step?;
        } else {
            moved(&it, ana).await?;
        }
        assert!(it.work.shop().asks.is_empty(), "{within} {resumes}: asked");
        assert_eq!(it.step(job_run).await?, CANCELLED, "{within} {resumes}");
        assert_eq!(it.last("state").await?, "cancelled");
        assert!(it.work.shop().asks.is_empty(), "{within} {resumes}: asked");
    }
    Ok(())
}

#[tokio::test]
async fn an_administrator_without_rights_on_pipelines_gives_only_one_that_they_see() -> Fallible {
    let it = Running::new().await?;
    it.owned().await?;
    let ana = person(someone(&it, "person", "active", true).await?);
    let unseen = give(&it, &it.other(&[WORKSPACE])?, &ana).await?;
    assert_eq!(unseen.status, StatusCode::NOT_FOUND, "{}", unseen.body);
    // Every verb on the pipeline is not the right to manage the workspace.
    let refused = give(&it, &it.other(&["read", "write", "manage"])?, &ana).await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);

    let own = app(
        &it.case.db,
        it.case.maker,
        setup(&it.case, &it.work, &[WORKSPACE]),
    )?;
    let given = give(&it, &own, &ana).await?;
    assert_eq!(given.status, StatusCode::OK, "{}", given.body);
    assert_eq!(given.body["owner"]["id"], ana, "{}", given.body);
    Ok(())
}

#[tokio::test]
async fn a_transfer_and_a_deploy_do_not_run_beside_each_other() -> Fallible {
    let gate = Arc::new(Gate {
        reached: Semaphore::new(0),
        go: Semaphore::new(0),
    });
    let mut fake = Fake::new();
    fake.gate = Some(gate.clone());
    for left in [false, true] {
        let it = Running::over(Case::with(fake.clone()).await?)?;
        it.owned().await?;
        let ana = someone(&it, "person", "active", true).await?;
        let ask = json!({});
        let (deployed, meanwhile) = tokio::join!(it.case.deploy(&ask), async {
            gate.reached.acquire().await?.forget();
            let done = async {
                if left {
                    return moved(&it, ana).await;
                }
                let refused = give(&it, &it.other(ALL)?, &person(ana)).await?;
                assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
                assert_eq!(refused.class(), DEPLOY_RUNNING);
                Ok(())
            }
            .await;
            gate.go.add_permits(1);
            done
        });
        meanwhile?;
        let deployed = deployed?;
        let state = it.case.engine_state().await?;
        if left {
            // A deactivation waits for no deploy, which then makes no table in the name of either.
            assert_eq!(deployed.class(), PLAN_STALE, "{}", deployed.body);
            assert_eq!(state, ["none"]);
            assert!(it.case.fake.world().made_as.is_empty());
            let own = as_owner(&it, ana)?;
            // The new owner begins their own.
            gate.go.add_permits(1);
            let done = send(&own, "POST", &it.case.at(":deploy"), Some(&ask)).await?;
            assert_eq!(done.status, StatusCode::OK, "{}", done.body);
            assert_eq!(it.case.fake.world().made_as, [ana]);
        } else {
            assert_eq!(state, ["active"], "{}", deployed.body);
            // The lock is free again.
            let given = give(&it, &it.other(ALL)?, &person(ana)).await?;
            assert_eq!(given.status, StatusCode::OK, "{}", given.body);
        }
        fake = Fake::new();
        fake.gate = Some(gate.clone());
    }
    Ok(())
}

#[tokio::test]
async fn a_membership_that_ends_during_a_transfer_makes_nobody_the_owner() -> Fallible {
    for by_team in [false, true] {
        let it = Running::new().await?;
        it.owned().await?;
        let kept = it.texts(OWNER_STATE).await?;
        let place = it.case.place;
        let ana = someone(&it, "person", "active", !by_team).await?;
        let mut ends = "DELETE FROM workspace_members WHERE principal_id = $1".to_owned();
        let mut held = ana;
        if by_team {
            let team = someone(&it, "team", "active", true).await?;
            let mut tx = it.case.db.store.workspace(place.org, place.ws).await?;
            sqlx::query(
                "INSERT INTO team_members (org_id, team_id, principal_id) VALUES ($1, $2, $3)",
            )
            .bind(place.org)
            .bind(team)
            .bind(ana)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            "DELETE FROM team_members WHERE team_id = $1".clone_into(&mut ends);
            held = team;
        }
        let mut tx = it.case.db.store.workspace(place.org, place.ws).await?;
        if by_team {
            // As the removal of a team's member begins.
            sqlx::query("SELECT 1 FROM principals WHERE id = $1 FOR NO KEY UPDATE")
                .bind(held)
                .execute(&mut *tx)
                .await?;
        }
        let gone = sqlx::query(sqlx::AssertSqlSafe(ends))
            .bind(held)
            .execute(&mut *tx)
            .await?;
        assert_eq!(gone.rows_affected(), 1);
        let manager = it.other(ALL)?;
        let to = person(ana);
        let (given, ended) = tokio::join!(give(&it, &manager, &to), async {
            // Long enough for the transfer to come to the row; sooner, it finds the row gone, with the same answer.
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            tx.commit().await
        });
        ended?;
        let given = given?;
        assert_eq!(
            given.status,
            StatusCode::BAD_REQUEST,
            "{by_team}: {}",
            given.body
        );
        assert_eq!(it.texts(OWNER_STATE).await?, kept);
    }
    Ok(())
}

#[tokio::test]
async fn a_member_by_a_team_may_get_a_pipeline() -> Fallible {
    let it = Running::new().await?;
    it.owned().await?;
    let place = it.case.place;
    let ana = someone(&it, "person", "active", false).await?;
    let team = someone(&it, "team", "active", true).await?;
    let mut tx = it.case.db.store.workspace(place.org, place.ws).await?;
    sqlx::query("INSERT INTO team_members (org_id, team_id, principal_id) VALUES ($1, $2, $3)")
        .bind(place.org)
        .bind(team)
        .bind(ana)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let given = give(&it, &it.other(ALL)?, &person(ana)).await?;
    assert_eq!(given.status, StatusCode::OK, "{}", given.body);
    Ok(())
}
