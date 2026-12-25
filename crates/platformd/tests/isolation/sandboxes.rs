// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Sandboxes.

use super::Class;

/// The public `GET`s of the area, classified.
pub(crate) const CLASSES: &[(&str, Class)] = &[
    (
        "/api/v1/w/{ws}/sandboxes",
        Class::NotInSuite(
            "sandboxes, the sandbox list (platformd's `sandboxes_mount`): this suite's router state does not hold \
             the sandbox API; the sandboxes crate's API tests ask for another workspace's sandbox",
        ),
    ),
    (
        "/api/v1/w/{ws}/sandboxes/{sandbox}",
        Class::NotInSuite(
            "sandboxes, one sandbox (platformd's `sandboxes_mount`): this suite's router state does not hold \
             the sandbox API; the sandboxes crate's API tests ask for another workspace's sandbox",
        ),
    ),
];
