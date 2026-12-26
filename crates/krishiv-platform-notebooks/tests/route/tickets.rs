// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Who gets a ticket with which claims, and who edits a notebook.

use super::*;

/// The generation in an answer.
fn generation(answer: &Value) -> Option<i64> {
    answer.get("generation").and_then(Value::as_i64)
}

#[tokio::test]
async fn a_ticket_says_who_may_do_what_for_a_minute() -> TestResult {
    let w = world().await?;
    let (_, mine) = w.open(w.ann).await?;
    let kernel = w.kernel(w.ann, text(&mine, "id")?).await?;
    let body = json!({
        "file_id": w.file_id(),
        "right": "run",
        "kernel_id": KernelId::from_uuid(kernel).to_string(),
    });
    let (status, answer) = w
        .call(w.ann, "POST", "notebook-tickets", Some(body))
        .await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(text(&answer, "ticket")?, "ticket");
    let claims = w
        .fakes
        .with(|around| around.minted.pop())
        .ok_or("nothing was minted")?;
    assert_eq!(
        (claims.org, claims.workspace, claims.subject, claims.person),
        (w.org, w.ws, TicketSubject::File(w.file), w.ann)
    );
    assert_eq!((claims.kernel, claims.generation), (Some(kernel), None));
    assert_eq!(claims.expires_at - claims.issued_at, 60);
    assert!(!claims.token, "this caller has a cookie");
    Ok(())
}

#[tokio::test]
async fn a_ticket_needs_the_right_to_the_file() -> TestResult {
    let w = world().await?;
    w.fakes.with(|around| {
        around.readers.insert(w.ann);
        around.strangers.insert(w.bob);
    });
    for (person, right, expected) in [
        (w.ann, "read", StatusCode::OK),
        (w.ann, "run", StatusCode::OK),
        (w.ann, "edit", StatusCode::FORBIDDEN),
        (w.bob, "read", StatusCode::NOT_FOUND),
        (w.bob, "run", StatusCode::NOT_FOUND),
        (w.bob, "edit", StatusCode::NOT_FOUND),
    ] {
        let (status, answer) = w.ticket(person, right).await?;
        assert_eq!(status, expected, "{right}: {answer}");
    }
    let path = format!("notebook-presence/{}", w.file_id());
    let (status, _) = w.call(w.bob, "GET", &path, None).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
async fn fields_that_do_not_fit_the_right_are_refused() -> TestResult {
    let w = world().await?;
    let file = w.file_id();
    let kernel = KernelId::from_uuid(Uuid::new_v4()).to_string();
    for body in [
        json!({ "file_id": file, "right": "read", "take_over": true }),
        json!({ "file_id": file, "right": "edit", "kernel_id": kernel }),
        json!({ "file_id": file, "right": "run", "kernel_id": "nothing" }),
        json!({ "file_id": "nothing", "right": "read" }),
    ] {
        let (status, answer) = w
            .call(w.ann, "POST", "notebook-tickets", Some(body.clone()))
            .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {answer}");
    }
    Ok(())
}

#[tokio::test]
async fn one_person_edits_at_a_time() -> TestResult {
    let w = world().await?;
    let (status, first) = w.ticket(w.ann, "edit").await?;
    assert_eq!(status, StatusCode::OK, "{first}");
    let (status, busy) = w.ticket(w.bob, "edit").await?;
    assert_eq!(status, StatusCode::CONFLICT, "{busy}");
    let holder = busy.pointer("/error/details/holder/name");
    assert_eq!(holder.and_then(Value::as_str), Some("ann"), "{busy}");

    let path = format!("notebook-presence/{}", w.file_id());
    let (_, seen) = w.call(w.bob, "GET", &path, None).await?;
    let holder = seen.pointer("/holder/name").and_then(Value::as_str);
    assert_eq!(holder, Some("ann"), "{seen}");

    // Only the holder gives the row up.
    let (status, _) = w.call(w.bob, "DELETE", &path, None).await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(w.ticket(w.bob, "edit").await?.0, StatusCode::CONFLICT);
    let (status, _) = w.call(w.ann, "DELETE", &path, None).await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, second) = w.ticket(w.bob, "edit").await?;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert!(generation(&second) > generation(&first));
    Ok(())
}

#[tokio::test]
async fn taking_over_waits_for_the_last_save() -> TestResult {
    let w = world().await?;
    let (_, first) = w.ticket(w.ann, "edit").await?;
    let (status, wait) = w.take_over(w.bob).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{wait}");
    assert_eq!(text(&wait, "state")?, "handing_over");
    let holder = wait.pointer("/holder/name").and_then(Value::as_str);
    assert_eq!(holder, Some("ann"));
    let voided = w.fakes.with(|around| around.voided.len());

    w.clock.advance(SignedDuration::from_secs(11));
    let (status, second) = w.take_over(w.bob).await?;
    assert_eq!(status, StatusCode::OK, "{second}");
    let new = generation(&second).ok_or("no generation")?;
    assert!(Some(new) > generation(&first));
    let cut = w.fakes.with(|around| around.voided.split_off(voided));
    assert_eq!(cut, [(w.file, new)], "the older saves are void");
    assert_eq!(w.ticket(w.ann, "edit").await?.0, StatusCode::CONFLICT);
    Ok(())
}

#[tokio::test]
async fn a_lapsed_row_taken_again_by_the_same_person_is_a_new_generation() -> TestResult {
    let w = world().await?;
    let (_, first) = w.ticket(w.ann, "edit").await?;
    w.clock.advance(SignedDuration::from_secs(60));
    let (_, renewed) = w.ticket(w.ann, "edit").await?;
    assert_eq!(generation(&renewed), generation(&first));
    w.clock.advance(SignedDuration::from_secs(121));
    let path = format!("notebook-presence/{}", w.file_id());
    let (_, seen) = w.call(w.bob, "GET", &path, None).await?;
    assert!(seen.get("holder").is_none_or(Value::is_null), "{seen}");
    let (status, again) = w.ticket(w.ann, "edit").await?;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert!(generation(&again) > generation(&first));
    Ok(())
}

#[tokio::test]
async fn a_ticket_for_a_git_copy_reads_the_callers_own_merge() -> TestResult {
    let w = world().await?;
    let (merging, quiet) = (Uuid::new_v4(), Uuid::new_v4());
    w.fakes.with(|around| {
        around.copies.insert(merging, (w.ann, true));
        around.copies.insert(quiet, (w.ann, false));
    });
    let body = |copy: Uuid, right: &str| json!({ "git_copy_id": GitCopyId::from_uuid(copy).to_string(), "right": right });
    let (status, answer) = w
        .call(
            w.ann,
            "POST",
            "notebook-tickets",
            Some(body(merging, "read")),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let claims = w
        .fakes
        .with(|around| around.minted.pop())
        .ok_or("nothing was minted")?;
    assert_eq!(claims.subject, TicketSubject::GitCopy(merging));
    assert_eq!((claims.person, claims.org), (w.ann, w.org));
    assert_eq!((claims.kernel, claims.generation), (None, None));

    let both = json!({
        "file_id": w.file_id(),
        "git_copy_id": GitCopyId::from_uuid(merging).to_string(),
        "right": "read",
    });
    for (person, body, expected) in [
        (w.bob, body(merging, "read"), StatusCode::NOT_FOUND),
        (w.ann, body(Uuid::new_v4(), "read"), StatusCode::NOT_FOUND),
        (w.ann, body(quiet, "read"), StatusCode::CONFLICT),
        (w.ann, body(merging, "run"), StatusCode::BAD_REQUEST),
        (w.ann, body(merging, "edit"), StatusCode::BAD_REQUEST),
        (w.ann, both, StatusCode::BAD_REQUEST),
        (w.ann, json!({ "right": "read" }), StatusCode::BAD_REQUEST),
    ] {
        let shown = body.to_string();
        let (status, answer) = w
            .call(person, "POST", "notebook-tickets", Some(body))
            .await?;
        assert_eq!(status, expected, "{shown}: {answer}");
    }
    assert!(w.fakes.with(|around| around.minted.is_empty()));
    Ok(())
}
