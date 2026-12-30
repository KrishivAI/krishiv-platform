// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The files of a task: put into its sandbox before its command starts, and kept once the command has ended.

use std::time::Duration;

use krishiv_platform_api::sandboxes::{RequestedBy, ResultFile};
use krishiv_platform_sandbox_backend::SandboxRef;
use krishiv_platform_types::log::Cause;

use super::{Inner, Work};
use crate::cause;
use crate::row::{Row, parse_requested_by};
use crate::seams::{AgentError, ResultsUnavailable};

/// How long all the results of one sandbox may take. The claim on it must outlast this and the calls around it.
const RESULTS_LIMIT: Duration = Duration::from_secs(30);

impl Inner {
    /// Puts the files of `work` into the sandbox, from the one at `sent` on, and counts them there: a later try goes on
    /// where this one ended.
    pub(super) async fn put_files(
        &self,
        row: &Row,
        sandbox: &SandboxRef,
        work: &Work,
        sent: &mut usize,
    ) -> Result<(), AgentError> {
        for (path, content) in work.files.iter().skip(*sent) {
            self.parts
                .agents
                .put_file(&sandbox.channel, row.key.id, path, &content.0)
                .await?;
            *sent += 1;
        }
        Ok(())
    }

    /// Keeps the results of a task whose command has ended. One that is not there, or cannot be kept, is left out: the
    /// sandbox's end does not wait for it. After a manager that was cut short the next one does it again, and what is
    /// kept already stays as it is.
    pub(super) async fn keep_results(&self, row: &Row) {
        let Some(sandbox) = row.sandbox.as_ref().filter(|_| has_results(row)) else {
            return;
        };
        let all = async {
            if self.parts.results.is_none() {
                tracing::warn!(sandbox_id = %row.key.id, "a task's results are not kept: this install has no place for them");
                return;
            }
            let requested_by = match parse_requested_by(&row.requested_by) {
                Ok(requested_by) => requested_by,
                Err(error) => {
                    let cause = krishiv_platform_api::store_cause(&error);
                    tracing::warn!(sandbox_id = %row.key.id, %cause, "a task's results are not kept");
                    return;
                }
            };
            // One after another: only one is in memory at a time.
            for result in &row.results {
                let kept = self.keep_result(row, sandbox, &requested_by, result).await;
                if let Err(cause) = kept {
                    tracing::warn!(sandbox_id = %row.key.id, result = result.name.as_str(), %cause, "a task's result is not kept");
                }
            }
        };
        if tokio::time::timeout(RESULTS_LIMIT, all).await.is_err() {
            tracing::warn!(sandbox_id = %row.key.id, "not all of a task's results were kept in time");
        }
    }

    async fn keep_result(
        &self,
        row: &Row,
        sandbox: &SandboxRef,
        requested_by: &RequestedBy,
        result: &ResultFile,
    ) -> Result<(), Cause> {
        let content = self
            .parts
            .agents
            .get_file(&sandbox.channel, row.key.id, &result.path, result.max_size)
            .await
            .map_err(|e| cause::of_agent(&e))?;
        let (Some(content), Some(results)) = (content, &self.parts.results) else {
            return Ok(());
        };
        results
            .keep(row.key, requested_by, &result.name, content)
            .await
            .map_err(|ResultsUnavailable(cause)| cause)
    }
}

/// Whether the task of `row` left something to keep. Code that the platform ended has not finished its files.
pub(super) fn has_results(row: &Row) -> bool {
    row.end.is_some() && row.stop.is_none() && row.sandbox.is_some() && !row.results.is_empty()
}
