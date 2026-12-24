// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Tests of the statement store: states and repeats, SQLSTATE details, and the housekeeping pass that asks members about held rows.

use super::*;

#[test]
fn every_state_reads_back_and_only_pending_and_running_are_open() {
    for s in StatementState::ALL {
        assert_eq!(s.as_str().parse::<StatementState>(), Ok(s));
        assert_eq!(
            s.is_final(),
            !matches!(s, StatementState::Pending | StatementState::Running)
        );
    }
    assert!("done".parse::<StatementState>().is_err());
}

#[test]
fn a_repeat_may_submit_only_while_pending_inside_the_window() -> Result<(), jiff::Error> {
    let at = Timestamp::from_second(1_800_000_000)?;
    let s = Statement {
        org_id: Uuid::nil(),
        workspace_id: Uuid::nil(),
        id: Uuid::nil(),
        owner_principal: Uuid::nil(),
        origin: Origin::Console,
        compute_id: Uuid::nil(),
        member_id: None,
        session_id: Uuid::nil(),
        operation_id: Uuid::nil(),
        mode: SessionMode::Read,
        engine_handle: None,
        page_cursor: None,
        result_types: None,
        state: StatementState::Pending,
        error_class: None,
        error: None,
        cancel_detail: None,
        created_at: at,
        submitted_at: None,
        finished_at: None,
        expires_at: at,
    };
    let edge = at.checked_add(RESUBMIT_WINDOW)?;
    assert!(s.may_submit(at));
    assert!(s.may_submit(edge.checked_sub(SignedDuration::from_micros(1))?));
    assert!(!s.may_submit(edge), "the window is half open");
    let running = Statement {
        state: StatementState::Running,
        ..s
    };
    assert!(!running.may_submit(at));
    Ok(())
}

/// Answers after `delay` (or never), and counts its calls.
struct Slow {
    delay: Option<Duration>,
    calls: std::sync::atomic::AtomicUsize,
    answer: Reattached,
}

impl Reattach for Slow {
    fn reattach<'a>(&'a self, _statement: &'a HeldOperation) -> BoxFuture<'a, Reattached> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async move {
            match self.delay {
                Some(d) => tokio::time::sleep(d).await,
                None => std::future::pending::<()>().await,
            }
            self.answer.clone()
        })
    }

    fn follow<'a>(&'a self, _statement: &'a HeldOperation) -> BoxFuture<'a, Option<End>> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async move {
            match self.delay {
                Some(d) => tokio::time::sleep(d).await,
                None => std::future::pending::<()>().await,
            }
            match &self.answer {
                Reattached::Ended(end) => Some(end.clone()),
                Reattached::Running { .. } | Reattached::Unknown => None,
            }
        })
    }

    fn release(&self, _removed: Vec<HeldOperation>) {}
}

fn pending_rows(n: usize, one_call: bool) -> Vec<HeldOperation> {
    (0..n)
        .map(|_| HeldOperation {
            org_id: Uuid::nil(),
            workspace_id: Uuid::nil(),
            id: Uuid::nil(),
            one_call,
            compute_id: Uuid::nil(),
            member_id: Some(Uuid::nil()),
            session_id: Uuid::nil(),
            operation_id: Uuid::nil(),
            mode: krishiv_platform_engine_client::SessionMode::Read,
            engine_handle: None,
            address: Some("127.0.0.1:1".to_owned()),
            act_as_statement: false,
            created_at: Timestamp::UNIX_EPOCH,
            owner_principal: Uuid::nil(),
        })
        .collect()
}

fn housekeeping(slow: Slow) -> (Arc<Slow>, StatementHousekeeping) {
    let slow = Arc::new(slow);
    (slow.clone(), StatementHousekeeping::new(slow))
}

#[tokio::test(start_paused = true)]
async fn a_call_that_never_answers_is_unknown_at_its_bound() -> Result<(), StoreError> {
    let (_, work) = housekeeping(Slow {
        delay: None,
        calls: 0.into(),
        answer: Reattached::Ended(End::Succeeded),
    });
    let started = tokio::time::Instant::now();
    let answers = work.ask(pending_rows(1, false)).await?;
    assert_eq!(started.elapsed(), REATTACH_CALL);
    assert_eq!(answers.len(), 1);
    assert_eq!(answers[0].1, Reattached::Unknown);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_step_stops_calling_at_its_budget_and_leaves_the_rest_unanswered()
-> Result<(), StoreError> {
    let (slow, work) = housekeeping(Slow {
        delay: Some(Duration::from_millis(4_900)),
        calls: 0.into(),
        answer: Reattached::Ended(End::Succeeded),
    });
    let started = tokio::time::Instant::now();
    let answers = work.ask(pending_rows(10, false)).await?;
    // 0, 4.9 and 9.8 s leave a whole call's bound; 14.7 s does not.
    assert_eq!(answers.len(), 3);
    assert_eq!(slow.calls.load(std::sync::atomic::Ordering::SeqCst), 3);
    assert!(started.elapsed() <= REATTACH_BUDGET);
    assert!(
        answers
            .iter()
            .all(|(_, a)| *a == Reattached::Ended(End::Succeeded))
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn running_rows_are_asked_at_once_within_one_call() {
    let (slow, work) = housekeeping(Slow {
        delay: None,
        calls: 0.into(),
        answer: Reattached::Unknown,
    });
    let started = tokio::time::Instant::now();
    assert!(work.follow(pending_rows(50, false)).await.is_empty());
    assert_eq!(started.elapsed(), REATTACH_CALL);
    assert_eq!(slow.calls.load(std::sync::atomic::Ordering::SeqCst), 50);

    let (_, work) = housekeeping(Slow {
        delay: Some(Duration::from_secs(1)),
        calls: 0.into(),
        answer: Reattached::Ended(End::Succeeded),
    });
    let ends = work.follow(pending_rows(3, false)).await;
    assert_eq!(ends.len(), 3);
    let (_, work) = housekeeping(Slow {
        delay: Some(Duration::ZERO),
        calls: 0.into(),
        answer: Reattached::Ended(End::NotStarted),
    });
    assert!(work.follow(pending_rows(1, true)).await.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_row_with_no_member_is_never_asked() -> Result<(), StoreError> {
    let (slow, work) = housekeeping(Slow {
        delay: None,
        calls: 0.into(),
        answer: Reattached::Ended(End::Succeeded),
    });
    let mut rows = pending_rows(3, false);
    for r in &mut rows {
        r.member_id = None;
    }
    let answers = work.ask(rows).await?;
    assert_eq!(answers.len(), 3);
    assert!(answers.iter().all(|(_, a)| *a == Reattached::Unknown));
    assert_eq!(slow.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    Ok(())
}

#[test]
fn a_sqlstate_is_five_letters_or_digits_and_the_detail_has_no_message() {
    assert_eq!(
        Sqlstate::new("22012").map(|s| s.as_str().to_owned()),
        Some("22012".to_owned())
    );
    assert_eq!(Sqlstate::new("2201"), None);
    assert_eq!(Sqlstate::new("22 12"), None);
    let detail = ErrorDetail::Engine {
        sqlstate: Sqlstate::new("22012"),
        start: Some(7),
        stop: None,
    };
    assert_eq!(
        detail.to_value(),
        serde_json::json!({ "sqlstate": "22012", "start": 7 })
    );
}

#[tokio::test(start_paused = true)]
async fn not_started_is_unknown_for_a_console_row_only() -> Result<(), StoreError> {
    let (_, work) = housekeeping(Slow {
        delay: Some(Duration::ZERO),
        calls: 0.into(),
        answer: Reattached::Ended(End::NotStarted),
    });
    let console = work.ask(pending_rows(1, false)).await?;
    assert_eq!(console[0].1, Reattached::Unknown);
    let mcp = work.ask(pending_rows(1, true)).await?;
    assert_eq!(mcp[0].1, Reattached::Ended(End::NotStarted));
    Ok(())
}
