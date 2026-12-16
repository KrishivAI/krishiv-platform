// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Journey J15 "Data in" (platform 0.2 topic T5): upload a file to a volume, create a table from it, register an
//! external Postgres and query it in place, define a metric view. Draft: one test per step, ignored until its part
//! is built (DI-1 C3: the volume and upload steps; DI-2 C4 and C5: the rest). An ignored test that is run fails
//! with what is missing.

use std::error::Error;

type Outcome = Result<(), Box<dyn Error>>;

fn not_built(what: &str) -> Outcome {
    Err(format!("T5 not built yet: {what}").into())
}

/// J15 step 1 (DI-1 week 1): `POST /volumes/{vol}/files:upload` with a two-part plan, `PUT` each part on its URL,
/// `:complete`: the file lists with its size and a version token; a replay of `:complete` with the same
/// `Idempotency-Key` answers the same body.
#[test]
#[ignore = "T5 DI-1: files routes not mounted"]
fn j15_upload_a_file_to_a_volume() -> Outcome {
    not_built("files:upload, :complete, files list")
}

/// J15 step 1, the console's form (DI-1 week 1): 100 files at once, each its own upload; one aborted leaves no
/// staged bytes after housekeeping and is not billed.
#[test]
#[ignore = "T5 DI-1: files routes not mounted"]
fn j15_a_hundred_uploads_and_an_abort() -> Outcome {
    not_built("files:abort, staging sweep from the route")
}

/// J15 step 2 (DI-1 week 1, with T13's page): `CREATE TABLE ... AS SELECT * FROM read_files('/Volumes/...')` on a
/// compute reads the uploaded file; the catalog sees an ordinary create and commit.
#[test]
#[ignore = "T5 DI-1: needs a compute (real engine) and the files routes"]
fn j15_create_a_table_from_the_uploaded_file() -> Outcome {
    not_built("read of /Volumes paths on a compute")
}

/// D9 phase 2 (DI-1 week 2): a broken upload resumes: `GET /volumes/{vol}/uploads/{handle}` lists the stored
/// parts, the client sends only the rest, `:complete` commits the whole file.
#[test]
#[ignore = "T5 DI-1: resume read not built"]
fn j15_a_broken_upload_resumes() -> Outcome {
    not_built("uploads/{handle} resume read")
}

/// DI-1 week 2: delete with `if_version`, undelete by `:restore` with `file_id`, a move keeps the file id.
#[test]
#[ignore = "T5 DI-1: delete, restore, move not built"]
fn j15_delete_undelete_and_move_keep_the_file() -> Outcome {
    not_built("DELETE files/{path}, :restore, :move")
}

/// DI-1 week 1: a new workspace has `__notebook_outputs`, `__git_repositories` and `__system_logs` in
/// `system.__workspace`, none listed or grantable; the migration makes them for every existing workspace.
#[test]
#[ignore = "T5 DI-1: hidden volumes not made"]
fn every_workspace_has_its_three_hidden_volumes() -> Outcome {
    not_built("creation hook step and migration")
}

/// J15 step 3 (DI-2 C4): register an external Postgres connection (secret from T4's store), a foreign catalog over
/// it, and `SELECT` a table in place.
#[test]
#[ignore = "T5 DI-2: C4 not started"]
fn j15_register_an_external_postgres_and_query_in_place() -> Outcome {
    not_built("C4 connections, foreign catalog postgres")
}

/// J15 step 4 (DI-2 C5): define a metric view over the new table and query a measure by a dimension.
#[test]
#[ignore = "T5 DI-2: C5 not started"]
fn j15_define_and_query_a_metric_view() -> Outcome {
    not_built("C5 metric views")
}
