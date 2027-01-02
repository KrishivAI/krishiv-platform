// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Nothing works with an owner's rights before they agreed to have the pipeline, and nothing that was asked for in the
//! name of the owner before goes on.

use krishiv_platform_pipelines::seams::DatasetClass;
use krishiv_platform_pipelines::{PLAN_STALE, USER_CODE_UNSUPPORTED};
use tokio::sync::Semaphore;

use crate::deployed::{Fake, Gate, STOPPED_AFTER_BIND, member};

use super::supervisor::{at_work, claim, continuous, runs, step};
use super::transfer::{as_owner, deploy, moved, person, reassigned, resumed_by, someone};
use super::*;

/// The state of a pipeline that is active to a server which knows nothing of the wait.
const UNASKED: &str = "UPDATE pipelines SET owner_unasked = true";

/// As a server of the version before leaves a run.
const NO_OWNER: &str = "UPDATE updates SET owner_principal = NULL";

/// As such a server leaves what it asked the engine: it compared no owner.
const UNCOMPARED: &str = "UPDATE update_asks SET owner_principal = NULL";

/// The first read of the run that such a server started got no answer, so nobody wrote down whom it works for.
const UNREAD: &str = "UPDATE updates SET run_as = NULL";

/// Writes the row of a job run that was queued for `by` and repaired by `repaired`.
async fn job_run_of(it: &Running, job_run: Uuid, by: Uuid, repaired: Uuid) -> Fallible {
    let place = it.case.place;
    let mut tx = it.case.db.store.workspace(place.org, place.ws).await?;
    sqlx::query(
        "INSERT INTO runs (org_id, workspace_id, id, job_id, job_name, job_version_id, state, trigger_kind, \
         first_run_as, run_as_principal) VALUES ($1, $2, $3, $3, 'orders', $3, 'running', 'manual', $4, $5)",
    )
    .bind(place.org)
    .bind(place.ws)
    .bind(job_run)
    .bind(by)
    .bind(repaired)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn a_run_of_an_older_server_belongs_to_the_owner_its_job_run_was_queued_for() -> Fallible {
    let it = Running::new().await?;
    it.owned().await?;
    let ana = someone(&it, "person", "active", true).await?;
    let job_run = it.started().await?;
    let token = it.token().await?;
    it.sql(NO_OWNER).await?;
    it.sql(UNCOMPARED).await?;
    assert_eq!(
        it.may_commit(token).await?,
        Err(RUN_STALE.to_owned()),
        "nothing says whose it is"
    );
    job_run_of(&it, job_run, it.case.maker.principal_id, ana).await?;
    assert_eq!(it.may_commit(token).await?, Ok(()));
    assert_eq!(it.step(job_run).await?, Progress::Running);
    assert!(it.work.shop().stops.is_empty());

    moved(&it, ana).await?;
    resumed_by(&it, ana).await?;
    assert_eq!(it.may_commit(token).await?, Err(RUN_STALE.to_owned()));
    it.step(job_run).await?;
    assert_eq!(it.work.shop().stops, ["run-1"]);
    Ok(())
}

#[tokio::test]
async fn a_continuous_run_of_an_older_server_belongs_to_the_owner_who_asked_for_it() -> Fallible {
    let it = continuous().await?;
    it.owned().await?;
    let ana = someone(&it, "person", "active", true).await?;
    let lease = claim(&it).await?;
    at_work(&it, &lease).await?;
    let token = it.token().await?;
    it.sql(NO_OWNER).await?;
    it.sql(UNCOMPARED).await?;
    assert_eq!(it.may_commit(token).await?, Ok(()));
    step(&it, &lease).await?;
    assert!(it.work.shop().stops.is_empty());

    moved(&it, ana).await?;
    resumed_by(&it, ana).await?;
    assert_eq!(it.may_commit(token).await?, Err(RUN_STALE.to_owned()));
    step(&it, &lease).await?;
    assert_eq!(it.work.shop().stops, ["run-1"]);
    Ok(())
}

#[tokio::test]
async fn a_run_that_the_engine_has_as_somebody_else_commits_nothing_and_is_stopped() -> Fallible {
    // Queued by an older server, or by one that wrote its owner and then started by an older one.
    for older_queued_it in [true, false] {
        let it = Running::new().await?;
        it.owned().await?;
        let job_run = it.started().await?;
        let token = it.token().await?;
        let maker = it.case.maker.principal_id;
        job_run_of(&it, job_run, maker, maker).await?;
        if older_queued_it {
            it.sql(NO_OWNER).await?;
        }
        it.sql(UNCOMPARED).await?;
        assert_eq!(it.may_commit(token).await?, Ok(()));
        it.sql("UPDATE updates SET run_as = gen_random_uuid()::text")
            .await?;
        assert_eq!(
            it.may_commit(token).await?,
            Err(RUN_STALE.to_owned()),
            "{older_queued_it}"
        );
        it.step(job_run).await?;
        assert_eq!(it.work.shop().stops, ["run-1"], "{older_queued_it}");
    }
    Ok(())
}

#[tokio::test]
async fn a_run_nobody_heard_the_owner_of_waits_for_the_engine_to_say_it() -> Fallible {
    for same in [true, false] {
        let it = Running::new().await?;
        it.owned().await?;
        let job_run = it.started().await?;
        let token = it.token().await?;
        it.sql(UNCOMPARED).await?;
        it.sql(UNREAD).await?;
        assert_eq!(it.may_commit(token).await?, Err(RUN_STALE.to_owned()));
        it.work.shop().unreachable = true;
        assert!(it.try_step(job_run).await.is_err(), "{same}");
        assert!(it.work.shop().stops.is_empty(), "nothing is decided");
        {
            let mut shop = it.work.shop();
            shop.unreachable = false;
            if !same {
                for run in shop.runs.values_mut() {
                    run.run_as = Some(Uuid::now_v7().to_string());
                }
            }
        }
        it.step(job_run).await?;
        if same {
            assert!(it.work.shop().stops.is_empty());
            assert_eq!(it.may_commit(token).await?, Ok(()));
        } else {
            assert_eq!(it.work.shop().stops, ["run-1"]);
            assert_eq!(it.may_commit(token).await?, Err(RUN_STALE.to_owned()));
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_run_that_the_engine_says_nothing_of_works_for_the_owner_its_ask_compared() -> Fallible {
    let it = Running::new().await?;
    it.work.shop().silent = true;
    let job_run = it.started().await?;
    assert_eq!(it.may_commit(it.token().await?).await?, Ok(()));
    assert_eq!(it.step(job_run).await?, Progress::Running);
    assert!(it.work.shop().stops.is_empty());
    Ok(())
}

#[tokio::test]
async fn whom_the_engine_names_later_counts_more_than_whom_it_was_asked_for() -> Fallible {
    let it = Running::new().await?;
    it.work.shop().silent = true;
    let job_run = it.started().await?;
    let token = it.token().await?;
    assert_eq!(it.may_commit(token).await?, Ok(()));
    for run in it.work.shop().runs.values_mut() {
        run.run_as = Some(Uuid::now_v7().to_string());
    }
    it.work.shop().misses = true;
    assert!(it.try_step(job_run).await.is_err());
    assert!(it.work.shop().stops.is_empty(), "it has not said it yet");
    // What fails later in the same step takes nothing of it back.
    it.work.says(0, "RUNNING", vec![committed()])?;
    it.work.shop().no_lineage = Some(ErrorCode::Unavailable);
    assert!(it.try_step(job_run).await.is_err(), "no lineage");
    assert_eq!(it.may_commit(token).await?, Err(RUN_STALE.to_owned()));
    assert_eq!(it.work.shop().stops, ["run-1"]);
    Ok(())
}

#[tokio::test]
async fn a_run_for_somebody_else_that_is_over_by_then_is_not_stopped() -> Fallible {
    for status in ["SUCCEEDED", "FAILED", "CANCELLED"] {
        let it = Running::new().await?;
        it.work.shop().silent = true;
        let job_run = it.started().await?;
        let other = Uuid::now_v7().to_string();
        it.work.says(0, status, vec![committed()])?;
        for run in it.work.shop().runs.values_mut() {
            run.run_as = Some(other.clone());
        }
        assert!(
            !matches!(it.step(job_run).await?, Progress::Running),
            "{status}"
        );
        assert_eq!(it.texts("SELECT run_as FROM updates").await?, [other]);
        assert!(
            it.work.shop().stops.is_empty(),
            "a stop of {status} could end the next run"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_run_nobody_heard_the_owner_of_is_still_asked_for_when_its_compute_is_gone() -> Fallible {
    let it = Running::new().await?;
    it.owned().await?;
    let job_run = it.started().await?;
    it.sql(UNCOMPARED).await?;
    it.sql(UNREAD).await?;
    it.work.shop().stopped = true;
    assert_eq!(it.step(job_run).await?, failed(COMPUTE_LOST));
    let maker = it.case.maker.principal_id.to_string();
    assert_eq!(it.texts("SELECT run_as FROM updates").await?, [maker]);
    assert!(it.work.shop().stops.is_empty());
    Ok(())
}

#[tokio::test]
async fn an_older_servers_run_that_the_engine_put_off_is_tried_again() -> Fallible {
    let it = Running::new().await?;
    it.owned().await?;
    let maker = it.case.maker.principal_id;
    let job_run = it.queued().await?;
    job_run_of(&it, job_run, maker, maker).await?;
    it.sql(NO_OWNER).await?;
    it.step(job_run).await?;
    it.work.shop().not_yet = true;
    assert!(matches!(it.step(job_run).await?, Progress::Waiting(_)));
    it.sql(UNCOMPARED).await?;
    it.work.shop().not_yet = false;
    it.sql("UPDATE update_asks SET closed_at = closed_at - interval '1 hour'")
        .await?;
    for _ in 0..2 {
        assert_eq!(it.step(job_run).await?, Progress::Running);
    }
    assert_eq!(it.last("state").await?, "running");
    assert_eq!(it.asked().await?, ["1 refused", "2 started"]);
    Ok(())
}

#[tokio::test]
async fn an_older_servers_ask_that_began_nothing_ends_no_run() -> Fallible {
    let it = Running::new().await?;
    it.owned().await?;
    let job_run = it.queued().await?;
    it.step(job_run).await?;
    it.work.shop().late = true;
    it.step(job_run).await?;
    it.sql(UNCOMPARED).await?;
    {
        let mut shop = it.work.shop();
        shop.late = false;
        shop.stopped = true;
    }
    assert_eq!(it.step(job_run).await?, Progress::Running, "looked for");
    it.work.shop().stopped = false;
    assert_eq!(it.step(job_run).await?, Progress::Running, "asked again");
    assert_eq!(it.last("state").await?, "running");
    assert_eq!(it.asked().await?, ["1 stopped", "2 started"]);
    Ok(())
}

#[tokio::test]
async fn lineage_names_whom_the_engine_ran_it_as_and_nobody_else() -> Fallible {
    // The engine says it when the run is over already, or never.
    for says in [true, false] {
        let it = Running::new().await?;
        it.owned().await?;
        let ana = someone(&it, "person", "active", true).await?;
        let maker = it.case.maker.principal_id;
        let job_run = it.started().await?;
        job_run_of(&it, job_run, maker, maker).await?;
        it.sql(NO_OWNER).await?;
        it.sql(UNCOMPARED).await?;
        it.sql(UNREAD).await?;
        moved(&it, ana).await?;
        resumed_by(&it, ana).await?;
        it.work.says(0, "SUCCEEDED", vec![committed()])?;
        if !says {
            for run in it.work.shop().runs.values_mut() {
                run.run_as = None;
            }
        }
        it.work.shop().misses = true;
        if it.try_step(job_run).await.is_err() {
            it.step(job_run).await?;
        }
        let recorded = it.work.shop().recorded.clone();
        let readers: Vec<String> = recorded.iter().map(|r| r.principal_id.clone()).collect();
        let expected = if says {
            vec![person(maker)]
        } else {
            Vec::new()
        };
        assert_eq!(readers, expected, "{says}");
    }
    Ok(())
}

#[tokio::test]
async fn an_active_pipeline_starts_nothing_before_its_owner_agreed() -> Fallible {
    for trigger in [hourly(), lag(3600)] {
        let it = Running::new().await?;
        let scheduled = trigger == hourly();
        it.triggered(json!([trigger])).await?;
        it.sql(UNASKED).await?;
        if scheduled {
            it.sql(DUE).await?;
        }
        assert_eq!(it.fire().await?, 0);
        let refused = it.run(&json!({})).await?;
        assert_eq!(refused.class(), AWAITING_OWNER, "{}", refused.body);
        let refused = it.call(":pause").await?;
        assert_eq!(refused.class(), AWAITING_OWNER, "{}", refused.body);
        let manager = it.other(ALL)?;
        let refused = send(&manager, "POST", &it.case.at(":resume"), None).await?;
        assert_eq!(refused.class(), AWAITING_OWNER, "{}", refused.body);
        let shown = send(&it.owner, "GET", &it.case.at(""), None).await?;
        assert_eq!(shown.body["state"], "awaiting_owner", "{}", shown.body);
        assert!(it.work.shop().queued.is_empty());

        let resumed = it.call(":resume").await?;
        assert_eq!(resumed.body["state"], "active", "{}", resumed.body);
        assert_eq!(
            it.texts("SELECT owner_unasked::text FROM pipelines")
                .await?,
            ["false"]
        );
        assert_eq!(
            it.texts(
                "SELECT details->>'before' FROM audit_records WHERE action = 'pipeline.resume' \
                 AND outcome = 'allowed'",
            )
            .await?,
            ["awaiting_owner"]
        );
        if scheduled {
            it.sql(DUE).await?;
        }
        assert_eq!(it.fire().await?, 1);
    }
    Ok(())
}

#[tokio::test]
async fn a_continuous_pipeline_begins_no_run_before_its_owner_agreed() -> Fallible {
    let it = continuous().await?;
    let lease = claim(&it).await?;
    it.sql(UNASKED).await?;
    for _ in 0..3 {
        step(&it, &lease).await?;
    }
    assert_eq!(runs(&it).await?, Vec::<String>::new());
    assert!(it.work.shop().asks.is_empty());
    let resumed = it.call(":resume").await?;
    assert_eq!(resumed.body["state"], "active", "{}", resumed.body);
    at_work(&it, &lease).await
}

#[tokio::test]
async fn a_start_that_the_engine_put_off_is_over_when_the_owner_changed_meanwhile() -> Fallible {
    for resumes in [false, true] {
        let it = Running::new().await?;
        it.owned().await?;
        let ana = someone(&it, "person", "active", true).await?;
        let job_run = it.queued().await?;
        assert_eq!(it.step(job_run).await?, Progress::Running, "resolved");
        let held = Arc::new(Held::default());
        {
            let mut shop = it.work.shop();
            shop.held = Some(Arc::clone(&held));
            shop.not_yet = true;
        }
        let (stepped, left) = tokio::join!(it.step(job_run), async {
            held.asked.notified().await;
            let done = async {
                moved(&it, ana).await?;
                if resumes {
                    resumed_by(&it, ana).await?;
                }
                Fallible::Ok(())
            }
            .await;
            held.let_go.notify_one();
            done
        });
        left?;
        assert_eq!(stepped?, CANCELLED, "{resumes}");
        assert_eq!(it.asked().await?, ["1 refused"]);
        assert_eq!(it.last("state").await?, "cancelled", "{resumes}");
        if resumes {
            // The new owner's request is a run of its own.
            let own = as_owner(&it, ana)?;
            let asked = send(&own, "POST", &it.case.at(":run"), Some(&json!({}))).await?;
            assert_eq!(asked.status, StatusCode::ACCEPTED, "{}", asked.body);
            assert_eq!(it.work.shop().queued.len(), 2);
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_request_does_not_join_the_run_that_waits_for_another_owner() -> Fallible {
    for of in [
        NO_OWNER,
        "UPDATE updates SET owner_principal = gen_random_uuid()",
    ] {
        let it = Running::new().await?;
        let first = it.queued().await?;
        it.sql(of).await?;
        let second = it.queued().await?;
        assert_ne!(first, second, "{of}");
        assert_eq!(runs(&it).await?, ["cancelled", "queued"], "{of}");
        assert_eq!(it.work.shop().cancelled, [first]);
        // The same owner's request joins the one that waits.
        assert_eq!(it.queued().await?, second);
    }
    Ok(())
}

/// An engine whose tables wait at a gate once they are made.
fn gated() -> (Fake, Arc<Gate>) {
    let gate = Arc::new(Gate {
        reached: Semaphore::new(0),
        go: Semaphore::new(0),
    });
    let mut fake = Fake::new();
    fake.made_gate = Some(gate.clone());
    (fake, gate)
}

#[tokio::test]
async fn a_deploy_makes_no_further_table_once_the_owner_changed() -> Fallible {
    // The pipeline goes to somebody else; or it comes back to the one before, who was not asked either.
    for returns in [false, true] {
        let (fake, gate) = gated();
        fake.world()
            .members
            .push(member("totals", DatasetClass::Added));
        let it = Running::over(Case::with(fake).await?)?;
        it.owned().await?;
        let maker = it.case.maker.principal_id;
        let ana = someone(&it, "person", "active", true).await?;
        let other = it.case.fake.app(&it.case.db, it.case.place.person(), ALL)?;
        let (path, ask) = (it.case.at(":deploy"), json!({}));
        let (deployed, left) = tokio::join!(send(&other, "POST", &path, Some(&ask)), async {
            gate.reached.acquire().await?.forget();
            let done = async {
                moved(&it, ana).await?;
                if returns {
                    reassigned(&it, ana, maker).await?;
                }
                Fallible::Ok(())
            }
            .await;
            gate.go.add_permits(100);
            done
        });
        left?;
        let deployed = deployed?;
        assert_eq!(deployed.class(), PLAN_STALE, "{returns}: {}", deployed.body);
        assert_eq!(it.case.fake.world().made_as, [maker], "{returns}");
        assert_eq!(it.case.states().await?, ["1 pending"]);
        assert_eq!(
            it.texts("SELECT dataset_name FROM dataset_sources WHERE target_table_id IS NOT NULL")
                .await?,
            Vec::<String>::new(),
            "a table was kept for the owner before"
        );
        assert_eq!(
            it.texts("SELECT step_error::text FROM pipeline_versions WHERE step_error IS NOT NULL")
                .await?,
            Vec::<String>::new(),
            "the next owner goes on with it"
        );
    }
    Ok(())
}

#[tokio::test]
async fn only_the_new_owner_finishes_a_deploy_of_the_one_before() -> Fallible {
    let (fake, gate) = gated();
    gate.go.add_permits(1);
    let it = Running::over(Case::with(fake).await?)?;
    it.owned().await?;
    let ana = someone(&it, "person", "active", true).await?;
    deploy(&it, &[], it.case.maker.principal_id).await?;
    gate.reached.acquire().await?.forget();
    it.case.change(STOPPED_AFTER_BIND).await?;
    it.case.fake.world().made_as.clear();
    let (swept, left) = tokio::join!(it.case.fake.sweep(&it.case.db), async {
        gate.reached.acquire().await?.forget();
        let done = async {
            moved(&it, ana).await?;
            resumed_by(&it, ana).await
        }
        .await;
        gate.go.add_permits(100);
        done
    });
    left?;
    assert_eq!(swept?.finished, 0);
    assert_eq!(it.case.states().await?, ["1 pending"]);
    // It was planned with the rights of the owner before, so its new owner says yes to it, and nobody else does.
    let swept = it.case.fake.sweep(&it.case.db).await?;
    assert_eq!(swept.finished, 0);
    assert_eq!(it.case.states().await?, ["1 pending"]);
    let path = it.case.at(":resume-deploy");
    let refused = send(&it.other(ALL)?, "POST", &path, None).await?;
    assert_eq!(refused.class(), AWAITING_OWNER, "{}", refused.body);
    let done = send(&as_owner(&it, ana)?, "POST", &path, None).await?;
    assert_eq!(done.status, StatusCode::OK, "{}", done.body);
    assert_eq!(
        it.case.fake.world().made_as,
        [it.case.maker.principal_id, ana]
    );
    assert_eq!(it.case.states().await?, ["1 live"]);
    Ok(())
}

#[tokio::test]
async fn a_run_that_read_a_changed_view_does_not_begin_again_for_another_owner() -> Fallible {
    let it = Running::new().await?;
    it.owned().await?;
    let ana = someone(&it, "person", "active", true).await?;
    let view = Uuid::now_v7();
    it.case.fake.world().views = vec![UsedName {
        name: "main.raw.recent".to_owned(),
        view_id: view,
        view_version: 1,
    }];
    let job_run = it.started().await?;
    assert_eq!(it.stale(view).await?, 1);
    moved(&it, ana).await?;
    resumed_by(&it, ana).await?;
    it.work.says(0, "FAILED", vec![dataset("FAILED")])?;
    let over = it.step(job_run).await?;
    assert!(matches!(over, Progress::Over { .. }), "{over:?}");
    assert_eq!(it.work.shop().asks.len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_live_version_with_what_does_not_run_any_more_is_not_run() -> Fallible {
    let it = Running::new().await?;
    let job_run = it.queued().await?;
    it.case.fake.world().not_run = Some(USER_CODE_UNSUPPORTED);
    assert_eq!(it.step(job_run).await?, failed(USER_CODE_UNSUPPORTED));
    assert!(it.work.shop().asks.is_empty(), "the engine was asked");
    Ok(())
}

#[tokio::test]
async fn a_run_whose_version_another_server_chose_is_checked_before_it_starts() -> Fallible {
    let it = Running::new().await?;
    let job_run = it.queued().await?;
    assert_eq!(it.step(job_run).await?, Progress::Running, "resolved");
    it.case.fake.world().not_run = Some(USER_CODE_UNSUPPORTED);
    assert_eq!(it.step(job_run).await?, failed(USER_CODE_UNSUPPORTED));
    assert!(it.work.shop().asks.is_empty(), "the engine was asked");
    Ok(())
}
