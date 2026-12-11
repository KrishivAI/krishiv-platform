// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! Journey J17 "Recover and copy", its recover half (0.2 bundle C1, topic T4 PR CR-1; the copy half is C2's):
//! DROP a table and a schema, find them in Recently deleted, UNDROP with their grants, PURGE one, each step in the
//! audit log, and the sweeper keeps the 7-day period. Draft: each test names one step and is ignored until the
//! routes of `krishiv_platform_catalog::api` are mounted; an ignored test that is run fails with what is missing.

use krishiv_platform_catalog::api::wire::{DroppedList, UndropRequest};

type Outcome = Result<(), Box<dyn std::error::Error>>;

fn not_built(what: &str) -> Outcome {
    Err(format!("C1 not built yet: {what}").into())
}

/// Step 1: `DROP TABLE` (SQL, Iceberg REST `dropTable`) and `DROP SCHEMA ... CASCADE` are soft: the rows stay with
/// one `deleted_at` and `deleted_by` for the tree, the names are free at once, the files are untouched.
#[test]
#[ignore = "C1 draft: deleted_by on the drops not built"]
fn j17_1_drop_table_and_schema_soft() -> Outcome {
    not_built("Trash::drop_* stamping deleted_by; the Iceberg drops passing the caller")
}

/// Step 2: `GET /dropped` lists the schema (with `children`) and the table dropped alone, newest first, with
/// `dropped_by`, `purge_after` and `grants`; `?within=<schema>` lists the schema's tree; another member who is
/// neither owner nor admin sees neither (hidden means absent).
#[test]
#[ignore = "C1 draft: GET /dropped not built"]
fn j17_2_recently_deleted_lists_them() -> Outcome {
    let empty: DroppedList =
        serde_json::from_str(r#"{"items":[],"next_page_token":null,"retention_days":7}"#)?;
    assert_eq!(empty.retention_days, 7);
    not_built("the dropped list over catalogs, schemas and objects")
}

/// Step 3: `POST /schemas/{sch}:undrop` brings the tree back with its grants as they were (same ids, so the same
/// `grants` rows); a grantee reads the table again; a name reused meanwhile answers `409` and the retry with
/// `as_name` succeeds.
#[test]
#[ignore = "C1 draft: :undrop routes not built"]
fn j17_3_undrop_restores_grants() -> Outcome {
    let body: UndropRequest = serde_json::from_str(r#"{"as_name":"orders_restored"}"#)?;
    assert_eq!(body.as_name.as_deref(), Some("orders_restored"));
    not_built("the :undrop handlers over Trash::undrop_*")
}

/// Step 4: `POST /objects/{id}:purge` by the owner deletes the table's rows, its `grants` and `grant_versions` rows
/// (identity's purge hook) and its files (folder purge); a later `:undrop` is `404`; a non-owner gets `403`.
#[test]
#[ignore = "C1 draft: :purge routes and the grants purge hook not built"]
fn j17_4_purge_one() -> Outcome {
    not_built("the :purge handlers and the grants PurgeHook")
}

/// Step 5: the audit log holds one record each for the drop (`object.drop`, `schema.drop`), the undrop
/// (`schema.undrop`) and the purge (`object.purge`), with the caller and the securable.
#[test]
#[ignore = "C1 draft: audit records of drops, undrops and purges not built"]
fn j17_5_every_step_audited() -> Outcome {
    not_built("the audit writer on the drop, undrop and purge paths")
}

/// Step 6: the sweeper (`catalog.trash_purge`, run by `platformd`'s housekeeping) leaves a row dropped 6 days ago
/// and purges one dropped 7 days and 1 hour ago (`PURGE_MARGIN`), by the movable clock.
#[test]
#[ignore = "C1 draft: the trash purge is not wired in platformd"]
fn j17_6_sweeper_keeps_seven_days() -> Outcome {
    not_built("platformd serve registering Trash::purge_work with the grants hook")
}
