// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Tickets: what the notebook paths of the data plane take in place of a cookie or token.
//!
//! The rights are read again for every ticket, so a right that is taken away ends within one ticket's life. Only the
//! person editing gets an `edit` ticket, and it carries the presence row's generation: a save with an older one is
//! refused.

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::{Caller, store_error, time_text};
use krishiv_platform_types::{ApiError, ErrorCode};
use serde_json::{Map, json};
use uuid::Uuid;

use crate::common::{Notebooks, file_field, git_copy_field, invalid, kernel_field, principal, sql};
use crate::presence::Asked;
use crate::seams::{TicketClaims, TicketSubject};
use crate::sessions::touch;
use crate::shapes::{
    HandoverState, NotebookHandover, NotebookTicket, NotebookTicketRequest, TicketRight,
};

/// How long a ticket lives.
pub const TICKET_LIFE: SignedDuration = SignedDuration::from_secs(60);

/// When to ask again while the row is being handed over.
const RETRY_AFTER_MS: u32 = 1_000;

/// The two answers of a request for a ticket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TicketAnswer {
    /// 200: the ticket.
    Ticket(NotebookTicket),
    /// 202: the person editing has a last save to finish.
    Handover(NotebookHandover),
}

impl Notebooks {
    /// A ticket for the caller; `token` says that they came with a personal token, not a cookie.
    pub(crate) async fn ticket(
        &self,
        caller: &Caller,
        workspace: Uuid,
        request: &NotebookTicketRequest,
        token: bool,
    ) -> Result<TicketAnswer, ApiError> {
        let person = caller.principal_id;
        let right = request.right;
        let take_over = request.take_over.unwrap_or(false);
        if take_over && right != TicketRight::Edit {
            return Err(invalid(
                "Only editing can be taken over.",
                "take_over",
                "needs the right `edit`",
            ));
        }
        if request.kernel_id.is_some() && right != TicketRight::Run {
            return Err(invalid(
                "Only a ticket to run names a kernel.",
                "kernel_id",
                "needs the right `run`",
            ));
        }
        let kernel = request.kernel_id.as_deref().map(kernel_field).transpose()?;

        let now = self.clock.now();
        let file = match (request.file_id.as_deref(), request.git_copy_id.as_deref()) {
            (Some(file), None) => file_field(file)?,
            (None, Some(copy)) => {
                let copy = git_copy_field(copy)?;
                if right != TicketRight::Read {
                    return Err(invalid(
                        "A ticket for a Git copy only reads.",
                        "right",
                        "needs to be `read` with `git_copy_id`",
                    ));
                }
                self.may_read_conflicts(caller, workspace, copy).await?;
                let subject = TicketSubject::GitCopy(copy);
                return self
                    .minted(&claims(caller, workspace, subject, right, token, now))
                    .map(TicketAnswer::Ticket);
            }
            _ => {
                return Err(invalid(
                    "A ticket is for a notebook or for a Git copy.",
                    "file_id",
                    "give exactly one of `file_id` and `git_copy_id`",
                ));
            }
        };
        let mut tx = self.tx(caller, workspace).await?;
        let facts = self.file(&mut tx, caller, workspace, file).await?;
        if right == TicketRight::Edit && !facts.may_write {
            return Err(ApiError::permission_denied(
                "You may read this notebook but not change it.",
                json!([]),
            ));
        }
        if let Some(kernel) = kernel {
            let own: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM notebook_kernels WHERE id = $1 AND person_id = $2 AND file_id = $3)",
            )
            .bind(kernel)
            .bind(person)
            .bind(file)
            .fetch_one(&mut *tx)
            .await
            .map_err(sql)?;
            if !own {
                return Err(ApiError::not_found());
            }
        }
        touch(&mut tx, person, file, now).await.map_err(sql)?;
        tx.commit().await.map_err(store_error)?;

        let mut claims = claims(
            caller,
            workspace,
            TicketSubject::File(file),
            right,
            token,
            now,
        );
        claims.kernel = kernel;
        if right != TicketRight::Edit {
            return self.minted(&claims).map(TicketAnswer::Ticket);
        }

        let mut tx = self.tx(caller, workspace).await?;
        let mut held = self
            .hold_presence(&mut tx, caller, workspace, file, now)
            .await?;
        let asked = held.now.ask(person, now.as_microsecond(), take_over);
        self.keep_presence(&mut tx, &held).await?;
        let answer = match asked {
            Asked::Editing => {
                claims.generation = Some(held.now.generation);
                // Before the commit: without a ticket the row does not move either.
                Ok(TicketAnswer::Ticket(self.minted(&claims)?))
            }
            Asked::HandingOver(holder) => Ok(TicketAnswer::Handover(NotebookHandover {
                state: HandoverState::HandingOver,
                retry_after_ms: RETRY_AFTER_MS,
                holder: principal(&mut tx, holder).await.map_err(sql)?.person(),
            })),
            Asked::Busy(who) => {
                let who = principal(&mut tx, who).await.map_err(sql)?.person();
                Err(ApiError::new(
                    ErrorCode::Conflict,
                    format!("{} is editing this notebook.", who.name),
                )
                .with_class("KRISHIV_NOTEBOOK_BEING_EDITED", None)
                .with_facts(Map::from_iter([(
                    "holder".to_owned(),
                    json!({ "id": who.id, "name": who.name }),
                )])))
            }
        };
        tx.commit().await.map_err(store_error)?;
        answer
    }

    /// The copy must be the caller's, and merging: there are no sides to read otherwise.
    async fn may_read_conflicts(
        &self,
        caller: &Caller,
        workspace: Uuid,
        copy: Uuid,
    ) -> Result<(), ApiError> {
        let mut tx = self.tx(caller, workspace).await?;
        let merging = self.copies.merging(&mut tx, caller, copy).await?;
        tx.commit().await.map_err(store_error)?;
        match merging {
            Some(true) => Ok(()),
            Some(false) => Err(
                ApiError::new(ErrorCode::Conflict, "This copy is not merging.")
                    .with_class("KRISHIV_GIT_NOT_MERGING", None),
            ),
            None => Err(ApiError::not_found()),
        }
    }

    fn minted(&self, claims: &TicketClaims) -> Result<NotebookTicket, ApiError> {
        Ok(NotebookTicket {
            ticket: self.mint.mint(claims)?,
            right: claims.right,
            generation: claims.generation,
            expires_at: time_text(claims.expires_at.saturating_mul(1_000_000))?,
        })
    }
}

/// A ticket's claims with no kernel and no generation.
fn claims(
    caller: &Caller,
    workspace: Uuid,
    subject: TicketSubject,
    right: TicketRight,
    token: bool,
    now: Timestamp,
) -> TicketClaims {
    let issued_at = now.as_second();
    TicketClaims {
        org: caller.org_id,
        workspace,
        subject,
        person: caller.principal_id,
        right,
        kernel: None,
        generation: None,
        token,
        issued_at,
        expires_at: issued_at + TICKET_LIFE.as_secs(),
    }
}
