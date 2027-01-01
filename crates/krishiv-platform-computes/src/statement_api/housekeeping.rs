// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The housekeeping's [`Reattach`] over a [`StatementEngine`]: it asks the member a row recorded, under the row's
//! ids and for its owner, where the operation is. It never submits.
//!
//! A progress call keeps a running operation from then on ([`ConnectEngine`](super::ConnectEngine)), so the process
//! that runs the housekeeping loop takes over the operations of a replica that ended, within one housekeeping
//! period of the engine's 5 min.

use std::sync::Arc;
use std::time::Duration;

use krishiv_platform_store::Store;
use krishiv_platform_store::queue::housekeeping::BoxFuture;

use super::engine::{ActAs, CANCEL_CALL, Progress, RELEASE_CALL, StatementEngine, Target};
use crate::statement_history::keep_error;
use crate::statements::{
    End, ErrorDetail, HeldOperation, KeptSession, OUTCOME_UNKNOWN, OUTCOME_UNKNOWN_MESSAGE, Owner,
    Reattach, Reattached,
};

/// [`Reattach`] by a [`StatementEngine`]'s progress.
#[derive(Clone)]
pub struct EngineReattach {
    engine: Arc<dyn StatementEngine>,
    store: Store,
}

impl std::fmt::Debug for EngineReattach {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineReattach").finish_non_exhaustive()
    }
}

impl EngineReattach {
    /// Over the engine the statement routes use; a failure it reads keeps its message in `store`.
    #[must_use]
    pub fn new(engine: Arc<dyn StatementEngine>, store: Store) -> Self {
        Self { engine, store }
    }

    /// `None`: no member to ask, or it gave no answer.
    async fn progress(&self, s: &HeldOperation) -> Option<Progress> {
        let target = target(s)?;
        let progress = self.engine.progress(&target, Duration::ZERO).await.ok()?;
        if let Progress::Failed(failure) = &progress {
            let owner = Owner {
                org_id: s.org_id,
                workspace_id: s.workspace_id,
                principal: s.owner_principal,
            };
            keep_error(&self.store, &owner, s.id, failure).await;
        }
        Some(progress)
    }
}

pub(super) fn target(s: &HeldOperation) -> Option<Target> {
    Some(Target {
        member_id: s.member_id?,
        address: s.address.clone()?,
        principal: s.owner_principal,
        session_id: s.session_id,
        operation_id: s.operation_id,
        mode: s.mode,
        engine_handle: s.engine_handle.clone(),
        act_as: ActAs::on(s.act_as_statement, s.id, s.created_at),
    })
}

/// The end an answer says, `None` while running. The row's end holds no message of the engine's: [`keep_error`] does, before it.
pub(super) fn end_of(progress: Progress) -> Option<End> {
    Some(match progress {
        Progress::Running => return None,
        Progress::Succeeded { .. } => End::Succeeded,
        Progress::Failed(failure) => End::Failed {
            error: Some(failure.detail()),
            class: failure.class,
        },
        Progress::Cancelled => End::EngineCancelled,
        Progress::Unknown => End::Failed {
            class: OUTCOME_UNKNOWN.to_owned(),
            error: Some(ErrorDetail::Platform(OUTCOME_UNKNOWN_MESSAGE)),
        },
    })
}

impl Reattach for EngineReattach {
    fn reattach<'a>(&'a self, s: &'a HeldOperation) -> BoxFuture<'a, Reattached> {
        Box::pin(async move {
            let (Some(member_id), Some(progress)) = (s.member_id, self.progress(s).await) else {
                return Reattached::Unknown;
            };
            match end_of(progress) {
                None => Reattached::Running {
                    member_id,
                    engine_handle: s.engine_handle.clone(),
                },
                Some(end) => Reattached::Ended(end),
            }
        })
    }

    fn follow<'a>(&'a self, s: &'a HeldOperation) -> BoxFuture<'a, Option<End>> {
        Box::pin(async move { end_of(self.progress(s).await?) })
    }

    fn release(&self, removed: Vec<HeldOperation>) {
        for target in removed.iter().filter_map(target) {
            let engine = Arc::clone(&self.engine);
            tokio::spawn(async move {
                let _ = tokio::time::timeout(RELEASE_CALL, engine.release(&target)).await;
            });
        }
    }

    fn cancel(&self, timed_out: Vec<HeldOperation>) {
        for target in timed_out.iter().filter_map(target) {
            let engine = Arc::clone(&self.engine);
            tokio::spawn(async move {
                let _ = tokio::time::timeout(CANCEL_CALL, engine.cancel(&target)).await;
            });
        }
    }

    fn stop(&self, ended: Vec<HeldOperation>) {
        for target in ended.iter().filter_map(target) {
            let engine = Arc::clone(&self.engine);
            tokio::spawn(async move {
                let _ = tokio::time::timeout(CANCEL_CALL, engine.cancel(&target)).await;
                let _ = tokio::time::timeout(RELEASE_CALL, engine.release(&target)).await;
            });
        }
    }

    fn close(&self, sessions: Vec<KeptSession>) {
        for s in sessions {
            let engine = Arc::clone(&self.engine);
            tokio::spawn(async move {
                let target = Target {
                    member_id: s.member_id,
                    address: s.address,
                    principal: s.person,
                    session_id: s.session_id,
                    // The call names the session only.
                    operation_id: s.session_id,
                    mode: s.mode,
                    engine_handle: None,
                    act_as: None,
                };
                let _ = tokio::time::timeout(RELEASE_CALL, engine.close_kept(&target)).await;
            });
        }
    }
}
