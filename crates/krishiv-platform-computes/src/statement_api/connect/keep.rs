// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Keeping a session alive, and the operation ids each owner holds.

use super::*;

impl ConnectEngine {
    /// Keeps the operation attached from now on (one task an operation; a use moves its end).
    pub(super) fn keep(&self, target: &Target) {
        let now = Instant::now();
        let mut kept = lock(&self.0.kept);
        if let Some(k) = kept.get_mut(&target.operation_id) {
            k.used = now;
        } else {
            let task = Uuid::now_v7();
            kept.insert(
                target.operation_id,
                Kept {
                    task,
                    used: now,
                    ended: None,
                },
            );
            tokio::spawn(self.clone().keep_task(target.clone(), task));
        }
    }

    /// Ends the keep that read `read`: forgets the operation, unless it was used since (its end moved, so the keep
    /// goes on: `false`) or another task keeps it now.
    pub(super) fn end_keep(&self, target: &Target, read: Kept) -> bool {
        let mut kept = lock(&self.0.kept);
        match kept.get(&target.operation_id) {
            Some(k) if k.task != read.task => true,
            Some(k) if k.used > read.used => false,
            _ => {
                kept.remove(&target.operation_id);
                true
            }
        }
    }

    async fn keep_task(self, target: Target, task: Uuid) {
        let owned = self.owned(&target);
        loop {
            tokio::time::sleep(self.0.keep_every).await;
            let Some(kept) = lock(&self.0.kept)
                .get(&target.operation_id)
                .filter(|k| k.task == task)
                .copied()
            else {
                return;
            };
            let over = kept.over(self.0.result_life);
            let Ok(client) = self.client(&target) else {
                if over && self.end_keep(&target, kept) {
                    return;
                }
                continue;
            };
            let bound = self.0.keep_every.max(Duration::from_secs(1));
            let state = tokio::time::timeout(bound, client.status(owned.ids())).await;
            let gone = match state {
                Ok(Ok(OperationState::Running | OperationState::Terminating)) => false,
                Ok(Ok(OperationState::Succeeded | OperationState::Failed)) => {
                    // The result's life counts from its end at the earliest, however long ago the last use was.
                    kept.ended.is_some() && over
                }
                Ok(Ok(OperationState::Cancelled | OperationState::Unknown)) => true,
                // No answer, or a refusal that may pass: ask again, until the result's life is over.
                Ok(Err(CallError::Engine(ref e))) => session_unknown(e) || over,
                Ok(Err(
                    CallError::NoAnswer(_) | CallError::NotConfirmed(_) | CallError::OtherSession,
                ))
                | Err(_) => over,
            };
            if matches!(
                state,
                Ok(Ok(OperationState::Succeeded | OperationState::Failed))
            ) && let Some(k) = lock(&self.0.kept).get_mut(&target.operation_id)
            {
                k.ended.get_or_insert_with(Instant::now);
            }
            if gone && self.end_keep(&target, kept) {
                return;
            }
            // The stream is dropped at once; an answer that is an error is read at the next status.
            let _ = tokio::time::timeout(bound, client.reattach(owned.ids(), None)).await;
        }
    }
}

/// The ids of a call, owned (the client borrows them).
pub(super) struct OwnedIds {
    session: String,
    operation: String,
    user: String,
    /// The session's rights group, from its id.
    rights: Option<String>,
    mode: SessionMode,
    /// The trace of the request that makes the call; none for a call no request waits for.
    pub(super) traceparent: Option<String>,
    assertion: Option<String>,
}

impl ConnectEngine {
    /// The ids of `target`'s calls in its own mode.
    pub(super) fn owned(&self, target: &Target) -> OwnedIds {
        self.owned_as(target, target.mode)
    }

    /// The ids of `target`'s calls in `mode`, with the assertion for `mode`'s groups when the target acts for a
    /// statement. One that cannot be signed is left out: the member then refuses the statement's catalogs.
    pub(super) fn owned_as(&self, target: &Target, mode: SessionMode) -> OwnedIds {
        let rights = rights_group(target.session_id);
        let assertion = match (&self.0.signer, target.act_as) {
            (Some(signer), Some(act_as)) => {
                let groups = session_groups(mode, rights.as_deref());
                signer.assertion(target.member_id, target.principal, &groups, act_as)
            }
            _ => None,
        };
        OwnedIds {
            session: target.session_id.to_string(),
            operation: target.operation_id.to_string(),
            user: target.principal.to_string(),
            rights,
            mode,
            assertion,
            traceparent: trace::current().map(|t| t.traceparent_text()),
        }
    }
}

impl OwnedIds {
    pub(super) fn with_operation(&self, operation: Uuid) -> Self {
        Self {
            session: self.session.clone(),
            operation: operation.to_string(),
            user: self.user.clone(),
            rights: self.rights.clone(),
            mode: self.mode,
            traceparent: self.traceparent.clone(),
            assertion: self.assertion.clone(),
        }
    }

    pub(super) fn ids(&self) -> Ids<'_> {
        Ids {
            session_id: &self.session,
            operation_id: &self.operation,
            user_id: &self.user,
            groups: groups(self.mode),
            rights_group: self.rights.as_deref(),
            mode: self.mode,
            assertion: self.assertion.as_deref(),
            observed: None,
            traceparent: self.traceparent.as_deref(),
        }
    }
}
