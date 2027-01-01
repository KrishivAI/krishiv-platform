// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! [`CatalogTables`]: the tables that a pipeline's datasets fill, in the platform's catalog. A dataset is named in full,
//! `catalog.schema.table`, and that is the name of its table.
//! `serve` gives it to the pipelines together with their `Engine` and `Sources`.

use std::collections::{BTreeMap, BTreeSet};

use krishiv_platform_api::{Caller, store_error};
use krishiv_platform_catalog::iceberg::address::CatalogRef;
use krishiv_platform_catalog::iceberg::empty_table::{
    Column, Member as TableMember, Place, create_empty_table, is_member_table,
};
use krishiv_platform_catalog::iceberg::error::IcebergError;
use krishiv_platform_catalog::iceberg::gate::{Kind, Object, Verb};
use krishiv_platform_catalog::iceberg::named::{Named, Occupant, named, refusal, sight};
use krishiv_platform_catalog::iceberg::routes::IcebergState;
use krishiv_platform_catalog::iceberg::store::{self, Writer};
use krishiv_platform_pipelines::pipelines::NAME_TAKEN;
use krishiv_platform_pipelines::rewrite::TableName;
use krishiv_platform_pipelines::seams::{
    CopyTargets, Member, SeamFuture, Subject, TableRights, Tables,
};
use krishiv_platform_store::{Store, TenantTx};
use krishiv_platform_types::{ApiError, ErrorCode};
use uuid::Uuid;

/// The catalog's tables, as pipelines ask about them.
pub(crate) struct CatalogTables {
    store: Store,
    state: IcebergState,
}

impl CatalogTables {
    pub(crate) fn new(store: Store, state: IcebergState) -> Self {
        Self { store, state }
    }

    /// Whether the name is taken by anything but this pipeline's table of that dataset.
    async fn is_taken(
        &self,
        tx: &mut TenantTx,
        subject: &Subject,
        engine_pipeline_id: Option<Uuid>,
        dataset: &str,
    ) -> Result<bool, ApiError> {
        let Some(found) = look(tx, dataset).await? else {
            return Ok(false);
        };
        let table = match found.occupant {
            None => return Ok(false),
            Some(Occupant::View(_)) => return Ok(true),
            Some(Occupant::Table(table)) => table,
        };
        let Some(pipeline_id) = engine_pipeline_id else {
            return Ok(true);
        };
        let member = TableMember {
            pipeline_id,
            member: dataset.to_owned(),
        };
        let owner = owner(subject);
        let ours = is_member_table(&self.state, &owner, subject.workspace_id, &table, &member)
            .await
            .map_err(refusal)?;
        Ok(!ours)
    }

    async fn rights_on(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        full_name: &str,
    ) -> Result<Option<TableRights>, ApiError> {
        // A name of another form is no table's.
        let Some(name) = TableName::parse(full_name) else {
            return Ok(None);
        };
        let Some(found) = find(tx, &name).await? else {
            return Ok(None);
        };
        let workspace_id = workspace(tx).await?;
        let view = sight(&self.state, caller, workspace_id)
            .await
            .map_err(refusal)?;
        let Some(view) = view else {
            return Ok(None);
        };
        Ok(found.seen_table(view.as_ref()).map(|table| {
            let object = Object::Table {
                catalog: &found.catalog,
                schema: &found.schema,
                table,
            };
            TableRights {
                table_id: table.id,
                browse: true,
                select: view.may(Verb::Read, object),
                manage: view.may(Verb::Manage, object),
            }
        }))
    }

    async fn rows_in(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        full_name: &str,
        table_id: Uuid,
    ) -> Result<Option<u64>, ApiError> {
        let Some(name) = TableName::parse(full_name) else {
            return Ok(None);
        };
        let Some(found) = find(tx, &name).await? else {
            return Ok(None);
        };
        let workspace_id = workspace(tx).await?;
        let view = sight(&self.state, caller, workspace_id)
            .await
            .map_err(refusal)?;
        let Some(view) = view else {
            return Ok(None);
        };
        let Some(table) = found
            .seen_table(view.as_ref())
            .filter(|table| table.id == table_id)
        else {
            return Ok(None);
        };
        let object = Object::Table {
            catalog: &found.catalog,
            schema: &found.schema,
            table,
        };
        if !view.may(Verb::Read, object) {
            return Ok(None);
        }
        let policies = self
            .state
            .gate
            .policed(tx, caller, workspace_id, object)
            .await
            .map_err(refusal)?;
        if !policies.is_empty() {
            return Ok(None);
        }
        // `total-records` still counts the rows that delete files take away.
        let rows: Option<Option<i64>> = sqlx::query_scalar(
            "SELECT CASE WHEN NOT inconsistent AND total_delete_files = 0 THEN total_records END \
             FROM table_commit_stats WHERE table_id = $1 ORDER BY seq DESC LIMIT 1",
        )
        .bind(table.id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|e| refusal(IcebergError::Store(e)))?;
        Ok(rows.flatten().and_then(|rows| u64::try_from(rows).ok()))
    }

    async fn made(
        &self,
        subject: &Subject,
        engine_pipeline_id: Uuid,
        dataset: &Member,
    ) -> Result<Uuid, ApiError> {
        let mut tx = self
            .store
            .workspace(subject.org_id, subject.workspace_id)
            .await
            .map_err(store_error)?;
        let name = full(&dataset.name)?;
        let found = look(&mut tx, &dataset.name).await?;
        tx.rollback()
            .await
            .map_err(|e| refusal(IcebergError::Transaction(e)))?;
        let Some(found) = found else {
            return Err(ApiError::new(
                ErrorCode::NotFound,
                format!("The schema of `{}` does not exist.", dataset.name),
            ));
        };
        let at = Place {
            workspace_id: subject.workspace_id,
            catalog_id: found.catalog.id,
            schema: name.schema,
            name: name.table,
        };
        let columns = dataset
            .columns
            .iter()
            .map(|column| Column {
                name: column.name.clone(),
                data_type: column.data_type.clone(),
                doc: column.doc.clone(),
            })
            .collect();
        let member = TableMember {
            pipeline_id: engine_pipeline_id,
            member: dataset.name.clone(),
        };
        let support_id = Uuid::new_v4().to_string();
        let table = create_empty_table(
            &self.state,
            owner(subject),
            at,
            columns,
            Some(member),
            &support_id,
        )
        .await
        .map_err(refusal)?;
        Ok(table.id)
    }
}

/// The pipeline's owner, as whom its tables are made.
fn owner(subject: &Subject) -> Caller {
    Caller {
        org_id: subject.org_id,
        principal_id: subject.owner,
    }
}

fn full(dataset: &str) -> Result<TableName, ApiError> {
    TableName::parse(dataset).ok_or_else(|| {
        ApiError::new(
            ErrorCode::InvalidRequest,
            format!("`{dataset}` is not a full table name, `catalog.schema.table`."),
        )
    })
}

async fn look(tx: &mut TenantTx, dataset: &str) -> Result<Option<Named>, ApiError> {
    find(tx, &full(dataset)?).await
}

async fn find(tx: &mut TenantTx, name: &TableName) -> Result<Option<Named>, ApiError> {
    named(&mut *tx, [&name.catalog, &name.schema, &name.table])
        .await
        .map_err(|e| refusal(IcebergError::Store(e)))
}

/// The workspace that `tx` is bound to.
async fn workspace(tx: &mut TenantTx) -> Result<Uuid, ApiError> {
    sqlx::query_scalar("SELECT current_setting('krishiv.workspace_id')::uuid")
        .fetch_one(&mut **tx)
        .await
        .map_err(|e| refusal(IcebergError::Store(e)))
}

impl Tables for CatalogTables {
    fn rights<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        full_name: &'a str,
    ) -> SeamFuture<'a, Option<TableRights>> {
        Box::pin(self.rights_on(tx, caller, full_name))
    }

    fn taken<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        subject: &'a Subject,
        engine_pipeline_id: Option<Uuid>,
        names: &'a [String],
    ) -> SeamFuture<'a, Vec<String>> {
        Box::pin(async move {
            let mut taken = Vec::new();
            for name in names {
                if self.is_taken(tx, subject, engine_pipeline_id, name).await? {
                    taken.push(name.clone());
                }
            }
            Ok(taken)
        })
    }

    fn visible<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        subject: &'a Subject,
        names: &'a [String],
    ) -> SeamFuture<'a, Vec<String>> {
        Box::pin(async move {
            let view = sight(&self.state, caller, subject.workspace_id)
                .await
                .map_err(refusal)?;
            let Some(view) = view else {
                return Ok(Vec::new());
            };
            let mut visible = Vec::new();
            for name in names {
                // A temporary view has a short name and no table.
                let Some(full) = TableName::parse(name) else {
                    continue;
                };
                let found = find(tx, &full).await?;
                if found.is_some_and(|n| n.seen_table(view.as_ref()).is_some()) {
                    visible.push(name.clone());
                }
            }
            Ok(visible)
        })
    }

    fn rows<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        full_name: &'a str,
        table_id: Uuid,
    ) -> SeamFuture<'a, Option<u64>> {
        Box::pin(self.rows_in(tx, caller, full_name, table_id))
    }

    fn make<'a>(
        &'a self,
        subject: &'a Subject,
        engine_pipeline_id: Uuid,
        member: &'a Member,
    ) -> SeamFuture<'a, Uuid> {
        Box::pin(self.made(subject, engine_pipeline_id, member))
    }
}

impl CopyTargets for CatalogTables {
    fn make<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        callers: &'a [Caller],
        subject: &'a Subject,
        schemas: &'a BTreeSet<(String, String)>,
    ) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            let mut views = Vec::with_capacity(callers.len());
            for caller in callers {
                let view = sight(&self.state, caller, subject.workspace_id)
                    .await
                    .map_err(refusal)?;
                views.push(view);
            }
            for (catalog, schema) in schemas {
                let named = CatalogRef::Named(catalog.clone());
                let found = store::resolve_catalog(&mut *tx, &named)
                    .await
                    .map_err(|e| refusal(IcebergError::Store(e)))?
                    .ok_or_else(|| {
                        ApiError::new(
                            ErrorCode::NotFound,
                            format!("The catalog `{catalog}` does not exist."),
                        )
                    })?;
                if let Some(there) = store::find_schema(&mut *tx, found.id, schema)
                    .await
                    .map_err(|e| refusal(IcebergError::Store(e)))?
                {
                    let of: Option<Uuid> =
                        sqlx::query_scalar("SELECT copy_of FROM schemas WHERE id = $1")
                            .bind(there.id)
                            .fetch_one(&mut **tx)
                            .await
                            .map_err(|e| refusal(IcebergError::Store(e)))?;
                    if of == Some(subject.pipeline_id) {
                        continue;
                    }
                    return Err(schema_taken(catalog, schema));
                }
                let refused = views.iter().position(|view| {
                    !view
                        .as_ref()
                        .is_some_and(|v| v.may(Verb::Create(Kind::Schema), Object::Catalog(&found)))
                });
                if refused.is_some() || views.is_empty() {
                    let who = if refused == Some(1) {
                        "its owner"
                    } else {
                        "you"
                    };
                    return Err(ApiError::new(
                        ErrorCode::PermissionDenied,
                        format!(
                            "The copy needs a schema in the catalog `{catalog}`, and {who} may not create one there."
                        ),
                    ));
                }
                let writer = Writer {
                    org_id: subject.org_id,
                    workspace_id: subject.workspace_id,
                    principal: subject.owner,
                };
                let made = store::create_schema(&mut *tx, writer, &found, schema, BTreeMap::new())
                    .await
                    .map_err(|e| match e {
                        IcebergError::NamespaceExists(_) => schema_taken(catalog, schema),
                        other => refusal(other),
                    })?;
                sqlx::query("UPDATE schemas SET copy_of = $2 WHERE id = $1")
                    .bind(made.id)
                    .bind(subject.pipeline_id)
                    .execute(&mut **tx)
                    .await
                    .map_err(|e| refusal(IcebergError::Store(e)))?;
            }
            Ok(())
        })
    }
}

/// A schema with the name of one of the copy's that the copy did not make: it is never written to.
fn schema_taken(catalog: &str, schema: &str) -> ApiError {
    ApiError::new(
        ErrorCode::Conflict,
        format!("The copy needs the schema `{catalog}.{schema}`, and there is one that is not this copy's."),
    )
    .with_class(NAME_TAKEN, None)
}

#[cfg(test)]
mod tests;
