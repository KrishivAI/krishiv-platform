// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! [`StatementStarts`] over the statement routes' own path: the same decision, rows, start gate and submit, so a
//! statement another module starts is read, cancelled and listed as one its caller ran.

use krishiv_platform_api::Caller;
use krishiv_platform_api::statement_start::{
    StartFuture, StartStatements, Started, StatementStarts,
};
use krishiv_platform_types::{ApiError, ErrorCode, PlatformId, StatementId};
use uuid::Uuid;

use super::StatementApi;
use super::run::{NewRun, allowed, begin};
use crate::home::DEFAULT_COMPUTE;

/// The class of a run on a compute the caller does not see, or that is not there.
pub const KRISHIV_COMPUTE_NOT_FOUND: &str = "KRISHIV_COMPUTE_NOT_FOUND";

impl StatementApi {
    async fn start_all(
        &self,
        caller: &Caller,
        request: StartStatements<'_>,
    ) -> Result<Started, ApiError> {
        let name = request.compute.unwrap_or(DEFAULT_COMPUTE);
        let compute = allowed(self, caller, request.recorder, request.workspace_id, name)
            .await
            .map_err(|e| match e.0.code() {
                // The route that asks has a path of its own: its `404` must say what was not found.
                ErrorCode::NotFound => ApiError::new(
                    ErrorCode::NotFound,
                    format!("There is no compute `{name}` in this workspace that you can see."),
                )
                .with_class(KRISHIV_COMPUTE_NOT_FOUND, None),
                _ => e.0,
            })?;
        let mut started = Started::with_capacity(request.statements.len());
        for statement in request.statements {
            // The key is the row's own: a repeat of the whole call is the calling route's to answer.
            let run = NewRun {
                key: Uuid::new_v4().to_string(),
                request_hash: [0; 32],
                text: statement.text,
                catalog: None,
                schema: None,
                parameters: statement.parameters,
            };
            match begin(self, &compute, run).await {
                Ok(row) => started.push(Ok(StatementId::from_uuid(row.id))),
                // The platform's own failure is the call's, so its cause is logged.
                Err(e) if e.0.code() == ErrorCode::Internal => return Err(e.0),
                Err(e) => started.push(Err(e.0)),
            }
        }
        Ok(started)
    }
}

impl StatementStarts for StatementApi {
    fn start<'a>(&'a self, caller: &'a Caller, request: StartStatements<'a>) -> StartFuture<'a> {
        Box::pin(self.start_all(caller, request))
    }
}
