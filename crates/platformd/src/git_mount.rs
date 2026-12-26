// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the Git routes ask of the other modules, and the notebook tickets' question about a merging copy.
//!
//! **No copy can be made in this release.** The platform has no secrets yet, so no secret is ever found and a clone
//! answers 404 before it writes anything. The runner, which needs a sandbox with a proxy to the one host, and the
//! sides of conflicts, which need a write by the catalog, answer `503 unavailable` until they are here. The folder
//! check reads the catalog already.

use std::sync::Arc;

use krishiv_platform_api::{Caller, store_cause};
use krishiv_platform_git::Git;
use krishiv_platform_git::copies::merging;
use krishiv_platform_git::seams::{
    Folders, QueuedOperation, Runner, SeamFuture, SecretFacts, Secrets, Sides, TakenSide,
};
use krishiv_platform_notebooks::seams::{GitCopies, SeamFuture as NotebookFuture};
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::{ApiError, ErrorCode};
use uuid::Uuid;

/// The Git routes' state over this process's modules.
pub(crate) fn git(store: &Store) -> Git {
    Git::new(
        store.clone(),
        Arc::new(NoSecrets),
        Arc::new(PersonalFolders),
        Arc::new(NoSides),
        Arc::new(NoRunner),
    )
}

fn database(e: sqlx::Error) -> ApiError {
    ApiError::new(ErrorCode::Internal, "Something went wrong on our side.")
        .with_cause(store_cause(&StoreError::Database(e)))
}

fn not_here() -> ApiError {
    ApiError::new(
        ErrorCode::Unavailable,
        "Git operations can't run in this release.",
    )
}

/// The platform keeps no secrets yet: every id is unknown.
struct NoSecrets;

impl Secrets for NoSecrets {
    fn named<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _caller: &'a Caller,
        _workspace: Uuid,
        _secret: &'a str,
    ) -> SeamFuture<'a, Option<SecretFacts>> {
        Box::pin(async { Ok(None) })
    }

    fn readable<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _caller: &'a Caller,
        _workspace: Uuid,
        _secrets: &'a [Uuid],
    ) -> SeamFuture<'a, Vec<SecretFacts>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

/// The folder `git/` of the volume `files` in the caller's own schema.
struct PersonalFolders;

impl Folders for PersonalFolders {
    fn is_empty<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        workspace: Uuid,
        folder: &'a str,
    ) -> SeamFuture<'a, bool> {
        Box::pin(async move {
            // `starts_with`, not LIKE: a folder's name may have `_` or `%` in it.
            let used: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM volume_files f \
                 JOIN objects o ON o.org_id = f.org_id AND o.workspace_id = f.workspace_id AND o.id = f.volume_id \
                 JOIN schemas s ON s.org_id = o.org_id AND s.workspace_id = o.workspace_id AND s.id = o.schema_id \
                 WHERE f.workspace_id = $1 AND s.personal_of = $2 AND o.kind = 'volume' AND o.name_key = 'files' \
                 AND f.version_seq > 0 AND f.deleted_at IS NULL AND o.deleted_at IS NULL AND s.deleted_at IS NULL \
                 AND starts_with(f.path, $3))",
            )
            .bind(workspace)
            .bind(caller.principal_id)
            .bind(format!("git/{folder}/"))
            .fetch_one(&mut **tx)
            .await
            .map_err(database)?;
            Ok(!used)
        })
    }
}

/// No operation ran, so no side is stored.
struct NoSides;

impl Sides for NoSides {
    fn take<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _caller: &'a Caller,
        _workspace: Uuid,
        _taken: TakenSide<'a>,
    ) -> SeamFuture<'a, ()> {
        Box::pin(async { Err(not_here()) })
    }

    fn forget<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _caller: &'a Caller,
        _workspace: Uuid,
        _copy: Uuid,
    ) -> SeamFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}

/// Fails every operation at once, so that none stays queued.
struct NoRunner;

impl Runner for NoRunner {
    fn start(&self, _queued: QueuedOperation) -> SeamFuture<'_, ()> {
        Box::pin(async { Err(not_here()) })
    }
}

/// The caller's copies, for a ticket to read the sides of a conflict.
pub(crate) struct OwnCopies;

impl GitCopies for OwnCopies {
    fn merging<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        copy: Uuid,
    ) -> NotebookFuture<'a, Option<bool>> {
        Box::pin(async move {
            merging(tx, caller.principal_id, copy)
                .await
                .map_err(database)
        })
    }
}
