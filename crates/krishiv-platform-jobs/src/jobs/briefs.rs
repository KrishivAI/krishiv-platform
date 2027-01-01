// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The runs a job carries: its last ones and the one that ended last, from the JSON the job query writes.

use krishiv_platform_api::time_text;
use krishiv_platform_types::{ApiError, PlatformId as _, RunId};
use serde::Deserialize;
use uuid::Uuid;

use crate::api::{RunBrief, run_state_text};
use crate::errors::internal;

/// A run of [`super::row::Row::recent_runs`] or [`super::row::Row::last_ended_run`], as [`super::row::ROW_SELECT`] writes it.
#[derive(Deserialize)]
struct StoredBrief {
    id: Uuid,
    state: String,
    queued_us: i64,
    ended_us: Option<i64>,
}

/// [`super::row::Row::recent_runs`] in the API's form.
pub(super) fn briefs(text: &str) -> Result<Vec<RunBrief>, ApiError> {
    let stored: Vec<StoredBrief> =
        serde_json::from_str(text).map_err(|_| internal("a job's recent runs do not parse"))?;
    stored.into_iter().map(brief).collect()
}

/// [`super::row::Row::last_ended_run`] in the API's form.
pub(super) fn last_ended(text: &str) -> Result<RunBrief, ApiError> {
    let stored = serde_json::from_str(text)
        .map_err(|_| internal("a job's last ended run does not parse"))?;
    brief(stored)
}

fn brief(run: StoredBrief) -> Result<RunBrief, ApiError> {
    Ok(RunBrief {
        id: RunId::from_uuid(run.id).to_string(),
        state: run_state_text(&run.state).to_owned(),
        queued_at: time_text(run.queued_us)?,
        ended_at: run.ended_us.map(time_text).transpose()?,
    })
}
