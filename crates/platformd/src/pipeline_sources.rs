// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! [`CatalogSources`]: what a pipeline's datasets read, resolved in the platform's catalog, with the rights and the
//! row filters and column masks checked: a source has none, whoever they except. A dataset may also read a `PostgreSQL`
//! database or a Kafka cluster through a connection: whoever deploys, and the pipeline's owner, need `USE` on it, and
//! the organization admin role gives none here. What cannot be checked is refused: a read that is neither a dataset of
//! the pipeline nor a catalog table (a view, a path), and a sink that writes through a connection.
//! `serve` gives it to the pipelines together with their `Engine` and `Tables`.

use std::collections::BTreeSet;

use krishiv_platform_access::policy::dependents::share_locations;
use krishiv_platform_api::{Caller, store_cause};
use krishiv_platform_catalog::connections::store::{self as rows, ConnectionRow};
use krishiv_platform_catalog::connections::{ConnectionRights as _, Right};
use krishiv_platform_catalog::context::store::Tenant;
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
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::names::name_key;
use krishiv_platform_types::{ApiError, ErrorCode};
use uuid::Uuid;

use crate::connection_access::{ConnectionGrants, Readers};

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
        let mut readers = None;
        // A removed dataset reads nothing any more.
        let kept = run
            .members
            .iter()
            .filter(|m| m.class != DatasetClass::Removed);
        for member in kept {
            let through = connections_of(member);
            if member.kind == DatasetKind::Sink && !through.is_empty() {
                return Err(unsupported(format!(
                    "`{}` writes through a connection. A pipeline writes catalog tables only.",
                    member.name
                )));
            }
            for name in &through {
                let readers = match &mut readers {
                    Some(readers) => readers,
                    none => none.insert(reading(tx, caller, subject).await?),
                };
                let source = connected(tx, subject, readers, member, name).await?;
                sources.insert(source);
            }
            if member.has_table() {
                may_fill(tx, view.as_ref(), &member.name).await?;
            }
            // A name with a dot is always checked as a table, so a connection named like one hides nothing.
            let is_connection =
                |read: &str| !read.contains('.') && through.iter().any(|name| *name == read);
            let tables = member
                .reads
                .iter()
                .filter(|read| !of_run(&run.members, read) && !is_connection(read));
            for read in tables {
                let (source, _) = self
                    .source(tx, subject, view.as_ref(), &member.name, read)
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

    /// The table of `name`, which `view` may read and which has no row filter and no column mask, whoever they
    /// except: the pipeline's copy has other readers.
    async fn source(
        &self,
        tx: &mut TenantTx,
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
            .protected(tx, subject.workspace_id, object)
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
        let owner = owner(subject);
        let (outside, tables): (Vec<&Source>, Vec<&Source>) = sources
            .iter()
            .partition(|source| source.connection_id.is_some());
        // The grants before the policies, as the routes of the tags lock them.
        hold_connections(tx, &owner, subject, outside).await?;
        share_locations(tx).await?;
        let view = self.view(&owner, subject).await?;
        let mut sources = tables;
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
                .source(tx, subject, view.as_ref(), &source.dataset, &source.name)
                .await?;
            if !held || now != table_id {
                return Err(not_found(&source.name));
            }
        }
        Ok(())
    }
}

/// The connections that the flows of `member` name, each once.
fn connections_of(member: &Member) -> BTreeSet<&str> {
    let changes = member.changes.iter().map(|read| read.connection.as_str());
    let named = member.connections.iter().map(String::as_str);
    named.chain(changes).collect()
}

async fn reading(
    tx: &mut TenantTx,
    caller: &Caller,
    subject: &Subject,
) -> Result<Readers, ApiError> {
    Readers::of(tx, caller, subject.workspace_id)
        .await
        .map_err(|e| failed(store_cause(&e)))
}

/// The source that `member` reads through the connection `name`.
async fn connected(
    tx: &mut TenantTx,
    subject: &Subject,
    readers: &Readers,
    member: &Member,
    name: &str,
) -> Result<Source, ApiError> {
    let row = usable(tx, subject, readers, name).await?;
    let changes = member.changes.iter().any(|read| read.connection == name);
    let possible = match row.kind.as_str() {
        "postgres" => true,
        "kafka" => !changes,
        _ => false,
    };
    if !possible {
        return Err(unsupported(format!(
            "`{}` cannot read `{name}`, a connection of the kind `{}`, in this way.",
            member.name, row.kind
        )));
    }
    Ok(Source {
        dataset: member.name.clone(),
        table_id: None,
        name: name.to_owned(),
        path: None,
        policy_version: 0,
        connection_id: Some(row.id),
    })
}

/// The connection `name`, if `readers` may read through it.
async fn usable(
    tx: &mut TenantTx,
    subject: &Subject,
    readers: &Readers,
    name: &str,
) -> Result<ConnectionRow, ApiError> {
    let found = rows::named(&mut *tx, tenant(subject), &name_key(name))
        .await
        .map_err(|e| refusal(IcebergError::Store(e)))?;
    let hidden = || {
        ApiError::new(
            ErrorCode::NotFound,
            format!("The connection `{name}` was not found."),
        )
    };
    let row = found.ok_or_else(hidden)?;
    match readers.right(row.id, row.owner_id) {
        Right::Allowed => Ok(row),
        Right::Denied => Err(denied(format!("No right to use the connection `{name}`."))),
        Right::Hidden => Err(hidden()),
    }
}

/// Locks the connections that `sources` name with the grants on them, and checks them again with the rights of `owner`.
async fn hold_connections(
    tx: &mut TenantTx,
    owner: &Caller,
    subject: &Subject,
    mut sources: Vec<&Source>,
) -> Result<(), ApiError> {
    if sources.is_empty() {
        return Ok(());
    }
    ConnectionGrants
        .hold(tx, owner, subject.workspace_id)
        .await
        .map_err(|e| failed(store_cause(&e)))?;
    let readers = reading(tx, owner, subject).await?;
    sources.sort_by_key(|source| source.connection_id);
    for source in sources {
        let Some(id) = source.connection_id else {
            continue;
        };
        let held = rows::hold(&mut *tx, tenant(subject), id)
            .await
            .map_err(|e| refusal(IcebergError::Store(e)))?;
        let now = usable(tx, subject, &readers, &source.name).await?;
        if !held || now.id != id {
            return Err(not_found(&source.name));
        }
    }
    Ok(())
}

const fn tenant(subject: &Subject) -> Tenant {
    Tenant {
        org_id: subject.org_id,
        workspace_id: subject.workspace_id,
    }
}

fn failed(cause: Cause) -> ApiError {
    ApiError::new(ErrorCode::Internal, "Something went wrong on our side.").with_cause(cause)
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
