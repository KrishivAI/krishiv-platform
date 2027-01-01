// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The authenticated caller of a request, as the frame's later layers read it.
//!
//! The authentication layer (identity's rows, ID0-1 and ID1-x) inserts a [`Caller`] into the request's
//! extensions; a request without one has no principal (sign-in, `/api/v1/version`). The idempotency middleware
//! keys its rows by it.

use std::sync::Arc;

use krishiv_platform_types::TokenId;
use uuid::Uuid;

/// The request's session is restricted (an `enrol` session inside the enrolment window). The authentication layer
/// inserts it beside the [`Caller`]; the router then answers a [`crate::Stage::Full`] route `403` with class
/// [`crate::SECOND_FACTOR_REQUIRED`] and removes the [`Caller`] on a public route (a restricted session counts as
/// none there).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Restricted;

/// Who sent a request: the organization of its session or token and its principal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Caller {
    /// The organization (never taken from the path).
    pub org_id: Uuid,
    /// The person or service principal.
    pub principal_id: Uuid,
}

/// The bearer token a request was sent with: the authentication layer inserts it beside the [`Caller`] for a token,
/// never for a console session. A write that rechecks its caller inside its own transaction (an Iceberg commit's step
/// 7) reads it to see a token revoked or expired after the request was let in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CallerToken(pub TokenId);

/// What a signed-in request came through: the authentication layer inserts it beside the [`Caller`], and an audit
/// record names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CallerClient {
    /// A console session.
    Console,
    /// A token of the command line.
    Cli,
    /// Any other token.
    Api,
}

/// The console session a request was sent in: the authentication layer inserts it beside the [`Caller`], never for
/// a token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallerSession(pub Uuid);

/// The [`Caller`] is a service identity, not a person: the authentication layer inserts it beside the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallerService;

/// The class of the `403` a bearer token gets when its [`TokenCap`] does not cover a route (never widen them).
pub const TOKEN_SCOPE: &str = "KRISHIV_TOKEN_SCOPE";

/// A bearer token's scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapScope {
    /// `GET`s, and running and cancelling statements in a session that only reads.
    Read,
    /// `read`, and starting job runs (`run` on a `job`).
    Run,
    /// All the holder may.
    Write,
}

/// What caps a request sent with a bearer token: the authentication layer inserts it beside the [`Caller`] for a
/// token, never for a console session (which has its holder's grants). The access gate applies it before the
/// `AccessCheck` (krishiv-platform-api) runs, so no checker can forget it (Fable 6f0e991 P2 on identity's ID1-3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenCap {
    /// The token's scope.
    pub scope: CapScope,
    /// The workspaces the token is limited to; empty for every workspace of its holder.
    pub workspaces: Arc<[Uuid]>,
}
