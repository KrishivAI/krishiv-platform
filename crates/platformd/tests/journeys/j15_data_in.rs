// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! J15 Data in: a person brings data in by volume, upload and an external Postgres that is registered and browsed (not queried in 0.2). Checkpoint: Sat 01-23.

use super::common::{Step, pending};

#[test]
#[ignore = "DI-1"]
fn s01_a_resumable_upload_survives_a_cut() -> Step {
    pending(
        "DI-1",
        "a volume is created and an upload of a large file resumes after an interruption",
    )
}

#[test]
#[ignore = "DI-1"]
fn s02_the_file_is_readable() -> Step {
    pending(
        "DI-1",
        "the uploaded file is listed in the volume and readable by a statement",
    )
}

#[test]
#[ignore = "CR-1"]
fn s03_the_secret_is_never_returned() -> Step {
    pending(
        "CR-1",
        "a Postgres password is stored in the secrets store and never returned by the API",
    )
}

#[test]
#[ignore = "DI-2"]
fn s04_a_postgres_is_registered() -> Step {
    pending(
        "DI-2",
        "an external Postgres is registered as a foreign catalog",
    )
}

#[test]
#[ignore = "DI-2"]
fn s05_browsing_lists_the_tables() -> Step {
    pending("DI-2", "browsing lists its schemas, tables and columns")
}

#[test]
#[ignore = "DI-2"]
fn s06_statistics_show_row_counts() -> Step {
    pending(
        "DI-2",
        "statistics show the row counts the Postgres reports",
    )
}

#[test]
#[ignore = "DI-2"]
fn s07_describe_shows_the_columns() -> Step {
    pending(
        "DI-2",
        "DESCRIBE of a foreign table shows its columns and types",
    )
}

#[test]
#[ignore = "DI-2"]
fn s08_a_query_is_refused_clearly() -> Step {
    pending(
        "DI-2",
        "a query against a foreign table is refused with the documented not-yet-supported error",
    )
}

#[test]
#[ignore = "DI-2"]
fn s09_a_metric_view_is_created_and_read() -> Step {
    pending("DI-2", "a metric view is created and read")
}

#[test]
#[ignore = "PG-1"]
fn s10_the_pages_show_all_three() -> Step {
    pending(
        "PG-1",
        "the catalog pages show the volume, the foreign catalog and the metric view",
    )
}
