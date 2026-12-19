// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What `GET …/me/capabilities` asks about: each console page with the route it stands on, and each kind that can be
//! created directly in a workspace with its create route. The page is open, and the kind creatable, when that route admits the
//! caller; the lists hold no rule of their own.

use krishiv_platform_access::capabilities::{Create, Page};

/// The console's workspace pages in menu order; a page without a route is not in this release.
pub(crate) const PAGES: &[Page] = &[
    ("home", Some(&krishiv_platform_api::home::GET_HOME)),
    (
        "catalog",
        Some(&krishiv_platform_catalog::api::routes::CATALOGS),
    ),
    ("sql", Some(&krishiv_platform_computes::statement_api::RUN)),
    ("files", None),
    ("jobs", None),
    ("pipelines", None),
    (
        "computes",
        Some(&krishiv_platform_computes::compute_api::LIST),
    ),
    (
        "queries",
        Some(&krishiv_platform_records::queries::LIST_QUERIES),
    ),
    ("access", Some(&krishiv_platform_access::roles::BINDINGS)),
    ("audit", None),
    ("usage", Some(&krishiv_platform_api::usage::GET_USAGE)),
    (
        "settings",
        Some(&krishiv_platform_identity::tenancy::SETTING_PUT),
    ),
];

/// The kinds created directly in a workspace.
pub(crate) const CREATES: &[Create] =
    &[("compute", &krishiv_platform_computes::compute_api::CREATE)];
