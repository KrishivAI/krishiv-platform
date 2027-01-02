// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Krishiv Data Platform access module (O4). Today its route table and the request and answer types (SH1-1: shapes before handlers):
//! a workspace's grants and the organization's (two tables, `grants` and `org_grants`), the role bindings of both,
//! `access:explain` and the shared lists. [`decide::RoleCheck`] is the minimal decision of `platformd serve` (ID1-6a: roles
//! only); [`decision::decide`] is the full decision over what the store read (ID1-6 part 1: grants, teams, roles, ownership, the
//! chain; no I/O), which [`read`] (the store read and batch form) and [`cache`] (rule 8's 5-second cache) wrap, and
//! [`check::DecisionCheck`] serves through the cache for the route kinds it can name as a path (ID1-6 part 3);
//! [`write::grant_write`] is the one writer of `grants` (section 6a); [`grant_routes`] serves a workspace's `…/grants`,
//! [`purge`] deletes a purged securable's, and [`explain`] its `access:explain` (section 4 rule 6); [`org_grant_routes`]
//! serves `/org/grants` and holds the one writer of `org_grants`; [`workspace_admin`] gives the identity
//! module's member routes the same decision under the same locks. [`run_as`] decides whether work may run as a principal
//! (`USE` on a service principal), and [`capabilities`] reports the caller's console pages and creatable kinds in a
//! workspace. [`access_requests`] and [`access_request_routes`] let a person ask for verbs on an object and whoever
//! manages it answer.
//! workspace. [`certification_routes`] marks a table or a view certified or deprecated ([`certifications`]).
//!
//! **One shape for both scopes.** `GET`, `POST` and `DELETE` of `…/grants` take and answer the same types on the
//! workspace and on the organization; `POST` adds the verbs of [`grants::GrantChange`] and `DELETE` removes them, so the
//! share dialog sends only the verbs that differ (section 6a: no level route).

pub mod access_request_routes;
pub mod access_requests;
pub mod cache;
pub mod capabilities;
pub mod certification_routes;
pub mod certifications;
pub mod check;
pub mod decide;
pub mod decision;
pub mod expiry;
pub mod explain;
pub mod foreign;
pub mod grant_read;
pub mod grant_routes;
pub mod grants;
pub mod org_grant_routes;
pub mod policy;
pub mod policy_block_routes;
pub mod policy_routes;
pub mod purge;
pub mod read;
pub mod role_routes;
pub mod roles;
pub mod run_as;
pub mod shared;
pub mod tag_assignment_routes;
pub mod tag_routes;
pub mod tags;
pub mod workspace_admin;
pub mod write;

use krishiv_platform_api::RouteEntry;

/// The module's route entries, which `platformd` adds to the frame's.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    let mut entries = Vec::new();
    entries.extend(grants::entries());
    entries.extend(roles::entries());
    entries.extend(capabilities::entries());
    entries.extend(tags::entries());
    entries.extend(policy_block_routes::entries());
    entries.extend(access_requests::entries());
    entries.extend(certifications::entries());
    entries
}
