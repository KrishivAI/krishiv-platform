// SPDX-License-Identifier: Apache-2.0

//! What a pipeline's event triggers may follow: a job or a table the caller may read.

use std::sync::Arc;

use krishiv_platform_api::{Caller, store_error};
use krishiv_platform_catalog::iceberg::address::CatalogRef;
use krishiv_platform_catalog::iceberg::error::IcebergError;
use krishiv_platform_catalog::iceberg::gate::{Gate, Object, Verb};
use krishiv_platform_catalog::iceberg::store::{self, CatalogRow, SchemaRow, TableRow};
use krishiv_platform_jobs::jobs::Jobs;
use krishiv_platform_pipelines::seams::{EventSource, SeamFuture, Watch};
use krishiv_platform_store::{Store, TenantTx};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode};
use uuid::Uuid;

use crate::grant_gate::GrantGate;

/// A permission view that could not be read, as the request's failure.
fn view_failed(error: IcebergError) -> ApiError {
    let cause = match error {
        IcebergError::Store(e) => krishiv_platform_api::store_cause(&e.into()),
        IcebergError::Transaction(e) => krishiv_platform_api::store_cause(&e),
        _ => Cause::from("the catalog failed"),
    };
    ApiError::new(
        ErrorCode::Internal,
        "This did not finish. Try again. If it keeps happening, send the support id to your admin.",
    )
    .with_cause(cause)
}

/// Reads jobs through the jobs module and tables through the catalog's grants.
pub(crate) struct Followed {
    store: Store,
    jobs: Jobs,
    tables: Arc<dyn Gate>,
}

impl Followed {
    pub(crate) fn new(store: Store, jobs: Jobs) -> Self {
        let tables = Arc::new(GrantGate::new(store.clone()));
        Self {
            store,
            jobs,
            tables,
        }
    }

    async fn tx(&self, caller: &Caller, ws: Uuid) -> Result<TenantTx, ApiError> {
        self.store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)
    }

    async fn may_read_table(
        &self,
        caller: &Caller,
        ws: Uuid,
        catalog: &CatalogRow,
        schema: &SchemaRow,
        table: &TableRow,
    ) -> Result<bool, ApiError> {
        let object = || Object::Table {
            catalog,
            schema,
            table,
        };
        Ok(self
            .tables
            .view(caller, ws)
            .await
            .map_err(view_failed)?
            .is_some_and(|view| view.sees(object()) && view.may(Verb::Read, object())))
    }

    /// The table `catalog.schema.table` names, when the caller may read it.
    async fn named(&self, caller: &Caller, ws: Uuid, name: &str) -> Result<Option<Uuid>, ApiError> {
        let parts: Vec<&str> = name.split('.').collect();
        let [catalog, schema, table] = parts[..] else {
            return Ok(None);
        };
        let mut tx = self.tx(caller, ws).await?;
        let named = CatalogRef::Named(catalog.to_owned());
        let Some(catalog) = store::resolve_catalog(&mut tx, &named)
            .await
            .map_err(|error| store_error(error.into()))?
        else {
            return Ok(None);
        };
        let Some(schema) = store::find_schema(&mut tx, catalog.id, schema)
            .await
            .map_err(|error| store_error(error.into()))?
        else {
            return Ok(None);
        };
        let Some(table) = store::find_table(&mut tx, schema.id, table)
            .await
            .map_err(|error| store_error(error.into()))?
        else {
            return Ok(None);
        };
        drop(tx);
        let may = self
            .may_read_table(caller, ws, &catalog, &schema, &table)
            .await?;
        Ok(may.then_some(table.id))
    }
}

impl Watch for Followed {
    fn job<'a>(
        &'a self,
        caller: &'a Caller,
        workspace_id: Uuid,
        name: &'a str,
    ) -> SeamFuture<'a, Option<Uuid>> {
        Box::pin(self.jobs.followable(caller, workspace_id, name))
    }

    fn table<'a>(
        &'a self,
        caller: &'a Caller,
        workspace_id: Uuid,
        name: &'a str,
    ) -> SeamFuture<'a, Option<Uuid>> {
        Box::pin(self.named(caller, workspace_id, name))
    }

    fn may_read<'a>(
        &'a self,
        caller: &'a Caller,
        workspace_id: Uuid,
        source: EventSource,
    ) -> SeamFuture<'a, bool> {
        Box::pin(async move {
            match source {
                EventSource::Job(id) => Ok(self
                    .jobs
                    .followable(caller, workspace_id, &id.to_string())
                    .await?
                    .is_some()),
                EventSource::Table(id) => {
                    let mut tx = self.tx(caller, workspace_id).await?;
                    let found = store::tables_by_ids(&mut tx, &[id])
                        .await
                        .map_err(|error| store_error(error.into()))?;
                    drop(tx);
                    let Some(placed) = found.first() else {
                        return Ok(false);
                    };
                    self.may_read_table(
                        caller,
                        workspace_id,
                        &placed.catalog,
                        &placed.schema,
                        &placed.table,
                    )
                    .await
                }
            }
        })
    }
}
