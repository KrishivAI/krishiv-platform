// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! A principal named by kind and id: what a grant's grantee, a member and an owner are on the wire. Here, not in
//! a module crate, because the identity and access modules both answer it and module crates never depend on each
//! other.

use serde::{Deserialize, Serialize};

/// The kinds of principal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PrincipalKind {
    /// A person (`usr_...`).
    Person,
    /// A team of people (`team_...`).
    Team,
    /// A service principal (`sp_...`).
    ServicePrincipal,
    /// An agent's principal.
    Agent,
}

/// A principal by kind and id.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, utoipa::ToSchema)]
pub struct PrincipalRef {
    /// Its kind.
    pub kind: PrincipalKind,
    /// Its id, with the kind's prefix.
    pub id: String,
    /// Its display name, where the answer carries one (a grant's grantee, an owner, a chain link), so a list
    /// shows it without a read per principal; absent where the caller already has it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub name: Option<String>,
}
