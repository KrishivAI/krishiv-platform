// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! [`AlertStatements`] over the statement routes' own path: the same rows, start gate, submit and page read, under the
//! origin `alert`, so no route of a person reads, pages or cancels an alert's statement. Nothing here decides a
//! right: the evaluator has asked the run-as question in the transaction that inserts the row. Nothing here logs or
//! answers a text, a row or an engine's message.

use std::time::Duration;

use krishiv_platform_api::HttpError;
use krishiv_platform_api::alert_statement::{
    AlertStatement, AlertStatementFuture, AlertStatements, Progress,
};
use krishiv_platform_store::{StoreError, TenantTx, rights_session};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode, PlatformId, StatementId};
use uuid::Uuid;

use super::read::{Cancels, cancel_row, follow, live_row, not_succeeded, place, release};
use super::run::{RunText, go_on};
use super::{RestsOn, StatementApi};
use crate::home::DEFAULT_COMPUTE;
use crate::statements::{self, EXPIRED, NewStatement, Origin, Owner, StatementState};

/// What an error without a class is to the evaluator: it knows nothing, and asks again.
fn unknown(error: &HttpError) -> StoreError {
    StoreError::Refused(format!("an alert's statement: {}", error.0.code().as_str()))
}

fn owner_of(s: &AlertStatement) -> Owner {
    Owner {
        org_id: s.org_id,
        workspace_id: s.workspace_id,
        principal: s.principal,
    }
}

impl StatementApi {
    async fn insert_alert(&self, tx: &mut TenantTx, s: &AlertStatement) -> Result<(), StoreError> {
        let new = NewStatement {
            id: s.id.as_uuid(),
            origin: Origin::Alert,
            compute_id: s.compute,
            session_id: rights_session::new_in(tx, s.org_id, s.workspace_id, s.principal).await?,
            operation_id: Uuid::now_v7(),
            idempotency_key: Uuid::new_v4().to_string(),
            request_hash: [0; 32],
            query_tag: None,
            may_write: false,
            created_at: self.clock.now(),
        };
        if statements::insert_in(tx, &owner_of(s), &new).await? {
            Ok(())
        } else {
            Err(StoreError::Refused(
                "an alert's statement: its fresh key has a row".to_owned(),
            ))
        }
    }

    /// The gate, then the submit of a committed row.
    async fn go_on_alert(&self, s: AlertStatement) -> Result<(), HttpError> {
        let owner = owner_of(&s);
        let row = live_row(self, &owner, s.id.as_uuid(), &Origin::Alert).await?;
        let outside = self.access.outside(owner.org_id).await.map_err(HttpError)?;
        let run = RunText {
            text: s.statement.text,
            catalog: None,
            schema: None,
            parameters: s.statement.parameters,
            may_write: false,
            only_running: false,
            // Its owner's rights alone: no request asked for it.
            rests: RestsOn::default(),
            turn: None,
        };
        go_on(self, &owner, outside, &row, run, self.clock.now()).await
    }

    /// The owner of the alert's statement `id`, when there is such a row.
    async fn alert_owner(
        &self,
        org_id: Uuid,
        workspace_id: Uuid,
        id: Uuid,
    ) -> Result<Option<Owner>, StoreError> {
        let principal = statements::alert_principal(&self.store, org_id, workspace_id, id).await?;
        Ok(principal.map(|principal| Owner {
            org_id,
            workspace_id,
            principal,
        }))
    }

    async fn look_at(&self, owner: &Owner, id: Uuid) -> Result<Progress, HttpError> {
        let row = live_row(self, owner, id, &Origin::Alert).await?;
        let (row, _) = follow(self, owner, row, Duration::ZERO).await?;
        match row.state {
            StatementState::Pending | StatementState::Running => Ok(Progress::Running),
            StatementState::Succeeded => Ok(Progress::Rows(self.first_rows(owner, &row).await?)),
            StatementState::Failed | StatementState::Cancelled | StatementState::NotStarted => {
                Err(not_succeeded(&row))
            }
        }
    }

    async fn cancel_at(&self, owner: &Owner, id: Uuid) -> Result<(), HttpError> {
        let row = live_row(self, owner, id, &Origin::Alert).await?;
        cancel_row(self, owner, row, None, Cancels::Any)
            .await
            .map(drop)
    }

    /// Only a succeeded statement still holds a session: every other end has released its own.
    async fn release_at(&self, owner: &Owner, id: Uuid) -> Result<(), HttpError> {
        let row = live_row(self, owner, id, &Origin::Alert).await?;
        let Some(member_id) = row.member_id else {
            return Ok(());
        };
        let (_, target) = place(self, owner, &row, Some(member_id)).await?;
        let taken = statements::take_alert_session(&self.store, owner, id, member_id)
            .await
            .map_err(super::store_internal)?;
        if let Some(target) = target.filter(|_| taken) {
            release(self, &target).await;
        }
        Ok(())
    }
}

impl AlertStatements for StatementApi {
    fn compute<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        workspace_id: Uuid,
        name: Option<&'a str>,
    ) -> AlertStatementFuture<'a, Option<Uuid>> {
        let name_key = self.access.name_key(name.unwrap_or(DEFAULT_COMPUTE));
        Box::pin(async move { statements::compute_named_in(tx, workspace_id, &name_key).await })
    }

    fn insert<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        statement: &'a AlertStatement,
    ) -> AlertStatementFuture<'a, ()> {
        Box::pin(self.insert_alert(tx, statement))
    }

    fn submit(&self, statement: AlertStatement) {
        let api = self.clone();
        // Detached: a row whose submit never comes is ended `NOT_RUN` by the housekeeping, and the evaluator reads it.
        tokio::spawn(async move {
            let id = statement.id;
            if let Err(HttpError(error)) = api.go_on_alert(statement).await {
                let cause = Cause::new("statement ")
                    .plain(&id.to_string())
                    .words(": ")
                    .plain(error.class().unwrap_or(error.code().as_str()));
                tracing::warn!(cause = %cause, "an alert's statement was not submitted");
            }
        });
    }

    fn look(
        &self,
        org_id: Uuid,
        workspace_id: Uuid,
        id: StatementId,
    ) -> AlertStatementFuture<'_, Progress> {
        Box::pin(async move {
            let id = id.as_uuid();
            let gone = || Progress::Failed {
                class: EXPIRED.to_owned(),
            };
            let Some(owner) = self.alert_owner(org_id, workspace_id, id).await? else {
                return Ok(gone());
            };
            match self.look_at(&owner, id).await {
                Ok(progress) => Ok(progress),
                Err(error) => match (error.0.class(), error.0.code()) {
                    (Some(class), _) => Ok(Progress::Failed {
                        class: class.to_owned(),
                    }),
                    // Removed between the two reads.
                    (None, ErrorCode::NotFound) => Ok(gone()),
                    (None, _) => Err(unknown(&error)),
                },
            }
        })
    }

    fn cancel(
        &self,
        org_id: Uuid,
        workspace_id: Uuid,
        id: StatementId,
    ) -> AlertStatementFuture<'_, ()> {
        Box::pin(async move {
            let id = id.as_uuid();
            let Some(owner) = self.alert_owner(org_id, workspace_id, id).await? else {
                return Ok(());
            };
            match self.cancel_at(&owner, id).await {
                Err(HttpError(e)) if ended(&e) => Ok(()),
                done => done.map_err(|e| unknown(&e)),
            }
        })
    }

    fn release(&self, org_id: Uuid, workspace_id: Uuid, id: StatementId) {
        let api = self.clone();
        // Detached and best effort. Before the take, the housekeeping still releases the session when the row expires;
        // after it, a call that fails leaves the session to the engine, which frees it as idle.
        tokio::spawn(async move {
            let id = id.as_uuid();
            let released = match api.alert_owner(org_id, workspace_id, id).await {
                Ok(Some(owner)) => api.release_at(&owner, id).await,
                Ok(None) => Ok(()),
                Err(error) => Err(super::store_internal(error)),
            };
            if let Err(HttpError(error)) = released
                && !ended(&error)
            {
                let cause = Cause::new("statement ")
                    .plain(&id.to_string())
                    .words(": ")
                    .plain(error.class().unwrap_or(error.code().as_str()));
                tracing::warn!(cause = %cause, "an alert's session was not released");
            }
        });
    }
}

/// Whether a cancel or a release found no live statement: it has expired, or its row is gone.
fn ended(error: &ApiError) -> bool {
    matches!(error.code(), ErrorCode::NotFound) || error.class() == Some(EXPIRED)
}
