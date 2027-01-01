// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The check of a pipeline's SQL files: a dry `StartRun` in an engine session of its own.
//!
//! - **The session is a job's.** It is opened with the same question about the run-as identity, in the same mode, and
//!   acts as that identity, so the engine decides with its grants. It is closed after the check, however that ended. A
//!   check whose caller goes away leaves it to the engine's idle limit.
//! - **It writes nothing.** A lost answer is no answer, and the check may be asked again under a new session id.
//! - **The catalog answers it only while it is on record.** A row of `pipeline_checks` names the member and the
//!   identity from before the first file until the check ends, or until [`RECORDED`] when the program stopped. Without
//!   the row the engine could resolve no name, so a check that cannot be recorded is not started.
//! - **A plan is whole or none.** The stream of a pipeline command ends without a mark, so only the engine's own last
//!   message says that every dataset was named ([`COMPLETED`]).

use std::collections::BTreeMap;

use krishiv_platform_api::task_session::{OpenAnswer, TaskSession};
use krishiv_platform_engine_client::proto::{
    CreateDataflowGraph, DefineSqlGraphElements, PipelineCommand, StartRun,
};
use krishiv_platform_engine_client::{CallError, EngineClient};
use krishiv_platform_store::StoreError;
use tokio::time::{Duration, Instant, timeout_at};
use uuid::Uuid;

use super::{ConnectSessions, NOT_BY_NAME, Place, ids, not_confirmed, session_unknown};

/// The engine's last message of a run that went well.
const COMPLETED: &str = "Run is COMPLETED.";

/// What [`NOT_BY_NAME`] says in a pipeline.
const GRAPH_NOT_BY_NAME: &str = "A pipeline's SQL reads and writes tables by name. A file path, a LOCATION, client \
     code, SET and temporary views are refused.";

/// The whole check, without the session's open and close.
const CHECK: Duration = Duration::from_secs(120);
/// How long a check's record counts when nothing removes it: the check, and the question what went wrong.
const RECORDED: Duration = Duration::from_secs(150);
/// The bytes of messages one check may send.
const MESSAGES_MAX: usize = 16 * 1024 * 1024;

/// A pipeline's definition as the engine is given it.
#[derive(Debug, Clone, Copy)]
pub struct GraphText<'a> {
    /// The catalog of a name without one. `None`: the session's own.
    pub catalog: Option<&'a str>,
    /// The schema of a name without one. `None`: the session's own.
    pub schema: Option<&'a str>,
    /// The settings its flows run with.
    pub settings: &'a BTreeMap<String, String>,
    /// Where the pipeline keeps its state: an absolute URI.
    pub storage: &'a str,
    /// Its SQL files: the text by the path in the project.
    pub files: &'a BTreeMap<String, String>,
}

/// What a check came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GraphAnswer {
    /// The engine planned the graph: its messages in order, without the last one.
    Planned(Vec<String>),
    /// The engine refused the graph, or the session.
    Refused {
        /// The error class.
        class: String,
        /// Its message.
        message: String,
        /// The file whose definition was refused. `None`: the refusal is not of one file.
        file: Option<String>,
    },
    /// No member of the compute can open the session under this id.
    Gone,
    /// The member did not answer, or not to the end.
    NoAnswer,
}

/// Why a check stopped before its end.
enum Stop {
    /// A call was refused or not answered, while this file was defined.
    Call(CallError, Option<String>),
    /// The answer is not a whole one.
    Broken,
}

impl ConnectSessions {
    /// Checks the graph in a new session, which it closes. `session` is not open yet, and its id was never used.
    pub async fn check_graph(&self, session: &TaskSession, graph: GraphText<'_>) -> GraphAnswer {
        let opened = self.open_inner(session).await;
        if !matches!(opened, OpenAnswer::Open(_)) {
            // An open whose answer was lost may have left a session.
            self.close_inner(session).await;
        }
        self.check_opened(session, opened, graph).await
    }

    /// The same on the member `member_id` of the session's compute, which need not take sessions yet: the one that an
    /// upgrade started beside the serving member. No other member is asked in its place.
    pub async fn check_graph_on(
        &self,
        session: &TaskSession,
        member_id: Uuid,
        graph: GraphText<'_>,
    ) -> GraphAnswer {
        let address = match self.place(session, member_id).await {
            Place::At(address) => address,
            Place::Ended => return GraphAnswer::Gone,
            Place::Unknown => return GraphAnswer::NoAnswer,
        };
        let opened = self.open_at(session, member_id, &address).await;
        if !matches!(opened, OpenAnswer::Open(_)) {
            self.free(session, member_id, &address).await;
        }
        self.check_opened(session, opened, graph).await
    }

    /// The check in the session that `opened` is the answer for. It closes the session when it is open.
    async fn check_opened(
        &self,
        session: &TaskSession,
        opened: OpenAnswer,
        graph: GraphText<'_>,
    ) -> GraphAnswer {
        let engine = match opened {
            OpenAnswer::Open(engine) => engine,
            OpenAnswer::Failed { class, message } => {
                return GraphAnswer::Refused {
                    class,
                    message,
                    file: None,
                };
            }
            OpenAnswer::Gone => return GraphAnswer::Gone,
            OpenAnswer::NoAnswer => return GraphAnswer::NoAnswer,
        };
        let opened = TaskSession {
            engine: Some(engine),
            ..session.clone()
        };
        let answer = match self.record(&opened).await {
            Ok(()) => {
                let answer = self.checked(&opened, graph).await;
                // A record that stays ends by itself.
                let _ = self.unrecord(&opened).await;
                answer
            }
            Err(_) => GraphAnswer::NoAnswer,
        };
        self.close_inner(&opened).await;
        answer
    }

    /// Records the check, and removes the workspace's records whose time is over.
    async fn record(&self, session: &TaskSession) -> Result<(), StoreError> {
        let mut tx = self
            .store
            .workspace(session.org_id, session.workspace_id)
            .await?;
        sqlx::query("DELETE FROM pipeline_checks WHERE expires_at <= now()")
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO pipeline_checks (org_id, workspace_id, id, member_id, principal, expires_at) \
             VALUES ($1, $2, $3, $4, $5, now() + make_interval(secs => $6))",
        )
        .bind(session.org_id)
        .bind(session.workspace_id)
        .bind(session.session_id)
        .bind(session.engine.as_ref().map(|engine| engine.member_id))
        .bind(session.run_as)
        .bind(RECORDED.as_secs_f64())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Removes the check's record.
    async fn unrecord(&self, session: &TaskSession) -> Result<(), StoreError> {
        let mut tx = self
            .store
            .workspace(session.org_id, session.workspace_id)
            .await?;
        sqlx::query("DELETE FROM pipeline_checks WHERE id = $1")
            .bind(session.session_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The check in the open session.
    async fn checked(&self, session: &TaskSession, graph: GraphText<'_>) -> GraphAnswer {
        let Some(engine) = &session.engine else {
            return GraphAnswer::NoAnswer;
        };
        let Place::At(address) = self.place(session, engine.member_id).await else {
            return GraphAnswer::NoAnswer;
        };
        let Ok(client) = self.engine.client_of(engine.member_id, &address) else {
            return GraphAnswer::NoAnswer;
        };
        let call = Commands {
            client: &client,
            session_id: session.session_id.to_string(),
            run_as: session.run_as.to_string(),
            server_id: &engine.server_id,
            until: Instant::now() + CHECK,
        };
        match call.plan(graph).await.map_err(|stop| *stop) {
            Ok(messages) => GraphAnswer::Planned(messages),
            Err(Stop::Call(CallError::Engine(e), _))
                if session_unknown(&e) || e.is("KRISHIV_SERVER_DRAINING") =>
            {
                GraphAnswer::NoAnswer
            }
            Err(Stop::Call(CallError::Engine(e), file)) => {
                let id = &call.session_id;
                let ids = ids(id, id, &call.run_as, Some(call.server_id));
                let (class, message) = Self::failure(&client, ids, e).await;
                let message = if class == NOT_BY_NAME {
                    GRAPH_NOT_BY_NAME.to_owned()
                } else {
                    message
                };
                GraphAnswer::Refused {
                    class,
                    message,
                    file,
                }
            }
            Err(Stop::Call(CallError::NotConfirmed(_), _)) => {
                let (class, message) = not_confirmed();
                GraphAnswer::Refused {
                    class,
                    message,
                    file: None,
                }
            }
            Err(Stop::Call(CallError::NoAnswer(_) | CallError::OtherSession, _) | Stop::Broken) => {
                GraphAnswer::NoAnswer
            }
        }
    }
}

/// What the engine answered one command with.
#[derive(Default)]
struct Said {
    graph_id: Option<String>,
    messages: Vec<String>,
}

/// The pipeline commands of one session.
struct Commands<'a> {
    client: &'a EngineClient,
    session_id: String,
    run_as: String,
    server_id: &'a str,
    until: Instant,
}

impl Commands<'_> {
    /// Defines the graph and plans it.
    async fn plan(&self, graph: GraphText<'_>) -> Result<Vec<String>, Box<Stop>> {
        let created = self
            .send(PipelineCommand {
                create_dataflow_graph: Some(CreateDataflowGraph {
                    default_catalog: graph.catalog.map(str::to_owned),
                    default_database: graph.schema.map(str::to_owned),
                    sql_conf: graph.settings.clone(),
                }),
                ..PipelineCommand::default()
            })
            .await
            .map_err(|e| e.of(None))?;
        let graph_id = created.graph_id.ok_or_else(|| Box::new(Stop::Broken))?;
        for (path, text) in graph.files {
            self.send(PipelineCommand {
                define_sql_graph_elements: Some(DefineSqlGraphElements {
                    dataflow_graph_id: Some(graph_id.clone()),
                    sql_file_path: Some(path.clone()),
                    sql_text: Some(text.clone()),
                }),
                ..PipelineCommand::default()
            })
            .await
            .map_err(|e| e.of(Some(path)))?;
        }
        let mut messages = self
            .send(PipelineCommand {
                start_run: Some(StartRun {
                    dataflow_graph_id: Some(graph_id),
                    dry: Some(true),
                    storage: Some(graph.storage.to_owned()),
                }),
                ..PipelineCommand::default()
            })
            .await
            .map_err(|e| e.of(None))?
            .messages;
        match messages.pop() {
            Some(last) if last == COMPLETED => Ok(messages),
            _ => Err(Box::new(Stop::Broken)),
        }
    }

    /// Sends one command and reads its answer to the end.
    async fn send(&self, command: PipelineCommand) -> Result<Said, Unsaid> {
        timeout_at(self.until, self.said(command))
            .await
            .unwrap_or(Err(Unsaid::Broken))
    }

    async fn said(&self, command: PipelineCommand) -> Result<Said, Unsaid> {
        let operation = Uuid::now_v7().to_string();
        let ids = ids(
            &self.session_id,
            &operation,
            &self.run_as,
            Some(self.server_id),
        );
        let mut stream = self
            .client
            .execute_pipeline(ids, command)
            .await
            .map_err(Unsaid::Call)?;
        let mut said = Said::default();
        let mut bytes = 0_usize;
        while let Some(response) = stream
            .message()
            .await
            .map_err(|status| Unsaid::Call(CallError::from(status)))?
        {
            let id = response
                .pipeline_command_result
                .and_then(|result| result.create_dataflow_graph_result)
                .and_then(|created| created.dataflow_graph_id);
            said.graph_id = id.or(said.graph_id);
            let message = response
                .pipeline_event_result
                .and_then(|result| result.event)
                .and_then(|event| event.message);
            if let Some(message) = message {
                bytes = bytes.saturating_add(message.len());
                if bytes > MESSAGES_MAX {
                    return Err(Unsaid::Broken);
                }
                said.messages.push(message);
            }
        }
        Ok(said)
    }
}

/// [`Stop`] before the file is known.
enum Unsaid {
    Call(CallError),
    Broken,
}

impl Unsaid {
    fn of(self, file: Option<&String>) -> Box<Stop> {
        Box::new(match self {
            Self::Call(e) => Stop::Call(e, file.cloned()),
            Self::Broken => Stop::Broken,
        })
    }
}
