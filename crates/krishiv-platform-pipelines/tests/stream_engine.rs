// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The fake engine of continuous runs does what the tests that use it rely on: it loses answers, takes starts in
//! late, refuses, checks tokens, and notices two writers.

#[path = "common/stream_engine.rs"]
#[expect(
    dead_code,
    reason = "the supervisor's tests use what these tests do not"
)]
mod stream_engine;

use std::error::Error;

use stream_engine::{Answer, FENCED, Generation, Reply, Run, StartAsk, Status, StreamEngine};
use uuid::Uuid;

type Fallible = Result<(), Box<dyn Error>>;

const PIPELINE: Uuid = Uuid::from_u128(1);

const FIRST: Generation = Generation {
    compute: Uuid::from_u128(7),
    number: 1,
};

const SECOND: Generation = Generation {
    compute: Uuid::from_u128(7),
    number: 2,
};

/// The ask with this token, whose request id is the token too.
fn ask(token: u64, generation: Generation) -> StartAsk {
    StartAsk {
        scope: PIPELINE,
        request_id: Uuid::from_u128(u128::from(token)),
        token: Some(token),
        generation,
        flows: vec!["orders".to_owned()],
        sinks: vec!["orders_clean".to_owned()],
        allow_state_upgrade: false,
    }
}

fn started(answer: Answer) -> Result<Run, String> {
    match answer {
        Answer::Started(run) => Ok(run),
        other => Err(format!("not started: {other:?}")),
    }
}

fn refused(class: &str, before_log: bool) -> Answer {
    Answer::Refused {
        before_log,
        class: class.to_owned(),
    }
}

fn fenced(subclass: &str) -> Answer {
    refused(&format!("{FENCED}.{subclass}"), true)
}

#[test]
fn a_lost_answer_leaves_a_run_that_is_found_by_its_token() -> Fallible {
    let engine = StreamEngine::default();
    engine.will([Reply::LosesAnswer]);
    assert_eq!(engine.start(ask(1, FIRST)), Answer::Silence);
    let runs = engine.runs(FIRST).ok_or("not reached")?;
    let run = runs.first().ok_or("no run")?;
    assert_eq!((run.token, &run.status), (Some(1), &Status::AtWork));
    assert!(run.enforced());
    engine.check()?;
    Ok(())
}

#[test]
fn a_late_start_with_an_older_token_is_refused() -> Fallible {
    let engine = StreamEngine::default();
    engine.will([Reply::Delays]);
    assert_eq!(engine.start(ask(1, FIRST)), Answer::Silence);
    assert_eq!(engine.runs(FIRST), Some(Vec::new()));
    let second = started(engine.start(ask(2, FIRST)))?;
    assert_eq!(engine.land(Uuid::from_u128(1)), Some(fenced("LOWER_TOKEN")));
    assert!(engine.commit(&second.id));
    assert_eq!(engine.tokens_sent(PIPELINE), [1, 2]);
    engine.check()?;
    Ok(())
}

#[test]
fn a_newer_token_fences_the_older_run_where_it_is_enforced() -> Fallible {
    let engine = StreamEngine::default();
    let old = started(engine.start(ask(1, FIRST)))?;
    engine.cut_off(FIRST);
    let new = started(engine.start(ask(2, SECOND)))?;
    engine.check()?;
    assert!(!engine.commit(&old.id));
    assert!(engine.commit(&new.id));
    engine.reconnect(FIRST);
    let runs = engine.runs(FIRST).ok_or("not reached")?;
    let status = runs.first().map(|run| run.status.clone());
    assert_eq!(
        status,
        Some(Status::Failed(format!("{FENCED}.LOWER_TOKEN")))
    );
    Ok(())
}

#[test]
fn a_second_start_is_two_writers_where_the_token_is_not_enforced() -> Fallible {
    let engine = StreamEngine::default();
    engine.does_not_enforce("orders_clean");
    let old = started(engine.start(ask(1, FIRST)))?;
    assert!(!old.enforced());
    engine.cut_off(FIRST);
    started(engine.start(ask(2, SECOND)))?;
    let wrong = engine.check().err().ok_or("two writers were not noticed")?;
    assert!(wrong.contains("run-1, run-2"), "{wrong}");
    // What was is not forgotten when the old compute stops.
    engine.stop_generation(FIRST);
    assert!(engine.check().is_err());
    Ok(())
}

#[test]
fn a_stopped_generation_runs_nothing_and_takes_nothing_in() -> Fallible {
    let engine = StreamEngine::default();
    engine.does_not_enforce("orders_clean");
    engine.will([Reply::Answers, Reply::Delays]);
    let old = started(engine.start(ask(1, FIRST)))?;
    assert_eq!(engine.start(ask(2, FIRST)), Answer::Silence);
    engine.stop_generation(FIRST);
    assert!(engine.is_stopped(FIRST));
    assert_eq!(engine.runs(FIRST), None);
    assert!(!engine.commit(&old.id));
    started(engine.start(ask(3, SECOND)))?;
    assert_eq!(engine.land(Uuid::from_u128(2)), Some(Answer::Silence));
    engine.check()?;
    Ok(())
}

#[test]
fn a_refusal_says_whether_the_token_was_used() -> Fallible {
    let engine = StreamEngine::default();
    let old = started(engine.start(ask(1, FIRST)))?;
    engine.will([
        Reply::Refuses("COMPUTE_IS_STARTING"),
        Reply::FailsAfterLogEntry("INTERNAL"),
    ]);
    assert_eq!(
        engine.start(ask(2, FIRST)),
        refused("COMPUTE_IS_STARTING", true)
    );
    assert_eq!(
        engine.root(PIPELINE, "orders").and_then(|r| r.max_token),
        Some(1)
    );
    assert!(engine.commit(&old.id));
    assert_eq!(engine.start(ask(3, FIRST)), refused("INTERNAL", false));
    assert_eq!(
        engine.root(PIPELINE, "orders").and_then(|r| r.max_token),
        Some(3)
    );
    assert!(!engine.commit(&old.id));
    engine.check()?;
    Ok(())
}

#[test]
fn an_equal_token_replaces_the_earlier_run_and_is_a_fault_of_the_caller() -> Fallible {
    let engine = StreamEngine::default();
    let first = started(engine.start(ask(1, FIRST)))?;
    let second = started(engine.start(ask(1, FIRST)))?;
    assert!(!engine.commit(&first.id));
    assert!(engine.commit(&second.id));
    let wrong = engine.check().err().ok_or("the repeat was not noticed")?;
    assert!(wrong.contains("sent twice"), "{wrong}");
    Ok(())
}

#[test]
fn a_flow_that_the_newer_start_drops_keeps_its_writer() -> Fallible {
    let engine = StreamEngine::default();
    let mut two = ask(1, FIRST);
    two.flows.push("refunds".to_owned());
    let old = started(engine.start(two))?;
    started(engine.start(ask(2, FIRST)))?;
    assert!(engine.commit(&old.id), "nothing fenced the dropped flow");
    assert!(engine.check().is_err());
    assert!(engine.stop(&old.id));
    assert_eq!(engine.stops(), [old.id]);
    Ok(())
}

#[test]
fn sealed_roots_missing_tokens_and_state_upgrades_are_refused() -> Fallible {
    let engine = StreamEngine::default();
    engine.needs_state_upgrade();
    assert_eq!(
        engine.start(ask(1, FIRST)),
        refused("KRISHIV_STREAM_STATE_UPGRADE_REQUIRED", true)
    );
    let mut allowed = ask(2, FIRST);
    allowed.allow_state_upgrade = true;
    let run = started(engine.start(allowed))?;
    engine.ends(&run.id, Status::Completed);
    let mut bare = ask(3, FIRST);
    bare.token = None;
    assert_eq!(engine.start(bare), fenced("TOKEN_REQUIRED"));
    engine.seal(PIPELINE, "orders");
    assert_eq!(engine.start(ask(4, FIRST)), fenced("SEALED"));
    Ok(())
}

#[test]
fn a_version_without_sinks_is_not_enforced_and_a_forgotten_run_is_not_shown() -> Fallible {
    let engine = StreamEngine::default();
    let mut none = ask(1, FIRST);
    none.sinks.clear();
    let run = started(engine.start(none))?;
    assert!(!run.enforced());
    engine.forget(&run.id);
    assert_eq!(engine.runs(FIRST), Some(Vec::new()));
    assert!(!engine.stop(&run.id));
    Ok(())
}

#[test]
fn a_forgotten_run_still_writes_until_its_generation_stops() -> Fallible {
    let engine = StreamEngine::default();
    engine.does_not_enforce("orders_clean");
    let old = started(engine.start(ask(1, FIRST)))?;
    engine.forget(&old.id);
    assert!(engine.commit(&old.id));
    let new = started(engine.start(ask(2, SECOND)))?;
    assert_ne!(old.id, new.id);
    assert!(engine.check().is_err());
    engine.stop_generation(FIRST);
    assert!(!engine.commit(&old.id));
    Ok(())
}

#[test]
fn a_start_that_does_not_enforce_a_flow_fences_nobody_on_it() -> Fallible {
    let engine = StreamEngine::default();
    let old = started(engine.start(ask(1, FIRST)))?;
    engine.does_not_enforce("orders");
    started(engine.start(ask(2, SECOND)))?;
    assert!(engine.commit(&old.id));
    assert!(engine.check().is_err());
    Ok(())
}

#[test]
fn an_unreached_generation_refuses_nothing_and_records_nothing() -> Fallible {
    let engine = StreamEngine::default();
    engine.cut_off(FIRST);
    engine.stop_generation(SECOND);
    for (token, generation) in [(1, FIRST), (3, SECOND)] {
        engine.will([
            Reply::Refuses("COMPUTE_IS_STARTING"),
            Reply::FailsAfterLogEntry("INTERNAL"),
        ]);
        assert_eq!(engine.start(ask(token, generation)), Answer::Silence);
        assert_eq!(engine.start(ask(token + 1, generation)), Answer::Silence);
    }
    assert_eq!(engine.root(PIPELINE, "orders"), None);
    Ok(())
}

#[test]
fn a_sealed_root_takes_no_commit_from_the_run_at_work() -> Fallible {
    let engine = StreamEngine::default();
    let run = started(engine.start(ask(1, FIRST)))?;
    engine.seal(PIPELINE, "orders");
    assert!(!engine.commit(&run.id));
    let runs = engine.runs(FIRST).ok_or("not reached")?;
    let status = runs.first().map(|run| run.status.clone());
    assert_eq!(status, Some(Status::Failed(format!("{FENCED}.SEALED"))));
    Ok(())
}

#[test]
fn a_start_without_a_token_does_not_use_up_the_state_upgrade() -> Fallible {
    let engine = StreamEngine::default();
    engine.needs_state_upgrade();
    let mut bare = ask(1, FIRST);
    bare.token = None;
    started(engine.start(bare))?;
    assert_eq!(
        engine.start(ask(2, FIRST)),
        refused("KRISHIV_STREAM_STATE_UPGRADE_REQUIRED", true)
    );
    Ok(())
}

#[test]
fn a_flow_that_stops_enforcing_takes_an_older_or_missing_token() -> Fallible {
    let engine = StreamEngine::default();
    started(engine.start(ask(2, FIRST)))?;
    engine.does_not_enforce("orders");
    started(engine.start(ask(1, FIRST)))?;
    let mut bare = ask(3, FIRST);
    bare.token = None;
    started(engine.start(bare))?;
    Ok(())
}

#[test]
fn a_sealed_root_takes_no_commit_from_a_run_that_is_not_enforced() -> Fallible {
    let engine = StreamEngine::default();
    engine.does_not_enforce("orders_clean");
    let run = started(engine.start(ask(1, FIRST)))?;
    assert!(engine.commit(&run.id));
    engine.seal(PIPELINE, "orders");
    assert!(!engine.commit(&run.id));
    Ok(())
}

#[test]
fn a_delayed_start_answers_nothing_while_its_generation_is_cut_off() -> Fallible {
    let engine = StreamEngine::default();
    engine.will([Reply::Delays]);
    assert_eq!(engine.start(ask(1, FIRST)), Answer::Silence);
    engine.cut_off(FIRST);
    assert_eq!(engine.land(Uuid::from_u128(1)), Some(Answer::Silence));
    engine.reconnect(FIRST);
    let runs = engine.runs(FIRST).ok_or("not reached")?;
    assert_eq!(runs.first().and_then(|run| run.token), Some(1));
    Ok(())
}
