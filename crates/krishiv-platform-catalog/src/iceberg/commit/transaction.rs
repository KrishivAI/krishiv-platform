// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `commitTransaction`: `POST /v1/{prefix}/transactions/commit`, one commit to several live tables of a catalog, all
//! or nothing.
//!
//! The steps are those of one table's commit ([`super::route`]). Steps 1 and 2 resolve and admit every table in one
//! transaction, so one refusal refuses all before any file is read. Steps 3 to 6 take the tables one after another
//! under the bounds of one request (`Budget`), and the quotas are asked again of what the tables add together. Step
//! 6a writes the metadata files at once, and one swap moves every pointer in one database transaction. A table with
//! requirements and no updates is locked and compared in that transaction too, so what the request relied on holds at
//! the moment it commits.

use std::collections::BTreeSet;
use std::time::Instant;

use axum::Json;
use axum::extract::rejection::{JsonRejection, PathRejection};
use axum::extract::{Path, State};
use axum::response::Response;
use krishiv_platform_telemetry::metrics::iceberg_commit_conflict;

use crate::api::wire::dotted;
use crate::iceberg::address::levels_of_table;
use crate::iceberg::commit::hooks::quota_of_all;
use crate::iceberg::commit::requirements::Requirement;
use crate::iceberg::commit::route::{Budget, Built, build, defect, land, resolve_in};
use crate::iceberg::commit::swap::{Commit, Unchanged};
use crate::iceberg::commit::updates::Update;
use crate::iceberg::error::IcebergError;
use crate::iceberg::gate::Verb;
use crate::iceberg::routes::{
    Call, Caught, IcebergState, Want, body, caller, no_content, open_for, path,
};
use crate::iceberg::trace::Act;
use crate::iceberg::wire::{CommitTableRequest, CommitTransactionRequest};

/// A request names at most this many tables: its swap holds a lock on each until all are done.
pub const MAX_TABLES: usize = 20;

pub(crate) async fn commit_transaction(
    State(state): State<IcebergState>,
    Call(support_id): Call,
    caught: Caught,
    prefix: Result<Path<String>, PathRejection>,
    request: Result<Json<CommitTransactionRequest>, JsonRejection>,
) -> Response {
    let support_id = support_id.to_string();
    let result = commit(&state, caught, prefix, request, &support_id)
        .await
        .map(|()| no_content());
    if result.as_ref().is_err_and(IcebergError::is_conflict) {
        iceberg_commit_conflict();
    }
    state.answer_as(&support_id, result)
}

/// One table's part of the request, read.
struct Change {
    namespace: String,
    name: String,
    requirements: Vec<Requirement>,
    updates: Vec<Update>,
}

impl Change {
    fn read(change: CommitTableRequest) -> Result<Self, IcebergError> {
        let Some(table) = change.identifier else {
            return Err(IcebergError::BadRequest(
                "a table change has no `identifier`".to_owned(),
            ));
        };
        let namespace = levels_of_table(&table.namespace, &table.name)?;
        let updates = change
            .updates
            .into_iter()
            .map(Update::from_value)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| {
                IcebergError::from(e).in_table(&dotted(&[namespace.clone(), table.name.clone()]))
            })?;
        Ok(Self {
            namespace,
            name: table.name,
            requirements: change.requirements,
            updates,
        })
    }
}

/// The request's tables, or why it is none the catalog takes. It reads nothing but the request.
fn changes(request: CommitTransactionRequest) -> Result<Vec<Change>, IcebergError> {
    let asked = request.table_changes.len();
    if asked == 0 {
        return Err(IcebergError::BadRequest(
            "`table-changes` names no table".to_owned(),
        ));
    }
    if asked > MAX_TABLES {
        return Err(IcebergError::BadRequest(format!(
            "`table-changes` names {asked} tables, above the bound of {MAX_TABLES}"
        )));
    }
    let changes = request
        .table_changes
        .into_iter()
        .map(Change::read)
        .collect::<Result<Vec<_>, _>>()?;
    let mut seen = BTreeSet::new();
    for Change {
        namespace, name, ..
    } in &changes
    {
        if !seen.insert((namespace, name)) {
            return Err(twice(&dotted(&[namespace.clone(), name.clone()])));
        }
    }
    Ok(changes)
}

fn twice(table: &str) -> IcebergError {
    IcebergError::BadRequest(format!("the table `{table}` is named twice"))
}

async fn commit(
    state: &IcebergState,
    caught: Caught,
    prefix: Result<Path<String>, PathRejection>,
    request: Result<Json<CommitTransactionRequest>, JsonRejection>,
    support_id: &str,
) -> Result<(), IcebergError> {
    let (caller, cap) = caller(caught)?;
    let prefix = path(prefix)?;
    let changes = changes(body(request)?)?;

    let want = Want {
        state,
        support_id,
        act: Act::CommitTable,
        verb: Verb::Write,
    };
    let mut scope = open_for(&want, caller, &cap, &prefix).await?;
    let mut steps = Vec::with_capacity(changes.len());
    let mut ids = BTreeSet::new();
    for change in &changes {
        // The name as the client gave it: a table it may not see reads as one that is not there.
        let asked = dotted(&[
            scope.catalog.name.clone(),
            change.namespace.clone(),
            change.name.clone(),
        ]);
        let (next, step) = resolve_in(&want, scope, &caller, (&change.namespace, &change.name))
            .await
            .map_err(|e| e.in_table(&asked))?;
        scope = next;
        // Two spellings of one name.
        if !ids.insert(step.table.id) {
            return Err(twice(&step.full_name));
        }
        steps.push(step);
    }
    scope.tx.rollback().await?;

    let mut budget = Budget::new(&state.commit_limits);
    let mut unchanged = Vec::new();
    let mut tables = Vec::new();
    let mut files = Vec::new();
    let mut added = Vec::new();
    for (step, change) in steps.iter().zip(&changes) {
        let asked = (change.requirements.as_slice(), change.updates.as_slice());
        let built = build(state, step, asked, None, &mut budget)
            .await
            .map_err(|e| e.in_table(&step.full_name))?;
        match built {
            Built::Same(_) => unchanged.push(Unchanged {
                table_id: step.table.id,
                schema_id: step.table.schema_id,
                full_name: step.full_name.clone(),
                base: step
                    .base
                    .clone()
                    .ok_or_else(|| defect("a table without a metadata file is unchanged"))?,
            }),
            Built::New(new) => {
                let new = *new;
                added.push((
                    step.table.schema_id,
                    new.bytes,
                    step.facts.facts.quotas.as_slice(),
                ));
                tables.push(new.swap);
                files.push((new.files, new.file));
            }
        }
    }
    quota_of_all(&added).map_err(IcebergError::from)?;

    // Every step has the same caller and place.
    let Some(first) = steps.first() else {
        return Err(defect("a transaction with no table"));
    };
    let commit = Commit {
        org_id: first.org_id,
        workspace_id: first.workspace_id,
        by: first.by,
        sent: first.sent.clone(),
        branch_id: None,
        compute_member: None,
        run: first.run.clone(),
        support_id: support_id.to_owned(),
        write_started: Instant::now(),
        tables,
        unchanged,
    };
    land(state, first.recheck.clone(), commit, files)
        .await
        .map_err(|failed| failed.error)
}
