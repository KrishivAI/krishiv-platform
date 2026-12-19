// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The copies: their rows, what a read answers, the first clone and the delete. Every query names the person.

use std::collections::HashMap;

use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::{Caller, store_error, time_text};
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{ApiError, ErrorCode, GitCopyId, PlatformId};
use uuid::Uuid;

use crate::Git;
use crate::common::{micros, record, refused, sql};
use crate::conflicts::{ConflictRow, conflicts_of};
use crate::names;
use crate::operations::{OperationRow, insert_operation, latest, refuse_live};
use crate::seams::{QueuedOperation, SecretFacts, Work};
use crate::shapes::{CreateGitCopy, GitChange, GitCopy, GitCopyList, GitSecret, StartedGitCopy};

/// The most copies a person has in one workspace.
pub const COPIES: i64 = 20;

/// The columns of a [`CopyRow`].
macro_rules! copy_columns {
    () => {
        concat!(
            "id, repo_url, branch, folder, secret_id, head, ahead, behind, changes::text AS changes, changes_total, ",
            micros!("status_at"),
            " AS status_at, merge_operation_id, repository_key"
        )
    };
}

/// A copy's row.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct CopyRow {
    pub(crate) id: Uuid,
    pub(crate) repo_url: String,
    pub(crate) branch: String,
    pub(crate) folder: String,
    pub(crate) secret_id: Uuid,
    pub(crate) head: Option<String>,
    ahead: Option<i32>,
    behind: Option<i32>,
    changes: String,
    pub(crate) changes_total: i32,
    status_at: Option<i64>,
    /// The pull whose merge is open.
    pub(crate) merge_operation_id: Option<Uuid>,
    repository_key: Option<String>,
}

impl CopyRow {
    /// The changed files of the last status.
    pub(crate) fn changes(&self) -> Result<Vec<GitChange>, ApiError> {
        serde_json::from_str(&self.changes).map_err(|_| {
            ApiError::new(ErrorCode::Internal, "The copy can't be read.")
                .with_cause("a copy's changes are not in their form")
        })
    }

    /// Refuses a copy whose first clone never ended well: there is no repository to work on.
    pub(crate) fn refuse_unfilled(&self) -> Result<(), ApiError> {
        if self.repository_key.is_some() {
            return Ok(());
        }
        Err(ApiError::new(
            ErrorCode::Conflict,
            "The clone did not finish. Delete this copy and clone the repository again.",
        ))
    }

    fn answer(
        &self,
        secret: Option<&SecretFacts>,
        conflicts: &[ConflictRow],
        operation: Option<&OperationRow>,
    ) -> Result<GitCopy, ApiError> {
        Ok(GitCopy {
            id: GitCopyId::from_uuid(self.id).to_string(),
            repo_url: self.repo_url.clone(),
            branch: self.branch.clone(),
            folder: self.folder.clone(),
            secret: secret.map(|secret| GitSecret {
                id: secret.public_id.clone(),
                name: secret.name.clone(),
            }),
            head: self.head.clone(),
            ahead: self.ahead,
            behind: self.behind,
            merging: self.merge_operation_id.is_some(),
            changes: self.changes()?,
            changes_total: self.changes_total,
            conflicts: conflicts.iter().map(ConflictRow::answer).collect(),
            status_at: self.status_at.map(time_text).transpose()?,
            operation: operation.map(OperationRow::answer).transpose()?,
        })
    }
}

/// Whether `person`'s own copy is merging; `None` for another person's copy and for none.
///
/// # Errors
/// The database's error.
pub async fn merging(
    tx: &mut TenantTx,
    person: Uuid,
    copy: Uuid,
) -> Result<Option<bool>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT merge_operation_id IS NOT NULL FROM git_copies WHERE id = $1 AND person_id = $2",
    )
    .bind(copy)
    .bind(person)
    .fetch_optional(&mut **tx)
    .await
}

/// The caller's copy; somebody else's is not found.
pub(crate) async fn own(
    tx: &mut TenantTx,
    caller: &Caller,
    copy: Uuid,
) -> Result<CopyRow, ApiError> {
    sqlx::query_as(concat!(
        "SELECT ",
        copy_columns!(),
        " FROM git_copies WHERE id = $1 AND person_id = $2"
    ))
    .bind(copy)
    .bind(caller.principal_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(sql)?
    .ok_or_else(ApiError::not_found)
}

/// The same with the row locked, the first lock of every change to a copy.
pub(crate) async fn own_locked(
    tx: &mut TenantTx,
    caller: &Caller,
    copy: Uuid,
) -> Result<CopyRow, ApiError> {
    sqlx::query_as(concat!(
        "SELECT ",
        copy_columns!(),
        " FROM git_copies WHERE id = $1 AND person_id = $2 FOR UPDATE"
    ))
    .bind(copy)
    .bind(caller.principal_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(sql)?
    .ok_or_else(ApiError::not_found)
}

impl Git {
    /// `POST …/git-copies`: the copy's row and its clone.
    pub async fn create_copy(
        &self,
        caller: &Caller,
        workspace: Uuid,
        request: &CreateGitCopy,
        recorder: &Recorder,
    ) -> Result<StartedGitCopy, ApiError> {
        let url = names::repo_url(&request.repo_url)?;
        names::branch(&request.branch)?;
        let folder = request.folder.as_deref().unwrap_or(&url.name);
        names::folder(folder)?;

        let mut tx = self.tx(caller, workspace).await?;
        let secret = self
            .secrets
            .named(&mut tx, caller, workspace, &request.secret)
            .await?
            .ok_or_else(ApiError::not_found)?;
        let host = secret.git_host.as_deref().ok_or_else(|| {
            refused(
                ErrorCode::InvalidRequest,
                "KRISHIV_GIT_CREDENTIAL_KIND",
                "The secret is not a Git credential.",
            )
        })?;
        if !host.eq_ignore_ascii_case(&url.host) {
            return Err(refused(
                ErrorCode::InvalidRequest,
                "KRISHIV_GIT_CREDENTIAL_HOST",
                "The secret is for another host than the repository's.",
            ));
        }

        // Two clones of one person count and name their folders one after the other.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('git_copies:' || $1::text || ':' || $2::text, 0))")
            .bind(workspace)
            .bind(caller.principal_id)
            .execute(&mut *tx)
            .await
            .map_err(sql)?;
        let (copies, taken): (i64, bool) = sqlx::query_as(
            "SELECT count(*), coalesce(bool_or(folder = $2), false) FROM git_copies WHERE person_id = $1",
        )
        .bind(caller.principal_id)
        .bind(folder)
        .fetch_one(&mut *tx)
        .await
        .map_err(sql)?;
        if copies >= COPIES {
            return Err(refused(
                ErrorCode::Conflict,
                "KRISHIV_GIT_COPY_LIMIT",
                "You have 20 copies in this workspace. Delete one first.",
            ));
        }
        if taken
            || !self
                .folders
                .is_empty(&mut tx, caller, workspace, folder)
                .await?
        {
            return Err(refused(
                ErrorCode::Conflict,
                "KRISHIV_GIT_FOLDER_EXISTS",
                "The folder is another copy's or has files in it. Choose another name.",
            ));
        }

        let copy = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO git_copies (org_id, workspace_id, id, person_id, repo_url, branch, folder, secret_id) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(caller.org_id)
        .bind(workspace)
        .bind(copy)
        .bind(caller.principal_id)
        .bind(&url.text)
        .bind(&request.branch)
        .bind(folder)
        .bind(secret.id)
        .execute(&mut *tx)
        .await
        .map_err(sql)?;
        let work = Work::Clone;
        let operation = insert_operation(&mut tx, caller, workspace, copy, &work).await?;
        record(
            &mut tx,
            "git.clone",
            copy,
            caller.principal_id,
            recorder,
            &[("repo_url", &url.text), ("branch", &request.branch)],
        )
        .await
        .map_err(store_error)?;
        tx.commit().await.map_err(store_error)?;

        let operation = self
            .hand_over(
                caller,
                QueuedOperation {
                    org: caller.org_id,
                    workspace,
                    person: caller.principal_id,
                    copy,
                    operation,
                    repo_url: url.text,
                    branch: request.branch.clone(),
                    folder: folder.to_owned(),
                    secret: secret.id,
                    work,
                },
            )
            .await?;
        Ok(StartedGitCopy {
            id: GitCopyId::from_uuid(copy).to_string(),
            operation,
        })
    }

    /// `GET …/git-copies`.
    pub async fn list_copies(
        &self,
        caller: &Caller,
        workspace: Uuid,
    ) -> Result<GitCopyList, ApiError> {
        let mut tx = self.tx(caller, workspace).await?;
        let rows: Vec<CopyRow> = sqlx::query_as(concat!(
            "SELECT ",
            copy_columns!(),
            " FROM git_copies WHERE person_id = $1 ORDER BY folder, id"
        ))
        .bind(caller.principal_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(sql)?;
        let copies = self.answers(&mut tx, caller, workspace, &rows).await?;
        Ok(GitCopyList { copies })
    }

    /// `GET …/git-copies/{copy}`.
    pub async fn get_copy(
        &self,
        caller: &Caller,
        workspace: Uuid,
        copy: Uuid,
    ) -> Result<GitCopy, ApiError> {
        let mut tx = self.tx(caller, workspace).await?;
        let row = own(&mut tx, caller, copy).await?;
        self.answers(&mut tx, caller, workspace, &[row])
            .await?
            .pop()
            .ok_or_else(ApiError::not_found)
    }

    /// `DELETE …/git-copies/{copy}`: the copy's rows, its repository and its stored sides. The folder's files stay.
    pub async fn delete_copy(
        &self,
        caller: &Caller,
        workspace: Uuid,
        copy: Uuid,
        recorder: &Recorder,
    ) -> Result<(), ApiError> {
        let mut tx = self.tx(caller, workspace).await?;
        let row = own_locked(&mut tx, caller, copy).await?;
        refuse_live(&mut tx, copy).await?;
        self.sides.forget(&mut tx, caller, workspace, copy).await?;
        // The operations, their files and the conflicts go with the row.
        sqlx::query("DELETE FROM git_copies WHERE id = $1 AND person_id = $2")
            .bind(copy)
            .bind(caller.principal_id)
            .execute(&mut *tx)
            .await
            .map_err(sql)?;
        record(
            &mut tx,
            "git.delete",
            copy,
            caller.principal_id,
            recorder,
            &[("repo_url", &row.repo_url), ("branch", &row.branch)],
        )
        .await
        .map_err(store_error)?;
        tx.commit().await.map_err(store_error)
    }

    async fn answers(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        workspace: Uuid,
        rows: &[CopyRow],
    ) -> Result<Vec<GitCopy>, ApiError> {
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<Uuid> = rows.iter().map(|row| row.id).collect();
        let operations: HashMap<Uuid, OperationRow> = latest(tx, &ids)
            .await?
            .into_iter()
            .map(|row| (row.copy_id, row))
            .collect();
        let mut conflicts: HashMap<Uuid, Vec<ConflictRow>> = HashMap::new();
        for row in conflicts_of(tx, &ids).await? {
            conflicts.entry(row.copy_id).or_default().push(row);
        }
        let mut wanted: Vec<Uuid> = rows.iter().map(|row| row.secret_id).collect();
        wanted.sort_unstable();
        wanted.dedup();
        let secrets: HashMap<Uuid, SecretFacts> = self
            .secrets
            .readable(tx, caller, workspace, &wanted)
            .await?
            .into_iter()
            .map(|secret| (secret.id, secret))
            .collect();
        rows.iter()
            .map(|row| {
                row.answer(
                    secrets.get(&row.secret_id),
                    conflicts.get(&row.id).map_or(&[][..], Vec::as_slice),
                    operations.get(&row.id),
                )
            })
            .collect()
    }
}
