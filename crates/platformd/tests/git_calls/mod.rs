// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! The recorded calls of the Git routes, for `audit_records`.

use krishiv_platform_types::{GitCopyId, PlatformId as _};
use serde_json::json;
use uuid::Uuid;

use super::{Run, TestResult, World, to, with};

/// Settles a conflict and deletes a copy. The rest needs a secret to sign in with, so here it only fails.
pub(crate) async fn run(run: &mut Run<'_>) -> TestResult {
    let clean = copy(run.w, "clean").await?;
    let merging = copy(run.w, "merging").await?;
    for sql in [
        "UPDATE git_copies SET merge_operation_id = gen_random_uuid(), theirs = repeat('b', 40), \
         pre_pull_head = head WHERE id = $1",
        "INSERT INTO git_conflicts (org_id, workspace_id, copy_id, n, path, mine_size, mine_hash, theirs_size, \
         theirs_hash) SELECT org_id, workspace_id, id, 1, 'a.ipynb', 3, sha256('one'), 4, sha256('four') \
         FROM git_copies WHERE id = $1",
    ] {
        on_copy(run.w, &merging, sql).await?;
    }

    let clone =
        json!({"repo_url": "http://git.example.com/a.git", "branch": "main", "secret": "token"});
    run.fails("create_git_copy", with("", clone)).await?;
    let commit = json!({"message": " ", "paths": ["a.ipynb"]});
    run.fails("commit_git_copy", with(&clean, commit)).await?;
    run.fails("checkout_git_branch", with(&clean, json!({"branch": ""})))
        .await?;
    run.fails("discard_git_changes", with(&clean, json!({"paths": []})))
        .await?;
    run.fails("abort_git_merge", to(&clean)).await?;
    run.fails("pull_git_copy", to(&merging)).await?;

    let edited = json!({"path": "a.ipynb", "take": "edited"});
    run.fails("resolve_git_conflict", with(&clean, edited.clone()))
        .await?;
    run.made("resolve_git_conflict", with(&merging, edited))
        .await?;

    on_copy(
        run.w,
        &clean,
        "INSERT INTO git_operations (org_id, workspace_id, id, copy_id, kind) \
         SELECT org_id, workspace_id, gen_random_uuid(), id, 'status' FROM git_copies WHERE id = $1",
    )
    .await?;
    run.fails("push_git_copy", to(&clean)).await?;
    run.fails("delete_git_copy", to(&clean)).await?;
    run.made("delete_git_copy", to(&merging)).await?;
    Ok(())
}

/// A copy of the caller's in `folder`, as a finished clone leaves it: its id.
async fn copy(w: &World, folder: &str) -> Result<String, Box<dyn std::error::Error>> {
    let id = Uuid::now_v7();
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "INSERT INTO git_copies (org_id, workspace_id, id, person_id, repo_url, branch, folder, secret_id, head, \
         repository_key) VALUES ($1, $2, $3, $4, 'https://git.example.com/a.git', 'main', $5, gen_random_uuid(), \
         repeat('a', 40), 'r.pack')",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(id)
    .bind(w.person)
    .bind(folder)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(GitCopyId::from_uuid(id).to_string())
}

/// Runs `sql` with the copy's id as `$1`.
async fn on_copy(w: &World, copy: &str, sql: &'static str) -> TestResult {
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query(sql)
        .bind(copy.parse::<GitCopyId>()?.as_uuid())
        .execute(&mut *tx)
        .await?;
    Ok(tx.commit().await?)
}
