// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The engine of a pipeline's compute, as the pipelines module asks it about a deployment.
//!
//! - **It asks the pipeline's own compute.** A pipeline without one is refused before any engine is asked.
//! - **It asks as a principal.** The live version is read as the owner, a check is made as its caller, the
//!   check of a deployed version on another engine as the owner, and the engine decides with that principal's grants. No session here is without the engine's limit on paths.
//! - **It adds nothing to what the engine says.** A plan that leaves out a fact a deploy depends on is refused with
//!   that fact's name, and a version is never counted here.
//! - **It lets no user code through that a compute may not run.** [`customer_code`] decides, and in 0.2 it allows none.
//! - **It starts without a certificate.** The engines are reached with the program certificate, which exists after
//!   `platformd admin init`. Until it is found, every call is answered as a compute that does not answer.
//! - **It does not deploy yet.** A real `StartRun` deploys and then runs, which is not what [`Engine::deploy`] promises.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use krishiv_platform_api::task_session::{
    Capture, Captured, EngineAnswer, OpenAnswer, TaskSession, TaskSessions as _, TaskStatement,
};
use krishiv_platform_api::{Caller, store_error};
use krishiv_platform_computes::customer_code::{
    self, ActAsPath, CustomerCodeRefusal, PythonSandbox, customer_code,
};
use krishiv_platform_computes::statement_api::{
    ConnectEngine, ConnectSessions, GraphAnswer, GraphText, KEEP_EVERY,
};
use krishiv_platform_pipelines::project::{self, Files};
use krishiv_platform_pipelines::seams::{
    DatasetClass, DeployAsk, Deployed, DryRun, Engine, EngineOn, GraphProblem, SeamFuture, Subject,
    graph_refused,
};
use krishiv_platform_pipelines::{DEPLOY_UNAVAILABLE, USER_CODE_UNSUPPORTED};
use krishiv_platform_store::Store;
use krishiv_platform_types::clock::Clock;
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode, PipelineId, PlatformId as _};
use serde_json::Value;
use tokio::sync::OnceCell;
use uuid::Uuid;

use crate::install_authority::InstallAuthority;
use crate::log_text::log_error;
use crate::pipeline_plan::{NoMember, planned};
use crate::pipeline_runs::{no_engine, sql_error, unavailable};
use crate::program_engine::{RETRY_AFTER, tls_source};
use crate::statement_access::DecisionStatements;

/// The engine's record of the pipeline whose state is in one folder.
pub(crate) const LIVE: &str = "SELECT CAST(pipeline_id AS STRING), CAST(deployment_version AS STRING), graph_fingerprint \
                    FROM system.pipelines WHERE storage = :storage";

/// One record is expected; a second one shows that the answer is not about one pipeline.
pub(crate) const LIVE_ROWS: Capture = Capture {
    max_rows: 2,
    max_bytes: 64 * 1024,
};

/// What a pipeline's compute offers user code: nothing yet. No released engine has a Python sandbox, and a compute on
/// one machine is not separated from the platform. Once an engine has the sandbox, these are the facts of the member
/// that runs the pipeline.
const COMPUTE: customer_code::Member = customer_code::Member {
    path: ActAsPath::MemberToken,
    python_sandbox: PythonSandbox::Off,
    separates_customer_code: false,
};

/// What an engine without the table [`LIVE`] reads says.
const NO_TABLE: &str = "TABLE_OR_VIEW_NOT_FOUND";

/// The engines that the computes run.
pub(crate) struct PipelineEngine {
    store: Store,
    clock: Arc<dyn Clock>,
    authority: Arc<InstallAuthority>,
    /// Set once the program certificate is found.
    sessions: OnceCell<ConnectSessions>,
    /// No read of the certificate before this.
    not_before: Mutex<Option<Instant>>,
}

impl PipelineEngine {
    /// Over the engines that the program certificate of `authority` reaches.
    pub(crate) fn new(
        store: Store,
        clock: Arc<dyn Clock>,
        authority: Arc<InstallAuthority>,
    ) -> Self {
        Self {
            store,
            clock,
            authority,
            sessions: OnceCell::new(),
            not_before: Mutex::new(None),
        }
    }

    /// The sessions, made at the first call that finds the program certificate. A read that found none, or failed, is
    /// not repeated for [`RETRY_AFTER`].
    async fn sessions(&self) -> Result<&ConnectSessions, ApiError> {
        if let Some(sessions) = self.sessions.get() {
            return Ok(sessions);
        }
        if !self.may_read() {
            return Err(no_engine());
        }
        let certificate = match self.authority.statements_certificate().await {
            Ok(Some(certificate)) => certificate,
            Ok(None) => return Err(no_engine()),
            Err(e) => {
                log_error("pipeline_engine", Some("program certificate"), &e);
                return Err(no_engine());
            }
        };
        Ok(self
            .sessions
            .get_or_init(|| async {
                let engine = ConnectEngine::new(tls_source(certificate), KEEP_EVERY);
                let access = DecisionStatements::new(self.store.clone(), Arc::clone(&self.clock));
                ConnectSessions::new(self.store.clone(), engine, Arc::new(access))
            })
            .await)
    }

    fn may_read(&self) -> bool {
        let now = Instant::now();
        let mut not_before = self
            .not_before
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if not_before.is_some_and(|t| now < t) {
            return false;
        }
        *not_before = now.checked_add(RETRY_AFTER);
        true
    }

    /// A session on the pipeline's compute that acts as `run_as`. It is not open yet.
    async fn session(&self, subject: &Subject, run_as: Uuid) -> Result<TaskSession, ApiError> {
        let mut tx = self
            .store
            .workspace(subject.org_id, subject.workspace_id)
            .await
            .map_err(store_error)?;
        let compute: Option<Option<Uuid>> = sqlx::query_scalar(
            "SELECT compute_id FROM pipelines \
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND deleted_at IS NULL",
        )
        .bind(subject.org_id)
        .bind(subject.workspace_id)
        .bind(subject.pipeline_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(sql_error)?;
        tx.rollback().await.map_err(store_error)?;
        let compute_id = compute.flatten().ok_or_else(no_compute)?;
        Ok(TaskSession {
            org_id: subject.org_id,
            workspace_id: subject.workspace_id,
            compute_id,
            session_id: Uuid::now_v7(),
            engine: None,
            run_as,
            tags: BTreeMap::from([(
                "pipeline_id",
                PipelineId::from_uuid(subject.pipeline_id).to_string(),
            )]),
        })
    }

    async fn live_inner(&self, subject: &Subject) -> Result<Option<Deployed>, ApiError> {
        let mut session = self.session(subject, subject.owner).await?;
        let sessions = self.sessions().await?;
        let answer = match sessions.open(&session).await {
            OpenAnswer::Open(engine) => {
                session.engine = Some(engine);
                let query_id = Uuid::now_v7().to_string();
                let statement = TaskStatement {
                    query_id: &query_id,
                    sql: LIVE,
                    parameters: &BTreeMap::from([("storage".to_owned(), subject.storage.clone())]),
                    follow: false,
                    capture: Some(LIVE_ROWS),
                };
                live_of(sessions.run(&session, statement).await)
            }
            OpenAnswer::Failed { class, message } => Err(refused(class, message)),
            OpenAnswer::Gone | OpenAnswer::NoAnswer => Err(no_engine()),
        };
        // An open whose answer was lost may have left a session too.
        sessions.close(&session).await;
        answer
    }

    /// The newest running member of `compute`, also one that an upgrade started beside the serving one.
    async fn newest(
        &self,
        org: Uuid,
        workspace: Uuid,
        compute: Uuid,
    ) -> Result<Option<EngineOn>, ApiError> {
        let mut tx = self
            .store
            .workspace(org, workspace)
            .await
            .map_err(store_error)?;
        let member: Option<(Uuid, Option<String>)> = sqlx::query_as(
            "SELECT id, engine_version FROM compute_members \
             WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND state = 'running' \
               AND address IS NOT NULL \
             ORDER BY id DESC LIMIT 1",
        )
        .bind(org)
        .bind(workspace)
        .bind(compute)
        .fetch_optional(&mut *tx)
        .await
        .map_err(sql_error)?;
        tx.rollback().await.map_err(store_error)?;
        Ok(member.and_then(|(member_id, version)| {
            version.map(|version| EngineOn { member_id, version })
        }))
    }

    /// The check of `files` as `run_as`: on the member `on`, or without one on the member that takes sessions.
    async fn check(
        &self,
        run_as: Uuid,
        on: Option<&EngineOn>,
        subject: &Subject,
        files: &Files,
    ) -> Result<DryRun, ApiError> {
        let definition = project::definition(files)?;
        let session = self.session(subject, run_as).await?;
        let graph = GraphText {
            catalog: definition.catalog.as_deref(),
            schema: definition.schema.as_deref(),
            settings: &definition.settings,
            storage: &subject.storage,
            files: &definition.files,
        };
        let sessions = self.sessions().await?;
        let answer = match on {
            Some(on) => sessions.check_graph_on(&session, on.member_id, graph).await,
            None => sessions.check_graph(&session, graph).await,
        };
        let run = dry_run_of(answer)?;
        self.may_run(&run)?;
        Ok(run)
    }
}

impl Engine for PipelineEngine {
    fn live<'a>(&'a self, subject: &'a Subject) -> SeamFuture<'a, Option<Deployed>> {
        Box::pin(self.live_inner(subject))
    }

    fn dry_run<'a>(
        &'a self,
        caller: &'a Caller,
        subject: &'a Subject,
        files: &'a Files,
    ) -> SeamFuture<'a, DryRun> {
        Box::pin(self.check(caller.principal_id, None, subject, files))
    }

    fn engine_of<'a>(
        &'a self,
        org: Uuid,
        workspace: Uuid,
        compute: Uuid,
    ) -> SeamFuture<'a, Option<EngineOn>> {
        Box::pin(self.newest(org, workspace, compute))
    }

    fn dry_run_on<'a>(
        &'a self,
        on: &'a EngineOn,
        subject: &'a Subject,
        files: &'a Files,
    ) -> SeamFuture<'a, DryRun> {
        Box::pin(self.check(subject.owner, Some(on), subject, files))
    }

    fn may_run(&self, run: &DryRun) -> Result<(), ApiError> {
        user_code_may_run(run, customer_code(&COMPUTE))
    }

    fn deploy<'a>(
        &'a self,
        _subject: &'a Subject,
        _ask: &'a DeployAsk,
    ) -> SeamFuture<'a, Deployed> {
        Box::pin(async {
            Err(ApiError::new(
                ErrorCode::Conflict,
                "The engine cannot deploy a pipeline without running it.",
            )
            .with_class(DEPLOY_UNAVAILABLE, None))
        })
    }
}

/// The live version in the answer to [`LIVE`]. Only a whole answer without a row says that there is none.
pub(crate) fn live_of(answer: EngineAnswer) -> Result<Option<Deployed>, ApiError> {
    match answer {
        EngineAnswer::Captured(rows) if rows.rows.is_empty() && !rows.truncated => Ok(None),
        EngineAnswer::Captured(rows) => deployed(&rows)
            .map(Some)
            .ok_or_else(|| unreadable("the engine's record of the pipeline")),
        EngineAnswer::Failed { class, .. } if class == NO_TABLE => Err(unavailable()),
        EngineAnswer::Failed { class, message } => Err(refused(class, message)),
        EngineAnswer::Done | EngineAnswer::NotCaptured(_) => {
            Err(unreadable("the engine's record of the pipeline"))
        }
        EngineAnswer::SessionNotOpen
        | EngineAnswer::OutcomeUnknown { .. }
        | EngineAnswer::NoAnswer => Err(no_engine()),
    }
}

/// The one record in `rows`.
fn deployed(rows: &Captured) -> Option<Deployed> {
    let ([row], false) = (rows.rows.as_slice(), rows.truncated) else {
        return None;
    };
    let [id, version, fingerprint] = row.as_slice() else {
        return None;
    };
    Some(Deployed {
        engine_pipeline_id: id.as_str()?.parse().ok()?,
        version: version.as_str()?.parse().ok()?,
        fingerprint: fingerprint.as_str().filter(|f| !f.is_empty())?.to_owned(),
        deploy_id: None,
    })
}

/// The check's [`DryRun`], or why there is none: the files make no graph, no engine answered, or the plans lack facts.
///
/// The graph is named by its fingerprint: the session that held it is closed, and the same files make the same one.
pub(crate) fn dry_run_of(answer: GraphAnswer) -> Result<DryRun, ApiError> {
    let messages = match answer {
        GraphAnswer::Planned(messages) => messages,
        GraphAnswer::Refused {
            class,
            message,
            file,
        } => {
            return Err(graph_refused(&[GraphProblem {
                message,
                class: Some(class),
                file,
                line: None,
                column: None,
                dataset: None,
            }]));
        }
        GraphAnswer::Gone | GraphAnswer::NoAnswer => return Err(no_engine()),
    };
    let mut unknown = BTreeSet::new();
    let mut problems = Vec::new();
    let mut members = Vec::new();
    // What every plan says of the whole graph.
    let mut whole: Option<(Option<String>, Option<Option<u64>>)> = None;
    for message in &messages {
        let plan = match planned(message) {
            Ok(Some(plan)) => plan,
            Ok(None) => continue,
            Err(_) => return Err(unreadable("the engine's plan")),
        };
        let fingerprint = plan.graph_fingerprint.clone().filter(|f| !f.is_empty());
        let said = (fingerprint, plan.compared_version);
        if whole.get_or_insert_with(|| said.clone()) != &said {
            return Err(unreadable("the engine's plan"));
        }
        match plan.member() {
            Ok(member) => members.push(member),
            Err(NoMember::Unknown(facts)) => unknown.extend(facts),
            Err(NoMember::Column(path)) => problems.push(GraphProblem {
                message: format!(
                    "The column `{path}` of `{}` has a type that a table cannot hold.",
                    plan.name
                ),
                class: None,
                file: None,
                line: None,
                column: None,
                dataset: Some(plan.name),
            }),
        }
    }
    if !problems.is_empty() {
        return Err(graph_refused(&problems));
    }
    let (fingerprint, compared) = whole.unwrap_or_default();
    if fingerprint.is_none() {
        unknown.insert("fingerprint");
    }
    if compared.is_none() {
        unknown.insert("compared_version");
    }
    if let (Some(fingerprint), Some(compared_with), true) =
        (fingerprint, compared, unknown.is_empty())
    {
        return Ok(DryRun {
            graph: fingerprint.clone(),
            fingerprint,
            compared_with,
            members,
        });
    }
    let unknown: Vec<&str> = unknown.into_iter().collect();
    let facts = serde_json::Map::from_iter([("unknown".to_owned(), Value::from(unknown.clone()))]);
    Err(ApiError::new(
        ErrorCode::Conflict,
        format!(
            "The pipeline's files make a graph, but the engine of this compute does not say everything a deploy \
             depends on: {}.",
            unknown.join(", ")
        ),
    )
    .with_class(DEPLOY_UNAVAILABLE, None)
    .with_facts(facts))
}

/// Refuses a graph with user code where `allowed` does not let the compute run it.
///
/// A removed dataset runs nothing, so a pipeline can still get rid of its user code.
fn user_code_may_run(
    run: &DryRun,
    allowed: Result<(), CustomerCodeRefusal>,
) -> Result<(), ApiError> {
    let with_code = run
        .members
        .iter()
        .find(|member| member.user_code && member.class != DatasetClass::Removed);
    match (with_code, allowed) {
        (Some(member), Err(_)) => Err(ApiError::unprocessable(format!(
            "The dataset `{}` runs Python or other user code, which a pipeline cannot run in this release.",
            member.name
        ))
        .with_class(USER_CODE_UNSUPPORTED, None)),
        _ => Ok(()),
    }
}

/// What the engine refused, in its words.
fn refused(class: String, message: String) -> ApiError {
    ApiError::new(ErrorCode::Conflict, message).with_class(class, None)
}

/// An answer that is not what was asked for.
fn unreadable(what: &'static str) -> ApiError {
    no_engine().with_cause(Cause::new(what).words(" cannot be read"))
}

/// The pipeline has no compute to ask.
fn no_compute() -> ApiError {
    ApiError::new(ErrorCode::Conflict, "This pipeline has no compute.")
        .with_hint("Choose a shared compute in the pipeline's settings.")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const ID: &str = "0197b0a0-0000-7000-8000-000000000001";

    fn rows(rows: Vec<Vec<Value>>, truncated: bool) -> EngineAnswer {
        EngineAnswer::Captured(Box::new(Captured {
            rows,
            truncated,
            ..Captured::default()
        }))
    }

    fn row(version: &str) -> Vec<Value> {
        vec![json!(ID), json!(version), json!("abc")]
    }

    #[test]
    fn a_record_is_the_live_version_as_the_engine_has_it() {
        let live = live_of(rows(vec![row("7")], false)).ok().flatten();
        let live = live.map(|d| {
            (
                d.engine_pipeline_id.to_string(),
                d.version,
                d.fingerprint,
                d.deploy_id,
            )
        });
        assert_eq!(live, Some((ID.to_owned(), 7, "abc".to_owned(), None)));
    }

    #[test]
    fn only_a_whole_empty_answer_says_that_nothing_is_deployed() {
        assert_eq!(live_of(rows(Vec::new(), false)), Ok(None));
        let null = vec![json!(ID), json!("7"), Value::Null];
        for answer in [
            rows(Vec::new(), true),
            rows(vec![row("7")], true),
            rows(vec![row("7"), row("8")], false),
            rows(vec![row("-1")], false),
            rows(vec![null], false),
            rows(vec![vec![json!(ID)]], false),
            EngineAnswer::Done,
            EngineAnswer::NotCaptured("a type".to_owned()),
            EngineAnswer::SessionNotOpen,
            EngineAnswer::OutcomeUnknown { reason: None },
            EngineAnswer::NoAnswer,
        ] {
            let status = live_of(answer.clone()).map_err(|e| e.status());
            assert_eq!(status, Err(503), "{answer:?}");
        }
    }

    #[test]
    fn an_engine_without_the_record_table_cannot_have_pipelines() {
        let failed = |class: &str| {
            live_of(EngineAnswer::Failed {
                class: class.to_owned(),
                message: "no".to_owned(),
            })
        };
        assert_eq!(failed(NO_TABLE), Err(unavailable()));
        let other = failed("INSUFFICIENT_PERMISSIONS").map_err(|e| e.class().map(str::to_owned));
        assert_eq!(other, Err(Some("INSUFFICIENT_PERMISSIONS".to_owned())));
    }

    #[test]
    fn a_refused_graph_names_its_class_and_file() {
        let error = dry_run_of(GraphAnswer::Refused {
            class: "PARSE_SYNTAX_ERROR".to_owned(),
            message: "Syntax error.".to_owned(),
            file: Some("transformations/a.sql".to_owned()),
        });
        let problem = GraphProblem {
            message: "Syntax error.".to_owned(),
            class: Some("PARSE_SYNTAX_ERROR".to_owned()),
            file: Some("transformations/a.sql".to_owned()),
            line: None,
            column: None,
            dataset: None,
        };
        assert_eq!(error, Err(graph_refused(&[problem])));
        for none in [GraphAnswer::NoAnswer, GraphAnswer::Gone] {
            assert_eq!(dry_run_of(none).map_err(|e| e.status()), Err(503));
        }
    }

    /// The plan of one dataset, with `extra`.
    fn plan(extra: Value) -> String {
        let mut plan = json!({
            "name": "main.sales.daily", "change": "added", "decision": null,
            "refresh_reasons": [], "lints": [],
            "schema": {"type": "struct", "fields": [
                {"name": "id", "type": "long", "nullable": true, "metadata": {}},
            ]},
        });
        if let (Some(plan), Value::Object(extra)) = (plan.as_object_mut(), extra) {
            plan.extend(extra);
        }
        format!("Plan: {plan}")
    }

    /// The plan with every fact, of the graph `fingerprint`.
    fn full(fingerprint: &str) -> String {
        plan(json!({
            "kind": "materialized_view", "reads": [], "user_code": false, "auto_cdc": false,
            "check_actions": [], "connections": [], "graph_fingerprint": fingerprint, "compared_version": null,
        }))
    }

    #[test]
    fn a_plan_that_leaves_out_facts_is_refused_with_their_names() {
        let refused = |plans: Vec<String>| {
            let mut messages = vec!["Run is RUNNING.".to_owned()];
            messages.extend(plans);
            let e = dry_run_of(GraphAnswer::Planned(messages)).err();
            e.map(|e| (e.class().map(str::to_owned), e.message().to_owned()))
        };
        let ends = |plans: Vec<String>, end: &str| {
            let (class, message) = refused(plans).unwrap_or_default();
            assert_eq!(class.as_deref(), Some(DEPLOY_UNAVAILABLE));
            assert!(message.ends_with(end), "{message}");
        };
        ends(
            vec![plan(json!({}))],
            ": auto_cdc, check_actions, compared_version, connections, fingerprint, kind, reads, user_code.",
        );
        // What engine 0.4.0 says.
        ends(
            vec![plan(json!({
                "kind": "materialized_view", "reads": [], "graph_fingerprint": "abc", "compared_version": null,
            }))],
            ": auto_cdc, check_actions, connections, user_code.",
        );
        ends(vec![full("")], ": fingerprint.");
        ends(Vec::new(), ": compared_version, fingerprint.");
    }

    /// The plan of the dataset with every fact but those of `changed`, which replace them; `null` leaves one out.
    fn full_but(changed: Value) -> String {
        let text = full("abc");
        let mut plan: Value = serde_json::from_str(text.strip_prefix("Plan: ").unwrap_or_default())
            .unwrap_or_default();
        if let (Some(plan), Value::Object(changed)) = (plan.as_object_mut(), changed) {
            for (key, value) in changed {
                if value.is_null() {
                    plan.remove(&key);
                } else {
                    plan.insert(key, value);
                }
            }
        }
        format!("Plan: {plan}")
    }

    /// What the check of a pipeline with `plans` answers: its class and its sentence, or nothing for a plan.
    fn checked(plans: Vec<String>) -> Option<(Option<String>, String)> {
        dry_run_of(GraphAnswer::Planned(plans))
            .and_then(|run| user_code_may_run(&run, customer_code(&COMPUTE)))
            .err()
            .map(|e| (e.class().map(str::to_owned), e.message().to_owned()))
    }

    #[test]
    fn a_dataset_with_user_code_is_refused_and_named() {
        let python = json!({"name": "main.sales.scored", "user_code": true});
        assert_eq!(
            checked(vec![full("abc"), full_but(python)]),
            Some((
                Some(USER_CODE_UNSUPPORTED.to_owned()),
                "The dataset `main.sales.scored` runs Python or other user code, which a pipeline cannot run in this \
                 release."
                    .to_owned()
            ))
        );
    }

    #[test]
    fn a_dataset_that_may_have_user_code_is_refused() {
        let (class, message) =
            checked(vec![full("abc"), full_but(json!({"user_code": null}))]).unwrap_or_default();
        assert_eq!(class.as_deref(), Some(DEPLOY_UNAVAILABLE));
        assert!(message.ends_with(": user_code."), "{message}");
    }

    #[test]
    fn sql_and_the_removal_of_user_code_are_not_refused() {
        assert_eq!(checked(vec![full("abc")]), None);
        let removed = json!({"change": "removed", "user_code": true});
        assert_eq!(checked(vec![full("abc"), full_but(removed)]), None);
    }

    #[test]
    fn a_compute_that_may_run_user_code_gets_it() {
        let run = dry_run_of(GraphAnswer::Planned(vec![full_but(
            json!({"user_code": true}),
        )]));
        assert_eq!(run.and_then(|run| user_code_may_run(&run, Ok(()))), Ok(()));
    }

    #[test]
    fn plans_with_every_fact_are_a_dry_run_of_one_graph() {
        let run = dry_run_of(GraphAnswer::Planned(vec![full("abc")]));
        let run = run.map(|r| (r.fingerprint, r.compared_with, r.members.len()));
        assert_eq!(run, Ok(("abc".to_owned(), None, 1)));
        let two = dry_run_of(GraphAnswer::Planned(vec![full("abc"), full("xyz")]));
        assert_eq!(two.map_err(|e| e.status()), Err(503));
    }

    #[test]
    fn a_plan_that_cannot_be_read_is_no_answer() {
        let answer = dry_run_of(GraphAnswer::Planned(vec!["Plan: [".to_owned()]));
        assert_eq!(answer.map_err(|e| e.status()), Err(503));
    }
}
