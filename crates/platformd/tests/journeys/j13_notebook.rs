// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! J13 Notebook: a person works in a notebook of SQL, Markdown and Python cells. Each SQL cell is its own statement and the kernel has its own session; cells do not share a session in 0.2. Checkpoint: Sat 01-23.

use super::common::{Step, pending};

#[test]
#[ignore = "NB-2"]
fn s01_a_notebook_is_created() -> Step {
    pending(
        "NB-2",
        "a notebook is created, renamed and listed in the workspace",
    )
}

#[test]
#[ignore = "NB-2"]
fn s02_a_sql_cell_shows_a_table() -> Step {
    pending(
        "NB-2",
        "a SQL cell runs as its own statement and shows a table when the answer has a schema",
    )
}

#[test]
#[ignore = "NB-2, JP-2"]
fn s03_markdown_and_python_cells_run() -> Step {
    pending(
        "NB-2, JP-2",
        "a Python cell runs in its kernel (NB-2) and a Markdown cell renders on the page (JP-2)",
    )
}

#[test]
#[ignore = "NB-2"]
fn s04_autosave_and_versions() -> Step {
    pending(
        "NB-2",
        "autosave keeps an edit; a reload shows it; the versions list has it",
    )
}

#[test]
#[ignore = "NB-2"]
fn s05_outputs_belong_to_the_person() -> Step {
    pending(
        "NB-2",
        "outputs are per person: a second person opening the notebook sees none of the first one's",
    )
}

#[test]
#[ignore = "NB-2"]
fn s06_a_parameter_reaches_the_cells() -> Step {
    pending(
        "NB-2",
        "a parameter set on the notebook is used by a run of it",
    )
}

#[test]
#[ignore = "NB-2"]
fn s07_a_parse_error_shows_on_run() -> Step {
    pending("NB-2", "a cell's parse error is shown when the cell runs")
}

#[test]
#[ignore = "JP-2"]
fn s08_the_git_panel_commits() -> Step {
    pending(
        "JP-2",
        "the Git panel commits the notebook and shows the commit",
    )
}

#[test]
#[ignore = "RT-1"]
fn s09_cells_go_through_the_router() -> Step {
    pending(
        "RT-1",
        "a cell's statement goes through the router and shows in the query history",
    )
}

#[test]
#[ignore = "NB-1"]
fn s10_the_kernel_has_no_other_egress() -> Step {
    pending(
        "NB-1",
        "the kernel runs in a sandbox with no egress beyond the proxy",
    )
}
