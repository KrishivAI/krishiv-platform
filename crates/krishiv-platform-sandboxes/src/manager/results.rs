// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The files of a task: put into its sandbox before its command starts, and kept once the command has ended.

use std::time::Duration;

use jiff::SignedDuration;
use krishiv_platform_api::sandboxes::{RequestedBy, ResultFile};
use krishiv_platform_sandbox_backend::SandboxRef;
use krishiv_platform_types::log::Cause;
use krishiv_sandbox_protocol::FileName;

use super::{Inner, Work};
use crate::cause;
use crate::row::{Row, parse_requested_by};
use crate::seams::{AgentError, ResultsUnavailable};

/// What one try to keep the results did.
#[derive(Debug, Default)]
pub(super) struct KeptResults {
    /// The names that are kept now and were not before.
    pub(super) names: Vec<FileName>,
    /// One was not read or not kept, and a later try may do it: its agent is still needed.
    pub(super) missed: bool,
}

/// How long all the results of one sandbox may take, from the time its command's end was seen and over every try. The
/// claim on it must outlast this and the calls around it.
const RESULTS_LIMIT: SignedDuration = SignedDuration::from_secs(30);

/// What is left of [`RESULTS_LIMIT`] for a try that starts `since` after the end was seen; `None` when it is used up.
/// After a manager that was cut short, whose claim has `lapsed`, a try has the whole time again. One that is only late
/// has not.
fn time_left(since: SignedDuration, lapsed: bool) -> Option<Duration> {
    let left = if lapsed {
        RESULTS_LIMIT
    } else {
        RESULTS_LIMIT.saturating_sub(since.max(SignedDuration::ZERO))
    };
    Duration::try_from(left).ok().filter(|left| !left.is_zero())
}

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

    /// Keeps the results of a task whose command has ended. One that is not there, or cannot be kept, is left out. The
    /// sandbox's end waits only a short time for a later look to get one that was missed. After a manager that was cut
    /// short (`lapsed`) the next one does it again, and what is kept already stays as it is.
    ///
    /// A write that ran out of time is not among the names of the answer, though it can still reach the store.
    pub(super) async fn keep_results(&self, row: &Row, lapsed: bool) -> KeptResults {
        let mut kept = KeptResults::default();
        let Some(sandbox) = row.sandbox.as_ref().filter(|_| has_results(row)) else {
            return kept;
        };
        let Some(limit) = time_left(self.now().duration_since(row.state_since), lapsed) else {
            kept.missed = true;
            tracing::warn!(sandbox_id = %row.key.id, "not all of a task's results were kept in time");
            return kept;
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
                if row.results_kept.contains(&result.name) {
                    continue;
                }
                match self.keep_result(row, sandbox, &requested_by, result).await {
                    Ok(true) => kept.names.push(result.name.clone()),
                    Ok(false) => {}
                    Err(cause) => {
                        kept.missed = true;
                        tracing::warn!(sandbox_id = %row.key.id, %cause, "a task's result is not kept");
                    }
                }
            }
        };
        if tokio::time::timeout(limit, all).await.is_err() {
            kept.missed = true;
            tracing::warn!(sandbox_id = %row.key.id, "not all of a task's results were kept in time");
        }
        kept
    }

    /// Whether it is kept; `false` when there is no such file.
    async fn keep_result(
        &self,
        row: &Row,
        sandbox: &SandboxRef,
        requested_by: &RequestedBy,
        result: &ResultFile,
    ) -> Result<bool, Cause> {
        let content = self
            .parts
            .agents
            .get_file(&sandbox.channel, row.key.id, &result.path, result.max_size)
            .await
            .map_err(|e| cause::of_agent(&e))?;
        let (Some(content), Some(results)) = (content, &self.parts.results) else {
            return Ok(false);
        };
        results
            .keep(row.key, requested_by, &result.name, content)
            .await
            .map_err(|ResultsUnavailable(cause)| cause)?;
        Ok(true)
    }
}

/// Whether the task of `row` left something to keep. Code that the platform ended has not finished its files.
pub(super) fn has_results(row: &Row) -> bool {
    row.end.is_some() && row.stop.is_none() && row.sandbox.is_some() && !row.results.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_try_shares_the_time_for_the_results() {
        let time = |since, lapsed| {
            time_left(SignedDuration::from_secs(since), lapsed).map(|left| left.as_secs())
        };
        let left = |since| time(since, false);
        assert_eq!(left(-5), Some(30));
        assert_eq!(left(0), Some(30));
        assert_eq!(left(10), Some(20));
        assert_eq!(left(30), None);
        // Late, and the manager before was not cut short.
        assert_eq!(left(60), None);
        assert_eq!(left(600), None);
        assert_eq!(time(60, true), Some(30));
    }
}
