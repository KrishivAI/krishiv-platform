// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! [`CatalogSources`]: what a pipeline's datasets read, resolved in the platform's catalog, with the rights and the
//! row filters and column masks checked: a source has none, whoever they except. What cannot be checked is refused:
//! a read that is neither a dataset of the pipeline nor a catalog table (a view, a path), and a connection.
//! `serve` gives it to the pipelines together with their `Engine` and `Tables`.

use std::collections::{BTreeMap, BTreeSet};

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
        // What each member reads of the catalog, by the member's name.
        let mut direct = BTreeMap::<&str, Vec<Source>>::new();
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
            let reads = direct.entry(&member.name).or_default();
            for read in &member.reads {
                if of_run(&run.members, read).is_none() {
                    let (source, _) = self
                        .source(tx, subject, view.as_ref(), &member.name, read)
                        .await?;
                    reads.push(source);
                }
            }
        }
        let mut sources: BTreeSet<Source> = direct.values().flatten().cloned().collect();
        for member in run
            .members
            .iter()
            .filter(|m| m.class != DatasetClass::Removed)
        {
            let through = Through::of(&run.members, member);
            let mut indirect = Vec::new();
            for view in &through.views {
                indirect.extend(direct.get(view).into_iter().flatten().cloned());
            }
            for table in &through.tables {
                indirect.extend(self.own(tx, subject, table).await?);
            }
            let named = direct.get(member.name.as_str());
            for mut source in indirect {
                if named.is_some_and(|n| n.iter().any(|d| d.table_id == source.table_id)) {
                    continue;
                }
                source.dataset.clone_from(&member.name);
                source.indirect = true;
                sources.insert(source);
            }
        }
        Ok(sources.into_iter().collect())
    }

    /// The table of the pipeline's own dataset `name`, as a source of the datasets that read it; `None` while there is
    /// none. No right on it is asked for, because the pipeline itself fills it, but it has no row filter and no column
    /// mask, as any source.
    async fn own(
        &self,
        tx: &mut TenantTx,
        subject: &Subject,
        name: &str,
    ) -> Result<Option<Source>, ApiError> {
        let Some(found) = look(tx, name).await? else {
            return Ok(None);
        };
        let Some(Occupant::Table(table)) = &found.occupant else {
            return Ok(None);
        };
        let object = Object::Table {
            catalog: &found.catalog,
            schema: &found.schema,
            table,
        };
        self.unfiltered(tx, subject, name, object).await?;
        Ok(Some(Source {
            dataset: String::new(),
            table_id: Some(table.id),
            name: name.to_owned(),
            path: Some(table.location.clone()),
            policy_version: table.policy_version,
            connection_id: None,
            indirect: true,
        }))
    }

    /// Refuses a source that a row filter or a column mask reaches, or that one blocks.
    async fn unfiltered(
        &self,
        tx: &mut TenantTx,
        subject: &Subject,
        name: &str,
        object: Object<'_>,
    ) -> Result<(), ApiError> {
        let policies = self
            .state
            .gate
            .protected(tx, subject.workspace_id, object)
            .await
            .map_err(refusal)?;
        if policies.is_empty() {
            return Ok(());
        }
        Err(ApiError::new(
            ErrorCode::PermissionDenied,
            format!(
                "`{name}` has a row filter or a column mask, or is blocked by one on a table it reads, and the \
                 pipeline's copy of it would have none."
            ),
        )
        .with_class(FILTERED, None))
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
        self.unfiltered(tx, subject, name, object).await?;
        let source = Source {
            dataset: dataset.to_owned(),
            table_id: Some(table.id),
            name: name.to_owned(),
            path: Some(table.location.clone()),
            policy_version: table.policy_version,
            connection_id: None,
            indirect: false,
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
            // What is read through a view of the pipeline is a source of that view too, and its right is checked there.
            let now = if source.indirect {
                self.own(tx, subject, &source.name)
                    .await?
                    .and_then(|s| s.table_id)
            } else {
                let (_, now) = self
                    .source(tx, subject, view.as_ref(), &source.dataset, &source.name)
                    .await?;
                Some(now)
            };
            if !held || now != Some(table_id) {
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

/// What a dataset reads of its own pipeline, through the pipeline's temporary views. The sources of a table that is
/// read are not listed: they are its own, and a policy on one finds both (`policy::dependents`).
#[derive(Default)]
struct Through<'a> {
    views: BTreeSet<&'a str>,
    tables: BTreeSet<&'a str>,
}

impl<'a> Through<'a> {
    fn of(members: &'a [Member], dataset: &'a Member) -> Self {
        let mut through = Self::default();
        let mut next = vec![dataset];
        while let Some(member) = next.pop() {
            for read in member.reads.iter().filter_map(|r| of_run(members, r)) {
                if read.has_table() {
                    through.tables.insert(&read.name);
                } else if through.views.insert(&read.name) {
                    next.push(read);
                }
            }
        }
        through.tables.remove(dataset.name.as_str());
        through.views.remove(dataset.name.as_str());
        through
    }
}

/// The dataset of the pipeline that `read` names, in full or by its own name. A removed dataset is none of it any
/// more, and a sink cannot be read: such a name is a catalog table's, whose rights are checked.
fn of_run<'a>(members: &'a [Member], read: &str) -> Option<&'a Member> {
    let readable = |member: &&Member| {
        member.has_table()
            || (member.kind == DatasetKind::TemporaryView && member.class != DatasetClass::Removed)
    };
    members.iter().filter(readable).find(|member| {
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
