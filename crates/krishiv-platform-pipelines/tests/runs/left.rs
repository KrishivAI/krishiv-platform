// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Nothing works with the rights of an owner who may not act any more, also where nobody gave the pipeline to another.

use std::{sync::Arc, time::Duration};

use krishiv_platform_pipelines::{Carried, OWNER_MAY_NOT_USE_COMPUTE, PLAN_STALE, RUN_ACTIVE};
use tokio::sync::Semaphore;

use crate::deployed::{Fake, Gate};

use super::supervisor::{at_work, claim, continuous, step};
use super::transfer::{give, moved, person, resumed_by, someone};
use super::*;

const DEACTIVATED: &str = "UPDATE principals SET state = 'deactivated' \
     WHERE id = (SELECT owner_principal FROM pipelines)";
const REMOVED: &str = "DELETE FROM workspace_members \
     WHERE principal_id = (SELECT owner_principal FROM pipelines)";
const BACK: &str = "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) \
     SELECT org_id, workspace_id, owner_principal, owner_principal FROM pipelines";
const ACTIVE: &str = "UPDATE principals SET state = 'active'";
const LEFT: &str = "The owner of the pipeline is no longer active in this workspace, and its runs run as the owner.";

#[tokio::test]
async fn a_run_ends_when_its_owner_may_act_no_more() -> Fallible {
    for left in [DEACTIVATED, REMOVED] {
        let it = Running::new().await?;
        let job_run = it.started().await?;
        let token = it.token().await?;
        assert_eq!(it.may_commit(token).await?, Ok(()));
        it.sql(left).await?;
        assert_eq!(it.may_commit(token).await?, Err(RUN_STALE.to_owned()));
        it.step(job_run).await?;
        assert_eq!(it.work.shop().stops, ["run-1"], "{left}");
        it.work.says(0, "CANCELLED", vec![dataset("CANCELLED")])?;
        assert_eq!(it.step(job_run).await?, CANCELLED, "{left}");

        // Nobody else starts one in their name either.
        let path = it.case.at(":run");
        let refused = send(&it.other(ALL)?, "POST", &path, Some(&json!({}))).await?;
        assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
        assert!(refused.body.to_string().contains(LEFT), "{}", refused.body);
    }
    Ok(())
}

#[tokio::test]
async fn a_run_that_waited_when_its_owner_left_asks_for_nothing() -> Fallible {
    for left in [DEACTIVATED, REMOVED] {
        let it = Running::new().await?;
        let job_run = it.queued().await?;
        it.sql(left).await?;
        assert_eq!(it.step(job_run).await?, CANCELLED, "{left}");
        assert!(it.work.shop().asks.is_empty(), "{left}");
    }
    Ok(())
}

#[tokio::test]
async fn a_member_by_a_team_goes_on_without_a_membership_of_their_own() -> Fallible {
    let it = Running::new().await?;
    let job_run = it.started().await?;
    let token = it.token().await?;
    let team = someone(&it, "team", "active", true).await?;
    let place = it.case.place;
    let mut tx = it.case.db.store.workspace(place.org, place.ws).await?;
    sqlx::query("INSERT INTO team_members (org_id, team_id, principal_id) VALUES ($1, $2, $3)")
        .bind(place.org)
        .bind(team)
        .bind(it.case.maker.principal_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    it.sql(REMOVED).await?;
    assert_eq!(it.may_commit(token).await?, Ok(()));
    assert_eq!(it.step(job_run).await?, Progress::Running);
    assert!(it.work.shop().stops.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_continuous_pipeline_rests_while_its_owner_may_not_act() -> Fallible {
    for (service, left) in [(false, DEACTIVATED), (false, REMOVED), (true, DEACTIVATED)] {
        let it = continuous().await?;
        if service {
            let robot = someone(&it, "service", "active", false).await?;
            moved(&it, robot).await?;
            resumed_by(&it, robot).await?;
        }
        let lease = claim(&it).await?;
        at_work(&it, &lease).await?;
        it.sql(left).await?;
        step(&it, &lease).await?;
        assert_eq!(it.work.shop().stops, ["run-1"], "{service} {left}");
        it.work.says(0, "CANCELLED", vec![dataset("CANCELLED")])?;
        step(&it, &lease).await?;
        assert_eq!(it.last("state").await?, "cancelled", "{service} {left}");
        for _ in 0..3 {
            step(&it, &lease).await?;
        }
        assert_eq!(step(&it, &lease).await?, Carried::Nothing);
        assert_eq!(it.work.shop().asks.len(), 1, "{service} {left}");

        if left == DEACTIVATED {
            it.sql(ACTIVE).await?;
            at_work(&it, &lease).await?;
            assert_eq!(it.work.shop().asks.len(), 2, "{service}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_run_ends_when_its_owner_may_not_use_its_compute_any_more() -> Fallible {
    let it = Running::new().await?;
    let job_run = it.started().await?;
    let token = it.token().await?;
    // Nobody can say it now: no reason to end the run.
    it.work.shop().no_right = Some(ErrorCode::Unavailable);
    assert_eq!(it.step(job_run).await?, Progress::Running);
    assert!(it.work.shop().stops.is_empty());
    assert_eq!(it.may_commit(token).await?, Ok(()));

    it.work.shop().no_right = Some(ErrorCode::Conflict);
    assert_eq!(it.step(job_run).await?, Progress::Running);
    assert_eq!(it.work.shop().stops, ["run-1"]);
    assert_eq!(it.may_commit(token).await?, Err(RUN_STALE.to_owned()));
    // To get the right back does not save a run that was told to stop.
    it.work.shop().no_right = None;
    it.work.says(0, "CANCELLED", vec![dataset("CANCELLED")])?;
    assert_eq!(it.step(job_run).await?, failed(OWNER_MAY_NOT_USE_COMPUTE));
    Ok(())
}

#[tokio::test]
async fn a_run_that_was_told_to_stop_is_not_saved_by_its_owners_return() -> Fallible {
    let it = Running::new().await?;
    let job_run = it.started().await?;
    let token = it.token().await?;
    it.sql(DEACTIVATED).await?;
    // The engine hears of no stop and says nothing.
    it.work.shop().unreachable = true;
    it.step(job_run).await?;
    assert_eq!(it.last("cancel").await?, "true");
    assert_eq!(it.last("lost").await?, "true", "the catalog goes by it");
    it.sql(ACTIVE).await?;
    it.work.shop().unreachable = false;
    it.work.shop().stops.clear();
    assert_eq!(it.may_commit(token).await?, Err(RUN_STALE.to_owned()));
    assert_eq!(it.step(job_run).await?, Progress::Running);
    assert_eq!(it.work.shop().stops, ["run-1"]);
    it.work.says(0, "CANCELLED", vec![dataset("CANCELLED")])?;
    assert_eq!(it.step(job_run).await?, CANCELLED);
    Ok(())
}

#[tokio::test]
async fn the_loss_of_a_compute_is_stored_whatever_else_fails_in_the_step() -> Fallible {
    for silent in [true, false] {
        let it = Running::new().await?;
        let job_run = it.started().await?;
        let token = it.token().await?;
        it.work.shop().no_right = Some(ErrorCode::Conflict);
        if silent {
            it.work.shop().unreachable = true;
            it.step(job_run).await?;
        } else {
            it.work.says(0, "RUNNING", vec![committed()])?;
            it.work.shop().no_lineage = Some(ErrorCode::Unavailable);
            assert!(it.try_step(job_run).await.is_err(), "no lineage");
        }
        assert_eq!(it.last("class").await?, OWNER_MAY_NOT_USE_COMPUTE);
        assert_eq!(it.last("cancel").await?, "true", "{silent}");
        assert_eq!(it.last("lost").await?, "true", "{silent}");
        assert_eq!(it.work.shop().stops, ["run-1"], "{silent}");
        assert_eq!(it.may_commit(token).await?, Err(RUN_STALE.to_owned()));
    }
    Ok(())
}

#[tokio::test]
async fn an_engine_that_does_not_answer_ends_no_run_of_an_owner_with_all_rights() -> Fallible {
    for no_right in [None, Some(ErrorCode::Unavailable)] {
        let it = Running::new().await?;
        let job_run = it.started().await?;
        it.work.shop().no_right = no_right;
        it.work.shop().unreachable = true;
        assert!(it.try_step(job_run).await.is_err());
        assert_eq!(it.last("cancel").await?, "false");
        assert!(it.work.shop().stops.is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn a_run_stopped_for_its_compute_says_so_however_the_engine_ends_it() -> Fallible {
    for status in ["SUCCEEDED", "FAILED", "CANCELLED"] {
        let it = Running::new().await?;
        let job_run = it.started().await?;
        it.work.shop().no_right = Some(ErrorCode::Conflict);
        assert_eq!(it.step(job_run).await?, Progress::Running);
        it.work.says(0, status, vec![committed()])?;
        let ended = it.step(job_run).await?;
        assert_eq!(ended, failed(OWNER_MAY_NOT_USE_COMPUTE), "{status}");
        assert_eq!(it.datasets().await?, ["orders completed"], "{status}");
    }
    // One that was done before anybody saw the loss keeps its end.
    let it = Running::new().await?;
    let job_run = it.started().await?;
    it.work.shop().no_right = Some(ErrorCode::Conflict);
    it.work.says(0, "SUCCEEDED", vec![committed()])?;
    assert_eq!(it.step(job_run).await?, COMPLETED);
    Ok(())
}

/// What may be taken from the owner of a run while it is under way.
const LOSSES: [Option<&str>; 3] = [None, Some(DEACTIVATED), Some(REMOVED)];

/// Takes the right to use the compute from the owner, or changes them as `left` says.
async fn taken(it: &Running, left: Option<&'static str>) -> Fallible {
    match left {
        Some(left) => it.sql(left).await?,
        None => it.work.shop().no_right = Some(ErrorCode::Conflict),
    }
    Ok(())
}

#[tokio::test]
async fn a_run_that_somebody_stopped_is_still_asked_for_its_rights() -> Fallible {
    for left in LOSSES {
        for silent in [true, false] {
            let it = Running::new().await?;
            let job_run = it.started().await?;
            cancel(&it, job_run).await?;
            assert_eq!(it.step(job_run).await?, Progress::Running);
            // Until then it may finish the dataset it is at.
            assert_eq!(it.last("lost").await?, "false", "{left:?}");
            it.work.shop().unreachable = silent;
            taken(&it, left).await?;
            it.step(job_run).await?;
            assert_eq!(it.last("lost").await?, "true", "{left:?} {silent}");
            // It ends as what it was asked for first.
            it.work.shop().unreachable = false;
            it.work.says(0, "CANCELLED", vec![dataset("CANCELLED")])?;
            assert_eq!(it.step(job_run).await?, CANCELLED, "{left:?} {silent}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_start_without_an_answer_is_asked_for_its_rights_when_it_is_not_found() -> Fallible {
    for left in LOSSES {
        let it = Running::new().await?;
        let job_run = it.queued().await?;
        assert_eq!(it.step(job_run).await?, Progress::Running, "resolved");
        it.work.shop().lost = true;
        assert_eq!(it.step(job_run).await?, UNCONFIRMED, "no answer");
        it.work.shop().unreachable = true;
        // Nobody can say it now: no reason to end the run.
        it.work.shop().no_right = Some(ErrorCode::Unavailable);
        it.step(job_run).await?;
        assert_eq!(it.last("cancel").await?, "false", "{left:?}");

        it.work.shop().no_right = None;
        let token = it.token().await?;
        assert_eq!(it.may_commit(token).await?, Ok(()), "{left:?}");
        taken(&it, left).await?;
        let waits = Progress::Waiting("compute_unreachable");
        assert_eq!(it.step(job_run).await?, waits, "{left:?}");
        assert_eq!(it.last("state").await?, "resolving", "{left:?}");
        assert_eq!(it.last("lost").await?, "true", "{left:?}");

        // To get it back does not save the run, which is stopped once it is found.
        it.work.shop().no_right = None;
        it.sql(ACTIVE).await?;
        if left == Some(REMOVED) {
            it.owned().await?;
        }
        assert_eq!(it.may_commit(token).await?, Err(RUN_STALE.to_owned()));
        it.work.shop().unreachable = false;
        assert_eq!(it.step(job_run).await?, Progress::Running, "found");
        assert_eq!(it.step(job_run).await?, Progress::Running, "told");
        assert_eq!(it.work.shop().stops, ["run-1"], "{left:?}");
        it.work.says(0, "CANCELLED", vec![dataset("CANCELLED")])?;
        let ended = it.step(job_run).await?;
        let why = left.map_or(failed(OWNER_MAY_NOT_USE_COMPUTE), |_| CANCELLED);
        assert_eq!(ended, why, "{left:?}");
    }
    Ok(())
}

#[tokio::test]
async fn a_start_without_an_answer_keeps_the_end_it_had_before_the_loss() -> Fallible {
    let it = Running::new().await?;
    let job_run = it.queued().await?;
    assert_eq!(it.step(job_run).await?, Progress::Running, "resolved");
    it.work.shop().lost = true;
    assert_eq!(it.step(job_run).await?, UNCONFIRMED, "no answer");
    it.work.says(0, "SUCCEEDED", vec![committed()])?;
    it.work.shop().no_right = Some(ErrorCode::Conflict);
    // At once: were the end left to the next read, one without an answer would store the loss first.
    it.work.shop().misses = true;
    assert_eq!(it.step(job_run).await?, COMPLETED);
    assert_eq!(it.last("lost").await?, "false");
    assert_eq!(it.last("settled").await?, "true");
    assert_eq!(it.datasets().await?, ["orders completed"]);
    Ok(())
}

/// How the platform finds out that the engine is done with a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Learned {
    /// From the answer to its start.
    Started,
    /// By looking for it, after a start without an answer.
    Found,
    /// By reading it.
    Read,
}

#[tokio::test]
async fn an_end_that_was_found_out_stays_when_lineage_fails_and_the_engine_is_gone() -> Fallible {
    for learned in [Learned::Started, Learned::Found, Learned::Read] {
        for (status, ended) in [("SUCCEEDED", COMPLETED), ("FAILED", failed(RUN_FAILED))] {
            for stopped in [false, true] {
                let case = format!("{learned:?} {status} {stopped}");
                let it = Running::new().await?;
                let job_run = if learned == Learned::Read {
                    it.started().await?
                } else {
                    let job_run = it.queued().await?;
                    assert_eq!(it.step(job_run).await?, Progress::Running, "resolved");
                    job_run
                };
                if learned == Learned::Found {
                    it.work.shop().lost = true;
                    assert_eq!(it.step(job_run).await?, UNCONFIRMED, "no answer");
                }
                if learned == Learned::Started {
                    it.work.shop().quick = Some(status);
                } else {
                    it.work.says(0, status, vec![committed()])?;
                }
                it.work.shop().no_lineage = Some(ErrorCode::Unavailable);
                assert!(it.try_step(job_run).await.is_err(), "no lineage: {case}");
                assert_eq!(it.last("state").await?, "running", "{case}");
                {
                    let mut shop = it.work.shop();
                    shop.no_lineage = None;
                    shop.lost = false;
                    shop.stopped = stopped;
                    shop.unreachable = stopped;
                }
                assert_eq!(it.step(job_run).await?, ended, "{case}");
                assert_eq!(it.datasets().await?, ["orders completed"], "{case}");
                assert_eq!(it.last("settled").await?, "true", "{case}");
                assert_eq!(it.work.shop().recorded.len(), 1, "{case}");
                assert_eq!(it.work.shop().asks.len(), 1, "not sent again: {case}");
            }
        }
    }
    Ok(())
}

/// Why the engine says nothing more about a run.
#[derive(Debug, Clone, Copy)]
enum Gone {
    /// Its compute is stopped.
    Stopped,
    /// The engine does not know the run.
    Unknown,
    /// The engine refuses to read it.
    Refused,
}

impl Gone {
    const ALL: [Self; 3] = [Self::Stopped, Self::Unknown, Self::Refused];

    fn happens(self, it: &Running) {
        let mut shop = it.work.shop();
        shop.no_lineage = None;
        match self {
            Self::Stopped => {
                shop.stopped = true;
                shop.unreachable = true;
            }
            Self::Unknown => shop.runs.clear(),
            Self::Refused => shop.unread = Some("SOME_CLASS"),
        }
    }
}

#[tokio::test]
async fn a_commit_of_a_run_under_way_stays_known_when_lineage_fails_and_the_engine_is_gone()
-> Fallible {
    for gone in Gone::ALL {
        let it = Running::new().await?;
        let job_run = it.started().await?;
        it.work.says(0, "RUNNING", vec![committed()])?;
        it.work.shop().no_lineage = Some(ErrorCode::Unavailable);
        assert!(it.try_step(job_run).await.is_err(), "no lineage: {gone:?}");
        gone.happens(&it);
        let class = match gone {
            Gone::Stopped => COMPUTE_LOST,
            Gone::Unknown => RUN_LOST,
            Gone::Refused => "SOME_CLASS",
        };
        assert_eq!(it.step(job_run).await?, failed(class), "{gone:?}");
        assert_eq!(it.datasets().await?, ["orders completed"], "{gone:?}");
        assert_eq!(it.work.shop().recorded.len(), 1, "{gone:?}");
    }
    Ok(())
}

#[tokio::test]
async fn a_run_ends_without_its_lineage_which_is_told_later_and_keeps_no_run_from_starting()
-> Fallible {
    for gone in [Gone::Unknown, Gone::Refused] {
        let it = Running::new().await?;
        let job_run = it.started().await?;
        it.work.says(0, "RUNNING", vec![committed()])?;
        it.work.shop().no_lineage = Some(ErrorCode::Unavailable);
        assert!(it.try_step(job_run).await.is_err(), "no lineage: {gone:?}");
        gone.happens(&it);
        it.work.shop().no_lineage = Some(ErrorCode::Unavailable);
        let over = it.step(job_run).await?;
        assert!(matches!(over, Progress::Over { .. }), "{gone:?}: {over:?}");
        assert_eq!(it.last("state").await?, "failed", "{gone:?}");
        assert_eq!(it.last("settled").await?, "false", "{gone:?}");

        // Its compute is stopped, so the next run starts, whatever lineage says.
        Gone::Stopped.happens(&it);
        it.work.shop().no_lineage = Some(ErrorCode::Unavailable);
        let next = it.queued().await?;
        assert_eq!(it.step(next).await?, Progress::Running, "{gone:?}");
        assert_eq!(it.tell_left().await?, (0, 1), "{gone:?}");
        assert!(it.work.shop().recorded.is_empty(), "{gone:?}");
        it.work.shop().no_lineage = None;
        assert_eq!(it.tell_left().await?, (1, 0), "{gone:?}");
        assert_eq!(it.tell_left().await?, (0, 0), "told once: {gone:?}");
        assert_eq!(it.work.shop().recorded.len(), 1, "{gone:?}");
    }
    Ok(())
}

/// What a deploy does to the sources that are not read any more.
const RETIRED: &str = "UPDATE dataset_sources SET retired_at = now()";

#[tokio::test]
async fn lineage_is_told_of_a_pipeline_that_never_runs_again() -> Fallible {
    for after in [RETIRED, "UPDATE pipelines SET deleted_at = now()"] {
        let it = Running::new().await?;
        let job_run = it.started().await?;
        it.work.says(0, "RUNNING", vec![committed()])?;
        it.step(job_run).await?;
        let target = it.work.shop().recorded.pop().ok_or("told")?.targets;
        // As if that had failed.
        it.sql("UPDATE table_refreshes SET lineage_recorded = false")
            .await?;
        assert_eq!(it.tell_left().await?, (0, 0), "under way: {after}");
        it.work.shop().no_lineage = Some(ErrorCode::Unavailable);
        it.work.shop().stopped = true;
        assert_eq!(it.step(job_run).await?, failed(COMPUTE_LOST), "{after}");
        it.sql(after).await?;
        it.work.shop().no_lineage = None;
        assert_eq!(it.tell_left().await?, (1, 0), "{after}");
        let told = it.work.shop().recorded.pop().ok_or("told later")?;
        assert_eq!(told.targets, target, "{after}");
    }
    Ok(())
}

/// How many refreshes still have lineage to tell.
const TO_TELL: &str = "SELECT count(*)::text FROM table_refreshes WHERE NOT lineage_recorded";

#[tokio::test]
async fn lineage_is_told_of_a_run_of_a_server_that_did_not_write_its_table() -> Fallible {
    let it = Running::new().await?;
    let job_run = it.started().await?;
    it.work.says(0, "SUCCEEDED", vec![committed()])?;
    assert_eq!(it.step(job_run).await?, COMPLETED);
    let target = it.work.shop().recorded.pop().ok_or("told")?.targets;
    it.sql("UPDATE table_refreshes SET lineage_recorded = false, target_table_id = NULL")
        .await?;
    it.sql(RETIRED).await?;
    assert_eq!(it.tell_left().await?, (1, 0));
    let told = it.work.shop().recorded.pop().ok_or("told later")?;
    assert_eq!(told.targets, target);
    Ok(())
}

#[tokio::test]
async fn a_dataset_that_became_a_sink_is_not_told_to_fill_the_table_it_had() -> Fallible {
    // The sources of the table it was are retired where the sink reads others, and live where it reads the same.
    for retired in [true, false] {
        let it = Running::new().await?;
        it.sql(
            "UPDATE pipeline_versions SET plan = jsonb_set(plan, '{run,members}', (SELECT jsonb_agg(CASE \
             WHEN m ->> 'name' = 'orders' THEN m || '{\"kind\": \"sink\"}' ELSE m END) \
             FROM jsonb_array_elements(plan #> '{run,members}') AS m))",
        )
        .await?;
        let job_run = it.started().await?;
        if retired {
            it.sql(RETIRED).await?;
        }
        it.work.says(0, "SUCCEEDED", vec![committed()])?;
        assert_eq!(it.step(job_run).await?, COMPLETED, "{retired}");
        assert!(it.work.shop().recorded.is_empty(), "{retired}");
        assert_eq!(it.texts(TO_TELL).await?, ["0"], "{retired}");
        // Nor by the pass, for a server that wrote neither.
        it.sql("UPDATE table_refreshes SET lineage_recorded = false")
            .await?;
        assert_eq!(it.tell_left().await?, (0, 0), "{retired}");
        assert!(it.work.shop().recorded.is_empty(), "{retired}");
        assert_eq!(it.texts(TO_TELL).await?, ["0"], "{retired}");
    }
    Ok(())
}

#[tokio::test]
async fn of_two_passes_at_once_one_tells_the_lineage_of_a_run() -> Fallible {
    let it = Running::new().await?;
    let job_run = it.started().await?;
    it.work.says(0, "SUCCEEDED", vec![committed()])?;
    assert_eq!(it.step(job_run).await?, COMPLETED);
    it.work.shop().recorded.clear();
    it.sql("UPDATE table_refreshes SET lineage_recorded = false")
        .await?;
    // Both have found the run before either may have it.
    let place = it.case.place;
    let mut tx = it.case.db.store.workspace(place.org, place.ws).await?;
    sqlx::query("SELECT 1 FROM updates FOR UPDATE")
        .execute(&mut *tx)
        .await?;
    let both_wait = async {
        loop {
            // The second waits behind the first.
            let waiting: i64 = sqlx::query_scalar(
                "WITH w AS (SELECT DISTINCT pid, pg_blocking_pids(pid) AS by FROM pg_locks WHERE NOT granted) \
                 SELECT count(*) FROM w WHERE pg_backend_pid() = ANY (w.by) \
                 OR EXISTS (SELECT 1 FROM w f WHERE f.pid = ANY (w.by) AND pg_backend_pid() = ANY (f.by))",
            )
            .fetch_one(&mut *tx)
            .await?;
            if waiting == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tx.commit().await?;
        Fallible::<()>::Ok(())
    };
    let (one, other, waited) = tokio::join!(
        it.tell_left(),
        it.tell_left(),
        tokio::time::timeout(Duration::from_secs(30), both_wait)
    );
    waited??;
    let (one, other) = (one?, other?);
    assert_eq!((one.0 + other.0, one.1 + other.1), (1, 0));
    assert_eq!(it.work.shop().recorded.len(), 1);
    Ok(())
}

#[tokio::test]
async fn lineage_that_is_refused_is_not_asked_for_again() -> Fallible {
    let it = Running::new().await?;
    let job_run = it.started().await?;
    it.work.says(0, "SUCCEEDED", vec![committed()])?;
    it.work.shop().no_lineage = Some(ErrorCode::InvalidRequest);
    assert_eq!(it.step(job_run).await?, COMPLETED);
    assert_eq!(it.tell_left().await?, (0, 0));
    Ok(())
}

#[tokio::test]
async fn an_end_that_one_worker_heard_counts_for_another_that_asked_before() -> Fallible {
    for gone in Gone::ALL {
        let it = Running::new().await?;
        let job_run = it.started().await?;
        it.work.says(0, "SUCCEEDED", vec![committed()])?;
        let held = Arc::new(Held::default());
        {
            let mut shop = it.work.shop();
            shop.held_stopped = Some(Arc::clone(&held));
            shop.no_lineage = Some(ErrorCode::Unavailable);
        }
        let (slow, quick) = tokio::join!(it.step(job_run), async {
            held.asked.notified().await;
            // It stores the end, and fails before the run is over.
            let quick = it.try_step(job_run).await;
            gone.happens(&it);
            held.let_go.notify_one();
            quick
        });
        assert!(quick.is_err(), "no lineage: {gone:?}");
        assert_eq!(slow?, COMPLETED, "{gone:?}");
        assert_eq!(it.datasets().await?, ["orders completed"], "{gone:?}");
        assert_eq!(it.last("settled").await?, "true", "{gone:?}");
        assert_eq!(it.work.shop().recorded.len(), 1, "{gone:?}");
    }
    Ok(())
}

#[tokio::test]
async fn a_run_that_is_over_when_its_start_is_answered_ends_at_once() -> Fallible {
    let it = Running::new().await?;
    let job_run = it.queued().await?;
    assert_eq!(it.step(job_run).await?, Progress::Running, "resolved");
    it.work.shop().quick = Some("SUCCEEDED");
    assert_eq!(it.step(job_run).await?, COMPLETED);
    assert_eq!(it.last("settled").await?, "true");
    Ok(())
}

/// How long the engine gets for an answer where it gives none.
const SOON: Duration = Duration::from_millis(200);

#[tokio::test]
async fn a_loss_is_stored_while_the_engine_keeps_an_answer_back() -> Fallible {
    for call in ["stop", "read"] {
        let mut it = Running::new().await?;
        it.pipelines = it.pipelines.with_engine_answers_within(SOON);
        let job_run = it.started().await?;
        cancel(&it, job_run).await?;
        it.work.shop().hangs = Some(call);
        it.step(job_run).await?;
        assert_eq!(it.last("lost").await?, "false", "{call}");
        // The catalog goes by `lost`, because one that somebody only stopped may finish its dataset.
        it.work.shop().no_right = Some(ErrorCode::Conflict);
        it.step(job_run).await?;
        assert_eq!(it.last("lost").await?, "true", "{call}");
    }
    Ok(())
}

#[tokio::test]
async fn a_loss_is_stored_while_the_engine_keeps_back_what_became_of_a_start() -> Fallible {
    let mut it = Running::new().await?;
    it.pipelines = it.pipelines.with_engine_answers_within(SOON);
    let job_run = it.queued().await?;
    assert_eq!(it.step(job_run).await?, Progress::Running, "resolved");
    it.work.shop().hangs = Some("start");
    assert_eq!(it.step(job_run).await?, UNCONFIRMED, "no answer");
    it.work.shop().hangs = Some("find");
    it.work.shop().no_right = Some(ErrorCode::Conflict);
    let waits = Progress::Waiting("compute_unreachable");
    assert_eq!(it.step(job_run).await?, waits);
    assert_eq!(it.last("lost").await?, "true");
    assert_eq!(it.work.shop().asks.len(), 1, "it is not sent again");
    Ok(())
}

#[tokio::test]
async fn a_run_whose_owner_left_during_its_start_stops_also_when_they_are_back() -> Fallible {
    // With the answer that the run began, and with none.
    for answered in [true, false] {
        let it = Running::new().await?;
        let job_run = it.queued().await?;
        assert_eq!(it.step(job_run).await?, Progress::Running, "resolved");
        let held = Arc::new(Held::default());
        it.work.shop().held = Some(Arc::clone(&held));
        it.work.shop().lost = !answered;
        let (stepped, left) = tokio::join!(it.step(job_run), async {
            held.asked.notified().await;
            let done = it.sql(REMOVED).await;
            held.let_go.notify_one();
            done
        });
        left?;
        let waits = if answered {
            Progress::Running
        } else {
            UNCONFIRMED
        };
        assert_eq!(stepped?, waits);
        assert_eq!(it.last("lost").await?, "true", "{answered}");
        it.work.shop().lost = false;
        it.sql(BACK).await?;
        let token = it.token().await?;
        let may_not = Err(RUN_STALE.to_owned());
        assert_eq!(it.may_commit(token).await?, may_not, "{answered}");
        it.step(job_run).await?;
        it.step(job_run).await?;
        assert!(!it.work.shop().stops.is_empty(), "{answered}");
        it.work.says(0, "CANCELLED", vec![])?;
        assert_eq!(it.step(job_run).await?, CANCELLED, "{answered}");
    }
    Ok(())
}

/// Carries the run one step on, and does `change` while the engine is asked for `call`.
async fn during(
    it: &Running,
    call: &'static str,
    job_run: Uuid,
    change: &'static str,
) -> Fallible<Progress> {
    let held = Arc::new(Held::default());
    it.work.shop().held_call = Some((call, Arc::clone(&held)));
    let (stepped, changed) = tokio::join!(it.step(job_run), async {
        held.asked.notified().await;
        let done = it.sql(change).await;
        held.let_go.notify_one();
        done
    });
    changed?;
    stepped
}

#[tokio::test]
async fn a_loss_is_stored_when_a_start_is_looked_for() -> Fallible {
    // The engine may not know it yet, may not answer, or may have it.
    for found in ["open", "silent", "run"] {
        let it = Running::new().await?;
        let job_run = it.queued().await?;
        assert_eq!(it.step(job_run).await?, Progress::Running, "resolved");
        it.work.shop().late = true;
        assert_eq!(it.step(job_run).await?, UNCONFIRMED, "no answer");
        match found {
            "silent" => it.work.shop().unreachable = true,
            "run" => it.work.lands(0)?,
            _ => {}
        }
        during(&it, "find", job_run, REMOVED).await?;
        assert_eq!(it.last("lost").await?, "true", "{found}");
        assert_eq!(it.work.shop().asks.len(), 1, "{found}: sent again");
    }
    Ok(())
}

/// Brings the owner back while the answer to a start is written down.
const BACK_AT_THE_ANSWER: [&str; 2] = [
    "CREATE FUNCTION back() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER AS $$ BEGIN \
     INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) \
     SELECT org_id, workspace_id, owner_principal, owner_principal FROM pipelines WHERE id = NEW.pipeline_id \
     ON CONFLICT DO NOTHING; RETURN NEW; END $$",
    "CREATE TRIGGER back AFTER UPDATE OF run_as ON updates FOR EACH ROW EXECUTE FUNCTION back()",
];

#[tokio::test]
async fn an_owner_who_is_back_while_the_answer_is_written_down_still_lost_the_run() -> Fallible {
    for call in ["start", "find", "read"] {
        let it = Running::new().await?;
        let mut admin = it.case.db.connect_admin().await?;
        for statement in BACK_AT_THE_ANSWER {
            sqlx::query(statement).execute(&mut admin).await?;
        }
        it.work.shop().silent = call == "read";
        let job_run = if call == "read" {
            it.started().await?
        } else {
            let job_run = it.queued().await?;
            assert_eq!(it.step(job_run).await?, Progress::Running, "resolved");
            job_run
        };
        if call == "find" {
            it.work.shop().lost = true;
            assert_eq!(it.step(job_run).await?, UNCONFIRMED, "no answer");
            it.work.shop().lost = false;
        }
        assert_eq!(
            during(&it, call, job_run, REMOVED).await?,
            Progress::Running
        );
        let members = "SELECT m.principal_id::text FROM workspace_members m \
                       JOIN pipelines p ON p.owner_principal = m.principal_id";
        assert_eq!(it.texts(members).await?.len(), 1, "back: {call}");
        assert_eq!(it.last("lost").await?, "true", "{call}");
        assert_eq!(it.work.shop().stops, ["run-1"], "{call}");
    }
    Ok(())
}

#[tokio::test]
async fn a_start_that_the_engine_runs_as_another_is_stopped_at_once() -> Fallible {
    let it = Running::new().await?;
    let job_run = it.queued().await?;
    assert_eq!(it.step(job_run).await?, Progress::Running, "resolved");
    it.work.shop().lost = true;
    assert_eq!(it.step(job_run).await?, UNCONFIRMED, "no answer");
    {
        let mut shop = it.work.shop();
        shop.lost = false;
        for run in shop.runs.values_mut() {
            run.run_as = Some(Uuid::new_v4().to_string());
        }
    }
    assert_eq!(it.step(job_run).await?, Progress::Running);
    assert_eq!(it.last("lost").await?, "true");
    assert_eq!(it.work.shop().stops, ["run-1"]);
    Ok(())
}

#[tokio::test]
async fn a_loss_is_stored_when_the_engine_cannot_be_read() -> Fallible {
    for left in [DEACTIVATED, REMOVED] {
        let it = Running::new().await?;
        let job_run = it.started().await?;
        it.work.shop().unreachable = true;
        let waits = Progress::Waiting("compute_unreachable");
        assert_eq!(during(&it, "read", job_run, left).await?, waits, "{left}");
        assert_eq!(it.last("lost").await?, "true", "{left}");
        assert_eq!(it.work.shop().stops, ["run-1"], "{left}");
    }
    Ok(())
}

#[tokio::test]
async fn a_loss_is_stored_however_long_the_platform_takes_to_find_it() -> Fallible {
    let mut it = Running::new().await?;
    it.pipelines = it.pipelines.with_engine_answers_within(SOON);
    let job_run = it.started().await?;
    it.work.shop().thinks = SOON * 3;
    it.work.shop().no_right = Some(ErrorCode::Conflict);
    assert_eq!(it.step(job_run).await?, Progress::Running);
    assert_eq!(it.last("lost").await?, "true");
    Ok(())
}

#[tokio::test]
async fn a_start_on_a_stopped_compute_is_settled_while_the_engine_keeps_its_runs_back() -> Fallible
{
    let mut it = Running::new().await?;
    it.pipelines = it.pipelines.with_engine_answers_within(SOON);
    let job_run = it.queued().await?;
    assert_eq!(it.step(job_run).await?, Progress::Running, "resolved");
    it.work.shop().late = true;
    assert_eq!(it.step(job_run).await?, UNCONFIRMED, "no answer");
    cancel(&it, job_run).await?;
    it.work.shop().hangs = Some("find");
    let waits = Progress::Waiting("compute_unreachable");
    assert_eq!(it.step(job_run).await?, waits, "it may still begin");
    it.work.shop().stopped = true;
    assert_eq!(it.step(job_run).await?, CANCELLED);
    assert_eq!(it.last("settled").await?, "true");
    Ok(())
}

#[tokio::test]
async fn a_run_stopped_for_its_compute_says_so_when_it_cannot_be_read_any_more() -> Fallible {
    for refused in [true, false] {
        let it = Running::new().await?;
        let job_run = it.started().await?;
        it.work.shop().no_right = Some(ErrorCode::Conflict);
        assert_eq!(it.step(job_run).await?, Progress::Running);
        if refused {
            it.work.shop().unread = Some("SOME_CLASS");
        } else {
            it.work.shop().runs.clear();
        }
        let ended = it.step(job_run).await?;
        assert_eq!(ended, failed(OWNER_MAY_NOT_USE_COMPUTE), "{refused}");
        // It may still write, so the next run waits for its compute.
        assert_eq!(it.last("settled").await?, "false", "{refused}");
    }
    Ok(())
}

#[tokio::test]
async fn an_earlier_owners_run_keeps_the_pipeline_until_its_compute_is_stopped() -> Fallible {
    // With `earlier`, whoever the run works for may act no more either.
    for earlier in [false, true] {
        let it = Running::new().await?;
        it.owned().await?;
        let job_run = it.started().await?;
        it.work.shop().runs.clear();
        assert_eq!(it.step(job_run).await?, failed(RUN_LOST));
        let ana = someone(&it, "person", "active", true).await?;
        let ben = person(someone(&it, "person", "active", true).await?);
        if earlier {
            it.sql(DEACTIVATED).await?;
        }
        moved(&it, ana).await?;
        it.sql(DEACTIVATED).await?;
        let manager = it.other(ALL)?;
        if !earlier {
            let refused = give(&it, &manager, &ben).await?;
            assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
            assert_eq!(refused.class(), RUN_ACTIVE, "{}", refused.body);
            it.work.shop().stopped = true;
        }
        let given = give(&it, &manager, &ben).await?;
        assert_eq!(given.status, StatusCode::OK, "{}", given.body);
    }
    Ok(())
}

#[tokio::test]
async fn a_pipeline_whose_earlier_run_may_still_write_is_not_given_away() -> Fallible {
    let it = Running::new().await?;
    let job_run = it.started().await?;
    it.work.shop().runs.clear();
    assert_eq!(it.step(job_run).await?, failed(RUN_LOST));
    assert_eq!(it.last("settled").await?, "false");
    let ana = person(someone(&it, "person", "active", true).await?);
    let manager = it.other(ALL)?;
    let refused = give(&it, &manager, &ana).await?;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    assert_eq!(refused.class(), RUN_ACTIVE, "{}", refused.body);

    // Nobody can run the pipeline of an owner who left to settle it, and the catalog takes nothing from them.
    it.sql(DEACTIVATED).await?;
    let given = give(&it, &manager, &ana).await?;
    assert_eq!(given.status, StatusCode::OK, "{}", given.body);
    Ok(())
}

/// Where a deploy waits while its pipeline's owner changes.
#[derive(Debug, Clone, Copy, PartialEq)]
enum At {
    /// Before its first step.
    Settle,
    /// While the engine plans it.
    Plan,
    /// After the plan was written down, before the engine gets it.
    Send,
    /// While a table is made.
    Bind,
}

#[tokio::test]
async fn a_deploy_goes_no_further_once_its_owner_changed_or_left() -> Fallible {
    for at in [At::Settle, At::Plan, At::Send, At::Bind] {
        for left in [None, Some(DEACTIVATED), Some(REMOVED)] {
            let gate = Arc::new(Gate {
                reached: Semaphore::new(0),
                go: Semaphore::new(0),
            });
            let mut fake = Fake::new();
            match at {
                At::Settle | At::Send => fake.live_gate = Some(gate.clone()),
                At::Plan => fake.gate = Some(gate.clone()),
                At::Bind => fake.made_gate = Some(gate.clone()),
            }
            let it = Running::over(Case::with(fake).await?)?;
            let ana = someone(&it, "person", "active", true).await?;
            let manager = it.case.fake.app(&it.case.db, it.case.place.person(), ALL)?;
            let (path, ask) = (it.case.at(":deploy"), json!({}));
            let (deployed, change) =
                tokio::join!(send(&manager, "POST", &path, Some(&ask)), async {
                    gate.reached.acquire().await?.forget();
                    if at == At::Send {
                        gate.go.add_permits(1);
                        gate.reached.acquire().await?.forget();
                    }
                    let done = match left {
                        Some(left) => it.sql(left).await,
                        None => moved(&it, ana).await,
                    };
                    gate.go.add_permits(100);
                    done
                });
            change?;
            let deployed = deployed?;
            let case = format!("{at:?} {left:?}: {}", deployed.body);
            assert_eq!(deployed.status, StatusCode::CONFLICT, "{case}");
            if left.is_some() {
                assert!(deployed.body.to_string().contains(LEFT), "{case}");
            } else {
                assert_eq!(deployed.class(), PLAN_STALE, "{case}");
            }
            let (state, asked) = match at {
                At::Settle => ("1 saved", 0),
                At::Plan | At::Send => ("1 failed", 0),
                At::Bind => ("1 pending", 1),
            };
            assert_eq!(it.case.states().await?, [state], "{case}");
            assert_eq!(it.case.fake.world().asks.len(), asked, "{case}");
            assert_eq!(it.case.fake.sweep(&it.case.db).await?.finished, 0, "{case}");
            assert_eq!(it.case.states().await?, [state], "{case}");
        }
    }
    Ok(())
}
