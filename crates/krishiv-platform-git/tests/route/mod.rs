// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The tests, by subject: copies here, operations in `operations`, conflicts in `merges`.

use super::*;

mod merges;
mod operations;

#[tokio::test]
async fn a_clone_is_queued_and_the_copy_is_seen_by_its_person_only() -> TestResult {
    let w = world().await?;
    let body = json!({ "repo_url": REPO, "branch": "main", "secret": "token" });
    let (status, started) = w.ann("POST", "git-copies", Some(body)).await?;
    assert_eq!(status, 202, "{started}");
    let operation = started.pointer("/operation").ok_or("no operation")?;
    assert_eq!(text(operation, "kind")?, "clone");
    assert_eq!(text(operation, "state")?, "queued");
    assert!(operation.get("error").is_none(), "{operation}");

    let id = text(&started, "id")?;
    let path = format!("git-copies/{id}");
    let (status, copy) = w.ann("GET", &path, None).await?;
    assert_eq!(status, 200, "{copy}");
    assert_eq!(
        text(&copy, "folder")?,
        "reports",
        "the repository's own name"
    );
    assert_eq!(text(&copy, "repo_url")?, REPO);
    assert_eq!(
        copy.pointer("/secret/name").and_then(Value::as_str),
        Some("token")
    );
    assert_eq!(copy.get("merging"), Some(&json!(false)));

    let queued = w.fakes.with(|around| around.queued.clone());
    let [queued] = queued.as_slice() else {
        return Err(format!("{queued:?}").into());
    };
    assert_eq!(queued.work, Work::Clone);
    assert_eq!((queued.person, queued.secret), (w.ann, w.token));
    assert_eq!(w.records("git.clone").await?, [1, 0, 0]);

    let (_, list) = w.ann("GET", "git-copies", None).await?;
    let copies = |list: &Value| list.get("copies").and_then(Value::as_array).map(Vec::len);
    assert_eq!(copies(&list), Some(1));
    let (_, list) = w.call(w.bob, "GET", "git-copies", None).await?;
    assert_eq!(copies(&list), Some(0));
    Ok(())
}

#[tokio::test]
async fn every_route_of_a_copy_is_not_found_for_another_member() -> TestResult {
    let w = world().await?;
    let id = w.merging().await?;
    let operation = text(
        w.ann("GET", &format!("git-copies/{id}"), None)
            .await?
            .1
            .get("operation")
            .ok_or("no operation")?,
        "id",
    )?
    .to_owned();
    let commit = json!({ "message": "m", "paths": ["a.ipynb"] });
    let checkout = json!({ "branch": "b", "create": true });
    let calls = [
        ("GET", String::new(), None),
        ("DELETE", String::new(), None),
        ("GET", format!("/operations/{operation}"), None),
        ("GET", "/conflicts/a.ipynb".to_owned(), None),
        ("POST", ":status".to_owned(), None),
        ("POST", ":pull".to_owned(), None),
        ("POST", ":push".to_owned(), None),
        ("POST", ":abort-merge".to_owned(), None),
        ("POST", ":commit".to_owned(), Some(commit)),
        ("POST", ":checkout".to_owned(), Some(checkout)),
        (
            "POST",
            ":discard".to_owned(),
            Some(json!({ "paths": ["a.ipynb"] })),
        ),
        (
            "POST",
            ":resolve".to_owned(),
            Some(json!({ "path": "a.ipynb", "take": "mine" })),
        ),
    ];
    for (method, rest, body) in calls {
        let path = format!("git-copies/{id}{rest}");
        let (status, answer) = w.call(w.bob, method, &path, body).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {rest}: {answer}");
    }
    assert_eq!(w.count("SELECT count(*) FROM git_copies").await?, 1);
    assert_eq!(w.fakes.with(|around| around.queued.len()), 1, "the clone");
    Ok(())
}

#[tokio::test]
async fn a_clone_is_refused_with_the_reason() -> TestResult {
    let w = world().await?;
    w.fakes.with(|around| around.full.insert("full".to_owned()));
    let long = "f".repeat(101);
    let cases = [
        (
            "http://git.example.com/a.git",
            "token",
            "x",
            400,
            "KRISHIV_GIT_URL_NOT_HTTPS",
        ),
        (
            "https://me:pw@git.example.com/a.git",
            "token",
            "x",
            400,
            "KRISHIV_GIT_URL_HAS_CREDENTIALS",
        ),
        (REPO, "elsewhere", "x", 400, "KRISHIV_GIT_CREDENTIAL_HOST"),
        (REPO, "password", "x", 400, "KRISHIV_GIT_CREDENTIAL_KIND"),
        (
            REPO,
            "token",
            long.as_str(),
            400,
            "KRISHIV_GIT_FOLDER_NAME_TOO_LONG",
        ),
        (REPO, "token", "full", 409, "KRISHIV_GIT_FOLDER_EXISTS"),
        (REPO, "nobody's", "x", 404, ""),
    ];
    for (url, secret, folder, status, class) in cases {
        let body = json!({ "repo_url": url, "branch": "main", "secret": secret, "folder": folder });
        let answer = w.ann("POST", "git-copies", Some(body)).await?;
        assert_eq!(refusal(&answer), (status, class), "{url} {secret} {folder}");
        assert!(!answer.1.to_string().contains("me:pw"), "{}", answer.1);
    }
    assert_eq!(w.count("SELECT count(*) FROM git_copies").await?, 0);
    assert_eq!(
        w.records("git.clone").await?,
        [0, 0, 6],
        "one for each refusal but the secret that isn't there"
    );
    assert_eq!(
        w.count(
            "SELECT count(*) FROM audit_records WHERE outcome = 'failed' \
             AND reason_class = 'KRISHIV_GIT_URL_NOT_HTTPS'"
        )
        .await?,
        1
    );
    assert_eq!(
        w.count("SELECT count(*) FROM audit_records r WHERE to_jsonb(r)::text LIKE '%me:pw%'")
            .await?,
        0
    );
    Ok(())
}

#[tokio::test]
async fn a_person_has_at_most_twenty_copies_one_per_folder() -> TestResult {
    let w = world().await?;
    for n in 0..20 {
        let (status, answer) = w.clone_into(&format!("copy{n}")).await?;
        assert_eq!(status, 202, "{answer}");
    }
    let answer = w.clone_into("one-more").await?;
    assert_eq!(refusal(&answer), (409, "KRISHIV_GIT_COPY_LIMIT"));

    let body = json!({ "repo_url": REPO, "branch": "main", "secret": "token", "folder": "copy1" });
    let (status, answer) = w
        .call(w.bob, "POST", "git-copies", Some(body.clone()))
        .await?;
    assert_eq!(
        status,
        StatusCode::ACCEPTED,
        "another person has folders of their own: {answer}"
    );
    let (status, answer) = w.call(w.bob, "POST", "git-copies", Some(body)).await?;
    assert_eq!(
        refusal(&(status.as_u16(), answer)),
        (409, "KRISHIV_GIT_FOLDER_EXISTS")
    );
    Ok(())
}

#[tokio::test]
async fn a_copy_is_deleted_with_its_rows_once_nothing_runs() -> TestResult {
    let w = world().await?;
    let id = w.merging().await?;
    let path = format!("git-copies/{id}");
    let (status, answer) = w.ann("POST", &format!("{path}:status"), None).await?;
    assert_eq!(status, 202, "{answer}");
    let answer = w.ann("DELETE", &path, None).await?;
    assert_eq!(refusal(&answer), (409, "KRISHIV_GIT_OPERATION_RUNNING"));

    w.end_operations().await?;
    assert_eq!(w.ann("DELETE", &path, None).await?, (204, Value::Null));
    for left in [
        "SELECT count(*) FROM git_copies",
        "SELECT count(*) FROM git_operations",
        "SELECT count(*) FROM git_conflicts",
    ] {
        assert_eq!(w.count(left).await?, 0, "{left}");
    }
    let copy = id.parse::<GitCopyId>()?.as_uuid();
    assert_eq!(w.fakes.with(|around| around.forgotten.clone()), [copy]);
    assert_eq!(w.ann("GET", &path, None).await?.0, 404);
    Ok(())
}
