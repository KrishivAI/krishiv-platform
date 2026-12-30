// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A pull that left conflicts: what is allowed while merging, and how each conflict is settled.

use super::*;

fn settle(path: &str, take: &str) -> Option<Value> {
    Some(json!({ "path": path, "take": take }))
}

#[tokio::test]
async fn merging_allows_only_what_ends_the_merge() -> TestResult {
    let w = world().await?;
    let copy = format!("git-copies/{}", w.merging().await?);
    let branch = json!({ "branch": "b", "create": true });
    let files = json!({ "paths": ["a.ipynb"] });
    let some = json!({ "message": "m", "paths": ["a.ipynb"] });
    for (verb, body) in [
        ("pull", None),
        ("checkout", Some(branch)),
        ("discard", Some(files)),
        ("commit", Some(some)),
    ] {
        let answer = w.ann("POST", &format!("{copy}:{verb}"), body).await?;
        assert_eq!(refusal(&answer), (409, "KRISHIV_GIT_MERGING"), "{verb}");
    }
    for verb in ["status", "push", "abort-merge"] {
        let (status, answer) = w.ann("POST", &format!("{copy}:{verb}"), None).await?;
        assert_eq!(status, 202, "{verb}: {answer}");
        w.end_operations().await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_copy_that_is_not_merging_has_nothing_to_settle() -> TestResult {
    let w = world().await?;
    let copy = format!("git-copies/{}", w.filled().await?);
    for (method, rest, body) in [
        ("POST", ":abort-merge", None),
        ("POST", ":resolve", settle("a.ipynb", "mine")),
        ("GET", "/conflicts/a.ipynb", None),
    ] {
        let answer = w.ann(method, &format!("{copy}{rest}"), body).await?;
        assert_eq!(refusal(&answer), (409, "KRISHIV_GIT_NOT_MERGING"), "{rest}");
    }
    Ok(())
}

#[tokio::test]
async fn a_conflict_shows_both_sides_and_may_be_settled_again() -> TestResult {
    let w = world().await?;
    let copy = format!("git-copies/{}", w.merging().await?);
    let (_, seen) = w.ann("GET", &copy, None).await?;
    assert_eq!(seen.get("merging"), Some(&json!(true)));
    let conflicts = seen.get("conflicts").and_then(Value::as_array);
    assert_eq!(conflicts.map(Vec::len), Some(2), "{seen}");

    let path = format!("{copy}/conflicts/dir%2Fb%20c.py");
    let (status, conflict) = w.ann("GET", &path, None).await?;
    assert_eq!(
        (status, text(&conflict, "path")?),
        (200, "dir/b c.py"),
        "{conflict}"
    );
    assert_eq!(text(&conflict, "state")?, "unsettled");
    assert_eq!(conflict.pointer("/mine/size"), Some(&json!(3)));
    assert_eq!(conflict.pointer("/theirs/absent"), Some(&json!(true)));
    assert!(conflict.pointer("/mine/relay_path").is_some(), "{conflict}");

    let resolve = format!("{copy}:resolve");
    let commit = format!("{copy}:commit");
    let whole = json!({ "message": "m" });
    for (path, take) in [
        ("dir/b c.py", "theirs"),
        ("dir/b c.py", "mine"),
        ("dir/b c.py", "edited"),
    ] {
        let (status, answer) = w.ann("POST", &resolve, settle(path, take)).await?;
        assert_eq!((status, text(&answer, "state")?), (200, take), "{answer}");
    }
    let answer = w.ann("POST", &commit, Some(whole.clone())).await?;
    assert_eq!(refusal(&answer), (409, "KRISHIV_GIT_CONFLICTS"));
    assert_eq!(
        w.ann("POST", &resolve, settle("c.py", "mine")).await?.0,
        404
    );
    assert_eq!(
        w.ann("POST", &resolve, settle("a.ipynb", "theirs"))
            .await?
            .0,
        200
    );
    assert_eq!(
        w.fakes.with(|around| around.taken.clone()),
        [
            "theirs true reports dir/b c.py",
            "mine false reports dir/b c.py",
            "theirs false reports a.ipynb"
        ],
        "an edited file is left as it is"
    );
    assert_eq!(
        w.count("SELECT count(*) FROM audit_records WHERE action = 'git.resolve'")
            .await?,
        4
    );
    let (status, answer) = w.ann("POST", &commit, Some(whole)).await?;
    assert_eq!(status, 202, "{answer}");
    let answer = w.ann("POST", &resolve, settle("a.ipynb", "mine")).await?;
    assert_eq!(refusal(&answer), (409, "KRISHIV_GIT_OPERATION_RUNNING"));
    Ok(())
}
