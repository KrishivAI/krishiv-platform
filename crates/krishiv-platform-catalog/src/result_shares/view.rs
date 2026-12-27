// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A share's row, and what of it each reader sees.

use jiff::Timestamp;
use krishiv_platform_api::time_text;
use krishiv_platform_store::result_shares::EndReason;
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, PlatformId, ResultShareId, StatementId};
use sqlx::PgConnection;
use uuid::Uuid;

use super::create::sql;
use super::people::named;
use super::wire::{ResultShare, ResultShareState};
use crate::table_loads::table::internal;

/// The query of [`Row`] with the caller's own end; `$1` is the organization and `$2` the workspace.
macro_rules! select_share {
    ($rest:literal) => {
        concat!(
            "SELECT r.id, r.sharer, r.statement_id, r.title, r.state, r.end_reason, r.columns, ",
            "r.pages, r.row_count, r.bytes, ",
            "(extract(epoch FROM r.ran_at) * 1000000)::bigint AS ran_at, ",
            "(extract(epoch FROM r.created_at) * 1000000)::bigint AS created_at, ",
            "(extract(epoch FROM r.ends_at) * 1000000)::bigint AS ends_at, ",
            "(extract(epoch FROM r.ended_at) * 1000000)::bigint AS ended_at, ",
            "ARRAY(SELECT p.principal FROM result_share_people p WHERE p.org_id = r.org_id ",
            "AND p.workspace_id = r.workspace_id AND p.share_id = r.id ",
            "ORDER BY p.added_at, p.principal) AS people ",
            "FROM result_shares r WHERE r.org_id = $1 AND r.workspace_id = $2 ",
            $rest
        )
    };
}
pub(super) use select_share;

/// One share as the database holds it; times are microseconds.
#[derive(sqlx::FromRow)]
pub(super) struct Row {
    pub(super) id: Uuid,
    pub(super) sharer: Uuid,
    statement_id: Uuid,
    title: String,
    state: String,
    end_reason: Option<String>,
    columns: Option<serde_json::Value>,
    row_count: i64,
    bytes: i64,
    ran_at: i64,
    pub(super) created_at: i64,
    pub(super) ends_at: i64,
    ended_at: Option<i64>,
    pub(super) people: Vec<Uuid>,
}

impl Row {
    /// Whether it is being copied or can be read at `now`.
    pub(super) fn is_live(&self, now: Timestamp) -> bool {
        matches!(self.state.as_str(), "copying" | "ready") && self.ends_at > now.as_microsecond()
    }

    /// Whether `principal` made it or is one of its people.
    pub(super) fn names(&self, principal: Uuid) -> bool {
        self.sharer == principal || self.people.contains(&principal)
    }

    /// What `principal` sees of it at `now`; `admin` when they administer the workspace.
    pub(super) async fn shown(
        self,
        conn: &mut PgConnection,
        principal: Uuid,
        admin: bool,
        now: Timestamp,
    ) -> Result<ResultShare, ApiError> {
        let mine = self.sharer == principal;
        let listed = self.names(principal);
        // Past its end and not swept yet: it is over all the same.
        let over = self.ends_at <= now.as_microsecond()
            && matches!(self.state.as_str(), "copying" | "ready");
        let (state, end_reason, ended_at) = if over {
            (
                ResultShareState::Ended,
                Some(EndReason::Expired.word().to_owned()),
                Some(self.ends_at),
            )
        } else {
            (state_of(&self.state)?, self.end_reason, self.ended_at)
        };
        let copied = self.columns.is_some();
        let columns = self
            .columns
            .filter(|_| listed)
            .map(serde_json::from_value)
            .transpose()
            .map_err(|_| internal(Cause::new("a share's columns do not parse")))?;
        let shared_by = named(conn, &[self.sharer])
            .await
            .map_err(sql)?
            .pop()
            .ok_or_else(|| internal(Cause::new("a share has no sharer")))?;
        let people = if mine || admin {
            Some(named(conn, &self.people).await.map_err(sql)?)
        } else {
            None
        };
        Ok(ResultShare {
            id: ResultShareId::from_uuid(self.id).to_string(),
            title: self.title,
            state,
            shared_by,
            ran_at: time_text(self.ran_at)?,
            created_at: time_text(self.created_at)?,
            ends_at: time_text(self.ends_at)?,
            bytes: copied.then_some(self.bytes),
            row_count: copied.then_some(self.row_count),
            columns,
            people,
            statement_id: mine.then(|| StatementId::from_uuid(self.statement_id).to_string()),
            ended_at: ended_at.map(time_text).transpose()?,
            end_reason,
        })
    }
}

fn state_of(text: &str) -> Result<ResultShareState, ApiError> {
    match text {
        "copying" => Ok(ResultShareState::Copying),
        "ready" => Ok(ResultShareState::Ready),
        "failed" => Ok(ResultShareState::Failed),
        "ended" => Ok(ResultShareState::Ended),
        _ => Err(internal(Cause::new("a share is in an unknown state"))),
    }
}
