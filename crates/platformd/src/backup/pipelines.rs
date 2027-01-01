// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `platformd restore pipelines` and `start-pipelines`: the pipelines that start nothing after a restore, and the
//! administrator's word that lets them start again. Both need the owner role's database URL, as a release does.

use std::fmt;

use krishiv_platform_store::StoreError;
use krishiv_platform_store::restore::pipelines::{self, Marked};
use krishiv_platform_types::{PipelineId, PlatformId as _};
use sqlx::{ConnectOptions as _, PgConnection};
use uuid::Uuid;

use super::worker::database;
use crate::migrate::OWNER_URL_FILE;
use crate::serve::{ServeError, database_url};

/// The word that confirms it.
pub const CONFIRMED: &str = "--old-runs-stopped";

/// What is said when it is not there.
pub const CONFIRM: &str = "a run that began before the restore may still write the pipeline's tables, and the restored \
     database may not know of it. Make sure that no compute from before the restore still runs, on this machine or on \
     another one, then add --old-runs-stopped. Nothing was changed.";

/// The pipelines that wait.
#[derive(Debug)]
pub struct Waiting(pub Vec<Marked>);

impl fmt::Display for Waiting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0.is_empty() {
            return writeln!(f, "No pipeline waits.");
        }
        writeln!(f, "These pipelines start no run since the restore:")?;
        for pipeline in &self.0 {
            writeln!(f, "  {}", line(pipeline))?;
        }
        Ok(())
    }
}

fn line(pipeline: &Marked) -> String {
    format!("{}  {}", PipelineId::from_uuid(pipeline.id), pipeline.name)
}

/// What became of each pipeline that waited.
#[derive(Debug, Default)]
pub struct Done {
    /// Those that start runs again.
    pub started: Vec<Marked>,
    /// Those that still wait, and why.
    pub refused: Vec<(Marked, String)>,
}

impl Done {
    /// # Errors
    /// Some pipelines still wait.
    pub fn whole(&self) -> Result<(), ServeError> {
        match self.refused.len() {
            0 => Ok(()),
            waiting => Err(ServeError::Config(format!(
                "{waiting} pipelines still wait; run the command again once the reason is gone"
            ))),
        }
    }
}

impl fmt::Display for Done {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.started.is_empty() && self.refused.is_empty() {
            return writeln!(f, "No pipeline waits.");
        }
        for pipeline in &self.started {
            writeln!(f, "started  {}", line(pipeline))?;
        }
        for (pipeline, why) in &self.refused {
            writeln!(f, "waits    {}: {why}", line(pipeline))?;
        }
        Ok(())
    }
}

/// The pipelines that wait.
///
/// # Errors
/// The owner's URL is missing or the database did not answer.
pub async fn waiting(var: impl Fn(&str) -> Option<String>) -> Result<Waiting, ServeError> {
    let mut conn = connect(var).await?;
    Ok(Waiting(pipelines::marked(&mut conn).await?))
}

/// Lets the pipeline `id` start runs again.
///
/// # Errors
/// As [`waiting`]; also when no such pipeline waits, the install is held, or a run of it may still be at work.
pub async fn start(var: impl Fn(&str) -> Option<String>, id: Uuid) -> Result<(), ServeError> {
    let mut conn = connect(var).await?;
    start_one(&mut conn, id).await
}

/// [`start`] over an open connection of the owner role.
///
/// # Errors
/// As [`start`]; also when pipelines of two workspaces have this id, waiting or not, for the word is given for one of them.
pub async fn start_one(conn: &mut PgConnection, id: Uuid) -> Result<(), ServeError> {
    let mut waiting = pipelines::marked(conn).await?;
    waiting.retain(|pipeline| pipeline.id == id);
    let shown = PipelineId::from_uuid(id);
    // The other one counts too when it waits no more: the word may be meant for it.
    if !waiting.is_empty() && pipelines::workspaces_with(conn, id).await? > 1 {
        return Err(ServeError::Config(format!(
            "pipelines of more than one workspace have the id {shown}; use --all once the old runs of every pipeline \
             are stopped"
        )));
    }
    if let Some(pipeline) = waiting.first()
        && pipelines::start(conn, pipeline).await?
    {
        return Ok(());
    }
    Err(ServeError::Config(format!(
        "no pipeline {shown} waits since a restore"
    )))
}

/// Lets every pipeline that waits start runs again, each on its own: one that is refused does not hold up the others.
///
/// # Errors
/// As [`waiting`]. Those started before the error stay started.
pub async fn start_all(var: impl Fn(&str) -> Option<String>) -> Result<Done, ServeError> {
    let mut conn = connect(var).await?;
    start_each(&mut conn).await
}

/// [`start_all`] over an open connection of the owner role.
///
/// # Errors
/// As [`start_all`].
pub async fn start_each(conn: &mut PgConnection) -> Result<Done, ServeError> {
    let mut done = Done::default();
    for pipeline in pipelines::marked(conn).await? {
        match pipelines::start(conn, &pipeline).await {
            Ok(true) => done.started.push(pipeline),
            // Another command was first.
            Ok(false) => {}
            Err(StoreError::Refused(why)) => done.refused.push((pipeline, why)),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(done)
}

async fn connect(var: impl Fn(&str) -> Option<String>) -> Result<PgConnection, ServeError> {
    database_url(&var, OWNER_URL_FILE)?
        .connect()
        .await
        .map_err(database)
}
