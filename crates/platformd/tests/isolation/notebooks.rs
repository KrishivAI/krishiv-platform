// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Notebooks and their kernels.

use super::Class;

/// The public `GET`s of the area, classified.
pub(crate) const CLASSES: &[(&str, Class)] = &[
    (
        "/api/v1/w/{ws}/notebook-sessions/{session}",
        Class::NotInSuite("notebooks: this suite does not mount them yet"),
    ),
    (
        "/api/v1/w/{ws}/notebook-presence/{file}",
        Class::NotInSuite("notebooks: this suite does not mount them yet"),
    ),
    (
        "/api/v1/w/{ws}/kernels",
        Class::NotInSuite("notebooks: this suite does not mount them yet"),
    ),
];
