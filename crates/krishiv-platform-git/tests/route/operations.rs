// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Starting an operation: one at a time, with the secret still readable, and what ends one that never ran.

use super::*;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_git::housekeeping::AgedOperations;
use krishiv_platform_store::queue::housekeeping::{Step, Work as Housekeeping};

#[tokio::test]
async fn one_operation_runs_at_a_time() -> TestResult {
    let w = world().await?;
    let copy = format!("git-copies/{}", w.filled().await?);
    let (status, pull) = w.ann("POST", &format!("{copy}:pull"), None).await?;
    assert_eq!((status, text(&pull, "kind")?), (202, "pull"), "{pull}");
    for verb in ["status", "pull", "push"] {
        let answer = w.ann("POST", &format!("{copy}:{verb}"), None).await?;
        assert_eq!(
            refusal(&answer),
            (409, "KRISHIV_GIT_OPERATION_RUNNING"),
            "{verb}"
        );
    }
    w.end_operations().await?;
    let path = format!("{copy}/operations/{}", text(&pull, "id")?);
    let (_, ended) = w.ann("GET", &path, None).await?;
    assert_eq!(text(&ended, "state")?, "done");
    assert!(ended.get("ended_at").is_some(), "{ended}");
    assert_eq!(w.ann("POST", &format!("{copy}:push"), None).await?.0, 202);
    Ok(())
}

#[tokio::test]
async fn a_copy_whose_clone_did_not_finish_takes_no_operation() -> TestResult {
    let w = world().await?;
    let (_, started) = w.clone_into("reports").await?;
    let copy = format!("git-copies/{}", text(&started, "id")?);
    w.end_operations().await?;
    assert_eq!(w.ann("POST", &format!("{copy}:pull"), None).await?.0, 409);
    assert_eq!(w.ann("DELETE", &copy, None).await?.0, 204);
    Ok(())
}

#[tokio::test]
async fn a_commit_names_changed_files_and_its_message_is_kept_nowhere() -> TestResult {
    let w = world().await?;
    let commit = format!("git-copies/{}:commit", w.filled().await?);
    for (message, paths, status) in [
        (" ", vec!["a.ipynb"], 400),
        ("m", vec![], 400),
        ("m", vec!["../a.ipynb"], 400),
        ("m", vec!["b.ipynb"], 404),
    ] {
        let body = json!({ "message": message, "paths": paths });
        let answer = w.ann("POST", &commit, Some(body)).await?;
        assert_eq!(answer.0, status, "{message:?} {paths:?}: {}", answer.1);
    }
    let body = json!({ "message": "zebra crossing", "paths": ["a.ipynb"] });
    let (status, answer) = w.ann("POST", &commit, Some(body)).await?;
    assert_eq!(status, 202, "{answer}");

    let last = w.fakes.with(|around| around.queued.last().cloned());
    let last = last.ok_or("nothing queued")?;
    assert!(
        matches!(&last.work, Work::Commit { message, .. } if message == "zebra crossing"),
        "{last:?}"
    );
    assert!(!format!("{last:?}").contains("zebra"));
    for kept in [
        "SELECT count(*) FROM audit_records r WHERE to_jsonb(r)::text LIKE '%zebra%'",
        "SELECT count(*) FROM git_operations r WHERE to_jsonb(r)::text LIKE '%zebra%'",
        "SELECT count(*) FROM outbox r WHERE to_jsonb(r)::text LIKE '%zebra%'",
    ] {
        assert_eq!(w.count(kept).await?, 0, "{kept}");
    }
    assert_eq!(
        w.count("SELECT count(*) FROM audit_records WHERE action = 'git.commit'")
            .await?,
        1
    );
    Ok(())
}

#[tokio::test]
async fn an_operation_needs_the_secret_still() -> TestResult {
    let w = world().await?;
    let copy = format!("git-copies/{}", w.filled().await?);
    w.fakes.with(|around| around.taken_away.insert(w.token));
    let answer = w.ann("POST", &format!("{copy}:pull"), None).await?;
    assert_eq!(refusal(&answer), (403, "KRISHIV_GIT_SECRET_NOT_ALLOWED"));
    let (status, seen) = w.ann("GET", &copy, None).await?;
    assert_eq!(status, 200, "{seen}");
    assert!(
        seen.get("secret").is_none_or(Value::is_null),
        "a secret the person may not read has no name: {seen}"
    );
    Ok(())
}

#[tokio::test]
async fn an_operation_that_cannot_start_fails_and_frees_the_copy() -> TestResult {
    let w = world().await?;
    let pull = format!("git-copies/{}:pull", w.filled().await?);
    w.fakes.with(|around| around.runner_fails = true);
    let (status, answer) = w.ann("POST", &pull, None).await?;
    assert_eq!((status, text(&answer, "state")?), (202, "failed"));
    assert_eq!(
        answer.pointer("/error/code").and_then(Value::as_str),
        Some("KRISHIV_GIT_FAILED")
    );
    w.fakes.with(|around| around.runner_fails = false);
    assert_eq!(w.ann("POST", &pull, None).await?.0, 202);
    Ok(())
}

#[tokio::test]
async fn housekeeping_fails_lost_operations_and_deletes_old_ones() -> TestResult {
    let w = world().await?;
    let copy = format!("git-copies/{}", w.filled().await?);
    let (_, pull) = w.ann("POST", &format!("{copy}:pull"), None).await?;
    let work = AgedOperations::new(w.db.store.clone()).batch(1);
    // From the operation's stored time, so that a slow run does not move the limits.
    let started: Timestamp = text(&pull, "started_at")?.parse()?;
    let run = async |after: SignedDuration| -> TestResult {
        loop {
            let mut tx = w.db.store.cross_organization().await?;
            let step = work.run(&mut tx, started + after).await?;
            tx.commit().await?;
            if matches!(step, Step::Done) {
                return Ok(());
            }
        }
    };
    let path = format!("{copy}/operations/{}", text(&pull, "id")?);
    run(SignedDuration::from_mins(4)).await?;
    let (_, seen) = w.ann("GET", &path, None).await?;
    assert_eq!(text(&seen, "state")?, "queued");
    run(SignedDuration::from_mins(6)).await?;
    let (_, seen) = w.ann("GET", &path, None).await?;
    assert_eq!(text(&seen, "state")?, "failed");
    assert_eq!(
        seen.pointer("/error/code").and_then(Value::as_str),
        Some("KRISHIV_GIT_OPERATION_LOST")
    );

    let all = "SELECT count(*) FROM git_operations";
    run(SignedDuration::from_hours(24 * 29)).await?;
    assert_eq!(w.count(all).await?, 2);
    run(SignedDuration::from_hours(24 * 31)).await?;
    assert_eq!(w.count(all).await?, 0);
    assert_eq!(w.ann("GET", &copy, None).await?.0, 200, "the copy stays");
    Ok(())
}
