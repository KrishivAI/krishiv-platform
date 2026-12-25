// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! J24 Table from a file: a person makes a table from a file in a volume and then adds a second file's rows to it.
//! Needs the load route (WR1-e2 part 2) and a way to create the volume the file is in.

use super::common::{Step, pending};

#[test]
#[ignore = "WR1-e2 part 2"]
fn s01_the_preview_reads_a_file() -> Step {
    pending(
        "WR1-e2 part 2",
        "a preview of a CSV file in a volume answers its columns, their types and its first rows",
    )
}

#[test]
#[ignore = "WR1-e2 part 2"]
fn s02_a_value_that_does_not_fit_is_named() -> Step {
    pending(
        "WR1-e2 part 2",
        "a preview whose column holds a value that does not fit its type gives an example of it",
    )
}

#[test]
#[ignore = "WR1-e2 part 2"]
fn s03_a_load_creates_the_table() -> Step {
    pending(
        "WR1-e2 part 2",
        "a load creates the table with the file's rows and leaves one commit in its history",
    )
}

#[test]
#[ignore = "WR1-e2 part 2"]
fn s04_a_load_appends_by_column_name() -> Step {
    pending(
        "WR1-e2 part 2",
        "a second load adds rows to the table, matched by column name",
    )
}

#[test]
#[ignore = "WR1-e2 part 2"]
fn s05_a_changed_file_is_not_loaded() -> Step {
    pending(
        "WR1-e2 part 2",
        "a load of a file that changed after its preview is refused and writes nothing",
    )
}

#[test]
#[ignore = "WR1-e2 part 2"]
fn s06_the_console_loads_a_file() -> Step {
    pending(
        "WR1-e2 part 2",
        "the console leads from New and from a volume's file row to Table from a file and opens the new table",
    )
}
