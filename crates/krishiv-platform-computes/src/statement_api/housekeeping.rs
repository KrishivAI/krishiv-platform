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
use uuid::Uuid;

use super::engine::{ActAs, Progress, StatementEngine, Target};
use super::lost;
use crate::statement_history::keep_error;
use crate::statements::{
    End, ErrorDetail, HeldOperation, OUTCOME_UNKNOWN, OUTCOME_UNKNOWN_MESSAGE, Owner, Reattach,
    Reattached,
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

    /// `None`: no member to ask, or it gave no answer, which the log says.
    async fn progress(&self, s: &HeldOperation) -> Option<Progress> {
        let target = target(s)?;
        let progress = match self.engine.progress(&target, Duration::ZERO).await {
            Ok(progress) => progress,
            Err(none) => {
                lost::no_progress(s.id, &target, &none);
                return None;
            }
        };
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

/// Each statement that has a member to call, with what names it there.
fn targets(held: &[HeldOperation]) -> impl Iterator<Item = (Uuid, Target)> {
    held.iter().filter_map(|s| Some((s.id, target(s)?)))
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
        for (id, target) in targets(&removed) {
            let engine = Arc::clone(&self.engine);
            tokio::spawn(async move {
                lost::release(engine.as_ref(), id, &target).await;
            });
        }
    }

    fn cancel(&self, timed_out: Vec<HeldOperation>) {
        for (id, target) in targets(&timed_out) {
            let engine = Arc::clone(&self.engine);
            tokio::spawn(async move {
                lost::cancel(engine.as_ref(), id, &target).await;
            });
        }
    }

    fn stop(&self, ended: Vec<HeldOperation>) {
        for (id, target) in targets(&ended) {
            let engine = Arc::clone(&self.engine);
            tokio::spawn(async move {
                lost::cancel(engine.as_ref(), id, &target).await;
                lost::release(engine.as_ref(), id, &target).await;
            });
        }
    }
}
