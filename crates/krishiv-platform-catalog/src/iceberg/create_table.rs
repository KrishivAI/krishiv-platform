// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `createTable`: `POST /v1/{prefix}/namespaces/{namespace}/tables`, a managed Iceberg table. The caller needs
//! `CREATE TABLE` on the namespace. The table is staged first ([`store::stage_table`]: its rows, its folder under
//! the workspace's managed root, a new `table-uuid`); a `location` other than that folder is `400`
//! (`KRISHIV_MANAGED_LOCATION_NOT_ALLOWED`).
//!
//! - **`stage-create`:** the stage is committed and the answer is the metadata the table would start with, without
//!   a `metadata-location`; the client's first commit ([`crate::iceberg::commit::route`]) makes it live.
//! - **A plain create** is that first commit at once: the updates of [`create::creation_updates`] run through the
//!   commit path from Iceberg's empty metadata, so the location check, the hooks, the metadata write and the swap
//!   are the commit's own. A first commit that fails removes its stage ([`store::unstage`]), so a retry is not an
//!   `AlreadyExists`; the create runs in a task of its own, so a dropped request does not skip that removal; a
//!   stage left by a failed removal expires. A failure that may have left a metadata file with no
//!   `refused_commits` row (a store failure after the write, an unknown `COMMIT`, a refusal not recorded) keeps
//!   its stage, so housekeeping finds the file and pages.
//!
//! **Not here yet:** external tables (a location inside an external location): in a catalog that is not
//! managed the create is `501` (`IcebergError::NotOffered`) until they are; vended keys in the answer's `config` (CT-T3b).

use axum::Json;
use axum::extract::rejection::{JsonRejection, PathRejection};
use axum::extract::{Path, State};
use axum::response::Response;
use krishiv_platform_api::Caller;
use serde_json::{Map, Value};

use crate::iceberg::address::namespace_from_path;
use crate::iceberg::commit::admission::admit;
use crate::iceberg::commit::create::{self, NewTable};
use crate::iceberg::commit::metadata::TableMetadata;
use crate::iceberg::commit::route::{now_ms, prepare, run, staged_row};
use crate::iceberg::commit::swap::Committer;
use crate::iceberg::commit::updates::{self, Update};
use crate::iceberg::error::IcebergError;
use crate::iceberg::gate::{Kind, Object, Verb};
use crate::iceberg::helpers::{self, PipelineRun};
use crate::iceberg::routes::{
    Asked, Call, Caught, IcebergState, Scope, Want, body, caller, json, open_for, path,
};
use crate::iceberg::store::{self, SchemaRow, StagedTable};
use crate::iceberg::trace::{Act, Subject};
use crate::iceberg::wire::{CreateTableRequest, LoadTableResponse};

pub(crate) async fn create_table(
    State(state): State<IcebergState>,
    Call(support_id): Call,
    caught: Caught,
    names: Result<Path<(String, String)>, PathRejection>,
    request: Result<Json<CreateTableRequest>, JsonRejection>,
) -> Response {
    let support_id = support_id.to_string();
    // A task of its own: a request dropped after the stage's commit cannot stop the first commit's `run` or
    // the `unstage` after it, so a failed create never keeps its stage.
    let task = {
        let (state, support_id) = (state.clone(), support_id.clone());
        tokio::spawn(async move { create(&state, caught, names, request, &support_id).await })
    };
    // A task that panicked leaves the outcome unknown: a `500`.
    let result = task
        .await
        .unwrap_or(Err(IcebergError::Store(sqlx::Error::WorkerCrashed)))
        .map(json);
    state.answer_as(&support_id, result)
}

async fn create(
    state: &IcebergState,
    caught: Caught,
    names: Result<Path<(String, String)>, PathRejection>,
    request: Result<Json<CreateTableRequest>, JsonRejection>,
    support_id: &str,
) -> Result<LoadTableResponse, IcebergError> {
    let (caller, cap) = caller(caught)?;
    let (prefix, namespace) = path(names)?;
    let request = body(request)?;
    let want = Want {
        state,
        support_id,
        act: Act::CreateTable,
        verb: Verb::Create(Kind::Table),
    };
    let scope = open_for(&want, caller, &cap, &prefix).await?;
    let namespace = namespace_from_path(&namespace)?;
    let (scope, schema) = scope.schema_for(&want, &namespace).await?;
    let mut scope = may_create(state, scope, &schema, support_id).await?;
    let root = state
        .commits
        .managed_root(scope.writer.org_id, scope.writer.workspace_id);
    let stage = store::stage_table(
        &mut scope.tx,
        scope.writer,
        &scope.catalog,
        &schema,
        &request.name,
        &root,
        cap.run(),
    )
    .await?;
    if let Some(asked) = &request.location
        && asked.trim_end_matches('/') != stage.location
    {
        return Err(IcebergError::ManagedLocation(stage.location));
    }
    let version = create::format_version(&request.properties)?;
    let table_uuid = stage.table_uuid.to_string();
    let updates = create::creation_updates(
        &NewTable {
            schema: request.schema,
            spec: request.partition_spec,
            order: request.write_order,
            properties: request.properties,
        },
        &table_uuid,
        &stage.location,
    )?;
    if request.stage_create {
        // Step 2's admission, as a plain create gets it in `prepare`: a stage holds the name for its lifetime.
        let flags = state
            .commits
            .recheck(caller.org_id, &Committer::caller(&caller, scope.token()))
            .flags(&mut scope.tx, &[schema.id])
            .await?;
        admit(&flags)?;
        let start = create::empty(version, &table_uuid, &stage.location);
        let metadata = create::finish(updates::apply(&start, &updates, now_ms())?)?;
        scope.tx.commit().await?;
        return Ok(answer(None, metadata.as_map().clone()));
    }
    let (location, metadata) = first_commit(
        state,
        scope,
        &caller,
        &schema,
        &stage,
        (version, &updates),
        support_id,
    )
    .await?;
    Ok(answer(Some(location), metadata.as_map().clone()))
}

/// The scope again when the caller may create a table in `schema` and its catalog takes one; a refusal is recorded.
pub(crate) async fn may_create(
    state: &IcebergState,
    scope: Scope,
    schema: &SchemaRow,
    support_id: &str,
) -> Result<Scope, IcebergError> {
    if let Err(no) = scope.require(
        Verb::Create(Kind::Table),
        Object::Schema {
            catalog: &scope.catalog,
            schema,
        },
        "creating a table here",
    ) {
        let asked = Asked {
            act: Act::CreateTable,
            verb: Verb::Create(Kind::Table),
            subject: Subject::schema(&scope.catalog, schema),
        };
        return Err(scope.refused(state, support_id, &asked, no).await);
    }
    if scope.catalog.read_only() {
        return Err(IcebergError::ReadOnlyCatalog);
    }
    if scope.catalog.kind != "managed" {
        return Err(IcebergError::NotOffered(
            "creating a table in a catalog that is not managed",
        ));
    }
    Ok(scope)
}

/// Commits the stage and runs its first commit, which makes the table live. A first commit that fails removes the
/// stage, unless it may have left a file that nothing records.
pub(crate) async fn first_commit(
    state: &IcebergState,
    mut scope: Scope,
    caller: &Caller,
    schema: &SchemaRow,
    stage: &StagedTable,
    (version, updates): (i64, &[Update]),
    support_id: &str,
) -> Result<(String, TableMetadata), IcebergError> {
    let row = staged_row(schema, stage);
    let step = prepare(state, &mut scope, caller, schema, row, Some(stage.clone())).await?;
    let workspace_id = scope.writer.workspace_id;
    let of_run = scope.run().cloned();
    scope.tx.commit().await?;
    match run(state, step, &[], updates, Some(version), support_id).await {
        Ok(made) => Ok(made),
        Err(failed) => {
            // A file that no `refused_commits` row names keeps its stage: the stage expires into housekeeping,
            // which pages for it. Removing it would leave the file in a folder no row names.
            if !failed.unrecorded_file {
                unstage(state, caller, workspace_id, stage.id, of_run.as_ref()).await;
            }
            Err(failed.error)
        }
    }
}

/// Removes the stage of a create whose first commit failed and left no unrecorded file; a failure here leaves it
/// to expire. `of_run` is the run of a pipeline that made it, if one did.
pub(crate) async fn unstage(
    state: &IcebergState,
    caller: &Caller,
    workspace_id: uuid::Uuid,
    id: uuid::Uuid,
    of_run: Option<&PipelineRun>,
) {
    let Ok(mut tx) = state.store.workspace(caller.org_id, workspace_id).await else {
        return;
    };
    if helpers::open(&mut tx, of_run).await.is_err() {
        return;
    }
    if store::unstage(&mut tx, id).await.is_ok() {
        let _ = tx.commit().await;
    }
}

fn answer(metadata_location: Option<String>, metadata: Map<String, Value>) -> LoadTableResponse {
    LoadTableResponse {
        metadata_location,
        metadata: Value::Object(metadata),
        config: Map::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_create_request_needs_only_its_name_and_schema() -> Result<(), serde_json::Error> {
        let request: CreateTableRequest =
            serde_json::from_str(r#"{"name": "t", "schema": {"type": "struct", "fields": []}}"#)?;
        assert!(!request.stage_create);
        assert_eq!(request.location, None);
        assert!(request.properties.is_empty());
        Ok(())
    }
}
