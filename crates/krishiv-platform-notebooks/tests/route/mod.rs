// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The tests, by subject: sessions and kernels here, tickets and presence in `tickets`.

use super::*;

mod tickets;

use krishiv_platform_notebooks::housekeeping::AgedNotebooks;
use krishiv_platform_store::queue::housekeeping::{Step, Work};

const HOUR: SignedDuration = SignedDuration::from_hours(1);

#[tokio::test]
async fn a_session_is_found_again_and_belongs_to_its_person() -> TestResult {
    let w = world().await?;
    let (status, first) = w.open(w.ann).await?;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(text(&first, "compute")?, "default");
    let id = text(&first, "id")?;
    let (_, again) = w.open(w.ann).await?;
    assert_eq!(text(&again, "id")?, id, "the same file, the same session");
    let (_, other) = w.open(w.bob).await?;
    assert_ne!(text(&other, "id")?, id, "each person has their own");

    let path = format!("notebook-sessions/{id}");
    let (status, seen) = w.call(w.ann, "GET", &path, None).await?;
    assert_eq!((status, text(&seen, "id")?), (StatusCode::OK, id));

    let switch = json!({ "compute": "big" });
    let (status, switched) = w.call(w.ann, "PATCH", &path, Some(switch)).await?;
    assert_eq!(status, StatusCode::OK, "{switched}");
    assert_eq!(text(&switched, "id")?, id);
    Ok(())
}

#[tokio::test]
async fn another_member_finds_nothing_of_my_session() -> TestResult {
    let w = world().await?;
    let (_, mine) = w.open(w.ann).await?;
    let session = text(&mine, "id")?;
    let kernel = KernelId::from_uuid(w.kernel(w.ann, session).await?);
    let path = format!("notebook-sessions/{session}");
    let stop = format!("{path}/kernels/{kernel}:stop");
    let run = json!({ "file_id": w.file_id(), "right": "run", "kernel_id": kernel.to_string() });
    for (method, path, body) in [
        ("GET", path.as_str(), None),
        ("PATCH", path.as_str(), Some(json!({ "compute": "big" }))),
        ("DELETE", path.as_str(), None),
        ("POST", stop.as_str(), None),
        ("POST", "notebook-tickets", Some(run)),
    ] {
        let (status, answer) = w.call(w.bob, method, path, body).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}: {answer}");
    }
    let (status, listed) = w.call(w.bob, "GET", "kernels", None).await?;
    assert_eq!((status, listed), (StatusCode::OK, json!({ "kernels": [] })));
    let live = "SELECT count(*) FROM notebook_kernels WHERE state = 'ready'";
    assert_eq!(w.count(live).await?, 1, "nothing was stopped");
    Ok(())
}

#[tokio::test]
async fn a_session_needs_the_file_and_a_compute_of_the_person() -> TestResult {
    let w = world().await?;
    w.fakes.with(|around| around.strangers.insert(w.bob));
    let (status, _) = w.open(w.bob).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let body = json!({ "file_id": w.file_id(), "compute": "none" });
    let (status, answer) = w
        .call(w.ann, "POST", "notebook-sessions", Some(body))
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert_eq!(w.count("SELECT count(*) FROM notebook_sessions").await?, 0);
    // The missing file leaves no record, the compute one that failed.
    let failed = "SELECT count(*) FROM audit_records WHERE action = 'notebook_session.create' \
                  AND outcome = 'failed' AND object_id IS NULL AND user_agent = 'notebook-tests'";
    assert_eq!(w.count(failed).await?, 1);
    assert_eq!(w.count("SELECT count(*) FROM audit_records").await?, 1);
    Ok(())
}

#[tokio::test]
async fn an_unused_session_is_over_after_two_hours_but_not_with_a_kernel() -> TestResult {
    let w = world().await?;
    let (_, mine) = w.open(w.ann).await?;
    let path = format!("notebook-sessions/{}", text(&mine, "id")?);
    w.clock.advance(HOUR * 2 + SignedDuration::from_secs(1));
    let (status, answer) = w.call(w.ann, "GET", &path, None).await?;
    assert_eq!(status, StatusCode::GONE, "{answer}");
    let class = answer.pointer("/error/class").and_then(Value::as_str);
    assert_eq!(class, Some("KRISHIV_NOTEBOOK_SESSION_RESTARTED"));
    let body = json!({ "compute": "big" });
    let (status, answer) = w.call(w.ann, "PATCH", &path, Some(body)).await?;
    assert_eq!(status, StatusCode::GONE, "{answer}");
    let failed = "SELECT count(*) FROM audit_records WHERE action = 'notebook_session.switch_compute' \
                  AND outcome = 'failed' AND reason_class = 'KRISHIV_NOTEBOOK_SESSION_RESTARTED'";
    assert_eq!(w.count(failed).await?, 1);
    let (status, next) = w.open(w.ann).await?;
    assert_eq!(status, StatusCode::OK, "{next}");
    let id = text(&next, "id")?;
    assert_ne!(id, text(&mine, "id")?);

    w.kernel(w.ann, id).await?;
    w.clock.advance(HOUR * 3);
    let path = format!("notebook-sessions/{id}");
    let (status, answer) = w.call(w.ann, "GET", &path, None).await?;
    assert_eq!(status, StatusCode::OK, "a live kernel keeps it: {answer}");
    Ok(())
}

#[tokio::test]
async fn the_twenty_first_session_takes_the_place_of_an_unused_one() -> TestResult {
    let w = world().await?;
    let mut files = Vec::new();
    w.fakes.with(|around| {
        for n in 0..21 {
            let file = Uuid::new_v4();
            around
                .paths
                .insert(file, format!("/Volumes/main/default/notes/{n}.ipynb"));
            files.push(file);
        }
    });
    let open = |file: Uuid| json!({ "file_id": FileId::from_uuid(file).to_string() });
    let (last, first) = files.split_last().ok_or("no files")?;
    let mut sessions = Vec::new();
    for file in first {
        let (status, answer) = w
            .call(w.ann, "POST", "notebook-sessions", Some(open(*file)))
            .await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
        sessions.push(text(&answer, "id")?.to_owned());
    }
    let (status, answer) = w
        .call(w.ann, "POST", "notebook-sessions", Some(open(*last)))
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "all are in use: {answer}");
    let class = answer.pointer("/error/class").and_then(Value::as_str);
    assert_eq!(class, Some("KRISHIV_NOTEBOOK_SESSION_LIMIT"));

    w.clock.advance(SignedDuration::from_mins(5));
    let (status, answer) = w
        .call(w.ann, "POST", "notebook-sessions", Some(open(*last)))
        .await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let live = "SELECT count(*) FROM notebook_sessions WHERE ended_at IS NULL";
    assert_eq!(w.count(live).await?, 20);
    Ok(())
}

#[tokio::test]
async fn a_stop_is_told_and_recorded_once() -> TestResult {
    let w = world().await?;
    let (_, mine) = w.open(w.ann).await?;
    let session = text(&mine, "id")?;
    let kernel = KernelId::from_uuid(w.kernel(w.ann, session).await?);
    let path = format!("notebook-sessions/{session}/kernels/{kernel}:stop");
    for _ in 0..2 {
        let (status, answer) = w.call(w.ann, "POST", &path, None).await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(text(&answer, "state")?, "stopped");
        assert_eq!(text(&answer, "reason")?, "user");
    }
    let events = "SELECT count(*) FROM outbox WHERE type = 'kernel.state' \
                  AND data->>'state' = 'stopped' AND data->>'reason' = 'user'";
    assert_eq!(w.count(events).await?, 1);
    let records = "SELECT count(*) FROM audit_records WHERE action = 'kernel.stop' \
                   AND outcome = 'allowed' AND user_agent = 'notebook-tests'";
    assert_eq!(w.count(records).await?, 1);
    Ok(())
}

#[tokio::test]
async fn who_manages_the_workspace_stops_a_kernel_without_seeing_its_file() -> TestResult {
    let w = world().await?;
    w.fakes.with(|around| around.strangers.insert(w.cat));
    let (_, mine) = w.open(w.ann).await?;
    let session = text(&mine, "id")?;
    let kernel = KernelId::from_uuid(w.kernel(w.ann, session).await?).to_string();
    let (status, listed) = w.call(w.cat, "GET", "kernels", None).await?;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let row = listed.pointer("/kernels/0").ok_or("no kernel")?;
    assert_eq!(text(row, "id")?, kernel);
    let person = PersonId::from_uuid(w.ann).to_string();
    assert_eq!(
        row.pointer("/person/id").and_then(Value::as_str),
        Some(person.as_str())
    );
    assert!(row.get("path").is_none_or(Value::is_null), "{row}");
    assert!(row.get("file_id").is_none_or(Value::is_null), "{row}");

    let path = format!("notebook-sessions/{session}/kernels/{kernel}:stop");
    let (status, stopped) = w.call(w.cat, "POST", &path, None).await?;
    assert_eq!(status, StatusCode::OK, "{stopped}");
    assert_eq!(text(&stopped, "reason")?, "admin");
    // Managing the workspace opens no session.
    let path = format!("notebook-sessions/{session}");
    let (status, _) = w.call(w.cat, "GET", &path, None).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
async fn ending_a_session_stops_its_kernel() -> TestResult {
    let w = world().await?;
    let (_, mine) = w.open(w.ann).await?;
    let session = text(&mine, "id")?;
    w.kernel(w.ann, session).await?;
    let path = format!("notebook-sessions/{session}");
    let (status, _) = w.call(w.ann, "DELETE", &path, None).await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let live = "SELECT count(*) FROM notebook_kernels WHERE state <> 'stopped'";
    assert_eq!(w.count(live).await?, 0);
    let (status, _) = w.call(w.ann, "GET", &path, None).await?;
    assert_eq!(status, StatusCode::GONE);
    Ok(())
}

#[tokio::test]
async fn housekeeping_ends_unused_sessions_and_deletes_old_rows() -> TestResult {
    let w = world().await?;
    let (_, mine) = w.open(w.ann).await?;
    let session = text(&mine, "id")?;
    let kernel = KernelId::from_uuid(w.kernel(w.ann, session).await?);
    let work = AgedNotebooks::new(w.db.store.clone());
    let run = async |after: SignedDuration| -> TestResult {
        w.clock.advance(after);
        loop {
            let mut tx = w.db.store.cross_organization().await?;
            let now = krishiv_platform_types::clock::Clock::now(&*w.clock);
            let step = work.run(&mut tx, now).await?;
            tx.commit().await?;
            if matches!(step, Step::Done) {
                return Ok(());
            }
        }
    };
    let ended = "SELECT count(*) FROM notebook_sessions WHERE ended_at IS NOT NULL";
    run(HOUR * 3).await?;
    assert_eq!(w.count(ended).await?, 0, "its kernel is live");

    let path = format!("notebook-sessions/{session}/kernels/{kernel}:stop");
    let (status, answer) = w.call(w.ann, "POST", &path, None).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    run(HOUR * 3).await?;
    assert_eq!(w.count(ended).await?, 1);
    run(HOUR * 25).await?;
    assert_eq!(w.count("SELECT count(*) FROM notebook_sessions").await?, 0);
    assert_eq!(w.count("SELECT count(*) FROM notebook_kernels").await?, 1);
    run(HOUR * 24 * 30).await?;
    assert_eq!(w.count("SELECT count(*) FROM notebook_kernels").await?, 0);
    Ok(())
}

#[tokio::test]
async fn housekeeping_goes_on_while_the_list_of_workspaces_was_full() -> TestResult {
    let w = world().await?;
    let mut others = Vec::new();
    for name in ["b", "c", "d"] {
        let ws = Uuid::new_v4();
        let label = format!("l{}", ws.simple());
        let mut tx = w.db.store.organization(w.org).await?;
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
            .bind(&label)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, $3, $3, $4, 'local')",
        )
        .bind(w.org)
        .bind(ws)
        .bind(name)
        .bind(&label)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut tx = w.db.store.workspace(w.org, ws).await?;
        sqlx::query(
            "INSERT INTO notebook_sessions \
             (org_id, workspace_id, id, person_id, file_id, compute_id, last_used_at, ended_at) \
             VALUES ($1, $2, $3, $4, $5, $5, '2026-01-01', '2026-01-01')",
        )
        .bind(w.org)
        .bind(ws)
        .bind(Uuid::new_v4())
        .bind(w.ann)
        .bind(w.file)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        others.push(ws);
    }
    let work = AgedNotebooks::new(w.db.store.clone()).workspaces(1);
    let mut steps = 1;
    loop {
        let mut tx = w.db.store.cross_organization().await?;
        let now = krishiv_platform_types::clock::Clock::now(&*w.clock);
        let step = work.run(&mut tx, now).await?;
        tx.commit().await?;
        if matches!(step, Step::Done) {
            break;
        }
        steps += 1;
    }
    assert_eq!(steps, 4, "one a workspace, and one that finds nothing");
    for ws in others {
        let mut tx = w.db.store.workspace(w.org, ws).await?;
        let left: i64 = sqlx::query_scalar("SELECT count(*) FROM notebook_sessions")
            .fetch_one(&mut *tx)
            .await?;
        assert_eq!(left, 0);
    }
    Ok(())
}
