// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Git copies.

use super::Class;

/// Why none of them is called here.
const UNMOUNTED: &str = "the router of this suite does not mount the Git API; `krishiv-platform-git`'s route tests \
                         ask as another member of the organization and get `404`, and row-level security holds its \
                         tables to the organization";

pub(crate) const CLASSES: &[(&str, Class)] = &[
    ("/api/v1/w/{ws}/git-copies", Class::NotInSuite(UNMOUNTED)),
    (
        "/api/v1/w/{ws}/git-copies/{copy}",
        Class::NotInSuite(UNMOUNTED),
    ),
    (
        "/api/v1/w/{ws}/git-copies/{copy}/operations/{operation}",
        Class::NotInSuite(UNMOUNTED),
    ),
    (
        "/api/v1/w/{ws}/git-copies/{copy}/conflicts/{path}",
        Class::NotInSuite(UNMOUNTED),
    ),
];
