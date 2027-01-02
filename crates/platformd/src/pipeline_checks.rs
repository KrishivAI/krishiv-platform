// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The counting query of a pipeline's checks: run as the pipeline's owner, through the statement path, on the compute
//! of the run, which it never starts.
//!
//! A table with a row filter or a column mask for the owner is not measured: its counts would be of other rows.
//! The engine's message is never kept or logged, since it can quote the data.

use std::sync::Arc;
use std::time::Duration;

use krishiv_platform_access::decision::Node;
use krishiv_platform_access::policy::read::applied;
use krishiv_platform_catalog::iceberg::gate::Object;
use krishiv_platform_catalog::iceberg::store::{PlacedTable, tables_by_ids};
use krishiv_platform_computes::statement_api::{
    McpRefused, McpStatement, ReadFor, RunDecision, StatementApi, run_read_only,
};
use krishiv_platform_pipelines::seams::{CheckQuery, Checker, SeamFuture, Subject, Unmeasured};
use krishiv_platform_store::Store;
use krishiv_platform_types::ApiError;
use krishiv_platform_types::clock::Clock;

use crate::grant_gate::path;
use crate::statement_access::DecisionStatements;

/// The most bytes of the one row of counts.
const ROW_BYTES: u64 = 64 * 1024;

/// The checks' queries over the computes.
pub(crate) struct ComputeChecks {
    store: Store,
    statements: Arc<StatementApi>,
    access: DecisionStatements,
}

impl ComputeChecks {
    /// Over the computes, which it reaches as the statement routes do.
    pub(crate) fn over(
        store: &Store,
        statements: &Arc<StatementApi>,
        clock: &Arc<dyn Clock>,
    ) -> Self {
        Self {
            store: store.clone(),
            statements: Arc::clone(statements),
            access: DecisionStatements::new(store.clone(), Arc::clone(clock)),
        }
    }

    /// The table's name in SQL, or why it is not read.
    async fn name(
        &self,
        subject: &Subject,
        table: uuid::Uuid,
    ) -> Result<Result<String, Unmeasured>, ApiError> {
        let mut tx = self
            .store
            .workspace(subject.org_id, subject.workspace_id)
            .await
            .map_err(krishiv_platform_api::store_error)?;
        let placed = tables_by_ids(&mut tx, &[table])
            .await
            .map_err(|e| krishiv_platform_api::store_error(e.into()))?
            .pop();
        let Some(PlacedTable {
            catalog,
            schema,
            table,
        }) = placed
        else {
            return Ok(Err(Unmeasured::Unavailable));
        };
        let nodes: Vec<Node> = path(
            subject.workspace_id,
            Object::Table {
                catalog: &catalog,
                schema: &schema,
                table: &table,
            },
        );
        let masks = applied(&mut tx, subject.workspace_id, subject.owner, &nodes)
            .await
            .map_err(krishiv_platform_api::store_error)?;
        if !masks.is_empty() {
            return Ok(Err(Unmeasured::Masked));
        }
        Ok(quoted([&catalog.name, &schema.name, &table.name]).ok_or(Unmeasured::Unavailable))
    }

    async fn count(
        &self,
        subject: &Subject,
        query: &CheckQuery,
        within: Duration,
    ) -> Result<Result<Vec<i64>, Unmeasured>, ApiError> {
        let name = match self.name(subject, query.table).await? {
            Ok(name) => name,
            Err(why) => return Ok(Err(why)),
        };
        let decision = self
            .access
            .decide_for_pipeline(
                subject.org_id,
                subject.owner,
                subject.workspace_id,
                query.compute,
            )
            .await?;
        if !matches!(decision, RunDecision::Allowed { .. }) {
            return Ok(Err(Unmeasured::Unavailable));
        }
        let statement = McpStatement {
            org_id: subject.org_id,
            workspace_id: subject.workspace_id,
            principal: subject.owner,
            read_for: ReadFor::Check,
            compute_id: query.compute,
            text: format!("SELECT {} FROM {name}", query.select),
            outside: self.access.outside_of(subject.org_id).await?,
            max_rows: 1,
            max_bytes: ROW_BYTES,
            time: within,
        };
        let answer = match run_read_only(&self.statements, statement).await {
            Ok(answer) => answer,
            Err(McpRefused::Api(e)) => return Err(*e),
            Err(McpRefused::Starting | McpRefused::NotServing | McpRefused::NoAnswer(_)) => {
                return Ok(Err(Unmeasured::ComputeStopped));
            }
            Err(McpRefused::NotAllowed(_)) => return Ok(Err(Unmeasured::Unavailable)),
            Err(McpRefused::NotReadOnly | McpRefused::Engine(_) | McpRefused::NotShown(_)) => {
                return Ok(Err(Unmeasured::Error));
            }
        };
        if answer.timed_out {
            return Ok(Err(Unmeasured::Timeout));
        }
        let row: Option<Vec<i64>> = answer
            .rows
            .first()
            .and_then(|row| row.iter().map(|c| c.as_deref()?.parse().ok()).collect());
        Ok(row.ok_or(Unmeasured::Error))
    }
}

/// The three names, each between backticks. `None` for a name that holds a backtick or a dot, which SQL names here
/// cannot say.
fn quoted(names: [&String; 3]) -> Option<String> {
    let parts: Option<Vec<String>> = names
        .iter()
        .map(|name| (!name.contains(['`', '.'])).then(|| format!("`{name}`")))
        .collect();
    parts.map(|p| p.join("."))
}

impl Checker for ComputeChecks {
    fn read<'a>(
        &'a self,
        subject: &'a Subject,
        query: &'a CheckQuery,
        within: Duration,
    ) -> SeamFuture<'a, Result<Vec<i64>, Unmeasured>> {
        Box::pin(self.count(subject, query, within))
    }
}

#[cfg(test)]
mod tests {
    use super::quoted;

    #[test]
    fn a_name_that_would_leave_its_quotes_is_refused() {
        let ok = "a b".to_owned();
        assert_eq!(
            quoted([&ok, &ok, &ok]).as_deref(),
            Some("`a b`.`a b`.`a b`")
        );
        for bad in ["a`b", "a.b"] {
            assert_eq!(quoted([&ok, &bad.to_owned(), &ok]), None);
        }
    }
}
