// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The start of a run whose answer is lost, late or refused: at most one run can ever commit.

use krishiv_platform_pipelines::DRIVER_REPLACED;

use super::*;

const NOT_READY: Progress = Progress::Waiting("engine_not_ready");

/// A run that was asked for once, without an answer and without a run at the engine so far.
async fn asked_in_vain(it: &Running) -> Fallible<Uuid> {
    let job_run = it.queued().await?;
    assert_eq!(it.step(job_run).await?, Progress::Running, "resolved");
    it.work.shop().late = true;
    assert_eq!(it.step(job_run).await?, UNCONFIRMED);
    assert_eq!(it.last("state").await?, "resolving");
    assert_eq!(it.asked().await?, ["1 open"]);
    Ok(job_run)
}

/// The tokens the engine was asked with, in order.
fn sent(it: &Running) -> Vec<i64> {
    it.work.shop().asks.iter().map(|ask| ask.token).collect()
}

/// How many of the tokens given out so far may commit now.
async fn committers(it: &Running) -> Fallible<Vec<i64>> {
    let mut may = Vec::new();
    for token in 0..=it.token().await? + 1 {
        if it.may_commit(token).await?.is_ok() {
            may.push(token);
        }
    }
    assert!(may.len() <= 1, "{may:?} may all commit");
    Ok(may)
}

/// Makes every refusal so far an hour old, so that the run need not wait any longer.
pub(super) async fn an_hour_later(it: &Running) -> Fallible {
    it.sql(
        "UPDATE update_asks SET asked_at = asked_at - interval '1 hour', \
         closed_at = closed_at - interval '1 hour'",
    )
    .await
}

#[tokio::test]
async fn a_run_whose_start_had_no_answer_is_found_and_not_asked_for_again() -> Fallible {
    let it = Running::new().await?;
    let job_run = it.queued().await?;
    it.step(job_run).await?;
    it.work.shop().lost = true;
    assert_eq!(it.step(job_run).await?, UNCONFIRMED);
    assert_eq!(it.last("engine").await?, "");
    assert_eq!(committers(&it).await?, [1], "the run at work may commit");

    assert_eq!(it.step(job_run).await?, Progress::Running);
    assert_eq!(it.last("engine").await?, "run-1");
    assert_eq!(it.asked().await?, ["1 started"]);
    assert_eq!(sent(&it), [1]);
    assert_eq!(committers(&it).await?, [1]);

    it.work.says(0, "SUCCEEDED", vec![committed()])?;
    assert_eq!(it.step(job_run).await?, COMPLETED);
    assert_eq!(it.asked().await?, ["1 ended"]);
    assert_eq!(it.last("settled").await?, "true");
    assert_eq!(committers(&it).await?, Vec::<i64>::new());
    Ok(())
}

#[tokio::test]
async fn a_run_that_appears_late_is_adopted() -> Fallible {
    let it = Running::new().await?;
    let job_run = asked_in_vain(&it).await?;
    for _ in 0..3 {
        assert_eq!(it.step(job_run).await?, UNCONFIRMED);
    }
    assert_eq!(sent(&it), [1], "it is not asked for again meanwhile");

    it.work.lands(0)?;
    assert_eq!(it.step(job_run).await?, Progress::Running);
    assert_eq!(it.last("state").await?, "running");
    assert_eq!(it.asked().await?, ["1 started"]);
    assert_eq!(sent(&it), [1]);
    assert_eq!(it.token().await?, 1);
    Ok(())
}

#[tokio::test]
async fn a_short_run_that_ended_before_it_was_found_is_not_run_twice() -> Fallible {
    let it = Running::new().await?;
    let job_run = asked_in_vain(&it).await?;
    it.work.lands(0)?;
    it.work.says(0, "SUCCEEDED", vec![committed()])?;
    assert_eq!(it.step(job_run).await?, Progress::Running, "found");
    assert_eq!(it.step(job_run).await?, COMPLETED);
    assert_eq!(sent(&it), [1]);
    Ok(())
}

#[tokio::test]
async fn a_start_is_asked_again_only_when_the_first_can_no_longer_run() -> Fallible {
    let it = Running::new().await?;
    let job_run = asked_in_vain(&it).await?;
    it.work.shop().stopped = true;
    assert_eq!(it.step(job_run).await?, Progress::Running);
    assert_eq!(it.asked().await?, ["1 stopped"]);
    assert_eq!(
        committers(&it).await?,
        Vec::<i64>::new(),
        "nothing is asked for"
    );

    {
        let mut shop = it.work.shop();
        shop.stopped = false;
        shop.late = false;
        shop.started_again = 1;
    }
    assert_eq!(it.step(job_run).await?, Progress::Running);
    assert_eq!(it.asked().await?, ["1 stopped", "2 started"]);
    {
        let shop = it.work.shop();
        assert_ne!(shop.asks[0].request_id, shop.asks[1].request_id);
        let generations: Vec<i64> = shop.asks.iter().map(|a| a.generation.number).collect();
        assert_eq!(
            generations,
            [1, 2],
            "each goes to the generation of its time"
        );
    }

    it.work.lands(0)?;
    assert_eq!(committers(&it).await?, [2], "the first may not commit");
    Ok(())
}

#[tokio::test]
async fn a_cancelled_start_without_an_answer_is_settled_only_when_its_run_is_over() -> Fallible {
    let it = Running::new().await?;
    let job_run = asked_in_vain(&it).await?;
    cancel(&it, job_run).await?;
    it.step(job_run).await?;
    assert_eq!(it.last("settled").await?, "false");
    assert_eq!(committers(&it).await?, Vec::<i64>::new());

    it.work.lands(0)?;
    it.step(job_run).await?;
    it.step(job_run).await?;
    assert_eq!(it.work.shop().stops, ["run-1"], "found and stopped");
    assert_eq!(it.last("settled").await?, "false");

    it.work.says(0, "CANCELED", vec![dataset("CANCELED")])?;
    it.step(job_run).await?;
    assert_eq!(it.last("state").await?, "cancelled");
    assert_eq!(it.last("settled").await?, "true");
    assert_eq!(sent(&it), [1]);
    Ok(())
}

#[tokio::test]
async fn an_attempt_that_was_replaced_changes_nothing() -> Fallible {
    let it = Running::new().await?;
    let job_run = it.queued().await?;
    it.step(job_run).await?;
    it.work.shop().taken_over = true;
    let Err(error) = it.try_step(job_run).await else {
        return Err("the replaced attempt went on".into());
    };
    assert_eq!(error.class(), Some(DRIVER_REPLACED));
    assert_eq!(it.asked().await?, ["1 open"], "its answer is not written");
    assert_eq!(it.last("engine").await?, "");
    it.work.shop().taken_over = false;

    assert!(it.step_by(job_run, 0).await.is_err());
    assert_eq!(it.asked().await?, ["1 open"]);
    assert_eq!(it.last("state").await?, "resolving");

    assert_eq!(it.step(job_run).await?, Progress::Running);
    assert_eq!(
        it.asked().await?,
        ["1 started"],
        "the new one finds the run"
    );
    assert_eq!(sent(&it), [1]);
    Ok(())
}

#[tokio::test]
async fn after_five_starts_without_an_answer_a_person_must_look() -> Fallible {
    let it = Running::new().await?;
    let job_run = it.queued().await?;
    it.step(job_run).await?;
    {
        let mut shop = it.work.shop();
        shop.late = true;
        shop.stopped = true;
    }
    for _ in 0..5 {
        assert_eq!(it.step(job_run).await?, UNCONFIRMED);
        assert_eq!(it.step(job_run).await?, Progress::Running, "proven stopped");
    }
    for _ in 0..2 {
        assert_eq!(
            it.step(job_run).await?,
            Progress::Waiting("start_unanswered")
        );
    }
    assert_eq!(sent(&it), [1, 2, 3, 4, 5]);
    cancel(&it, job_run).await?;
    it.step(job_run).await?;
    assert_eq!(it.last("state").await?, "cancelled");
    assert_eq!(it.last("settled").await?, "true");
    Ok(())
}

#[tokio::test]
async fn an_engine_that_is_not_ready_is_asked_again_after_a_while() -> Fallible {
    let it = Running::new().await?;
    let job_run = it.queued().await?;
    it.step(job_run).await?;
    it.work.shop().not_yet = true;
    assert_eq!(it.step(job_run).await?, NOT_READY);
    assert_eq!(it.last("state").await?, "waiting");
    assert_eq!(it.asked().await?, ["1 refused"]);
    assert_eq!(it.step(job_run).await?, NOT_READY, "too early");
    assert_eq!(sent(&it), [1]);

    it.work.shop().not_yet = false;
    an_hour_later(&it).await?;
    assert_eq!(it.step(job_run).await?, Progress::Running, "resolved");
    assert_eq!(it.step(job_run).await?, Progress::Running, "started");
    assert_eq!(it.asked().await?, ["1 refused", "2 started"]);
    assert_eq!(committers(&it).await?, [2]);
    Ok(())
}

#[tokio::test]
async fn after_ten_refusals_in_a_row_a_person_must_look() -> Fallible {
    let it = Running::new().await?;
    let job_run = it.queued().await?;
    it.work.shop().not_yet = true;
    for _ in 0..10 {
        assert_eq!(it.step(job_run).await?, Progress::Running, "resolved");
        assert_eq!(it.step(job_run).await?, NOT_READY);
        an_hour_later(&it).await?;
    }
    assert_eq!(it.step(job_run).await?, Progress::Waiting("start_refused"));
    assert_eq!(sent(&it).len(), 10);
    Ok(())
}

#[tokio::test]
async fn a_refusal_with_a_run_queued_behind_closes_the_ask_and_keeps_the_turn() -> Fallible {
    let it = Running::new().await?;
    let first = it.queued().await?;
    assert_eq!(it.step(first).await?, Progress::Running, "resolved");
    let second = it.queued().await?;
    assert_ne!(first, second);
    it.work.shop().not_yet = true;
    assert_eq!(it.step(first).await?, NOT_READY);
    assert_eq!(it.asked().await?, ["1 refused"]);
    assert_eq!(it.step(first).await?, NOT_READY, "too early");
    assert_eq!(sent(&it), [1]);
    assert_eq!(it.step(second).await?, Progress::Waiting("previous_run"));

    it.work.shop().not_yet = false;
    an_hour_later(&it).await?;
    assert_eq!(it.step(first).await?, Progress::Running, "started");
    assert_eq!(it.asked().await?, ["1 refused", "2 started"]);
    assert_eq!(committers(&it).await?, [2]);
    Ok(())
}

#[tokio::test]
async fn ten_refusals_stop_a_run_that_has_another_queued_behind() -> Fallible {
    let it = Running::new().await?;
    let first = it.queued().await?;
    assert_eq!(it.step(first).await?, Progress::Running, "resolved");
    it.queued().await?;
    it.work.shop().not_yet = true;
    for _ in 0..10 {
        assert_eq!(it.step(first).await?, NOT_READY);
        an_hour_later(&it).await?;
    }
    assert_eq!(it.step(first).await?, Progress::Waiting("start_refused"));
    assert_eq!(sent(&it).len(), 10);
    Ok(())
}

#[tokio::test]
async fn a_compute_without_a_generation_is_not_asked() -> Fallible {
    let it = Running::new().await?;
    let job_run = it.queued().await?;
    it.step(job_run).await?;
    it.work.shop().no_place = true;
    assert_eq!(it.step(job_run).await?, NOT_READY);
    assert_eq!(it.asked().await?, Vec::<String>::new());
    assert_eq!(it.token().await?, 0);
    it.work.shop().no_place = false;
    assert_eq!(it.step(job_run).await?, Progress::Running);
    assert_eq!(it.asked().await?, ["1 started"]);
    Ok(())
}

#[tokio::test]
async fn a_start_that_an_older_platformd_asked_for_is_not_asked_for_again() -> Fallible {
    let it = Running::new().await?;
    let job_run = it.queued().await?;
    it.step(job_run).await?;
    it.sql("UPDATE updates SET asked_at = now(), asked_last_at = now()")
        .await?;
    assert_eq!(it.step(job_run).await?, Progress::Running, "written down");
    assert_eq!(it.asked().await?, ["1 open"]);
    assert_eq!(it.step(job_run).await?, UNCONFIRMED);
    assert_eq!(sent(&it), Vec::<i64>::new());
    Ok(())
}

#[tokio::test]
async fn a_stop_after_the_first_start_is_proven_stopped_asks_for_nothing_more() -> Fallible {
    let it = Running::new().await?;
    let job_run = asked_in_vain(&it).await?;
    it.work.shop().stopped = true;
    assert_eq!(it.step(job_run).await?, Progress::Running);
    assert_eq!(it.asked().await?, ["1 stopped"]);
    cancel(&it, job_run).await?;
    assert_eq!(it.step(job_run).await?, CANCELLED);
    assert_eq!(it.last("state").await?, "cancelled");
    assert_eq!(it.last("settled").await?, "true");
    assert_eq!(sent(&it), [1]);
    assert_eq!(committers(&it).await?, Vec::<i64>::new());
    Ok(())
}

#[tokio::test]
async fn a_pause_leaves_a_start_without_an_answer_to_its_run() -> Fallible {
    let it = Running::new().await?;
    let job_run = asked_in_vain(&it).await?;
    let answer = it.call(":pause").await?;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert_eq!(it.asked().await?, ["1 open"]);
    assert_eq!(it.last("settled").await?, "false");

    it.work.lands(0)?;
    assert_eq!(it.step(job_run).await?, Progress::Running);
    assert_eq!(it.asked().await?, ["1 started"], "found and followed");
    assert_eq!(sent(&it), [1]);
    Ok(())
}

#[tokio::test]
async fn the_start_of_a_deleted_pipeline_is_settled_only_when_its_run_is_over() -> Fallible {
    let it = Running::new().await?;
    let job_run = asked_in_vain(&it).await?;
    it.sql("UPDATE pipelines SET deleted_at = now()").await?;
    it.step(job_run).await?;
    assert_eq!(it.last("settled").await?, "false");
    assert_eq!(committers(&it).await?, Vec::<i64>::new());

    it.work.lands(0)?;
    it.step(job_run).await?;
    it.step(job_run).await?;
    assert_eq!(it.work.shop().stops, ["run-1"], "found and stopped");
    it.work.says(0, "CANCELED", vec![dataset("CANCELED")])?;
    it.step(job_run).await?;
    assert_eq!(it.last("settled").await?, "true");
    assert_eq!(sent(&it), [1]);
    Ok(())
}

#[tokio::test]
async fn an_old_run_whose_start_is_still_open_is_not_removed() -> Fallible {
    let it = Running::new().await?;
    asked_in_vain(&it).await?;
    it.sql(
        "UPDATE updates SET state = 'cancelled', queued_at = now() - interval '40 days', \
         ended_at = now() - interval '40 days'",
    )
    .await?;
    it.sql(
        "INSERT INTO updates (org_id, workspace_id, id, pipeline_id, job_run_id, state, trigger_kind, requested_by, \
             request_id, requested_datasets, every_dataset, engine_run_id, started_at, ended_at, settled_at) \
         SELECT org_id, workspace_id, gen_random_uuid(), id, gen_random_uuid(), 'completed', 'manual', \
             gen_random_uuid(), gen_random_uuid(), '{}', true, 'later', now(), now(), now() FROM pipelines",
    )
    .await?;
    let removed = it.pipelines.trim_runs().await;
    assert_eq!(removed.map_err(|e| e.message().to_owned())?, 0);
    assert_eq!(
        it.asked().await?.first().map(String::as_str),
        Some("1 open")
    );
    Ok(())
}

#[tokio::test]
async fn an_answer_that_comes_after_its_start_was_proven_stopped_changes_nothing() -> Fallible {
    // A refusal while nothing else is asked for, and a run after the second start.
    for asked_again in [false, true] {
        let it = Running::new().await?;
        let job_run = it.queued().await?;
        it.step(job_run).await?;
        let held = Arc::new(Held::default());
        {
            let mut shop = it.work.shop();
            shop.held = Some(Arc::clone(&held));
            shop.late = true;
            shop.refuses = (!asked_again).then_some("SOME_REFUSAL");
        }
        let meanwhile = async {
            held.asked.notified().await;
            it.work.shop().stopped = true;
            assert_eq!(it.step(job_run).await?, Progress::Running);
            assert_eq!(it.asked().await?, ["1 stopped"]);
            if asked_again {
                {
                    let mut shop = it.work.shop();
                    shop.stopped = false;
                    shop.late = false;
                    shop.started_again = 1;
                }
                assert_eq!(it.step(job_run).await?, Progress::Running);
                assert_eq!(it.asked().await?, ["1 stopped", "2 started"]);
            }
            held.let_go.notify_one();
            Fallible::Ok(())
        };
        let (first, meanwhile) = tokio::join!(it.step(job_run), meanwhile);
        meanwhile?;
        assert_eq!(first?, Progress::Running);
        if asked_again {
            assert_eq!(it.asked().await?, ["1 stopped", "2 started"]);
            assert_eq!(it.last("state").await?, "running");
            assert_eq!(it.last("engine").await?, "run-1");
            assert_eq!(committers(&it).await?, [2]);
        } else {
            assert_eq!(it.asked().await?, ["1 stopped"]);
            assert_eq!(it.last("state").await?, "resolving");
            assert_eq!(committers(&it).await?, Vec::<i64>::new());
        }
    }
    Ok(())
}
