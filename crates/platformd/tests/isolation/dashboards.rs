// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Dashboards and saved queries.

use super::Class;

/// The public `GET`s of the area, classified.
pub(crate) const CLASSES: &[(&str, Class)] = &[
    (
        "/api/v1/w/{ws}/saved-queries",
        Class::NotInSuite(
            "dashboards, saved queries and dashboards: the module's `tests/routes.rs` has the two workspaces",
        ),
    ),
    (
        "/api/v1/w/{ws}/saved-queries/{saved_query}",
        Class::NotInSuite(
            "dashboards, saved queries and dashboards: the module's `tests/routes.rs` has the two workspaces",
        ),
    ),
    (
        "/api/v1/w/{ws}/saved-queries/{saved_query}/versions",
        Class::NotInSuite(
            "dashboards, saved queries and dashboards: the module's `tests/routes.rs` has the two workspaces",
        ),
    ),
    (
        "/api/v1/w/{ws}/saved-queries/{saved_query}/versions/{number}",
        Class::NotInSuite(
            "dashboards, saved queries and dashboards: the module's `tests/routes.rs` has the two workspaces",
        ),
    ),
    (
        "/api/v1/w/{ws}/saved-queries/{saved_query}/diff",
        Class::NotInSuite(
            "dashboards, saved queries and dashboards: the module's `tests/routes.rs` has the two workspaces",
        ),
    ),
    (
        "/api/v1/w/{ws}/dashboards",
        Class::NotInSuite(
            "dashboards, saved queries and dashboards: the module's `tests/routes.rs` has the two workspaces",
        ),
    ),
    (
        "/api/v1/w/{ws}/dashboards/{dashboard}",
        Class::NotInSuite(
            "dashboards, saved queries and dashboards: the module's `tests/routes.rs` has the two workspaces",
        ),
    ),
    (
        "/api/v1/w/{ws}/dashboards/{dashboard}/versions",
        Class::NotInSuite(
            "dashboards, saved queries and dashboards: the module's `tests/routes.rs` has the two workspaces",
        ),
    ),
    (
        "/api/v1/w/{ws}/dashboards/{dashboard}/versions/{number}",
        Class::NotInSuite(
            "dashboards, saved queries and dashboards: the module's `tests/routes.rs` has the two workspaces",
        ),
    ),
    (
        "/api/v1/w/{ws}/dashboards/{dashboard}/diff",
        Class::NotInSuite(
            "dashboards, saved queries and dashboards: the module's `tests/routes.rs` has the two workspaces",
        ),
    ),
    (
        "/api/v1/w/{ws}/alerts",
        Class::NotServed("dashboards, alerts: a shape only, until the evaluator is there"),
    ),
    (
        "/api/v1/w/{ws}/alerts/{alert}",
        Class::NotServed("dashboards, alerts: a shape only, until the evaluator is there"),
    ),
    (
        "/api/v1/w/{ws}/alerts/{alert}/evaluations",
        Class::NotServed("dashboards, alerts: a shape only, until the evaluator is there"),
    ),
];
