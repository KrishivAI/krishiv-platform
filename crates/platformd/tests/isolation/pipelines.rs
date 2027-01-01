// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Pipelines.

use super::Class;

/// The public `GET`s of the area, classified.
pub(crate) const CLASSES: &[(&str, Class)] = &[
    (
        "/api/v1/w/{ws}/datasets/{full_name}/state",
        Class::NotInSuite(
            "pipelines: the module's `tests/dataset_pages.rs` has the two organizations",
        ),
    ),
    (
        "/api/v1/w/{ws}/datasets/{full_name}/refreshes",
        Class::NotInSuite(
            "pipelines: the module's `tests/dataset_pages.rs` has the two organizations",
        ),
    ),
    (
        "/api/v1/w/{ws}/datasets/{full_name}/refreshes/{refresh}",
        Class::NotInSuite(
            "pipelines: the module's `tests/dataset_pages.rs` has the two organizations",
        ),
    ),
    (
        "/api/v1/w/{ws}/datasets/{full_name}/usage",
        Class::NotInSuite(
            "pipelines: the module's `tests/dataset_pages.rs` has the two organizations",
        ),
    ),
    (
        "/api/v1/w/{ws}/pipelines",
        Class::NotInSuite("pipelines: the module's `tests/pipelines.rs` has the two organizations"),
    ),
    (
        "/api/v1/w/{ws}/pipelines/{pipeline}",
        Class::NotInSuite("pipelines: the module's `tests/pipelines.rs` has the two organizations"),
    ),
    (
        "/api/v1/w/{ws}/pipelines/{pipeline}/plan",
        Class::NotInSuite("pipelines: the module's `tests/deploy.rs` has the two organizations"),
    ),
    (
        "/api/v1/w/{ws}/pipelines/{pipeline}/versions",
        Class::NotInSuite("pipelines: the module's `tests/pipelines.rs` has the two organizations"),
    ),
    (
        "/api/v1/w/{ws}/pipelines/{pipeline}/versions/{number}",
        Class::NotInSuite("pipelines: the module's `tests/pipelines.rs` has the two organizations"),
    ),
    (
        "/api/v1/w/{ws}/pipelines/{pipeline}/updates",
        Class::NotInSuite("pipelines: the module's `tests/runs.rs` has the two organizations"),
    ),
    (
        "/api/v1/w/{ws}/pipelines/{pipeline}/updates/{update}",
        Class::NotInSuite("pipelines: the module's `tests/runs.rs` has the two organizations"),
    ),
    (
        "/api/v1/w/{ws}/pipelines/{pipeline}/events",
        Class::NotInSuite("pipelines: the module's `tests/runs.rs` has the two organizations"),
    ),
    (
        "/api/v1/w/{ws}/pipelines/{pipeline}/graph",
        Class::NotInSuite("pipelines: the module's `tests/runs.rs` has the two organizations"),
    ),
    (
        "/api/v1/w/{ws}/pipelines/{pipeline}/triggers",
        Class::NotInSuite("pipelines: the module's `tests/runs.rs` has the two organizations"),
    ),
    (
        "/api/v1/w/{ws}/ingest/streams",
        Class::NotInSuite("pipelines: the module's `tests/runs.rs` has the two workspaces"),
    ),
    (
        "/api/v1/w/{ws}/ingest/streams/{stream}",
        Class::NotInSuite("pipelines: the module's `tests/runs.rs` has the two workspaces"),
    ),
    (
        "/api/v1/w/{ws}/ingest/streams/{stream}/events",
        Class::NotInSuite("pipelines: the module's `tests/runs.rs` has the two workspaces"),
    ),
    (
        "/api/v1/w/{ws}/resync-requests/{resync}",
        Class::NotInSuite("pipelines: the module's `tests/runs.rs` has the two workspaces"),
    ),
];
