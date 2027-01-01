// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A bearer token's cap on the Iceberg routes (never widen them).
//!
//! The Iceberg routes are not entries of the API's route table, so the frame's access gate
//! (`krishiv_platform_api::access`), which applies a [`TokenCap`] before its checker, never runs for them. The
//! routes apply it here instead, before and beside the [`crate::iceberg::gate::Gate`], so no gate implementation can
//! forget it:
//! - **Workspace limit.** A workspace outside the token's list is answered as one the caller does not see: an
//!   absent warehouse (hidden means absent), whatever the holder's grants there.
//! - **Scope.** A `read` token (and a `run` token: no job runs through this surface) holds only `USE` and `READ`;
//!   every other verb is refused with `403` before the holder's grants are asked, so a commit, a create, a drop or a
//!   rename never starts. A `write` token holds all its holder may.
//!
//! A console session carries no cap (the frame drops cookies under the Iceberg root), and neither does a
//! request whose authentication layer inserted none.

use std::net::IpAddr;
use std::sync::Arc;

use krishiv_platform_api::{CallerToken, CapScope, TokenCap};
use krishiv_platform_store::records::audit::Client;
use krishiv_platform_types::{ComputeId, JobId, RunId, StatementId};
use uuid::Uuid;

use crate::iceberg::gate::Verb;

/// The work of a compute that a call was made for, for its audit records. The layer that decides who a compute's call
/// acts for puts it in the request; a call of any other client has none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CalledFor {
    /// The compute that made the call.
    pub compute: Option<ComputeId>,
    /// What ran there; `None` when more than one piece of work was open and the call may be of any.
    pub work: Option<OpenWork>,
}

/// One piece of open work on a compute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenWork {
    /// A statement.
    Statement(StatementId),
    /// A run of a job.
    Run {
        /// The job.
        job: JobId,
        /// The run.
        run: RunId,
    },
}

/// How a request was sent, for its audit records: the client, the address it came from, its user agent and the work it
/// was made for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sent {
    /// The client the call came through; `None` when the authentication layer named none.
    pub client: Option<Client>,
    /// The address the call came from.
    pub address: Option<IpAddr>,
    /// The call's `User-Agent`.
    pub user_agent: Option<Arc<str>>,
    /// The work of a compute that the call was made for.
    pub called_for: Option<CalledFor>,
}

/// The cap of one request, and the token it came with (both `None` for a caller with its holder's grants), with how
/// it was sent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cap {
    cap: Option<TokenCap>,
    token: Option<CallerToken>,
    sent: Sent,
}

impl Cap {
    /// The cap a token carries, or none.
    #[must_use]
    pub fn new(cap: Option<TokenCap>) -> Self {
        Self {
            cap,
            token: None,
            sent: Sent::default(),
        }
    }

    /// The same cap, sent with `token` (the commit's recheck sees it revoked).
    #[must_use]
    pub fn with_token(self, token: Option<CallerToken>) -> Self {
        Self { token, ..self }
    }

    /// The token the request was sent with; `None` for a session.
    #[must_use]
    pub fn token(&self) -> Option<CallerToken> {
        self.token
    }

    /// The same cap, of a request sent as `sent` says.
    #[must_use]
    pub fn with_sent(self, sent: Sent) -> Self {
        Self { sent, ..self }
    }

    /// How the request was sent.
    #[must_use]
    pub const fn sent(&self) -> &Sent {
        &self.sent
    }

    /// Whether the cap lets the caller into the workspace at all.
    #[must_use]
    pub fn admits(&self, workspace_id: Uuid) -> bool {
        self.cap
            .as_ref()
            .is_none_or(|t| t.workspaces.is_empty() || t.workspaces.contains(&workspace_id))
    }

    /// Whether the cap's scope covers `verb` (the holder's grants are asked separately).
    #[must_use]
    pub fn covers(&self, verb: Verb) -> bool {
        match self.cap.as_ref().map(|t| t.scope) {
            None | Some(CapScope::Write) => true,
            Some(CapScope::Read | CapScope::Run) => matches!(verb, Verb::Use | Verb::Read),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::iceberg::gate::Kind;

    const ALL: [Verb; 6] = [
        Verb::Use,
        Verb::Read,
        Verb::Write,
        Verb::Create(Kind::Schema),
        Verb::Create(Kind::Table),
        Verb::Manage,
    ];

    fn token(scope: CapScope, workspaces: &[Uuid]) -> Cap {
        Cap::new(Some(TokenCap {
            scope,
            workspaces: Arc::from(workspaces),
        }))
    }

    #[test]
    fn no_cap_covers_everything_everywhere() {
        let cap = Cap::default();
        assert!(cap.admits(Uuid::new_v4()));
        assert!(ALL.iter().all(|v| cap.covers(*v)));
    }

    #[test]
    fn a_write_token_covers_every_verb() {
        let cap = token(CapScope::Write, &[]);
        assert!(ALL.iter().all(|v| cap.covers(*v)));
    }

    #[test]
    fn read_and_run_tokens_cover_use_and_read_only() {
        for scope in [CapScope::Read, CapScope::Run] {
            let cap = token(scope, &[]);
            let covered: Vec<Verb> = ALL.into_iter().filter(|v| cap.covers(*v)).collect();
            assert_eq!(covered, [Verb::Use, Verb::Read], "{scope:?}");
        }
    }

    #[test]
    fn a_workspace_limit_admits_only_its_workspaces() {
        let (mine, other) = (Uuid::new_v4(), Uuid::new_v4());
        let cap = token(CapScope::Write, &[mine]);
        assert!(cap.admits(mine));
        assert!(!cap.admits(other));
        assert!(token(CapScope::Read, &[]).admits(other));
    }
}
