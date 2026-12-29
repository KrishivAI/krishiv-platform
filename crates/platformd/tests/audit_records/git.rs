// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Git copies.

use krishiv_platform_types::{GitCopyId, PlatformId as _};
use serde_json::json;
use uuid::Uuid;

use super::{Area, Run, TestResult, leaves_its_records, to, with};

pub(crate) const AREA: Area = Area {
    name: "git",
    operations: &OPERATIONS,
    without_allowed: &WITHOUT_ALLOWED,
    without_failed: &OPERATIONS,
    elsewhere: &[],
};

#[test]
fn each_operation_leaves_its_records() -> TestResult {
    leaves_its_records(&AREA, walk)
}

/// The served operations of the area that record and need a caller, by name. None has a failing call here: a
/// handler of this area records nothing for a call that fails.
const OPERATIONS: [&str; 9] = [
    "abort_git_merge",
    "checkout_git_branch",
    "commit_git_copy",
    "create_git_copy",
    "delete_git_copy",
    "discard_git_changes",
    "pull_git_copy",
    "push_git_copy",
    "resolve_git_conflict",
];

/// No allowed call here: this release keeps no secrets, so no call that signs in to a repository is accepted.
const WITHOUT_ALLOWED: [&str; 7] = [
    "abort_git_merge",
    "checkout_git_branch",
    "commit_git_copy",
    "create_git_copy",
    "discard_git_changes",
    "pull_git_copy",
    "push_git_copy",
];

/// A copy that waits in a merge with one conflict: settled by the content in the folder, then deleted.
async fn walk(run: &mut Run<'_>) -> TestResult {
    let copy = Uuid::now_v7();
    let mut admin = run.w.db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO git_copies (org_id, workspace_id, id, person_id, repo_url, branch, folder, secret_id, \
         merge_operation_id, theirs, pre_pull_head) VALUES ($1, $2, $3, $4, 'https://git.example.com/a.git', \
         'main', 'a', $5, $5, repeat('a', 40), repeat('b', 40))",
    )
    .bind(run.w.org)
    .bind(run.w.ws)
    .bind(copy)
    .bind(run.w.person)
    .bind(Uuid::now_v7())
    .execute(&mut admin)
    .await?;
    sqlx::query(
        "INSERT INTO git_conflicts (org_id, workspace_id, copy_id, n, path, mine_size, mine_hash) \
         VALUES ($1, $2, $3, 1, 'a.py', 1, sha256('a'))",
    )
    .bind(run.w.org)
    .bind(run.w.ws)
    .bind(copy)
    .execute(&mut admin)
    .await?;
    let copy = GitCopyId::from_uuid(copy).to_string();
    let edited = json!({ "path": "a.py", "take": "edited" });
    run.made("resolve_git_conflict", with(&copy, edited))
        .await?;
    run.made("delete_git_copy", to(&copy)).await?;
    Ok(())
}
