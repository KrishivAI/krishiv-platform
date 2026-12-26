// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! What Git copies answer. A copy is its person's alone: here the admin's, in a merge with one conflict. This release
//! keeps no secrets, so the calls that sign in to the repository are refused for the admin too.

use krishiv_platform_types::{GitCopyId, GitOperationId, PlatformId as _};
use serde_json::{Value, json};

use crate::{Area, TestResult, World};

pub(crate) const AREA: Area = Area {
    answers: ANSWERS,
    empty: &[("list_git_copies", &[0, 1])],
    query: |_, _| None,
    body,
};

const ANSWERS: &[(&str, [u16; 4])] = &[
    ("abort_git_merge", [404, 404, 404, 403]),
    ("checkout_git_branch", [404, 404, 404, 409]),
    ("commit_git_copy", [404, 404, 404, 409]),
    ("create_git_copy", [404, 404, 404, 404]),
    ("delete_git_copy", [404, 404, 404, 204]),
    ("discard_git_changes", [404, 404, 404, 409]),
    ("get_git_conflict", [404, 404, 404, 200]),
    ("get_git_copy", [404, 404, 404, 200]),
    ("get_git_operation", [404, 404, 404, 200]),
    ("list_git_copies", [200, 200, 404, 200]),
    ("pull_git_copy", [404, 404, 404, 409]),
    ("push_git_copy", [404, 404, 404, 403]),
    ("read_git_status", [404, 404, 404, 403]),
    ("resolve_git_conflict", [404, 404, 404, 200]),
];

/// See [`Area::body`].
fn body(_: &World, operation: &str) -> Option<Value> {
    Some(match operation {
        "create_git_copy" => json!({
            "repo_url": "https://git.example.com/b.git",
            "branch": "main",
            "secret": "walked",
        }),
        "commit_git_copy" => json!({"message": "walked", "paths": ["a.py"]}),
        "checkout_git_branch" => json!({"branch": "walked"}),
        "discard_git_changes" => json!({"paths": ["a.py"]}),
        "resolve_git_conflict" => json!({"path": "a.py", "take": "edited"}),
        _ => return None,
    })
}

/// The admin's copy, an ended operation of it and its conflict.
pub(crate) async fn fill(w: &mut World) -> TestResult {
    let copy = w
        .plant(
            "INSERT INTO git_copies (org_id, workspace_id, id, person_id, repo_url, branch, folder, secret_id, \
             merge_operation_id, theirs, pre_pull_head, repository_key) VALUES ($1, $2, gen_random_uuid(), $3, \
             'https://git.example.com/a.git', 'main', 'a', gen_random_uuid(), gen_random_uuid(), repeat('a', 40), \
             repeat('b', 40), 'walked') RETURNING id",
        )
        .await?;
    let operation = w
        .plant(
            "INSERT INTO git_operations (org_id, workspace_id, id, copy_id, kind, state, ended_at) \
             SELECT $1, $2, gen_random_uuid(), id, 'pull', 'done', now() FROM git_copies \
             WHERE workspace_id = $2 AND person_id = $3 RETURNING id",
        )
        .await?;
    w.plant(
        "INSERT INTO git_conflicts (org_id, workspace_id, copy_id, n, path, mine_size, mine_hash) \
         SELECT $1, $2, id, 1, 'a.py', 1, sha256('a') FROM git_copies \
         WHERE workspace_id = $2 AND person_id = $3 RETURNING copy_id",
    )
    .await?;
    w.name("copy", GitCopyId::from_uuid(copy));
    w.name("operation", GitOperationId::from_uuid(operation));
    w.name("get_git_conflict.path", "a.py");
    Ok(())
}
