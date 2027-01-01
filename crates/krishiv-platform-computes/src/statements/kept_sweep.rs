// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The end of the engine sessions that notebook sessions kept ([`KeptSessionSweep`]).

use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_engine_client::SessionMode;
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::{CrossOrgTx, StoreError};
use uuid::Uuid;

use super::{HOUSEKEEPING_PERIOD, Reattach};

/// The most sessions one step deletes.
const SESSIONS_BATCH: i64 = 100;

/// An engine session that a notebook session kept and that takes no more cells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptSession {
    /// The member that holds it.
    pub member_id: Uuid,
    /// That member's in-cell address.
    pub address: String,
    /// The person it is for: the session's user.
    pub person: Uuid,
    /// The session id the platform chose.
    pub session_id: Uuid,
    /// What it may do, which is part of whose session it is.
    pub mode: SessionMode,
}

/// The housekeeping of `notebook_engine_sessions`, one workspace a step: it deletes each row that was let go, or whose
/// notebook session is gone, ended or on another compute, and ends its engine session ([`Reattach::close`]).
///
/// A row waits while a statement of its session has a row: a running cell is never cut, and a result that can still be
/// read stays. A session that takes cells is not deleted because its member is gone: the next cell must learn that
/// its state is lost.
#[derive(Clone)]
pub struct KeptSessionSweep {
    reattach: Arc<dyn Reattach>,
}

impl std::fmt::Debug for KeptSessionSweep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeptSessionSweep").finish_non_exhaustive()
    }
}

/// Which rows `e` are over, the same in the search and in the delete.
macro_rules! over {
    () => {
        "(e.let_go_at IS NOT NULL OR NOT EXISTS ( \
              SELECT 1 FROM notebook_sessions n \
              WHERE n.org_id = e.org_id AND n.workspace_id = e.workspace_id AND n.id = e.notebook_session_id \
                AND n.compute_id = e.compute_id AND n.ended_at IS NULL)) \
         AND NOT EXISTS ( \
              SELECT 1 FROM console_statements s \
              WHERE s.org_id = e.org_id AND s.workspace_id = e.workspace_id AND s.session_id = e.id) "
    };
}

/// A deleted row.
#[derive(sqlx::FromRow)]
struct Deleted {
    id: Uuid,
    person_id: Uuid,
    member_id: Option<Uuid>,
    mode: Option<String>,
    address: Option<String>,
}

impl Deleted {
    /// The engine session to end. `None`: it was never opened, or its member is gone with it.
    fn session(self) -> Option<KeptSession> {
        Some(KeptSession {
            member_id: self.member_id?,
            address: self.address?,
            person: self.person_id,
            session_id: self.id,
            mode: if self.mode? == "write" {
                SessionMode::Write
            } else {
                SessionMode::Read
            },
        })
    }
}

impl KeptSessionSweep {
    /// With what ends a session in the engine.
    #[must_use]
    pub fn new(reattach: Arc<dyn Reattach>) -> Self {
        Self { reattach }
    }

    async fn step(&self, tx: &mut CrossOrgTx) -> Result<Step, StoreError> {
        // No holder: the role reads every organization and writes nothing. Find one workspace with work.
        set_holder(tx, "", "").await?;
        let holder = sqlx::query_as::<_, (Uuid, Uuid)>(concat!(
            "SELECT e.org_id, e.workspace_id FROM notebook_engine_sessions e WHERE ",
            over!(),
            "LIMIT 1"
        ))
        .fetch_optional(&mut **tx)
        .await?;
        let Some((org, workspace)) = holder else {
            return Ok(Step::Done);
        };
        set_holder(tx, &org.to_string(), &workspace.to_string()).await?;
        let deleted = sqlx::query_as::<_, Deleted>(concat!(
            "DELETE FROM notebook_engine_sessions d WHERE d.org_id = $1 AND d.workspace_id = $2 AND d.id IN ( \
                 SELECT e.id FROM notebook_engine_sessions e WHERE e.org_id = $1 AND e.workspace_id = $2 AND ",
            over!(),
            "LIMIT $3) \
             RETURNING d.id, d.person_id, d.member_id, d.mode, \
                 (SELECT m.address FROM compute_members m \
                  WHERE m.org_id = d.org_id AND m.workspace_id = d.workspace_id AND m.compute_id = d.compute_id \
                    AND m.id = d.member_id AND m.state NOT IN ('stopped', 'failed')) AS address"
        ))
        .bind(org)
        .bind(workspace)
        .bind(SESSIONS_BATCH)
        .fetch_all(&mut **tx)
        .await?;
        // No cell can use them any more, so a rolled back step loses nothing.
        let sessions: Vec<KeptSession> = deleted.into_iter().filter_map(Deleted::session).collect();
        if !sessions.is_empty() {
            self.reattach.close(sessions);
        }
        Ok(Step::More)
    }
}

/// Whose rows the next statements of the transaction may change.
async fn set_holder(tx: &mut CrossOrgTx, org: &str, workspace: &str) -> Result<(), StoreError> {
    sqlx::query(
        "SELECT set_config('krishiv.org_id', $1, true), set_config('krishiv.workspace_id', $2, true)",
    )
    .bind(org)
    .bind(workspace)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

impl Work for KeptSessionSweep {
    fn name(&self) -> &'static str {
        "computes.notebook_sessions"
    }

    fn period(&self) -> SignedDuration {
        HOUSEKEEPING_PERIOD
    }

    fn runs_while_held(&self) -> bool {
        true
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        _now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(self.step(tx))
    }
}
