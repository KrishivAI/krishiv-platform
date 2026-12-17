// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! J17 Recover and branch: a person drops a table and gets it back, then branches a large table for an experiment
//! without copying it. Steps 1 to 5 need CR-1 (UNDROP over soft delete), steps 6 to 10 need CR-2 (zero-copy branches),
//! the CLI and the catalog UI. Checkpoint: Sat 01-16.

use super::common::{Step, pending};

#[test]
#[ignore = "CR-1: soft delete and SHOW ... DROPPED"]
fn s01_a_dropped_table_is_listed_as_dropped_with_its_id() -> Step {
    pending(
        "CR-1",
        "DROP TABLE; SHOW TABLES DROPPED lists it with an id and the dropper",
    )
}

#[test]
#[ignore = "CR-1: UNDROP ... WITH ID (engine UNDROP-SQL1, merged)"]
fn s02_undrop_with_the_id_brings_back_data_and_grants() -> Step {
    pending(
        "CR-1",
        "UNDROP TABLE ... WITH ID; the rows read back equal; the grants of before the drop are back",
    )
}

#[test]
#[ignore = "CR-1: a name taken after the drop"]
fn s03_undrop_onto_a_name_that_was_reused_is_refused_naming_the_conflict() -> Step {
    pending(
        "CR-1",
        "create a table of the dropped name, UNDROP the old one: the documented error, nothing changed",
    )
}

#[test]
#[ignore = "CR-1: PURGE and the audit trail"]
fn s04_purge_removes_the_table_for_good_and_the_audit_says_who() -> Step {
    pending(
        "CR-1",
        "PURGE; UNDROP now fails; the audit log has the purge with the actor",
    )
}

#[test]
#[ignore = "CR-1: the retention sweeper"]
fn s05_the_sweeper_purges_a_dropped_table_after_its_retention() -> Step {
    pending(
        "CR-1",
        "with the retention at 1 s the sweeper purges the table and its objects leave the bucket",
    )
}

#[test]
#[ignore = "CR-2: zero-copy table branches"]
fn s06_a_branch_of_a_large_table_is_created_in_under_five_seconds() -> Step {
    pending(
        "CR-2",
        "branch a multi-GB table; the call returns in under 5 s; storage in the bucket grows by metadata only",
    )
}

#[test]
#[ignore = "CR-2: writes on a branch"]
fn s07_a_write_on_the_branch_leaves_the_main_table_untouched() -> Step {
    pending(
        "CR-2",
        "INSERT into the branch; main reads the old rows; storage grew by the written bytes only",
    )
}

#[test]
#[ignore = "cli: krishiv branch create, list and delete (cli branches)"]
fn s08_the_cli_creates_lists_and_deletes_a_branch() -> Step {
    pending(
        "cli",
        "krishiv branch create/list/delete against the stack; the list shows the branch and its base snapshot",
    )
}

#[test]
#[ignore = "ui-catalog: the branch and dropped-tables views (T13)"]
fn s09_the_catalog_page_shows_dropped_tables_and_branches() -> Step {
    pending(
        "T13",
        "the catalog page lists a dropped table with Restore and a branch with its base; Restore works",
    )
}

#[test]
#[ignore = "CR-2: deleting a branch"]
fn s10_deleting_a_branch_frees_what_only_it_wrote() -> Step {
    pending(
        "CR-2",
        "delete the branch; its own objects leave the bucket, the shared ones stay, main reads the same",
    )
}
