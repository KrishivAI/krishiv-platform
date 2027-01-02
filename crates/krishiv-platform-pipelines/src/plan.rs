// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The check of a version against the engine: its dry run, what the platform refuses of it, the decisions it needs, and
//! what a caller is shown of it.

use std::collections::{BTreeMap, BTreeSet};

use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use krishiv_platform_api::audited::Attempt;
use krishiv_platform_api::idempotency::{self, StoredAnswer};
use krishiv_platform_api::{Caller, HttpError, store_error};
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{ApiError, ErrorCode};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::Row as _;
use uuid::Uuid;

use crate::api::{ChangedDataset, PipelineChanges, PipelinePlan, PlannedDataset};
use crate::checks::{bad_field, internal, not_found, sql_error};
use crate::copies::Copied;
use crate::copies::graph::{origin, schemas};
use crate::deploy::{Deploys, makers, subject_of};
use crate::pipelines::{Pipelines, Row, Target, Which, contents, denied, number_of};
use crate::project::Files;
use crate::record::By;
use crate::routes::VALIDATE;
use crate::seams::{DatasetClass, DatasetKind, Decision, DryRun, Member, Source, Subject};

/// The class of a deploy that has no decision for a dataset that needs one.
pub const DECISION_REQUIRED: &str = "KRISHIV_PIPELINE_STATE_DECISION_REQUIRED";
/// The class of a plan that no longer fits: the files, their data or the engine's version changed since.
pub const PLAN_STALE: &str = "KRISHIV_PLAN_STALE";
/// The class of a dataset whose table name another table has.
pub const TARGET_EXISTS: &str = "KRISHIV_PIPELINE_TARGET_EXISTS";
/// The class of Python or a sink's own code in a deploy by someone other than the owner.
pub const USER_CODE_REQUIRES_OWNER: &str = "KRISHIV_PIPELINE_USER_CODE_REQUIRES_OWNER";
/// The class of a check with an action other than `warn`.
pub const CHECK_ACTION_UNSUPPORTED: &str = "KRISHIV_PIPELINE_CHECK_ACTION_UNSUPPORTED";
/// The class of a flow that this release does not run.
pub const FLOW_UNSUPPORTED: &str = "KRISHIV_PIPELINE_FLOW_UNSUPPORTED";

/// A dry run that the platform accepts, with the sources it found: what a version's `plan` holds, so that a sweep can
/// finish a deploy without another dry run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Planned {
    pub(crate) run: DryRun,
    pub(crate) sources: Vec<Source>,
    /// How its datasets stand to production: only for a copy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) copied: Option<Copied>,
}

impl Planned {
    pub(crate) fn value(&self) -> Result<Value, ApiError> {
        serde_json::to_value(self).map_err(|_| internal("a plan does not serialize"))
    }

    pub(crate) fn of(value: Value) -> Result<Self, ApiError> {
        serde_json::from_value(value).map_err(|_| internal("a stored plan is not one"))
    }

    fn answer(&self, number: i32) -> Result<PipelinePlan, ApiError> {
        let datasets: Vec<PlannedDataset> = self
            .run
            .members
            .iter()
            .map(|member| PlannedDataset {
                name: member.name.clone(),
                kind: member.kind,
                change: member.class,
                reasons: member.reasons.clone(),
                warnings: member.lints.clone(),
                reads: member.reads.clone(),
                user_code: member.user_code,
                decisions: offered(member).to_vec(),
                full_refresh_may_lose_data: may_lose(member),
            })
            .collect();
        Ok(PipelinePlan {
            version: number_of(number)?,
            fingerprint: self.run.fingerprint.clone(),
            compared_with: self.run.compared_with,
            datasets,
        })
    }
}

/// The decisions that `member` may take; none where it needs none.
///
/// `keep` is only for a streaming table whose stateful operators still fit their state: a materialized view that keeps
/// its rows after its query changed would hold rows of two queries.
pub(crate) fn offered(member: &Member) -> &'static [Decision] {
    if !member.class.needs_decision() || member.kind == DatasetKind::TemporaryView {
        &[]
    } else if member.kind == DatasetKind::StreamingTable && member.operators_match {
        &[Decision::Keep, Decision::FullRefresh]
    } else {
        &[Decision::FullRefresh]
    }
}

/// Whether a full refresh that `member` is offered can lose rows. A materialized view is computed from tables; a
/// streaming table reads its sources again, which may no longer hold what it has.
fn may_lose(member: &Member) -> bool {
    member.kind == DatasetKind::StreamingTable && offered(member).contains(&Decision::FullRefresh)
}

/// Refuses `decisions` that do not fit `run`, and a dataset of `run` that needs one and has none.
pub(crate) fn decided(
    run: &DryRun,
    decisions: &BTreeMap<String, Decision>,
) -> Result<(), ApiError> {
    for (name, decision) in decisions {
        let options = run
            .members
            .iter()
            .find(|member| member.name == *name)
            .map(offered)
            .unwrap_or_default();
        if options.is_empty() {
            return Err(bad_field(
                "decisions",
                "names a dataset that needs no decision",
            ));
        }
        if !options.contains(decision) {
            return Err(bad_field(
                "decisions",
                "keeps a dataset whose data does not fit its new definition: only `full_refresh` is possible",
            ));
        }
    }
    let open: Vec<Value> = run
        .members
        .iter()
        .filter(|member| !offered(member).is_empty() && !decisions.contains_key(&member.name))
        .map(|member| {
            json!({
                "name": member.name,
                "change": member.class,
                "reasons": member.reasons,
                "decisions": offered(member),
                "full_refresh_may_lose_data": may_lose(member),
            })
        })
        .collect();
    if open.is_empty() {
        return Ok(());
    }
    let mut facts = Map::new();
    facts.insert("datasets".to_owned(), Value::Array(open));
    Err(ApiError::new(
        ErrorCode::Conflict,
        "A changed dataset needs a decision about the data it already has.",
    )
    .with_class(DECISION_REQUIRED, None)
    .with_hint("Deploy again with a decision for each dataset in `datasets`.")
    .with_facts(facts))
}

/// Refuses what this release cannot run.
pub(crate) fn supported(run: &DryRun) -> Result<(), ApiError> {
    for member in &run.members {
        if member.auto_cdc {
            return Err(ApiError::unprocessable(format!(
                "The dataset `{}` uses AUTO CDC, which is not available yet.",
                member.name
            ))
            .with_class(FLOW_UNSUPPORTED, None));
        }
        if let Some(action) = member.check_actions.iter().find(|action| *action != "warn") {
            return Err(ApiError::unprocessable(format!(
                "A check of the dataset `{}` has the action `{action}`: only `warn` is available.",
                member.name
            ))
            .with_class(CHECK_ACTION_UNSUPPORTED, None));
        }
    }
    Ok(())
}

/// Refuses user code from anyone but the owner: once deployed it runs with the owner's rights.
pub(crate) fn owners_code(caller: &Caller, row: &Row, run: &DryRun) -> Result<(), ApiError> {
    if caller.principal_id == row.owner || !run.members.iter().any(|member| member.user_code) {
        return Ok(());
    }
    let owner = row.owner_name.as_deref().unwrap_or("its owner");
    Err(denied(&format!(
        "This pipeline has Python code, which runs with its owner's rights. Only {owner} may deploy it."
    ))
    .with_class(USER_CODE_REQUIRES_OWNER, None))
}

/// The refusal of a plan that no longer fits.
pub(crate) fn stale() -> ApiError {
    ApiError::new(
        ErrorCode::Conflict,
        "The pipeline changed since this plan was made.",
    )
    .with_class(PLAN_STALE, None)
    .with_hint("Check the pipeline again and deploy the new plan.")
}

/// The files of the version `id`.
pub(crate) async fn files_of(tx: &mut TenantTx, id: Uuid) -> Result<Files, ApiError> {
    let list: Value = sqlx::query_scalar("SELECT files FROM pipeline_versions WHERE id = $1")
        .bind(id)
        .fetch_one(&mut **tx)
        .await
        .map_err(sql_error)?;
    let files = contents(tx, list).await?;
    Ok(files.into_iter().map(|f| (f.path, f.content)).collect())
}

impl Pipelines {
    /// The dry run of `files` as `caller`, refused where the platform cannot or may not run it.
    ///
    /// The dry run is outside every transaction: it can take as long as the graph's Python does.
    pub(crate) async fn checked_run(
        &self,
        deploys: &Deploys,
        caller: &Caller,
        subject: &Subject,
        files: &Files,
    ) -> Result<Planned, ApiError> {
        let mut tx = self
            .store
            .workspace(subject.org_id, subject.workspace_id)
            .await
            .map_err(store_error)?;
        let origin = origin(&mut tx, subject).await?;
        tx.rollback().await.map_err(store_error)?;
        let (run, copied) = if let Some(origin) = &origin {
            let (run, copied) = self
                .copy_run(deploys, caller, subject, files, origin)
                .await?;
            (run, Some(copied))
        } else {
            let mut run = deploys.engine.dry_run(caller, subject, files).await?;
            supported(&run)?;
            crate::expectations::attach(files, &mut run.members)?;
            (run, None)
        };
        let names: Vec<String> = run
            .members
            .iter()
            .filter(|member| member.has_table())
            .map(|member| member.name.clone())
            .collect();
        let mut tx = self
            .store
            .workspace(subject.org_id, subject.workspace_id)
            .await
            .map_err(store_error)?;
        if origin.is_some() {
            // Only for the checks below, which look at the schemas: the transaction is rolled back.
            self.copying()?
                .targets
                .make(
                    &mut tx,
                    &makers(caller.principal_id, subject),
                    subject,
                    &schemas(&run)?,
                )
                .await?;
        }
        let engine_id: Option<Uuid> =
            sqlx::query_scalar("SELECT engine_pipeline_id FROM pipelines WHERE id = $1")
                .bind(subject.pipeline_id)
                .fetch_one(&mut *tx)
                .await
                .map_err(sql_error)?;
        let taken = deploys
            .tables
            .taken(&mut tx, subject, engine_id, &names)
            .await?;
        if !taken.is_empty() {
            let mut facts = Map::new();
            facts.insert("datasets".to_owned(), json!(taken));
            return Err(ApiError::new(
                ErrorCode::Conflict,
                "A table that is not this pipeline's has the name of one of its datasets.",
            )
            .with_class(TARGET_EXISTS, None)
            .with_hint("Rename the dataset, or rename or drop the table.")
            .with_facts(facts));
        }
        let found = deploys
            .sources
            .resolve(&mut tx, caller, subject, &run)
            .await?;
        tx.rollback().await.map_err(store_error)?;
        let sources: BTreeSet<Source> = found.into_iter().collect();
        Ok(Planned {
            run,
            sources: sources.into_iter().collect(),
            copied,
        })
    }

    /// Checks the newest version and keeps the plan with it. Nothing is deployed.
    pub(crate) async fn validate(
        self,
        by: By,
        ws: Uuid,
        pipeline: String,
        reservation: Option<idempotency::Reservation>,
    ) -> Result<Response, ApiError> {
        let mut tx = self
            .store
            .workspace(by.caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let target = Target::read(&mut tx, &pipeline).await?;
        let begun = self.to_check(&mut tx, &by.caller, ws, &pipeline).await;
        tx.rollback().await.map_err(store_error)?;
        let made = match begun {
            Ok((row, files)) => self
                .validated(&by.caller, ws, &row, &files)
                .await
                .map(|planned| (row, planned)),
            Err(e) => Err(e),
        };
        let tx = self
            .store
            .workspace(by.caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let mut attempt = Attempt::begin(tx).await.map_err(|HttpError(e)| e)?;
        let made = match made {
            Ok((row, planned)) => {
                keep_plan(attempt.tx(), &by, &row, &planned, reservation.as_ref()).await
            }
            Err(e) => Err(e),
        };
        let answer = by.end(attempt, &VALIDATE, target.object(), made).await?;
        Ok(answer.into_response())
    }

    async fn to_check(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        ws: Uuid,
        pipeline: &str,
    ) -> Result<(Row, Files), ApiError> {
        let row = self.readable(tx, caller, ws, pipeline, Which::Live).await?;
        if !self.may(caller, "write", ws, row.owner).await?
            && !self.holds(caller, "manage", ws).await?
        {
            return Err(denied("Checking this pipeline needs WRITE on it."));
        }
        let files = files_of(tx, row.current).await?;
        Ok((row, files))
    }

    async fn validated(
        &self,
        caller: &Caller,
        ws: Uuid,
        row: &Row,
        files: &Files,
    ) -> Result<Planned, ApiError> {
        let subject = subject_of(caller.org_id, ws, row);
        self.checked_run(self.deploys()?, caller, &subject, files)
            .await
    }

    /// What the last check of the newest version found, for a caller who may only read: the changed datasets that they
    /// may see, and no more of them than the name. It asks no engine, so it never runs the pipeline's Python.
    pub(crate) async fn changes(
        &self,
        caller: &Caller,
        ws: Uuid,
        pipeline: &str,
    ) -> Result<PipelineChanges, ApiError> {
        let mut tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let row = self
            .readable(&mut tx, caller, ws, pipeline, Which::Live)
            .await?;
        let found = sqlx::query(
            "SELECT v.plan, (SELECT l.engine_version FROM pipeline_versions l \
             WHERE l.pipeline_id = v.pipeline_id AND l.state = 'live') AS live \
             FROM pipeline_versions v WHERE v.id = $1",
        )
        .bind(row.current)
        .fetch_optional(&mut *tx)
        .await
        .map_err(sql_error)?
        .ok_or_else(|| not_found(pipeline))?;
        let plan: Option<Value> = found.try_get("plan").map_err(sql_error)?;
        let live: Option<String> = found.try_get("live").map_err(sql_error)?;
        let version = number_of(row.number)?;
        let Some(planned) = plan.map(Planned::of).transpose()? else {
            return Ok(PipelineChanges {
                version,
                checked: false,
                up_to_date: false,
                datasets: Vec::new(),
            });
        };
        let mut names: Vec<String> = planned
            .run
            .members
            .iter()
            .filter(|member| member.class != DatasetClass::Unchanged)
            .map(|member| member.name.clone())
            .collect();
        // Whoever may change the pipeline reads its files, and so its datasets' names.
        if !self.may(caller, "write", ws, row.owner).await?
            && !self.holds(caller, "manage", ws).await?
        {
            let subject = subject_of(caller.org_id, ws, &row);
            let seen = self
                .deploys()?
                .tables
                .visible(&mut tx, caller, &subject, &names)
                .await?;
            names.retain(|name| seen.contains(name));
        }
        tx.rollback().await.map_err(store_error)?;
        Ok(PipelineChanges {
            version,
            checked: true,
            up_to_date: planned.run.compared_with.map(|v| v.to_string()) == live,
            datasets: names
                .into_iter()
                .map(|name| ChangedDataset { name })
                .collect(),
        })
    }
}

/// Keeps `planned` with the version it was made of, unless that version has been deployed since: its plan is then the
/// record of what was deployed.
async fn keep_plan(
    tx: &mut TenantTx,
    by: &By,
    row: &Row,
    planned: &Planned,
    reservation: Option<&idempotency::Reservation>,
) -> Result<StoredAnswer, ApiError> {
    sqlx::query(
        "UPDATE pipeline_versions SET plan = $2, graph_fingerprint = $3 \
         WHERE id = $1 AND state IN ('saved', 'needs_decision')",
    )
    .bind(row.current)
    .bind(planned.value()?)
    .bind(&planned.run.fingerprint)
    .execute(&mut **tx)
    .await
    .map_err(sql_error)?;
    by.pipeline(
        tx,
        &VALIDATE,
        (row.id, &row.name),
        &[],
        &[("version", &row.number.to_string())],
    )
    .await?;
    let body = serde_json::to_value(planned.answer(row.number)?)
        .map_err(|_| internal("a plan does not serialize"))?;
    let answer = StoredAnswer::new(StatusCode::OK, body);
    idempotency::store_answer(tx, reservation, &answer).await?;
    Ok(answer)
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::unwrap_used,
        reason = "tests: a failed unwrap is the test failing"
    )]

    use super::*;

    fn member(kind: DatasetKind, class: DatasetClass, operators_match: bool) -> Member {
        Member {
            name: "d".to_owned(),
            kind,
            class,
            operators_match,
            reasons: Vec::new(),
            lints: Vec::new(),
            columns: Vec::new(),
            reads: Vec::new(),
            user_code: false,
            check_actions: Vec::new(),
            auto_cdc: false,
            connections: Vec::new(),
            checks: Vec::new(),
        }
    }

    fn run(member: Member) -> DryRun {
        DryRun {
            graph: "g".to_owned(),
            fingerprint: "f".to_owned(),
            compared_with: None,
            members: vec![member],
        }
    }

    #[test]
    fn keep_is_only_for_a_streaming_table_whose_operators_match() {
        use DatasetClass::{
            Added, DefinitionChanged, FormatChanged, KeyChanged, OptionsChanged, Removed, Unchanged,
        };
        use DatasetKind::{MaterializedView, Sink, StreamingTable, TemporaryView};
        for class in [Unchanged, OptionsChanged, Added, Removed] {
            for kind in [MaterializedView, StreamingTable, Sink, TemporaryView] {
                assert!(
                    offered(&member(kind, class, true)).is_empty(),
                    "{kind:?} {class:?}"
                );
            }
        }
        for class in [FormatChanged, DefinitionChanged, KeyChanged] {
            assert_eq!(
                offered(&member(StreamingTable, class, true)),
                [Decision::Keep, Decision::FullRefresh]
            );
            assert_eq!(
                offered(&member(StreamingTable, class, false)),
                [Decision::FullRefresh]
            );
            for kind in [MaterializedView, Sink] {
                assert_eq!(offered(&member(kind, class, true)), [Decision::FullRefresh]);
            }
            assert!(offered(&member(TemporaryView, class, true)).is_empty());
        }
    }

    #[test]
    fn a_decision_is_needed_and_must_fit() {
        let view = run(member(
            DatasetKind::MaterializedView,
            DatasetClass::DefinitionChanged,
            true,
        ));
        let of = |decision| BTreeMap::from([("d".to_owned(), decision)]);
        let open = decided(&view, &BTreeMap::new()).unwrap_err();
        assert_eq!(open.class(), Some(DECISION_REQUIRED));
        assert!(decided(&view, &of(Decision::Keep)).is_err());
        assert!(decided(&view, &of(Decision::FullRefresh)).is_ok());

        let same = run(member(
            DatasetKind::MaterializedView,
            DatasetClass::Unchanged,
            true,
        ));
        assert!(decided(&same, &BTreeMap::new()).is_ok());
        assert!(decided(&same, &of(Decision::FullRefresh)).is_err());

        let unknown = BTreeMap::from([("gone".to_owned(), Decision::FullRefresh)]);
        let refused = decided(&same, &unknown).unwrap_err();
        assert!(refused.message().contains("needs no decision"));
    }

    #[test]
    fn python_is_refused_with_the_name_of_its_owner() {
        let owner = Uuid::now_v7();
        let mut row = Row {
            id: Uuid::now_v7(),
            name: "p".to_owned(),
            description: String::new(),
            managed_by: "console".to_owned(),
            mode: "triggered".to_owned(),
            storage: "s3://team/p".to_owned(),
            owner,
            owner_kind: None,
            owner_name: Some("Ana".to_owned()),
            current: Uuid::now_v7(),
            number: 1,
            version: 1,
            created_us: 0,
            updated_us: 0,
            deleted_us: None,
            engine_state: None,
            copy: None,
        };
        let by = |principal_id| Caller {
            org_id: Uuid::now_v7(),
            principal_id,
        };
        let sql = member(DatasetKind::StreamingTable, DatasetClass::Added, true);
        let mut python = sql.clone();
        python.user_code = true;
        let (sql, python) = (run(sql), run(python));
        let other = by(Uuid::now_v7());
        assert!(owners_code(&other, &row, &sql).is_ok());
        assert!(owners_code(&by(owner), &row, &python).is_ok());
        let refused = owners_code(&other, &row, &python).unwrap_err();
        assert_eq!(refused.class(), Some(USER_CODE_REQUIRES_OWNER));
        assert!(refused.message().contains("Only Ana may deploy it"));
        row.owner_name = None;
        let refused = owners_code(&other, &row, &python).unwrap_err();
        assert!(refused.message().contains("Only its owner may deploy it"));
    }

    #[test]
    fn auto_cdc_and_every_check_action_but_warn_are_refused() {
        let mut cdc = member(DatasetKind::StreamingTable, DatasetClass::Added, true);
        cdc.auto_cdc = true;
        assert_eq!(
            supported(&run(cdc)).unwrap_err().class(),
            Some(FLOW_UNSUPPORTED)
        );
        let mut checks = member(DatasetKind::StreamingTable, DatasetClass::Added, true);
        checks.check_actions = vec!["warn".to_owned()];
        assert!(supported(&run(checks.clone())).is_ok());
        checks.check_actions.push("drop".to_owned());
        assert_eq!(
            supported(&run(checks)).unwrap_err().class(),
            Some(CHECK_ACTION_UNSUPPORTED)
        );
    }
}
