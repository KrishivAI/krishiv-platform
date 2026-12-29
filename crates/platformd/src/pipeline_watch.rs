// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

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
use krishiv_platform_types::{ApiError, ErrorCode, JobId, PlatformId as _};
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
                    // The wire form: a bare UUID would be looked up as a job's name.
                    .followable(caller, workspace_id, &JobId::from_uuid(id).to_string())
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

#[cfg(test)]
mod tests {
    use krishiv_platform_testkit::TestDb;

    use super::*;
    use crate::pipelines_mount::followed;

    /// An event names its job by id alone: the real permission check must find the job by it.
    #[tokio::test]
    async fn the_owner_of_a_job_reads_its_events_and_a_stranger_does_not()
    -> Result<(), Box<dyn std::error::Error>> {
        let db = TestDb::new().await?;
        let (org, ws) = (Uuid::new_v4(), Uuid::new_v4());
        let (job, version) = (Uuid::now_v7(), Uuid::now_v7());
        let (owner, stranger) = (Uuid::new_v4(), Uuid::new_v4());
        let mut tx = db.store.organization(org).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', 'wslabel')")
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, 'w', 'w', 'wslabel', 'local')",
        )
        .bind(org)
        .bind(ws)
        .execute(&mut *tx)
        .await?;
        for (id, name) in [(owner, "a"), (stranger, "b")] {
            sqlx::query(
                "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
                 VALUES ($1, $2, 'person', $3, $3, $3, $3)",
            )
            .bind(org)
            .bind(id)
            .bind(name)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        let mut tx = db.store.workspace(org, ws).await?;
        sqlx::query(
            "INSERT INTO jobs (org_id, workspace_id, id, name, name_key, current_version_id, owner_principal, \
                               run_as_principal, created_by) VALUES ($1, $2, $3, 'load', 'load', $4, $5, $5, $5)",
        )
        .bind(org)
        .bind(ws)
        .bind(job)
        .bind(version)
        .bind(owner)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO job_versions (org_id, workspace_id, id, job_id, number, definition, definition_hash, \
                                       source, created_by) VALUES ($1, $2, $3, $4, 1, '{\"tasks\": []}', '', 'api', $5)",
        )
        .bind(org)
        .bind(ws)
        .bind(version)
        .bind(job)
        .bind(owner)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        let followed = followed(&db.store);
        let caller = |principal_id| Caller {
            org_id: org,
            principal_id,
        };
        let source = EventSource::Job(job);
        assert!(followed.may_read(&caller(owner), ws, source).await?);
        assert!(!followed.may_read(&caller(stranger), ws, source).await?);
        assert_eq!(followed.job(&caller(owner), ws, "load").await?, Some(job));
        Ok(())
    }
}
