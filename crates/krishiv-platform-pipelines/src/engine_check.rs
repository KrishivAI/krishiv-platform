// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Whether the deployed pipelines of a compute still fit the engine that it runs, or is about to run.
//!
//! - **It asks about what is deployed**, not about the newest files: each live version is checked as its owner, whose
//!   rights its runs use. It changes nothing in the engine.
//! - **A missing answer is never "unchanged".** A pipeline that could not be asked about is listed as not checked, and
//!   what an earlier check found stays.
//! - **It does not hold up an upgrade.** A pipeline that needs a decision starts no run on that engine version until it
//!   is deployed again ([`undecided`]).
//! - **A caller sees only pipelines that they may read**, and of those that they may not change only the datasets that
//!   they may see.

use std::time::Duration;

use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use krishiv_platform_api::audited::Attempt;
use krishiv_platform_api::idempotency::{self, StoredAnswer};
use krishiv_platform_api::{Caller, HttpError, store_error};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::records::audit::Object;
use krishiv_platform_types::{ApiError, ComputeId, PipelineId, PlatformId as _};
use sqlx::Row as _;
use tokio::time::Instant;
use uuid::Uuid;

use crate::api::{ChangedDataset, CheckOutcome, CheckedPipeline, ComputePipelineChecks};
use crate::checks::{internal, path_key, sql_error};
use crate::deploy::{DEPLOY_UNAVAILABLE, Deploys, refused};
use crate::pipelines::{Pipelines, denied};
use crate::plan::{files_of, supported};
use crate::record::By;
use crate::routes::CHECK_ENGINE;
use crate::seams::{DatasetClass, EngineOn, Subject};

/// How long one call checks pipelines. Those that it does not reach are listed as not checked.
const CALL_TAKES: Duration = Duration::from_secs(240);

/// How long the check of one pipeline takes at most.
const ONE_TAKES: Duration = Duration::from_secs(60);

/// How many pipelines of each outcome a check found.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EngineChecks {
    /// They run as before.
    pub unchanged: usize,
    /// They start no run on this engine until they are deployed again.
    pub needs_decision: usize,
    /// The engine refuses their graph.
    pub refused: usize,
    /// Nothing is known about them.
    pub not_checked: usize,
}

/// A deployed pipeline of the compute.
struct Candidate {
    subject: Subject,
    /// Its live version.
    version: Uuid,
    /// What the engine calls that version.
    deployed: Option<String>,
    /// Its owner has not agreed yet, so nothing is asked with their rights.
    waits: bool,
}

/// What a check found.
enum Found {
    Unchanged,
    NeedsDecision(Vec<String>),
    Refused {
        class: Option<String>,
        message: String,
    },
    NotChecked(&'static str),
}

impl Found {
    /// The outcome as it is stored; `None` for one that is not.
    const fn stored(&self) -> Option<&'static str> {
        match self {
            Self::Unchanged => Some("unchanged"),
            Self::NeedsDecision(_) => Some("needs_decision"),
            Self::Refused { .. } => Some("refused"),
            Self::NotChecked(_) => None,
        }
    }
}

impl EngineChecks {
    const fn count(&mut self, found: &Found) {
        match found {
            Found::Unchanged => self.unchanged += 1,
            Found::NeedsDecision(_) => self.needs_decision += 1,
            Found::Refused { .. } => self.refused += 1,
            Found::NotChecked(_) => self.not_checked += 1,
        }
    }
}

/// The deployed pipelines of `compute`, those without a check of their live version on `engine` first and then the
/// oldest check first, so that a repeated call reaches every one.
async fn candidates(
    tx: &mut TenantTx,
    (org_id, workspace_id, compute): (Uuid, Uuid, Uuid),
    engine: Option<&str>,
) -> Result<Vec<Candidate>, ApiError> {
    let rows = sqlx::query(
        "SELECT p.id, p.name, p.storage_uri, p.owner_principal, l.id AS version_id, l.engine_version AS deployed, \
           (p.owner_unasked OR p.engine_state IS NOT DISTINCT FROM 'awaiting_owner') AS waits \
         FROM pipelines p \
         JOIN pipeline_versions l ON l.org_id = p.org_id AND l.workspace_id = p.workspace_id \
           AND l.pipeline_id = p.id AND l.state = 'live' \
         LEFT JOIN pipeline_engine_checks c ON c.org_id = p.org_id AND c.workspace_id = p.workspace_id \
           AND c.pipeline_id = p.id AND c.version_id = l.id AND c.engine_version = $2 \
         WHERE p.compute_id = $1 AND p.deleted_at IS NULL \
         ORDER BY c.checked_at NULLS FIRST, p.id",
    )
    .bind(compute)
    .bind(engine)
    .fetch_all(&mut **tx)
    .await
    .map_err(sql_error)?;
    rows.iter()
        .map(|row| {
            Ok(Candidate {
                subject: Subject {
                    org_id,
                    workspace_id,
                    pipeline_id: row.try_get("id")?,
                    name: row.try_get("name")?,
                    storage: row.try_get("storage_uri")?,
                    owner: row.try_get("owner_principal")?,
                },
                version: row.try_get("version_id")?,
                deployed: row.try_get("deployed")?,
                waits: row.try_get("waits")?,
            })
        })
        .collect::<Result<_, sqlx::Error>>()
        .map_err(sql_error)
}

/// Whether the live version of `pipeline` needs a decision before it runs on `engine`.
pub(crate) async fn undecided(
    tx: &mut TenantTx,
    pipeline: Uuid,
    engine: &str,
) -> Result<bool, ApiError> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pipeline_engine_checks c \
           JOIN pipeline_versions l ON l.org_id = c.org_id AND l.workspace_id = c.workspace_id \
             AND l.id = c.version_id AND l.state = 'live' \
         WHERE c.pipeline_id = $1 AND c.engine_version = $2 AND c.outcome = 'needs_decision')",
    )
    .bind(pipeline)
    .bind(engine)
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)
}

impl Pipelines {
    /// Checks every deployed pipeline of `compute` on the engine `on`, which takes no sessions yet, and keeps what it
    /// found. A call that is dropped keeps what it found until then.
    ///
    /// # Errors
    /// When the database cannot be asked. An engine that does not answer is no error.
    pub async fn check_before_upgrade(
        &self,
        org: Uuid,
        ws: Uuid,
        compute: Uuid,
        on: &EngineOn,
    ) -> Result<EngineChecks, ApiError> {
        let deploys = self.deploys()?;
        let mut tx = self.store.workspace(org, ws).await.map_err(store_error)?;
        let all = candidates(&mut tx, (org, ws, compute), Some(&on.version)).await?;
        tx.rollback().await.map_err(store_error)?;
        let mut counts = EngineChecks::default();
        for one in &all {
            counts.count(&self.check_one(deploys, on, one).await?);
        }
        Ok(counts)
    }

    /// Checks the deployed pipelines of the compute `name` that the caller may read, on the newest engine it runs.
    pub(crate) async fn check_engine(
        self,
        by: By,
        ws: Uuid,
        name: String,
        reservation: Option<idempotency::Reservation>,
    ) -> Result<Response, ApiError> {
        let caller = &by.caller;
        let mut tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let (compute, name) = self.managed_compute(&mut tx, caller, ws, &name).await?;
        tx.rollback().await.map_err(store_error)?;

        let checked = self.check_all(caller, ws, compute).await;
        let tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let mut attempt = Attempt::begin(tx).await.map_err(|HttpError(e)| e)?;
        let made = match checked {
            Ok((answer, counts)) => {
                recorded(
                    attempt.tx(),
                    &by,
                    (compute, &name),
                    counts,
                    &answer,
                    reservation.as_ref(),
                )
                .await
            }
            Err(e) => Err(e),
        };
        let id = ComputeId::from_uuid(compute).to_string();
        let object = Object {
            kind: "compute",
            id: Some(&id),
            name: Some(&name),
        };
        let answer = by.end(attempt, &CHECK_ENGINE, object, made).await?;
        Ok(answer.into_response())
    }

    /// Checks the deployed pipelines of `compute` that the caller may read, as far as the time of one call reaches.
    async fn check_all(
        &self,
        caller: &Caller,
        ws: Uuid,
        compute: Uuid,
    ) -> Result<(ComputePipelineChecks, EngineChecks), ApiError> {
        let deploys = self.deploys()?;
        let began = Instant::now();
        let on = deploys.engine.engine_of(caller.org_id, ws, compute).await?;
        let mut tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let version = on.as_ref().map(|on| on.version.as_str());
        let all = candidates(&mut tx, (caller.org_id, ws, compute), version).await?;
        tx.rollback().await.map_err(store_error)?;

        let mut counts = EngineChecks::default();
        let mut pipelines = Vec::new();
        for one in all {
            if !self.may(caller, "read", ws, one.subject.owner).await? {
                continue;
            }
            let found = match &on {
                None => {
                    Found::NotChecked("The compute runs no engine. Start it, then check again.")
                }
                Some(_) if began.elapsed() >= CALL_TAKES => {
                    Found::NotChecked("The time for one call ran out. Check again.")
                }
                Some(on) => self.check_one(deploys, on, &one).await?,
            };
            counts.count(&found);
            pipelines.push(self.shown(deploys, caller, &one, found).await?);
        }
        pipelines.sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
        let answer = ComputePipelineChecks {
            engine_version: on.map(|on| on.version),
            pipelines,
        };
        Ok((answer, counts))
    }

    /// The compute `name`, which the caller manages. One that they may not even use is not found.
    async fn managed_compute(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        ws: Uuid,
        name: &str,
    ) -> Result<(Uuid, String), ApiError> {
        let key = path_key(name).ok_or_else(ApiError::not_found)?;
        let row: Option<(Uuid, String)> = sqlx::query_as(
            "SELECT id, name FROM computes WHERE name_key = $1 AND deleted_at IS NULL",
        )
        .bind(key)
        .fetch_optional(&mut **tx)
        .await
        .map_err(sql_error)?;
        let (id, name) = row.ok_or_else(ApiError::not_found)?;
        if self.holds_compute(caller, "manage", ws, id).await? {
            return Ok((id, name));
        }
        if self.holds_compute(caller, "use", ws, id).await? {
            return Err(denied(
                "Checking a compute's pipelines needs MANAGE on the compute.",
            ));
        }
        Err(ApiError::hidden())
    }

    /// Checks one pipeline and keeps what was found.
    async fn check_one(
        &self,
        deploys: &Deploys,
        on: &EngineOn,
        one: &Candidate,
    ) -> Result<Found, ApiError> {
        if one.waits {
            return Ok(Found::NotChecked(
                "The pipeline waits for its new owner to start it.",
            ));
        }
        let mut tx = self
            .store
            .workspace(one.subject.org_id, one.subject.workspace_id)
            .await
            .map_err(store_error)?;
        let files = files_of(&mut tx, one.version).await?;
        tx.rollback().await.map_err(store_error)?;
        let asked = deploys.engine.dry_run_on(on, &one.subject, &files);
        let run = match tokio::time::timeout(ONE_TAKES, asked).await {
            Ok(run) => run.and_then(|run| supported(&run).map(|()| run)),
            Err(_) => return Ok(Found::NotChecked("The engine did not answer in time.")),
        };
        let found = match run {
            Ok(run) => {
                let compared = run.compared_with.map(|version| version.to_string());
                if compared.is_none() || compared != one.deployed {
                    return Ok(Found::NotChecked(
                        "The engine did not compare it with the deployed version.",
                    ));
                }
                let changed: Vec<String> = run
                    .members
                    .into_iter()
                    .filter(|member| DatasetClass::needs_decision(member.class))
                    .map(|member| member.name)
                    .collect();
                if changed.is_empty() {
                    Found::Unchanged
                } else {
                    Found::NeedsDecision(changed)
                }
            }
            // No engine answered, which says nothing about the graph.
            Err(e) if e.class() == Some(DEPLOY_UNAVAILABLE) => {
                return Ok(Found::NotChecked("The engine could not be asked."));
            }
            Err(e) if refused(&e) => Found::Refused {
                class: e.class().map(str::to_owned),
                message: e.message().to_owned(),
            },
            Err(_) => return Ok(Found::NotChecked("The engine could not be asked.")),
        };
        if self.keep(on, one, &found).await? {
            Ok(found)
        } else {
            Ok(Found::NotChecked(
                "The pipeline changed during the check. Check again.",
            ))
        }
    }

    /// Stores `found`, unless the pipeline has another live version or owner by now.
    async fn keep(&self, on: &EngineOn, one: &Candidate, found: &Found) -> Result<bool, ApiError> {
        let Some(outcome) = found.stored() else {
            return Ok(true);
        };
        let mut tx = self
            .store
            .workspace(one.subject.org_id, one.subject.workspace_id)
            .await
            .map_err(store_error)?;
        // A deploy locks the pipeline's row before it changes the live version.
        let same: Option<bool> = sqlx::query_scalar(
            "SELECT owner_principal = $2 AND NOT owner_unasked \
               AND engine_state IS DISTINCT FROM 'awaiting_owner' \
             FROM pipelines WHERE id = $1 AND deleted_at IS NULL FOR UPDATE",
        )
        .bind(one.subject.pipeline_id)
        .bind(one.subject.owner)
        .fetch_optional(&mut *tx)
        .await
        .map_err(sql_error)?;
        if same != Some(true) {
            return Ok(false);
        }
        let stored = sqlx::query(
            "INSERT INTO pipeline_engine_checks \
               (org_id, workspace_id, pipeline_id, version_id, engine_version, outcome) \
             SELECT org_id, workspace_id, pipeline_id, id, $3, $4 FROM pipeline_versions \
              WHERE pipeline_id = $1 AND id = $2 AND state = 'live' \
             ON CONFLICT (org_id, workspace_id, pipeline_id, engine_version) DO UPDATE \
               SET version_id = excluded.version_id, outcome = excluded.outcome, checked_at = now()",
        )
        .bind(one.subject.pipeline_id)
        .bind(one.version)
        .bind(&on.version)
        .bind(outcome)
        .execute(&mut *tx)
        .await
        .map_err(sql_error)?;
        if stored.rows_affected() == 0 {
            return Ok(false);
        }
        // What was found about earlier versions of the pipeline says nothing any more.
        sqlx::query(
            "DELETE FROM pipeline_engine_checks WHERE pipeline_id = $1 AND version_id <> $2",
        )
        .bind(one.subject.pipeline_id)
        .bind(one.version)
        .execute(&mut *tx)
        .await
        .map_err(sql_error)?;
        tx.commit().await.map_err(store_error)?;
        Ok(true)
    }

    /// `found` as the caller may see it.
    async fn shown(
        &self,
        deploys: &Deploys,
        caller: &Caller,
        one: &Candidate,
        found: Found,
    ) -> Result<CheckedPipeline, ApiError> {
        let (ws, owner) = (one.subject.workspace_id, one.subject.owner);
        // Whoever may change the pipeline reads its files, and so its datasets' names.
        let whole =
            self.may(caller, "write", ws, owner).await? || self.holds(caller, "manage", ws).await?;
        let mut shown = CheckedPipeline {
            id: PipelineId::from_uuid(one.subject.pipeline_id).to_string(),
            name: one.subject.name.clone(),
            outcome: CheckOutcome::Unchanged,
            datasets: Vec::new(),
            class: None,
            message: None,
        };
        match found {
            Found::Unchanged => {}
            Found::NeedsDecision(mut names) => {
                if !whole {
                    let mut tx = self
                        .store
                        .workspace(caller.org_id, ws)
                        .await
                        .map_err(store_error)?;
                    let seen = deploys
                        .tables
                        .visible(&mut tx, caller, &one.subject, &names)
                        .await?;
                    tx.rollback().await.map_err(store_error)?;
                    names.retain(|name| seen.contains(name));
                }
                shown.outcome = CheckOutcome::NeedsDecision;
                shown.datasets = names
                    .into_iter()
                    .map(|name| ChangedDataset { name })
                    .collect();
            }
            Found::Refused { class, message } => {
                shown.outcome = CheckOutcome::Refused;
                shown.class = class;
                shown.message = whole.then_some(message);
            }
            Found::NotChecked(why) => {
                shown.outcome = CheckOutcome::NotChecked;
                shown.message = Some(why.to_owned());
            }
        }
        Ok(shown)
    }
}

/// Writes the call's record and keeps its answer.
async fn recorded(
    tx: &mut TenantTx,
    by: &By,
    compute: (Uuid, &str),
    counts: EngineChecks,
    answer: &ComputePipelineChecks,
    reservation: Option<&idempotency::Reservation>,
) -> Result<StoredAnswer, ApiError> {
    let texts = [
        counts.unchanged,
        counts.needs_decision,
        counts.refused,
        counts.not_checked,
    ]
    .map(|count| count.to_string());
    by.compute(
        tx,
        &CHECK_ENGINE,
        compute,
        &[
            ("unchanged", &texts[0]),
            ("needs_decision", &texts[1]),
            ("refused", &texts[2]),
            ("not_checked", &texts[3]),
        ],
    )
    .await?;
    let body = serde_json::to_value(answer).map_err(|_| internal("a check does not serialize"))?;
    let answer = StoredAnswer::new(StatusCode::OK, body);
    idempotency::store_answer(tx, reservation, &answer).await?;
    Ok(answer)
}
