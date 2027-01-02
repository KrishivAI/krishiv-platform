// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Calls to the engine about a run, each with a time by which it must have answered.
//!
//! An engine can take a call and never answer it. A step that waited for that would keep its run, and do nothing else
//! that the run needs meanwhile. So every call goes through [`Calls`], and one that takes too long is one without an
//! answer: what it asked for may still happen.
//!
//! What the platform's own database answers has no such limit: a right that was lost has to be seen, however long that
//! takes.

use std::{sync::Arc, time::Duration};

use krishiv_platform_types::{ApiError, ErrorCode};
use uuid::Uuid;

use crate::seams::{
    Answer, EngineRun, Found, Generation, Place, RunAsk, Runs, SeamFuture, SentAsk, Subject,
};

/// A stop, which every later step asks for again.
const STOP: Duration = Duration::from_secs(10);
/// A look at a run. With a stop before and after it, a step stays below the minute that a supervisor gives it.
const LOOK: Duration = Duration::from_secs(15);
/// A start, for which the engine is asked several things. Each of them has its own limit in platformd, and together they
/// stay below this one, which would lose the id of a run that the engine has given already.
const START: Duration = Duration::from_secs(40);

/// The engine's runs, asked for no longer than each call may take. The calls are those of [`Runs`].
#[derive(Clone)]
pub(crate) struct Calls {
    runs: Arc<dyn Runs>,
    /// No call takes longer than this, whatever its own limit is.
    most: Duration,
}

impl Calls {
    pub(crate) fn new(runs: Arc<dyn Runs>) -> Self {
        Self {
            runs,
            most: Duration::MAX,
        }
    }

    /// The same, with no call longer than `most`.
    pub(crate) fn at_most(self, most: Duration) -> Self {
        Self { most, ..self }
    }

    async fn within<T>(&self, limit: Duration, call: SeamFuture<'_, T>) -> Result<T, ApiError> {
        tokio::time::timeout(limit.min(self.most), call)
            .await
            .unwrap_or_else(|_| {
                Err(ApiError::new(
                    ErrorCode::Unavailable,
                    "The compute's engine did not answer in time.",
                ))
            })
    }

    pub(crate) async fn place(&self, subject: &Subject, update: Uuid) -> Result<Place, ApiError> {
        self.runs.place(subject, update).await
    }

    pub(crate) async fn may_use(&self, subject: &Subject, compute: Uuid) -> Result<(), ApiError> {
        self.runs.may_use(subject, compute).await
    }

    pub(crate) async fn start(&self, subject: &Subject, ask: &RunAsk) -> Result<Answer, ApiError> {
        self.within(START, self.runs.start(subject, ask)).await
    }

    /// Without an answer, a start that was sent to a generation which is stopped left nothing that can still write. That
    /// is read before the engine is asked, so that no run can begin between the two.
    pub(crate) async fn find(&self, subject: &Subject, ask: &SentAsk) -> Result<Found, ApiError> {
        let stopped = self.is_stopped(subject, ask.generation).await?;
        match self.within(LOOK, self.runs.find(subject, ask)).await {
            Err(_) if stopped => Ok(Found::Never),
            found => found,
        }
    }

    pub(crate) async fn read(
        &self,
        subject: &Subject,
        run_id: &str,
    ) -> Result<Option<EngineRun>, ApiError> {
        self.within(LOOK, self.runs.read(subject, run_id)).await
    }

    pub(crate) async fn stop(&self, subject: &Subject, run_id: &str) -> Result<(), ApiError> {
        self.within(STOP, self.runs.stop(subject, run_id)).await
    }

    pub(crate) async fn is_stopped(
        &self,
        subject: &Subject,
        generation: Generation,
    ) -> Result<bool, ApiError> {
        self.runs.is_stopped(subject, generation).await
    }
}
