// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The conflicts of a merge: their rows and how a person settles one. The row tells what was taken; the file itself is
//! changed by the catalog.

use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::{Caller, store_error};
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{ApiError, GitCopyId, PlatformId};
use uuid::Uuid;

use crate::Git;
use crate::common::{record, sql};
use crate::copies::{own, own_locked};
use crate::operations::{not_merging, refuse_live};
use crate::seams::TakenSide;
use crate::shapes::{GitConflict, GitSide, GitTake, ResolveGitConflict};

/// A conflict's row.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct ConflictRow {
    pub(crate) copy_id: Uuid,
    n: i32,
    path: String,
    mine_size: Option<i64>,
    mine_hash: Option<String>,
    theirs_size: Option<i64>,
    theirs_hash: Option<String>,
    state: String,
}

impl ConflictRow {
    pub(crate) fn answer(&self) -> GitConflict {
        GitConflict {
            path: self.path.clone(),
            state: self.state.clone(),
            mine: self.side("mine", self.mine_size, self.mine_hash.as_deref()),
            theirs: self.side("theirs", self.theirs_size, self.theirs_hash.as_deref()),
        }
    }

    fn side(&self, side: &str, size: Option<i64>, hash: Option<&str>) -> GitSide {
        let (Some(size), Some(hash)) = (size, hash) else {
            return GitSide {
                absent: Some(true),
                ..GitSide::default()
            };
        };
        let copy = GitCopyId::from_uuid(self.copy_id);
        GitSide {
            absent: None,
            size: Some(size),
            hash: Some(hash.to_owned()),
            relay_path: Some(format!("/k/git-copies/{copy}/conflicts/{}/{side}", self.n)),
        }
    }
}

/// The columns of a [`ConflictRow`].
macro_rules! conflict_columns {
    () => {
        "copy_id, n, path, mine_size, encode(mine_hash, 'hex') AS mine_hash, theirs_size, \
         encode(theirs_hash, 'hex') AS theirs_hash, state"
    };
}

/// The conflicts of the copies, by path.
pub(crate) async fn conflicts_of(
    tx: &mut TenantTx,
    copies: &[Uuid],
) -> Result<Vec<ConflictRow>, ApiError> {
    sqlx::query_as(concat!(
        "SELECT ",
        conflict_columns!(),
        " FROM git_conflicts WHERE copy_id = ANY($1) ORDER BY copy_id, path"
    ))
    .bind(copies)
    .fetch_all(&mut **tx)
    .await
    .map_err(sql)
}

/// The conflict of exactly this path.
async fn conflict(tx: &mut TenantTx, copy: Uuid, path: &str) -> Result<ConflictRow, ApiError> {
    sqlx::query_as(concat!(
        "SELECT ",
        conflict_columns!(),
        " FROM git_conflicts WHERE copy_id = $1 AND path = $2"
    ))
    .bind(copy)
    .bind(path)
    .fetch_optional(&mut **tx)
    .await
    .map_err(sql)?
    .ok_or_else(ApiError::not_found)
}

impl Git {
    /// `GET …/git-copies/{copy}/conflicts/{path}`.
    pub async fn get_conflict(
        &self,
        caller: &Caller,
        workspace: Uuid,
        copy: Uuid,
        path: &str,
    ) -> Result<GitConflict, ApiError> {
        let mut tx = self.tx(caller, workspace).await?;
        let row = own(&mut tx, caller, copy).await?;
        if row.merge_operation_id.is_none() {
            return Err(not_merging());
        }
        Ok(conflict(&mut tx, copy, path).await?.answer())
    }

    /// `POST …/git-copies/{copy}:resolve`. A settled conflict may be settled again: both sides are kept until the
    /// merge ends.
    pub async fn resolve(
        &self,
        caller: &Caller,
        workspace: Uuid,
        copy: Uuid,
        request: &ResolveGitConflict,
        recorder: &Recorder,
    ) -> Result<GitConflict, ApiError> {
        let mut tx = self.tx(caller, workspace).await?;
        let row = own_locked(&mut tx, caller, copy).await?;
        refuse_live(&mut tx, copy).await?;
        let merge_operation = row.merge_operation_id.ok_or_else(not_merging)?;
        let mut settled = conflict(&mut tx, copy, &request.path).await?;
        let absent = match request.take {
            GitTake::Mine => Some(settled.mine_size.is_none()),
            GitTake::Theirs => Some(settled.theirs_size.is_none()),
            GitTake::Edited => None,
        };
        let side = request.take.text();
        if let Some(absent) = absent {
            let taken = TakenSide {
                copy,
                merge_operation,
                n: settled.n,
                side,
                absent,
                folder: &row.folder,
                path: &settled.path,
            };
            self.sides.take(&mut tx, caller, workspace, taken).await?;
        }
        sqlx::query("UPDATE git_conflicts SET state = $3 WHERE copy_id = $1 AND n = $2")
            .bind(copy)
            .bind(settled.n)
            .bind(side)
            .execute(&mut *tx)
            .await
            .map_err(sql)?;
        sqlx::query("UPDATE git_copies SET version = version + 1 WHERE id = $1")
            .bind(copy)
            .execute(&mut *tx)
            .await
            .map_err(sql)?;
        record(
            &mut tx,
            "git.resolve",
            copy,
            caller.principal_id,
            recorder,
            &[
                ("repo_url", &row.repo_url),
                ("branch", &row.branch),
                ("path", &settled.path),
                ("side", side),
            ],
        )
        .await
        .map_err(store_error)?;
        tx.commit().await.map_err(store_error)?;
        side.clone_into(&mut settled.state);
        Ok(settled.answer())
    }
}
