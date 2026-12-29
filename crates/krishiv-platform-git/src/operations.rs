// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The operations on a copy: the checks before one starts, its row and its read. A copy runs one at a time: the start
//! takes the copy's row, then looks for a live operation, and a unique index holds the same.

use krishiv_platform_api::{Caller, store_error, time_text};
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{ApiError, ErrorCode, GitOperationId, PlatformId};
use uuid::Uuid;

use crate::Git;
use crate::common::{invalid, micros, record, refused, sql};
use crate::copies::{CopyRow, own, own_locked};
use crate::names;
use crate::seams::{QueuedOperation, Work};
use crate::shapes::{GitOperation, GitOperationError};

/// The most bytes of a commit's message.
const MESSAGE_BYTES: usize = 64 * 1024;

/// The columns of an [`OperationRow`].
macro_rules! operation_columns {
    () => {
        concat!(
            "id, copy_id, kind, state, ",
            micros!("started_at"),
            " AS started_at, ",
            micros!("ended_at"),
            " AS ended_at, error::text AS error"
        )
    };
}

/// An operation's row.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct OperationRow {
    id: Uuid,
    pub(crate) copy_id: Uuid,
    kind: String,
    state: String,
    started_at: i64,
    ended_at: Option<i64>,
    error: Option<String>,
}

impl OperationRow {
    pub(crate) fn answer(&self) -> Result<GitOperation, ApiError> {
        let error: Option<GitOperationError> = self
            .error
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|_| {
                ApiError::new(ErrorCode::Internal, "The operation can't be read.")
                    .with_cause("an operation's error is not in its form")
            })?;
        Ok(GitOperation {
            id: GitOperationId::from_uuid(self.id).to_string(),
            kind: self.kind.clone(),
            state: self.state.clone(),
            started_at: time_text(self.started_at)?,
            ended_at: self.ended_at.map(time_text).transpose()?,
            error,
        })
    }
}

/// The newest operation of each copy.
pub(crate) async fn latest(
    tx: &mut TenantTx,
    copies: &[Uuid],
) -> Result<Vec<OperationRow>, ApiError> {
    sqlx::query_as(concat!(
        "SELECT ",
        operation_columns!(),
        " FROM (SELECT DISTINCT ON (copy_id) * FROM git_operations WHERE copy_id = ANY($1) \
         ORDER BY copy_id, git_operations.started_at DESC, id DESC) newest"
    ))
    .bind(copies)
    .fetch_all(&mut **tx)
    .await
    .map_err(sql)
}

/// Refuses while an operation of the copy runs, or while a failed one still has the person's files to put back. The
/// copy's row is locked.
pub(crate) async fn refuse_live(tx: &mut TenantTx, copy: Uuid) -> Result<(), ApiError> {
    let live: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM git_operations WHERE copy_id = $1 \
         AND (state IN ('queued', 'running') OR put_back_pending))",
    )
    .bind(copy)
    .fetch_one(&mut **tx)
    .await
    .map_err(sql)?;
    if live {
        return Err(refused(
            ErrorCode::Conflict,
            "KRISHIV_GIT_OPERATION_RUNNING",
            "An operation is running on this copy. Try again when it has ended.",
        ));
    }
    Ok(())
}

/// Queues an operation. What it does beyond its kind is in no row.
pub(crate) async fn insert_operation(
    tx: &mut TenantTx,
    caller: &Caller,
    workspace: Uuid,
    copy: Uuid,
    work: &Work,
) -> Result<Uuid, ApiError> {
    let id = Uuid::now_v7();
    // The time of the insert, not of the transaction's start: the copy's row lock is held by now, so the newest
    // operation has the latest time.
    sqlx::query(
        "INSERT INTO git_operations (org_id, workspace_id, id, copy_id, kind, started_at) \
         VALUES ($1, $2, $3, $4, $5, clock_timestamp())",
    )
    .bind(caller.org_id)
    .bind(workspace)
    .bind(id)
    .bind(copy)
    .bind(work.kind())
    .execute(&mut **tx)
    .await
    .map_err(sql)?;
    Ok(id)
}

/// What can be refused without the copy's row.
fn check(work: &Work) -> Result<(), ApiError> {
    match work {
        Work::Commit { message, paths } => {
            if message.trim().is_empty() || message.len() > MESSAGE_BYTES || message.contains('\0')
            {
                return Err(invalid(
                    "The commit's message is not valid.",
                    "message",
                    "must have text, at most 64 KiB",
                ));
            }
            // Empty is right while merging only; the copy's row tells.
            if paths.is_empty() {
                Ok(())
            } else {
                names::paths(paths)
            }
        }
        Work::Checkout { branch, .. } => names::branch(branch),
        Work::Discard { paths } => names::paths(paths),
        Work::Clone | Work::Status | Work::Pull | Work::Push | Work::AbortMerge => Ok(()),
    }
}

/// The audit action of an operation; reading the status is none.
fn action(work: &Work) -> Option<&'static str> {
    match work {
        Work::Clone => Some("git.clone"),
        Work::Status => None,
        Work::Pull => Some("git.pull"),
        Work::Commit { .. } => Some("git.commit"),
        Work::Push => Some("git.push"),
        Work::Checkout { .. } => Some("git.checkout"),
        Work::Discard { .. } => Some("git.discard"),
        Work::AbortMerge => Some("git.abort_merge"),
    }
}

pub(crate) fn not_merging() -> ApiError {
    refused(
        ErrorCode::Conflict,
        "KRISHIV_GIT_NOT_MERGING",
        "This copy is not merging.",
    )
}

/// Refuses what doesn't go with the copy's merge, or with there being none.
async fn check_merge(tx: &mut TenantTx, copy: &CopyRow, work: &Work) -> Result<(), ApiError> {
    let merging = copy.merge_operation_id.is_some();
    let in_the_way = match work {
        Work::Pull | Work::Checkout { .. } | Work::Discard { .. } => true,
        Work::Commit { paths, .. } => !paths.is_empty(),
        Work::Clone | Work::Status | Work::Push | Work::AbortMerge => false,
    };
    if merging && in_the_way {
        return Err(refused(
            ErrorCode::Conflict,
            "KRISHIV_GIT_MERGING",
            "This copy is merging. Commit the whole merge or abort it first.",
        ));
    }
    match work {
        Work::AbortMerge if !merging => Err(not_merging()),
        Work::Commit { .. } if merging => {
            let unsettled: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM git_conflicts WHERE copy_id = $1 AND state = 'unsettled')",
            )
            .bind(copy.id)
            .fetch_one(&mut **tx)
            .await
            .map_err(sql)?;
            if unsettled {
                return Err(refused(
                    ErrorCode::Conflict,
                    "KRISHIV_GIT_CONFLICTS",
                    "Some conflicts are not settled yet.",
                ));
            }
            Ok(())
        }
        Work::Commit { paths, .. } | Work::Discard { paths } => {
            names::paths(paths)?;
            let changes = copy.changes()?;
            // A cut list can't tell; the operation itself finds a file that has no change.
            let whole = i32::try_from(changes.len()).is_ok_and(|n| n == copy.changes_total);
            let known = |path: &String| changes.iter().any(|change| change.path == *path);
            if whole && !paths.iter().all(known) {
                return Err(ApiError::not_found());
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

impl Git {
    /// Starts an operation on the caller's copy and answers it.
    pub async fn start(
        &self,
        caller: &Caller,
        workspace: Uuid,
        copy: Uuid,
        work: Work,
        support: Option<&str>,
    ) -> Result<GitOperation, ApiError> {
        check(&work)?;
        let mut tx = self.tx(caller, workspace).await?;
        let row = own_locked(&mut tx, caller, copy).await?;
        refuse_live(&mut tx, copy).await?;
        row.refuse_unfilled()?;
        check_merge(&mut tx, &row, &work).await?;
        if self
            .secrets
            .readable(&mut tx, caller, workspace, &[row.secret_id])
            .await?
            .is_empty()
        {
            return Err(refused(
                ErrorCode::PermissionDenied,
                "KRISHIV_GIT_SECRET_NOT_ALLOWED",
                "You may not read this copy's secret any more.",
            ));
        }

        // The last operation's record of files is of use until the next one starts.
        sqlx::query(
            "DELETE FROM git_operation_paths WHERE operation_id IN \
             (SELECT id FROM git_operations WHERE copy_id = $1)",
        )
        .bind(copy)
        .execute(&mut *tx)
        .await
        .map_err(sql)?;
        let operation = insert_operation(&mut tx, caller, workspace, copy, &work).await?;
        if let Some(action) = action(&work) {
            let branch = match &work {
                Work::Checkout { branch, .. } => branch,
                _ => &row.branch,
            };
            let mut details = vec![("repo_url", row.repo_url.as_str()), ("branch", branch)];
            if let Some(head) = &row.head {
                details.push(("head", head));
            }
            record(
                &mut tx,
                action,
                copy,
                caller.principal_id,
                support,
                &details,
            )
            .await
            .map_err(store_error)?;
        }
        tx.commit().await.map_err(store_error)?;

        self.hand_over(
            caller,
            QueuedOperation {
                org: caller.org_id,
                workspace,
                person: caller.principal_id,
                copy,
                operation,
                repo_url: row.repo_url,
                branch: row.branch,
                folder: row.folder,
                secret: row.secret_id,
                work,
            },
        )
        .await
    }

    /// `GET …/git-copies/{copy}/operations/{operation}`.
    pub async fn get_operation(
        &self,
        caller: &Caller,
        workspace: Uuid,
        copy: Uuid,
        operation: Uuid,
    ) -> Result<GitOperation, ApiError> {
        let mut tx = self.tx(caller, workspace).await?;
        own(&mut tx, caller, copy).await?;
        let row: Option<OperationRow> = sqlx::query_as(concat!(
            "SELECT ",
            operation_columns!(),
            " FROM git_operations WHERE id = $1 AND copy_id = $2"
        ))
        .bind(operation)
        .bind(copy)
        .fetch_optional(&mut *tx)
        .await
        .map_err(sql)?;
        row.ok_or_else(ApiError::not_found)?.answer()
    }

    /// Gives a queued operation to the runner and answers it as it is then. One the runner doesn't take has failed:
    /// nothing has touched the copy yet.
    pub(crate) async fn hand_over(
        &self,
        caller: &Caller,
        queued: QueuedOperation,
    ) -> Result<GitOperation, ApiError> {
        let (workspace, copy, operation) = (queued.workspace, queued.copy, queued.operation);
        if self.runner.start(queued).await.is_err() {
            let mut tx = self.tx(caller, workspace).await?;
            fail_queued(
                &mut tx,
                &[operation],
                "KRISHIV_GIT_FAILED",
                "The operation could not start. Try again.",
            )
            .await
            .map_err(sql)?;
            tx.commit().await.map_err(store_error)?;
        }
        self.get_operation(caller, workspace, copy, operation).await
    }
}

/// Fails those of the operations that are still queued.
pub(crate) async fn fail_queued(
    tx: &mut TenantTx,
    operations: &[Uuid],
    code: &str,
    message: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE git_operations SET state = 'failed', ended_at = now(), \
         error = jsonb_build_object('code', $2::text, 'message', $3::text) \
         WHERE id = ANY($1) AND state = 'queued'",
    )
    .bind(operations)
    .bind(code)
    .bind(message)
    .execute(&mut **tx)
    .await
    .map(drop)
}
