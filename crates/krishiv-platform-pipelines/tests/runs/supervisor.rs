// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Continuous pipelines: who carries one on, what follows the end of a run, and that at most one run may commit.

use std::time::Duration;

use krishiv_platform_pipelines::seams::PipelineLease;
use krishiv_platform_pipelines::{
    CONTINUOUS, Carried, DRIVER_REPLACED, GAVE_UP, RUN_ENDED, Supervisor,
};
use krishiv_platform_types::{OrgId, PlatformId as _, WorkspaceId};

use super::*;

/// A deployed pipeline that runs without an end. Nobody carries it on yet.
async fn continuous() -> Fallible<Running> {
    let it = Running::new().await?;
    it.sql("UPDATE pipelines SET mode = 'continuous'").await?;
    Ok(it)
}

async fn try_claim(it: &Running) -> Fallible<Option<PipelineLease>> {
    let place = it.case.place;
    let of = (
        OrgId::from_uuid(place.org),
        WorkspaceId::from_uuid(place.ws),
        it.pipeline().await?,
    );
    let claimed = it.pipelines.claim_lease(of, Uuid::now_v7()).await;
    claimed.map_err(|e| e.message().to_owned().into())
}

async fn claim(it: &Running) -> Fallible<PipelineLease> {
    Ok(try_claim(it).await?.ok_or("another supervisor holds it")?)
}

/// One step, after which at most one run may commit and the token has not fallen.
async fn step(it: &Running, lease: &PipelineLease) -> Fallible<Carried> {
    let before = it.token().await?;
    let carried = it
        .pipelines
        .carry_on(lease)
        .await
        .map_err(|e| format!("the step failed: {}", e.message()))?;
    let after = it.token().await?;
    assert!(after >= before, "the token fell from {before} to {after}");
    let mut may = Vec::new();
    for token in 0..=after + 1 {
        if it.may_commit(token).await?.is_ok() {
            may.push(token);
        }
    }
    assert!(may.len() <= 1, "{may:?} may all commit");
    Ok(carried)
}

/// Whether a step of `lease` is refused because the lease is no longer in force.
async fn is_replaced(it: &Running, lease: &PipelineLease) -> bool {
    matches!(it.pipelines.carry_on(lease).await, Err(e) if e.class() == Some(DRIVER_REPLACED))
}

/// Begins a run and steps until the engine has it.
async fn at_work(it: &Running, lease: &PipelineLease) -> Fallible {
    for _ in 0..3 {
        assert_eq!(step(it, lease).await?, Carried::Working);
    }
    assert_eq!(it.last("state").await?, "running");
    Ok(())
}

/// The engine ends its newest run like this, and the supervisor sees it.
async fn ends(it: &Running, lease: &PipelineLease, status: &str) -> Fallible {
    let nth = it.work.shop().asks.len() - 1;
    let one = if status == "SUCCEEDED" {
        committed()
    } else {
        dataset(status)
    };
    it.work.says(nth, status, vec![one])?;
    step(it, lease).await?;
    assert_eq!(it.last("settled").await?, "true");
    Ok(())
}

/// Every wait after a run that ended is over.
async fn waited(it: &Running) -> Fallible {
    it.sql(
        "UPDATE updates SET ended_at = ended_at - interval '6 minutes' WHERE ended_at IS NOT NULL",
    )
    .await
}

async fn runs(it: &Running) -> Fallible<Vec<String>> {
    it.texts("SELECT concat_ws(' ', cause, state) FROM updates ORDER BY queued_at, id")
        .await
}

async fn expire(it: &Running) -> Fallible {
    it.sql("UPDATE pipeline_leases SET lease_expires_at = clock_timestamp() - interval '1 second'")
        .await
}

#[tokio::test]
async fn of_two_supervisors_one_gets_the_lease() -> Fallible {
    let it = continuous().await?;
    let (one, two) = tokio::join!(try_claim(&it), try_claim(&it));
    let held: Vec<_> = [one?, two?].into_iter().flatten().collect();
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].epoch, 1);
    assert!(try_claim(&it).await?.is_none(), "still held");
    Ok(())
}

#[tokio::test]
async fn a_supervisor_whose_lease_ran_out_writes_nothing_and_the_next_goes_on_with_its_run()
-> Fallible {
    let it = continuous().await?;
    let old = claim(&it).await?;
    at_work(&it, &old).await?;
    expire(&it).await?;
    assert!(is_replaced(&it, &old).await, "expired, though unclaimed");

    let new = claim(&it).await?;
    assert_eq!(new.epoch, old.epoch + 1);
    assert!(is_replaced(&it, &old).await);
    assert_eq!(step(&it, &new).await?, Carried::Working);
    assert_eq!(it.asked().await?, ["1 started"], "the same run and token");
    assert_eq!(it.token().await?, 1);
    assert_eq!(runs(&it).await?, ["manual running"]);
    Ok(())
}

#[tokio::test]
async fn an_answer_that_comes_after_the_lease_was_lost_is_left_to_the_next_supervisor() -> Fallible
{
    let it = continuous().await?;
    let old = claim(&it).await?;
    step(&it, &old).await?;
    step(&it, &old).await?;
    let held = Arc::new(Held::default());
    it.work.shop().held = Some(Arc::clone(&held));
    let (late, new) = tokio::join!(it.pipelines.carry_on(&old), async {
        held.asked.notified().await;
        expire(&it).await?;
        let new = claim(&it).await;
        held.let_go.notify_one();
        new
    });
    let new = new?;
    assert!(late.is_err(), "{late:?}");
    assert_eq!(it.asked().await?, ["1 open"]);

    step(&it, &new).await?;
    assert_eq!(it.last("state").await?, "running");
    assert_eq!(it.asked().await?, ["1 started"], "found, not asked again");
    assert_eq!(it.work.shop().runs.len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_lost_answer_is_adopted_under_the_same_token() -> Fallible {
    let it = continuous().await?;
    let lease = claim(&it).await?;
    step(&it, &lease).await?;
    step(&it, &lease).await?;
    it.work.shop().lost = true;
    assert_eq!(step(&it, &lease).await?, Carried::Waiting);
    assert_eq!(step(&it, &lease).await?, Carried::Working);
    assert_eq!(it.asked().await?, ["1 started"]);
    assert_eq!(it.token().await?, 1);
    Ok(())
}

#[tokio::test]
async fn a_run_that_ends_by_itself_is_started_again_ten_times_in_an_hour() -> Fallible {
    let it = continuous().await?;
    let lease = claim(&it).await?;
    for _ in 0..11 {
        at_work(&it, &lease).await?;
        ends(&it, &lease, "SUCCEEDED").await?;
        assert_eq!(it.last("state").await?, "failed");
        assert_eq!(it.last("class").await?, RUN_ENDED);
        assert_eq!(it.asked().await?.len(), it.work.shop().runs.len());
        waited(&it).await?;
    }
    let gave_up = Carried::GaveUp(GAVE_UP.to_owned());
    assert_eq!(step(&it, &lease).await?, gave_up);
    assert_eq!(step(&it, &lease).await?, Carried::Nothing);
    assert_eq!(runs(&it).await?.len(), 11);
    let said = it
        .texts("SELECT detail->>'class' FROM pipeline_events WHERE kind = 'gave_up'")
        .await?;
    assert_eq!(said, [GAVE_UP]);

    // A person starts it again.
    for verb in [":pause", ":resume"] {
        let answer = it.call(verb).await?;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    }
    at_work(&it, &lease).await?;
    assert_eq!(
        runs(&it).await?.last().map(String::as_str),
        Some("manual running")
    );
    Ok(())
}

#[tokio::test]
async fn the_wait_before_a_restart_doubles_up_to_five_minutes() -> Fallible {
    let it = continuous().await?;
    let lease = claim(&it).await?;
    at_work(&it, &lease).await?;
    ends(&it, &lease, "FAILED").await?;
    // Eight restarts in the last hour: 256 seconds.
    it.sql(
        "UPDATE pipeline_leases SET restarts = array_fill(clock_timestamp() - interval '30 minutes', ARRAY[8]) \
         || (clock_timestamp() - interval '2 hours')",
    )
    .await?;
    it.sql("UPDATE updates SET ended_at = clock_timestamp() - interval '250 seconds'")
        .await?;
    assert_eq!(step(&it, &lease).await?, Carried::Waiting);
    it.sql("UPDATE updates SET ended_at = clock_timestamp() - interval '257 seconds'")
        .await?;
    assert_eq!(step(&it, &lease).await?, Carried::Working);
    let kept = it
        .texts("SELECT cardinality(restarts)::text FROM pipeline_leases")
        .await?;
    assert_eq!(kept, ["9"], "the one of two hours ago is forgotten");

    at_work_after_queue(&it, &lease).await?;
    ends(&it, &lease, "FAILED").await?;
    it.sql("UPDATE updates SET ended_at = clock_timestamp() - interval '299 seconds'")
        .await?;
    assert_eq!(step(&it, &lease).await?, Carried::Waiting);
    it.sql("UPDATE updates SET ended_at = clock_timestamp() - interval '301 seconds'")
        .await?;
    assert_eq!(step(&it, &lease).await?, Carried::Working);
    Ok(())
}

/// The two steps that bring a queued run to the engine.
async fn at_work_after_queue(it: &Running, lease: &PipelineLease) -> Fallible {
    step(it, lease).await?;
    step(it, lease).await?;
    assert_eq!(it.last("state").await?, "running");
    Ok(())
}

#[tokio::test]
async fn a_run_whose_writer_was_replaced_is_not_started_again() -> Fallible {
    let it = continuous().await?;
    let lease = claim(&it).await?;
    at_work(&it, &lease).await?;
    let class = "KRISHIV_STREAM_WRITER_FENCED.EPOCH";
    for run in it.work.shop().runs.values_mut() {
        run.error_class = Some(class.to_owned());
    }
    ends(&it, &lease, "FAILED").await?;
    waited(&it).await?;
    assert_eq!(step(&it, &lease).await?, Carried::GaveUp(class.to_owned()));
    assert_eq!(step(&it, &lease).await?, Carried::Nothing);
    assert_eq!(runs(&it).await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_run_of_an_older_deploy_makes_room_without_a_wait() -> Fallible {
    let it = continuous().await?;
    let lease = claim(&it).await?;
    at_work(&it, &lease).await?;
    ends(&it, &lease, "FAILED").await?;
    it.sql("UPDATE updates SET error_class = 'KRISHIV_PIPELINE_RUN_STALE'")
        .await?;
    assert_eq!(RUN_STALE, "KRISHIV_PIPELINE_RUN_STALE");
    assert_eq!(step(&it, &lease).await?, Carried::Working);
    assert_eq!(runs(&it).await?, ["manual failed", "manual queued"]);
    Ok(())
}

/// Ends the wish for a run with `off`, takes it back with `on`, and expects one new run after the old one is over.
async fn off_and_on(it: &Running, off: &'static str, on: &'static str) -> Fallible {
    let lease = claim(it).await?;
    at_work(it, &lease).await?;
    it.sql(off).await?;
    step(it, &lease).await?;
    it.sql(on).await?;
    // Wanted again, while the engine's run is still there.
    step(it, &lease).await?;
    assert_eq!(it.work.shop().asks.len(), 1);
    assert_eq!(
        it.work.shop().stops.first().map(String::as_str),
        Some("run-1")
    );
    assert_eq!(it.last("settled").await?, "false");
    assert_eq!(it.token().await?, 1, "nothing was asked for");

    ends(it, &lease, "CANCELED").await?;
    assert_eq!(runs(it).await?, ["manual cancelled"]);
    at_work(it, &lease).await?;
    assert_eq!(it.asked().await?, ["1 ended", "2 started"]);
    Ok(())
}

#[tokio::test]
async fn a_pause_and_a_resume_start_nothing_before_the_old_run_is_over() -> Fallible {
    off_and_on(
        &continuous().await?,
        "UPDATE pipelines SET engine_state = 'paused'",
        "UPDATE pipelines SET engine_state = 'active'",
    )
    .await
}

#[tokio::test]
async fn a_deletion_that_is_undone_starts_nothing_before_the_old_run_is_over() -> Fallible {
    off_and_on(
        &continuous().await?,
        "UPDATE pipelines SET deleted_at = now()",
        "UPDATE pipelines SET deleted_at = NULL",
    )
    .await
}

#[tokio::test]
async fn a_change_of_the_mode_starts_nothing_before_the_old_run_is_over() -> Fallible {
    off_and_on(
        &continuous().await?,
        "UPDATE pipelines SET mode = 'triggered'",
        "UPDATE pipelines SET mode = 'continuous'",
    )
    .await
}

#[tokio::test]
async fn a_run_that_was_not_asked_for_yet_ends_with_a_pause() -> Fallible {
    let it = continuous().await?;
    let lease = claim(&it).await?;
    step(&it, &lease).await?;
    let answer = it.call(":pause").await?;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert_eq!(step(&it, &lease).await?, Carried::Nothing);
    assert_eq!(runs(&it).await?, ["manual cancelled"]);
    assert!(it.work.shop().asks.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_continuous_copy_past_its_end_date_ends_its_run_and_starts_no_other() -> Fallible {
    let it = continuous().await?;
    let lease = claim(&it).await?;
    step(&it, &lease).await?;
    it.past_its_end().await?;
    for _ in 0..2 {
        let carried = it.pipelines.carry_on(&lease).await;
        assert_eq!(
            carried.map_err(|e| e.message().to_owned())?,
            Carried::Nothing
        );
    }
    assert_eq!(runs(&it).await?, ["manual cancelled"]);

    // Nor does another supervisor take it up.
    expire(&it).await?;
    let mut next = Supervisor::new(it.pipelines.clone());
    next.pass().await.map_err(|e| e.message().to_owned())?;
    let epochs = "SELECT lease_epoch::text FROM pipeline_leases";
    assert_eq!(it.texts(epochs).await?, ["1"]);
    Ok(())
}

#[tokio::test]
async fn a_triggered_run_ends_before_the_first_continuous_one_begins() -> Fallible {
    let it = Running::new().await?;
    let job_run = it.started().await?;
    it.sql("UPDATE pipelines SET mode = 'continuous'").await?;
    let lease = claim(&it).await?;
    assert_eq!(step(&it, &lease).await?, Carried::Waiting);
    it.work.says(0, "SUCCEEDED", vec![committed()])?;
    assert_eq!(it.step(job_run).await?, COMPLETED);
    at_work(&it, &lease).await?;
    assert_eq!(it.asked().await?, ["1 ended", "2 started"]);
    Ok(())
}

#[tokio::test]
async fn a_person_cannot_start_a_run_of_a_continuous_pipeline() -> Fallible {
    let it = continuous().await?;
    let answer = it.run(&json!({})).await?;
    assert_eq!(answer.status, StatusCode::CONFLICT, "{}", answer.body);
    assert!(
        answer.body.to_string().contains(CONTINUOUS),
        "{}",
        answer.body
    );
    assert!(it.work.shop().queued.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_restored_pipeline_starts_nothing_while_old_runs_may_still_write() -> Fallible {
    let it = continuous().await?;
    let lease = claim(&it).await?;
    it.sql("UPDATE pipelines SET writer_unproven = true")
        .await?;
    for _ in 0..4 {
        step(&it, &lease).await?;
    }
    assert_eq!(it.last("wait").await?, "writer_unproven");
    assert!(it.work.shop().asks.is_empty());
    assert_eq!(it.token().await?, 0);

    it.confirm_stopped().await?;
    step(&it, &lease).await?;
    step(&it, &lease).await?;
    assert_eq!(it.asked().await?, ["1 started"]);
    Ok(())
}

#[tokio::test]
async fn a_restored_pipeline_goes_on_once_its_old_runs_are_said_to_be_stopped() -> Fallible {
    let it = Running::new().await?;
    let old = it.started().await?;
    // What a restore makes of a run that was at work.
    it.sql(
        "UPDATE updates SET state = 'cancelled', error_class = 'KRISHIV_RESTORED', ended_at = now()",
    )
    .await?;
    it.sql("UPDATE pipelines SET writer_unproven = true")
        .await?;
    // The engine it ran on is gone, and nothing answers for it.
    {
        let mut shop = it.work.shop();
        shop.runs.clear();
        shop.stopped = true;
    }
    let next = it.queued().await?;
    assert_ne!(old, next);
    for _ in 0..3 {
        it.step(next).await?;
    }
    assert_eq!(it.last("wait").await?, "writer_unproven");
    assert_eq!(it.asked().await?, ["1 started"]);

    it.confirm_stopped().await?;
    assert_eq!(it.asked().await?, ["1 stopped"]);
    // The compute of the next run is there.
    it.work.shop().stopped = false;
    for _ in 0..3 {
        it.step(next).await?;
    }
    assert_eq!(it.asked().await?, ["1 stopped", "2 started"]);
    let unsettled = it
        .texts("SELECT id::text FROM updates WHERE ended_at IS NOT NULL AND settled_at IS NULL")
        .await?;
    assert!(unsettled.is_empty(), "the old run is settled");
    let holds = it
        .texts(
            "SELECT h.update_id::text FROM dataset_holds h JOIN updates u ON u.id = h.update_id \
             WHERE u.ended_at IS NOT NULL",
        )
        .await?;
    assert!(holds.is_empty(), "its holds are gone");
    Ok(())
}

#[tokio::test]
async fn after_a_restore_a_stopped_compute_settles_no_older_run() -> Fallible {
    let it = continuous().await?;
    let lease = claim(&it).await?;
    at_work(&it, &lease).await?;
    it.sql("UPDATE pipelines SET writer_unproven = true")
        .await?;
    // The engine that the restored database names is another one: it is stopped and knows no such run.
    {
        let mut shop = it.work.shop();
        shop.runs.clear();
        shop.stopped = true;
    }
    for _ in 0..3 {
        // The step may say that it cannot tell. It must not settle the run or start another.
        let _ = it.pipelines.carry_on(&lease).await;
    }
    waited(&it).await?;
    let _ = it.pipelines.carry_on(&lease).await;
    assert_eq!(it.asked().await?, ["1 started"], "not closed");
    assert_eq!(it.work.shop().asks.len(), 1);
    assert_eq!(it.token().await?, 1);
    Ok(())
}

#[tokio::test]
async fn an_engine_that_forgot_the_run_leaves_it_unsettled_and_starts_no_other() -> Fallible {
    let it = continuous().await?;
    let lease = claim(&it).await?;
    at_work(&it, &lease).await?;
    it.work.shop().runs.clear();
    for _ in 0..3 {
        let _ = it.pipelines.carry_on(&lease).await;
        waited(&it).await?;
    }
    assert_eq!(it.last("settled").await?, "false");
    assert_eq!(it.work.shop().asks.len(), 1, "no other run was asked for");
    Ok(())
}

#[tokio::test]
async fn two_processes_keep_one_run_and_the_second_takes_over_after_the_first_is_gone() -> Fallible
{
    let it = continuous().await?;
    let mut one = Supervisor::new(it.pipelines.clone());
    let mut two = Supervisor::new(it.pipelines.clone());
    let (a, b) = tokio::join!(one.pass(), two.pass());
    a.map_err(|e| e.message().to_owned())?;
    b.map_err(|e| e.message().to_owned())?;
    until(&it, "1 started").await?;
    assert_eq!(it.work.shop().runs.len(), 1);
    let epochs = "SELECT lease_epoch::text FROM pipeline_leases";
    assert_eq!(it.texts(epochs).await?, ["1"], "claimed once");

    drop(one);
    drop(two);
    expire(&it).await?;
    let mut three = Supervisor::new(it.pipelines.clone());
    let news = three.pass().await.map_err(|e| e.message().to_owned())?;
    assert!(news.is_empty(), "{news:?}");
    assert_eq!(it.texts(epochs).await?, ["2"]);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(it.asked().await?, ["1 started"], "the run goes on");
    Ok(())
}

/// Waits until the only ask is this far.
async fn until(it: &Running, asked: &str) -> Fallible {
    for _ in 0..300 {
        if it.asked().await? == [asked] {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(format!("never {asked}: {:?}", it.asked().await?).into())
}

/// A continuous pipeline whose `orders` has two checks, after a run that committed it and ended.
async fn ended_with_checks(reader: &Reader) -> Fallible<(Running, PipelineLease)> {
    let it = checked(reader).await?;
    it.sql("UPDATE pipelines SET mode = 'continuous'").await?;
    let lease = claim(&it).await?;
    at_work(&it, &lease).await?;
    ends(&it, &lease, "SUCCEEDED").await?;
    assert_eq!(measured(&it).await?, ["pending"]);
    assert!(reader.script().asked.is_empty());
    Ok((it, lease))
}

/// How far the checks of the first run are, and then what is stored of each.
async fn measured(it: &Running) -> Fallible<Vec<String>> {
    let mut all = it
        .texts("SELECT checks_state FROM updates WHERE checks_state IS NOT NULL ORDER BY queued_at LIMIT 1")
        .await?;
    all.extend(
        it.texts(
            "SELECT concat_ws(' ', check_name, passed, failed, reason) FROM check_results ORDER BY check_name",
        )
        .await?,
    );
    Ok(all)
}

#[tokio::test]
async fn the_checks_of_a_run_that_ended_are_measured_before_the_next_one_begins() -> Fallible {
    let reader = Reader::answering(&[Ok(vec![5, 0, 2])]);
    let (it, lease) = ended_with_checks(&reader).await?;
    // The wait before the restart is over, and the checks still come first.
    it.sql("UPDATE updates SET ended_at = ended_at - interval '10 seconds'")
        .await?;
    assert_eq!(step(&it, &lease).await?, Carried::Working);
    let counts = ["done", "known 3 2", "positive 5 0"];
    assert_eq!(measured(&it).await?, counts);
    assert_eq!(runs(&it).await?, ["manual failed"]);

    at_work(&it, &lease).await?;
    assert_eq!(runs(&it).await?, ["manual failed", "restart running"]);
    assert_eq!(measured(&it).await?, counts);
    assert_eq!(reader.script().asked.len(), 1, "counted once");
    Ok(())
}

#[tokio::test]
async fn checks_that_cannot_be_measured_do_not_hold_the_next_run_back_for_long() -> Fallible {
    let reader = Reader::answering(&[Ok(vec![5, 0, 0])]);
    let (it, lease) = ended_with_checks(&reader).await?;
    it.sql("UPDATE updates SET ended_at = ended_at - interval '3 minutes'")
        .await?;
    step(&it, &lease).await?;
    let late = ["done", "known timeout", "positive timeout"];
    assert_eq!(measured(&it).await?, late);
    assert!(reader.script().asked.is_empty());
    step(&it, &lease).await?;
    assert_eq!(runs(&it).await?, ["manual failed", "restart queued"]);
    Ok(())
}

#[tokio::test]
async fn a_new_supervisor_measures_the_checks_of_a_pipeline_that_is_not_to_run_any_more() -> Fallible
{
    let reader = Reader::answering(&[Ok(vec![5, 0, 0])]);
    let (it, _gone) = ended_with_checks(&reader).await?;
    // Longer ago than a restart would wait for: nothing waits here.
    it.sql("UPDATE updates SET ended_at = ended_at - interval '3 minutes'")
        .await?;
    it.sql("UPDATE pipelines SET engine_state = 'paused'")
        .await?;
    expire(&it).await?;
    let mut next = Supervisor::new(it.pipelines.clone());
    next.pass().await.map_err(|e| e.message().to_owned())?;
    let counts = ["done", "known 5 0", "positive 5 0"];
    for _ in 0..100 {
        if measured(&it).await? == counts {
            assert_eq!(runs(&it).await?, ["manual failed"]);
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(format!("not measured: {:?}", measured(&it).await?).into())
}
