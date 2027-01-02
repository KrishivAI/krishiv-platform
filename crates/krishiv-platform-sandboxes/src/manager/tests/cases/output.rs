// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The output of a task: kept while it runs, and all of it once it has ended.

use super::*;

#[tokio::test]
async fn output_is_kept_while_the_task_runs_and_to_its_last_line() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let key = bench.start(&manager, bench.task()).await?;
    bench.world.state().printed = vec!["1", "2", "3"];
    bench.advance(10);
    pass(&manager).await?;
    assert_eq!(bench.world.state().log, ["1", "2", "3"]);
    bench.world.state().printed.push("4");
    bench.advance(10);
    pass(&manager).await?;
    {
        let state = bench.world.state();
        assert_eq!(state.log, ["1", "2", "3", "4"]);
        assert_eq!(state.log_asked, 1, "the manager knows how far it came");
    }

    // Another manager goes on where the log ends, and what the first one knew is old.
    let other = bench.manager();
    bench.world.state().printed.push("5");
    bench.advance(10);
    pass(&other).await?;
    {
        let mut state = bench.world.state();
        assert_eq!(state.log, ["1", "2", "3", "4", "5"]);
        state.printed_last = vec!["6", "7", "8"];
        state.status.state = UserState::Ended;
        state.status.end = Some(End::Exited(1));
    }
    bench.advance(10);
    pass(&manager).await?;
    let view = manager.get(key).await?;
    assert_eq!(view.state, SandboxState::Destroyed);
    assert_eq!(view.end, Some(End::Exited(1)));
    assert_eq!(
        bench.world.state().log,
        ["1", "2", "3", "4", "5", "6", "7", "8"]
    );
    Ok(())
}

#[tokio::test]
async fn a_task_that_was_stopped_keeps_what_it_printed() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let key = bench.start(&manager, bench.task()).await?;
    bench.world.said();
    {
        let mut state = bench.world.state();
        state.printed = vec!["1"];
        state.printed_last = vec!["2"];
        state.status.end = Some(End::Signalled(15));
    }
    manager.stop(key, StopReason::Owner).await?;
    pass(&manager).await?;
    assert_eq!(manager.get(key).await?.state, SandboxState::Destroyed);
    assert_eq!(bench.world.state().log, ["1", "2"]);
    let stops = bench.world.said();
    assert_eq!(stops.iter().filter(|said| *said == "stop").count(), 1);
    Ok(())
}

#[tokio::test]
async fn a_full_log_or_output_that_cannot_be_read_does_not_keep_a_sandbox() -> TestResult {
    for fails in [false, true] {
        let bench = Bench::new().await?;
        let manager = bench.manager();
        let key = bench.start(&manager, bench.task()).await?;
        {
            let mut state = bench.world.state();
            state.printed = vec!["1", "2", "3", "4"];
            state.log_full = 2;
            state.output_fails = fails;
        }
        bench.advance(10);
        pass(&manager).await?;
        assert_eq!(manager.get(key).await?.state, SandboxState::Running);
        manager.stop(key, StopReason::Owner).await?;
        pass(&manager).await?;
        assert_eq!(manager.get(key).await?.state, SandboxState::Destroyed);
        assert_eq!(bench.world.state().log.len(), if fails { 0 } else { 2 });
    }
    Ok(())
}

/// Longer than the rest is waited for when there is nothing new.
#[tokio::test]
async fn the_rest_is_kept_although_the_backend_fails_for_some_seconds() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let key = bench.start(&manager, bench.task()).await?;
    {
        let mut state = bench.world.state();
        state.printed = vec!["1"];
        state.printed_last = vec!["2"];
        state.output_fails = true;
    }
    manager.stop(key, StopReason::Owner).await?;
    let (passed, ()) = tokio::join!(pass(&manager), async {
        tokio::time::sleep(Duration::from_secs(4)).await;
        bench.world.state().output_fails = false;
    });
    passed?;
    assert_eq!(manager.get(key).await?.state, SandboxState::Destroyed);
    assert_eq!(bench.world.state().log, ["1", "2"]);
    Ok(())
}

#[tokio::test]
async fn the_output_of_a_session_goes_nowhere() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let key = bench.start(&manager, bench.session()).await?;
    bench.world.state().printed = vec!["1"];
    bench.advance(10);
    pass(&manager).await?;
    manager.stop(key, StopReason::Owner).await?;
    pass(&manager).await?;
    assert_eq!(manager.get(key).await?.state, SandboxState::Destroyed);
    let state = bench.world.state();
    assert!(state.log.is_empty());
    assert_eq!(state.log_asked, 0);
    Ok(())
}

/// The end of a task is written down although nothing answers for its output.
#[tokio::test]
async fn output_that_hangs_holds_up_no_end() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let key = bench.start(&manager, bench.task()).await?;
    {
        let mut state = bench.world.state();
        state.printed = vec!["1"];
        state.output_hangs = true;
        state.status.state = UserState::Ended;
        state.status.end = Some(End::Exited(0));
    }
    bench.advance(10);
    let ended = async {
        // Less than a look gives the output of a running task.
        for _ in 0..300 {
            if manager.get(key).await?.end.is_some() {
                return Ok::<_, Box<dyn Error>>(true);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Ok(false)
    };
    let seen = async {
        let seen = ended.await;
        bench.world.state().output_hangs = false;
        seen
    };
    let (looked, seen) = tokio::join!(pass(&manager), seen);
    looked?;
    assert!(seen?, "the end waited for the output");
    assert_eq!(manager.get(key).await?.state, SandboxState::Destroyed);
    assert_eq!(bench.world.state().log, ["1"]);
    Ok(())
}

/// Code that its agent does not stop is halted, and its output kept. Code that nobody could stop may print on and on:
/// its sandbox goes at once.
#[tokio::test]
async fn code_that_its_agent_does_not_stop_is_halted_or_destroyed_at_once() -> TestResult {
    for fails in [false, true] {
        let bench = Bench::new().await?;
        let manager = bench.manager();
        let key = bench.start(&manager, bench.task()).await?;
        {
            let mut state = bench.world.state();
            state.printed = vec!["1"];
            state.printed_last = vec!["2"];
            state.agent_down = true;
            state.halt_fails = u32::from(fails);
        }
        manager.stop(key, StopReason::Owner).await?;
        pass(&manager).await?;
        assert_eq!(manager.get(key).await?.state, SandboxState::Destroyed);
        let state = bench.world.state();
        assert!(state.objects.is_empty());
        if fails {
            assert!(state.log.is_empty() && state.log_asked == 0);
        } else {
            assert_eq!(state.log, ["1", "2"]);
        }
    }
    Ok(())
}

/// The task has ended, and its agent is lost with the output still open: it is not destroyed before it was halted, for
/// as long as that may still work.
#[tokio::test]
async fn an_ended_task_whose_agent_is_lost_keeps_its_last_line() -> TestResult {
    for always in [false, true] {
        let bench = Bench::new().await?;
        let manager = bench.manager();
        let key = bench.start(&manager, bench.task()).await?;
        bench.advance(10);
        {
            let ended = bench.now();
            let mut state = bench.world.state();
            state.printed = vec!["1"];
            state.printed_last = vec!["2"];
            state.agent_down = true;
            // As often as one look tries.
            state.halt_fails = if always { u32::MAX } else { 3 };
            let object = state.objects.get_mut(&key.id).ok_or("not made")?;
            object.observed.state = ObservedState::Ended;
            object.observed.end = Some(End::Exited(0));
            object.observed.finished_at = Some(ended);
        }
        pass(&manager).await?;
        assert_ne!(manager.get(key).await?.state, SandboxState::Destroyed);
        assert!(bench.world.state().log.is_empty());

        bench.advance(10);
        pass(&manager).await?;
        let state = manager.get(key).await?.state;
        assert_eq!(state == SandboxState::Destroyed, !always);

        bench.advance(11);
        pass(&manager).await?;
        assert_eq!(manager.get(key).await?.state, SandboxState::Destroyed);
        let kept: &[&str] = if always { &["1"] } else { &["1", "2"] };
        assert_eq!(bench.world.state().log, kept);
    }
    Ok(())
}

/// The time for another look is used up, as by results that were asked for again: a halt that fails once still costs no
/// line.
#[tokio::test]
async fn a_halt_that_fails_once_is_tried_again_after_the_time_for_results() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let key = bench.start(&manager, bench.task()).await?;
    let ended = bench.now();
    bench.advance(30);
    {
        let mut state = bench.world.state();
        state.printed = vec!["1"];
        state.printed_last = vec!["2"];
        state.agent_down = true;
        state.halt_fails = 1;
        let object = state.objects.get_mut(&key.id).ok_or("not made")?;
        object.observed.state = ObservedState::Ended;
        object.observed.end = Some(End::Exited(0));
        object.observed.finished_at = Some(ended);
    }
    pass(&manager).await?;
    assert_eq!(manager.get(key).await?.state, SandboxState::Destroyed);
    assert_eq!(bench.world.state().log, ["1", "2"]);
    Ok(())
}

/// The agent gives the results and holds the output open: it stays for a result that failed, and not for ever.
#[tokio::test]
async fn a_result_that_was_not_kept_costs_no_output() -> TestResult {
    for always in [false, true] {
        let bench = Bench::new().await?;
        let manager = bench.manager();
        let mut request = bench.task();
        request.results = vec![super::files::result("a", "a")?];
        let key = bench.start(&manager, request).await?;
        bench.world.said();
        let ended = bench.now();
        {
            let mut state = bench.world.state();
            state.home.insert("a".to_owned(), b"a".to_vec());
            if always {
                state.keep_fails = Some("a");
            } else {
                state.lose_file = Some("a");
            }
            state.printed = vec!["1"];
            state.printed_last = vec!["2", "3"];
            state.status.state = UserState::Ended;
            state.status.end = Some(End::Exited(0));
            state.status.ended_at_ms = Some(ended.as_millisecond());
        }
        bench.advance(10);
        pass(&manager).await?;
        let view = manager.get(key).await?;
        assert_ne!(view.state, SandboxState::Destroyed);
        assert_eq!(view.end, Some(End::Exited(0)));
        assert!(!bench.world.said().iter().any(|said| said == "stop"));

        bench.advance(10);
        pass(&manager).await?;
        let view = manager.get(key).await?;
        assert_eq!(view.state, SandboxState::Destroyed);
        assert_eq!(view.results.len(), usize::from(!always));
        assert!(bench.world.said().iter().any(|said| said == "stop"));
        assert_eq!(bench.world.state().log, ["1", "2", "3"]);
    }
    Ok(())
}
