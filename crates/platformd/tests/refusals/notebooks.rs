// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Notebooks and their kernels.

use crate::{Area, TestResult, World};

pub(crate) const AREA: Area = Area {
    answers: ANSWERS,
    empty: &[],
    query: |_, _| None,
    body: |_, _| None,
};

/// See [`Area::answers`].
const ANSWERS: &[(&str, [u16; 4])] = &[
    ("create_notebook_session", [400, 400, 404, 400]),
    ("create_notebook_ticket", [400, 400, 404, 400]),
    ("delete_notebook_session", [404, 404, 404, 404]),
    ("get_notebook_presence", [404, 404, 404, 404]),
    ("get_notebook_session", [404, 404, 404, 404]),
    ("list_kernels", [200, 200, 404, 200]),
    ("release_notebook_presence", [404, 404, 404, 404]),
    ("stop_kernel", [404, 404, 404, 404]),
    ("switch_notebook_compute", [400, 400, 404, 400]),
];

/// Makes what the paths of this area name.
pub(crate) async fn fill(w: &mut World) -> TestResult {
    w.name("kernel", "kernel-1");
    w.name("file", "analysis.ipynb");
    Ok(())
}
