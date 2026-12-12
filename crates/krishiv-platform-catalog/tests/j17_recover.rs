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

/// An ignored test of a step that is not built, with its reason.
macro_rules! step {
    ($(#[$doc:meta])* $name:ident, $what:literal) => {
        $(#[$doc])*
        #[test]
        #[ignore = $what]
        fn $name() -> Outcome {
            not_built($what)
        }
    };
}

step!(
    /// Step 1: `DROP TABLE` (SQL, Iceberg REST `dropTable`) and `DROP SCHEMA ... CASCADE` are soft: the rows stay
    /// with one `deleted_at` and `deleted_by` for the tree, the names are free at once, the files are untouched.
    j17_1_drop_table_and_schema_soft,
    "C1 draft: deleted_by on the drops, the Iceberg drops passing the caller"
);

/// Step 2: `GET /dropped` lists the schema (with `children`) and the table dropped alone, newest first, with
/// `dropped_by`, `purge_after` and `grants`; a member who is none of owner, admin and dropper sees neither, and gets
/// the same `404` on `:undrop` and `:purge` as for an id that does not exist.
#[test]
#[ignore = "C1 draft: GET /dropped not built"]
fn j17_2_recently_deleted_lists_them() -> Outcome {
    let empty: DroppedList =
        serde_json::from_str(r#"{"items":[],"next_page_token":null,"retention_days":7}"#)?;
    assert_eq!(empty.retention_days, 7);
    not_built("the dropped list over catalogs, schemas and objects")
}

step!(
    /// `within=<catalog>` lists the schemas and their objects (every level), each with the catalog as `within`;
    /// `kind=table&parent=<schema>` finds the tables a `CASCADE` took and those dropped alone, the schema live or
    /// dropped; `name=` finds each drop of a reused name, newest first; a table dropped alone before its schema is a
    /// root with `parent_dropped`.
    j17_2_the_list_filters,
    "C1 draft: the filters of GET /dropped"
);

/// Step 3: `POST /schemas/{sch}:undrop` brings the tree back with its grants as they were: `granted_by`,
/// `granted_at` and the `grant_versions` value are unchanged; the grantee is refused between the drop and the
/// undrop and reads the table after it; a name reused meanwhile answers `409 conflict` and the retry with `as_name`
/// succeeds; a table whose schema is in the trash answers `409 not_ready`.
#[test]
#[ignore = "C1 draft: :undrop routes not built"]
fn j17_3_undrop_restores_grants() -> Outcome {
    let body: UndropRequest = serde_json::from_str(r#"{"as_name":"orders_restored"}"#)?;
    assert_eq!(body.as_name.as_deref(), Some("orders_restored"));
    not_built("the :undrop handlers over Trash::undrop_*")
}

step!(
    /// No grant is added on a securable in the trash, through any writer of `grant_write` (identity's `POST /grants`,
    /// the catalog's `PUT`, SQL, an access request's `:approve`): each answers `404`, so nothing new comes back with
    /// the undrop. (`grant_write` itself: `krishiv-platform-access`, `tests/write.rs`.)
    j17_3_no_grant_is_added_in_the_trash,
    "C1 draft: the grants routes over a securable in the trash"
);

step!(
    /// A grant is revoked on a table in the trash by its owner, by an admin, and by an admin's removal of everything
    /// the grantee holds: the record is `grant.delete`, `DroppedObject.grants` is one lower, and after the undrop
    /// the grantee is still refused. A caller who does not see the row gets `404` and the grant stays.
    j17_3_a_revoke_in_the_trash_stays_after_the_undrop,
    "C1 draft: the grants routes over a securable in the trash"
);

step!(
    /// A `:purge` of a catalog, an `:undrop` of a schema in it, a drop of a table in that and a sweeper run, at once
    /// and 100 times: none ends in a deadlock, and a lock wait past its limit answers the retryable `503`.
    j17_4_the_trash_takes_its_locks_in_one_order,
    "C1 draft: the lock order of :undrop, :purge and the sweeper"
);

step!(
    /// An owner whose create right on the schema was revoked gets `403` on `:undrop`, with and without `as_name`;
    /// an admin does it.
    j17_3_undrop_needs_the_create_right,
    "C1 draft: the create right of :undrop"
);

step!(
    /// `as_name` follows a rename's rules: reserved, `__`, id-shaped, empty and over-long names answer `400`.
    j17_3_undrop_as_name_follows_the_name_rules,
    "C1 draft: as_name through Name::new"
);

step!(
    /// An undrop that would pass the objects per schema or the schemas per catalog answers `403 quota_exceeded` and
    /// restores nothing.
    j17_3_undrop_keeps_the_limits,
    "C1 draft: the limits of :undrop"
);

step!(
    /// Step 4: a workspace admin's `POST /objects/{id}:purge` answers `202`; the row is out of `GET /dropped` and
    /// its `:undrop` is `404` at once; after a sweeper run no `objects`, `grants`, `grant_versions` or (for a
    /// volume) `volume_path` row and no file is left.
    j17_4_purge_one,
    "C1 draft: the :purge handlers and the grants PurgeHook"
);

step!(
    /// `:purge` of a table whose folder purge answers `false` after deleting some files: `:undrop` is `404` from the
    /// answer on, on a node an hour behind too, the row is held, and the next sweeper run finishes it.
    j17_4_a_half_done_purge_is_never_undropped,
    "C1 draft: :purge expiring the row in its own commit"
);

step!(
    /// `:purge` of a schema also takes a table dropped on its own before it, by another owner: the answer, the audit
    /// record and `purge_rows` count it, and no row under the schema is left after the sweeper.
    j17_4_purge_takes_the_whole_subtree,
    "C1 draft: :purge over the subtree"
);

step!(
    /// The owner of a dropped table, and of a schema holding one, gets `403` on `:purge`; the owner of a dropped
    /// view purges it; a member who does not see the row gets `404`.
    j17_4_files_are_an_admins_to_purge,
    "C1 draft: the rights of :purge"
);

step!(
    /// A `:purge` of 51 tables answers `409` and leaves every row undroppable as before; two `:purge`s at once that
    /// pass the stop only together: one answers `409`. 50 tables waiting for one workspace's purge do not hold the
    /// timed run of another organization. Purges the sweeper holds show in the housekeeping status with their
    /// workspace and counts.
    j17_4_the_safety_stop_is_per_workspace,
    "C1 draft: the safety stop of :purge"
);

step!(
    /// Step 5: one audit record each for the drop (`object.drop`, `schema.drop`), the undrop (`schema.undrop`) and
    /// the purge (`object.purge`), with the caller, the securable and the tree's counts; and in the same transaction
    /// one outbox event per root (`object.dropped`, `object.undropped`, `object.purged`). A refused call writes no
    /// event.
    j17_5_every_step_audited_and_evented,
    "C1 draft: audit records and events of drops, undrops and purges"
);

step!(
    /// Step 6: the sweeper (`catalog.trash_purge`, run by `platformd`'s housekeeping) leaves a row dropped 6 days
    /// ago; keeps one dropped 7 days and 30 minutes ago (inside `PURGE_MARGIN`), whose `:undrop` is `404`; and
    /// purges one dropped 7 days and 2 hours ago, by the movable clock.
    j17_6_sweeper_keeps_seven_days,
    "C1 draft: platformd serve registering Trash::purge_work with the grants hook"
);
