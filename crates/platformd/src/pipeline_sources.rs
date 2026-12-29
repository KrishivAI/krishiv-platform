// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! [`CatalogSources`]: what a pipeline's datasets read, resolved in the platform's catalog, with the rights and the
//! row filters and column masks checked. What cannot be checked is refused: a read that is neither a dataset of the
//! pipeline nor a catalog table (a view, a path), and a connection.
//! `serve` gives it to the pipelines together with their `Engine` and `Tables`.

#![cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "PL-DEPLOY: serve wires it once the pipelines have their Engine"
    )
)]

use std::collections::BTreeSet;

use krishiv_platform_access::policy::dependents::share_locations;
use krishiv_platform_api::Caller;
use krishiv_platform_catalog::iceberg::error::IcebergError;
use krishiv_platform_catalog::iceberg::gate::{Kind, Object, Verb, View};
use krishiv_platform_catalog::iceberg::named::{
    Named, Occupant, hold_object, named, refusal, sight,
};
use krishiv_platform_catalog::iceberg::routes::IcebergState;
use krishiv_platform_pipelines::rewrite::TableName;
use krishiv_platform_pipelines::seams::{
    DatasetClass, DatasetKind, DryRun, Member, SeamFuture, Source, Sources, Subject, UsedName,
};
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{ApiError, ErrorCode};
use uuid::Uuid;

/// A source has a row filter or a column mask.
const FILTERED: &str = "KRISHIV_PIPELINE_SOURCE_FILTERED";
/// A source is not a table that the platform can check.
const UNSUPPORTED: &str = "KRISHIV_PIPELINE_SOURCE_UNSUPPORTED";

/// The catalog's tables, as the sources of pipelines.
pub(crate) struct CatalogSources {
    state: IcebergState,
}

impl CatalogSources {
    pub(crate) fn new(state: IcebergState) -> Self {
        Self { state }
    }

    /// Every source of `run`, with the rights of `caller`.
    async fn sources(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        subject: &Subject,
        run: &DryRun,
    ) -> Result<Vec<Source>, ApiError> {
        let view = self.view(caller, subject).await?;
        let mut sources = BTreeSet::new();
        // A removed dataset reads nothing any more.
        let kept = run
            .members
            .iter()
            .filter(|m| m.class != DatasetClass::Removed);
        for member in kept {
            if !member.connections.is_empty() {
                return Err(unsupported(format!(
                    "`{}` uses a connection. A pipeline reads and writes catalog tables only.",
                    member.name
                )));
            }
            if member.has_table() {
                may_fill(tx, view.as_ref(), &member.name).await?;
            }
            for read in member.reads.iter().filter(|r| !of_run(&run.members, r)) {
                let (source, _) = self
                    .source(tx, caller, subject, view.as_ref(), &member.name, read)
                    .await?;
                sources.insert(source);
            }
        }
        Ok(sources.into_iter().collect())
    }

    async fn view(&self, caller: &Caller, subject: &Subject) -> Result<Box<dyn View>, ApiError> {
        sight(&self.state, caller, subject.workspace_id)
            .await
            .map_err(refusal)?
            .ok_or_else(|| {
                ApiError::new(
                    ErrorCode::PermissionDenied,
                    "No access to the pipeline's workspace.",
                )
            })
    }

    /// The table of `name`, which `caller` may read as it is.
    async fn source(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        subject: &Subject,
        view: &dyn View,
        dataset: &str,
        name: &str,
    ) -> Result<(Source, Uuid), ApiError> {
        let found = look(tx, name).await?;
        if let Some(Named {
            occupant: Some(Occupant::View(_)),
            ..
        }) = found
        {
            return Err(unsupported(format!(
                "`{name}` is a view. A pipeline reads tables only."
            )));
        }
        let Some((found, table)) = found
            .as_ref()
            .and_then(|n| n.seen_table(view).map(|table| (n, table)))
        else {
            return Err(not_found(name));
        };
        let object = Object::Table {
            catalog: &found.catalog,
            schema: &found.schema,
            table,
        };
        if !view.may(Verb::Read, object) {
            return Err(denied(format!("No right to read `{name}`.")));
        }
        let policies = self
            .state
            .gate
            .policed(tx, caller, subject.workspace_id, object)
            .await
            .map_err(refusal)?;
        if !policies.is_empty() {
            return Err(ApiError::new(
                ErrorCode::PermissionDenied,
                format!(
                    "`{name}` has a row filter or a column mask, and the pipeline's copy of it would have none."
                ),
            )
            .with_class(FILTERED, None));
        }
        let source = Source {
            dataset: dataset.to_owned(),
            table_id: Some(table.id),
            name: name.to_owned(),
            path: Some(table.location.clone()),
            policy_version: table.policy_version,
            connection_id: None,
        };
        Ok((source, table.id))
    }

    /// Locks what `sources` name, and checks them again with the rights of the pipeline's owner.
    async fn held(
        &self,
        tx: &mut TenantTx,
        subject: &Subject,
        sources: &[Source],
    ) -> Result<(), ApiError> {
        share_locations(tx).await?;
        let owner = owner(subject);
        let view = self.view(&owner, subject).await?;
        let mut sources: Vec<&Source> = sources.iter().collect();
        sources.sort_by_key(|source| source.table_id);
        for source in sources {
            let Some(table_id) = source.table_id else {
                return Err(unsupported(format!(
                    "`{}` is not a catalog table.",
                    source.name
                )));
            };
            let held = hold_object(&mut *tx, table_id)
                .await
                .map_err(|e| refusal(IcebergError::Store(e)))?;
            let (_, now) = self
                .source(
                    tx,
                    &owner,
                    subject,
                    view.as_ref(),
                    &source.dataset,
                    &source.name,
                )
                .await?;
            if !held || now != table_id {
                return Err(not_found(&source.name));
            }
        }
        Ok(())
    }
}

/// Refuses a dataset whose table `view` may not write, or may not create when there is none.
async fn may_fill(tx: &mut TenantTx, view: &dyn View, dataset: &str) -> Result<(), ApiError> {
    let Some(found) = look(tx, dataset).await? else {
        return Err(not_found(dataset));
    };
    let allowed = match &found.occupant {
        Some(Occupant::Table(table)) => view.may(
            Verb::Write,
            Object::Table {
                catalog: &found.catalog,
                schema: &found.schema,
                table,
            },
        ),
        // Whether the name is free is the question of `Tables::taken`.
        Some(Occupant::View(_)) => true,
        None => view.may(
            Verb::Create(Kind::Table),
            Object::Schema {
                catalog: &found.catalog,
                schema: &found.schema,
            },
        ),
    };
    if allowed {
        Ok(())
    } else {
        Err(denied(format!("No right to fill `{dataset}`.")))
    }
}

/// Whether `read` is another dataset of the pipeline, in full or by its own name. A removed dataset is none of it any
/// more, and a sink cannot be read: such a name is a catalog table's, whose rights are checked.
fn of_run(members: &[Member], read: &str) -> bool {
    let readable = |member: &&Member| {
        member.has_table()
            || (member.kind == DatasetKind::TemporaryView && member.class != DatasetClass::Removed)
    };
    members.iter().filter(readable).any(|member| {
        member.name == read || (!read.contains('.') && member.name.rsplit('.').next() == Some(read))
    })
}

async fn look(tx: &mut TenantTx, name: &str) -> Result<Option<Named>, ApiError> {
    let Some(full) = TableName::parse(name) else {
        return Err(unsupported(format!(
            "`{name}` is not a catalog table by its full name, `catalog.schema.table`."
        )));
    };
    named(&mut *tx, [&full.catalog, &full.schema, &full.table])
        .await
        .map_err(|e| refusal(IcebergError::Store(e)))
}

fn owner(subject: &Subject) -> Caller {
    Caller {
        org_id: subject.org_id,
        principal_id: subject.owner,
    }
}

fn not_found(name: &str) -> ApiError {
    ApiError::new(ErrorCode::NotFound, format!("`{name}` was not found."))
}

fn denied(message: String) -> ApiError {
    ApiError::new(ErrorCode::PermissionDenied, message)
}

fn unsupported(message: String) -> ApiError {
    ApiError::new(ErrorCode::InvalidRequest, message).with_class(UNSUPPORTED, None)
}

impl Sources for CatalogSources {
    fn resolve<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        subject: &'a Subject,
        run: &'a DryRun,
    ) -> SeamFuture<'a, Vec<Source>> {
        Box::pin(self.sources(tx, caller, subject, run))
    }

    fn hold<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        subject: &'a Subject,
        sources: &'a [Source],
    ) -> SeamFuture<'a, ()> {
        Box::pin(self.held(tx, subject, sources))
    }

    fn resolve_for_run<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        subject: &'a Subject,
        run: &'a DryRun,
    ) -> SeamFuture<'a, Vec<Source>> {
        Box::pin(async move { self.sources(tx, &owner(subject), subject, run).await })
    }

    /// None: a view is refused as a source.
    fn used_names<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _subject: &'a Subject,
        _run: &'a DryRun,
    ) -> SeamFuture<'a, Vec<UsedName>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}
