// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A backend, an agent, the identity files and the settings of a test, all over one [`World`]: what they hold, what
//! they were asked, and what they answer next.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::sandboxes::{HomePath, RequestedBy, SandboxKey};
use krishiv_platform_sandbox_backend::{
    EgressEnforcement, Endpoint, ImageKind, InstallId, Isolation, KeptOutput, Listed, Observed,
    ObservedState, Output, OutputLine, OutputPiece, OutputPlace, SandboxBackend, SandboxCaps,
    SandboxError, SandboxRef, SandboxSpec,
};
use krishiv_platform_types::{OrgId, SandboxId, WorkspaceId};
use krishiv_sandbox_protocol::{
    Credential, FileName, FileNameError, PutIdentity, Sensitive, Status, UserState,
};
use serde_json::{Map, json};

use crate::network::WorkspaceNetwork;
use crate::row::Row;
use crate::seams::{
    Agent, AgentError, Agents, Identities, IdentityError, IdentityFiles, Results,
    ResultsUnavailable, SeamFuture, Settings, SettingsUnavailable, WorkspaceSettings,
};
use crate::store::SessionLimits;

/// One sandbox the backend holds.
#[derive(Debug, Clone)]
pub(super) struct Object {
    pub install: InstallId,
    pub created_at: Timestamp,
    pub observed: Observed,
}

/// Everything the fakes hold and answer.
#[derive(Debug)]
pub(super) struct State {
    pub caps: SandboxCaps,
    /// What the backend holds.
    pub objects: BTreeMap<SandboxId, Object>,
    /// The specs it was given, also those it refused.
    pub specs: Vec<SandboxSpec>,
    /// What the next calls of `create` answer; then it makes sandboxes.
    pub create_errors: VecDeque<SandboxError>,
    /// `create` never answers.
    pub create_hangs: bool,
    /// What the next calls of `destroy` and `destroy_id` answer.
    pub destroy_errors: VecDeque<SandboxError>,
    pub list_fails: bool,
    /// The control credential each sandbox's agent took with the bootstrap credential.
    pub taken: BTreeMap<PathBuf, String>,
    /// The agent takes the first bootstrap credential, and its answer is lost.
    pub lose_first: bool,
    /// What the command has printed; the backend gives two lines a piece, and its place is their number.
    pub printed: Vec<&'static str>,
    /// What comes only once the agent was told to stop.
    pub printed_last: Vec<&'static str>,
    /// The sandboxes whose agent was told to stop: their output is complete.
    pub gone: BTreeSet<SandboxId>,
    /// The next calls to halt a sandbox that fail.
    pub halt_fails: u32,
    /// The next questions to the backend how a sandbox is that fail.
    pub observe_fails: u32,
    /// What the backend says of the code once its sandbox was halted, and not before.
    pub end_once_halted: Option<krishiv_sandbox_protocol::End>,
    /// The backend does not read the output.
    pub output_fails: bool,
    /// The backend does not answer for the output while this is set.
    pub output_hangs: bool,
    /// The log of the task, line by line.
    pub log: Vec<String>,
    /// The log takes no more lines than these.
    pub log_full: usize,
    /// How often the log was asked for its end.
    pub log_asked: usize,
    /// No agent answers.
    pub agent_down: bool,
    /// The agent never answers.
    pub agent_hangs: bool,
    /// The agent takes the identity files and its answer is lost.
    pub identity_answer_lost: bool,
    pub status: Status,
    /// The files in the sandboxes' homes.
    pub home: BTreeMap<String, Vec<u8>>,
    /// The first time this file is put in or asked for, the agent does not answer.
    pub lose_file: Option<&'static str>,
    /// The files that were kept, by attempt and name.
    pub kept: BTreeMap<String, Vec<u8>>,
    /// This one cannot be kept.
    pub keep_fails: Option<&'static str>,
    /// This one is kept, but the answer never comes, and the manager's time for it runs out.
    pub keep_hangs: Option<&'static str>,
    /// What the agents were told, in order.
    pub said: Vec<String>,
    /// The identity files' error, if any.
    pub identity: Option<IdentityError>,
    /// The names of the identity files.
    pub identity_names: Vec<&'static str>,
    /// How long the identity files are good.
    pub renew_after: SignedDuration,
    pub settings: Result<WorkspaceSettings, SettingsUnavailable>,
    pub now: Timestamp,
}

/// The state of every fake of a test.
#[derive(Debug, Clone)]
pub(super) struct World(Arc<Mutex<State>>);

impl World {
    pub(super) fn new(now: Timestamp) -> Self {
        Self(Arc::new(Mutex::new(State {
            caps: SandboxCaps {
                image: Some(ImageKind::Host),
                isolation: Isolation::Gvisor,
                isolation_limit: None,
                data_channel: true,
                port: true,
                egress: EgressEnforcement::Allowlist,
                ingress: true,
                separates_customer_code: true,
                separation_limit: None,
                limits_enforced: true,
                max_lifetime: None,
            },
            objects: BTreeMap::new(),
            specs: Vec::new(),
            create_errors: VecDeque::new(),
            create_hangs: false,
            destroy_errors: VecDeque::new(),
            list_fails: false,
            taken: BTreeMap::new(),
            lose_first: false,
            printed: Vec::new(),
            printed_last: Vec::new(),
            gone: BTreeSet::new(),
            halt_fails: 0,
            observe_fails: 0,
            end_once_halted: None,
            output_fails: false,
            output_hangs: false,
            log: Vec::new(),
            log_full: usize::MAX,
            log_asked: 0,
            agent_down: false,
            agent_hangs: false,
            identity_answer_lost: false,
            status: Status {
                state: UserState::Ready,
                end: None,
                ended_at_ms: None,
                busy: false,
                last_activity_ms: None,
            },
            home: BTreeMap::new(),
            lose_file: None,
            kept: BTreeMap::new(),
            keep_fails: None,
            keep_hangs: None,
            said: Vec::new(),
            identity: None,
            identity_names: vec!["token"],
            renew_after: SignedDuration::from_mins(5),
            settings: Ok(WorkspaceSettings {
                network: WorkspaceNetwork::Open,
                package_hosts: BTreeSet::new(),
                image: None,
                min_isolation: None,
                idle_limit: Some(Duration::from_secs(600)),
                limits: SessionLimits {
                    owner: 10,
                    workspace: 100,
                },
            }),
            now,
        })))
    }

    /// The state. Never held over an `await`.
    pub(super) fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What the agents were told since the last call.
    pub(super) fn said(&self) -> Vec<String> {
        std::mem::take(&mut self.state().said)
    }
}

/// Where a sandbox's agent listens.
fn channel(id: SandboxId) -> PathBuf {
    PathBuf::from(format!("/run/fake/{id}"))
}

pub(super) fn running() -> Observed {
    Observed {
        state: ObservedState::Running,
        finished_at: None,
        end: None,
    }
}

/// The backend.
#[derive(Debug)]
pub(super) struct FakeBackend(pub World);

impl FakeBackend {
    fn remove(&self, id: SandboxId) -> Result<(), SandboxError> {
        let mut state = self.0.state();
        if let Some(error) = state.destroy_errors.pop_front() {
            return Err(error);
        }
        state
            .objects
            .remove(&id)
            .map(drop)
            .ok_or(SandboxError::NotFound)
    }
}

fn id_of(r: &SandboxRef) -> Result<SandboxId, SandboxError> {
    r.fields
        .get("id")
        .and_then(|id| serde_json::from_value(id.clone()).ok())
        .ok_or(SandboxError::NotFound)
}

impl SandboxBackend for FakeBackend {
    fn kind(&self) -> &'static str {
        "fake"
    }

    async fn capabilities(&self) -> SandboxCaps {
        self.0.state().caps.clone()
    }

    async fn create(&self, spec: &SandboxSpec) -> Result<SandboxRef, SandboxError> {
        let hangs = {
            let mut state = self.0.state();
            state.specs.push(spec.clone());
            if let Some(error) = state.create_errors.pop_front() {
                return Err(error);
            }
            let created_at = state.now;
            state.objects.insert(
                spec.id,
                Object {
                    install: spec.install,
                    created_at,
                    observed: running(),
                },
            );
            state.create_hangs
        };
        if hangs {
            std::future::pending::<()>().await;
        }
        Ok(SandboxRef {
            fields: Map::from_iter([("id".to_owned(), json!(spec.id))]),
            channel: Endpoint::Unix(channel(spec.id)),
        })
    }

    async fn expose(&self, _: &SandboxRef, _: u16) -> Result<Endpoint, SandboxError> {
        Err(SandboxError::NotFound)
    }

    async fn halt(&self, r: &SandboxRef) -> Result<(), SandboxError> {
        let id = id_of(r)?;
        let mut state = self.0.state();
        if state.halt_fails > 0 {
            state.halt_fails -= 1;
            return Err(SandboxError::Unavailable {
                reason: "no answer".to_owned(),
            });
        }
        state.said.push("halt".to_owned());
        state.gone.insert(id);
        if let Some(end) = state.end_once_halted
            && let Some(object) = state.objects.get_mut(&id)
        {
            object.observed.state = ObservedState::Ended;
            object.observed.end = Some(end);
        }
        Ok(())
    }

    async fn destroy(&self, r: &SandboxRef) -> Result<(), SandboxError> {
        self.remove(id_of(r)?)
    }

    async fn destroy_id(&self, id: SandboxId) -> Result<(), SandboxError> {
        self.remove(id)
    }

    async fn observe(&self, r: &SandboxRef) -> Result<Observed, SandboxError> {
        let id = id_of(r)?;
        let mut state = self.0.state();
        if state.observe_fails > 0 {
            state.observe_fails -= 1;
            return Err(SandboxError::Unavailable {
                reason: "no answer".to_owned(),
            });
        }
        Ok(state.objects.get(&id).map_or(
            Observed {
                state: ObservedState::Absent,
                finished_at: None,
                end: None,
            },
            |object| object.observed,
        ))
    }

    async fn list(&self, install: &InstallId) -> Result<Vec<Listed>, SandboxError> {
        let state = self.0.state();
        if state.list_fails {
            return Err(SandboxError::Unavailable {
                reason: "no answer".to_owned(),
            });
        }
        Ok(state
            .objects
            .iter()
            .filter(|(_, object)| object.install == *install)
            .map(|(id, object)| Listed {
                id: *id,
                sandbox: SandboxRef {
                    fields: Map::from_iter([("id".to_owned(), json!(id))]),
                    channel: Endpoint::Unix(channel(*id)),
                },
                created_at: object.created_at,
            })
            .collect())
    }

    async fn output(
        &self,
        r: &SandboxRef,
        from: Option<&OutputPlace>,
    ) -> Result<Output, SandboxError> {
        let id = id_of(r)?;
        while self.0.state().output_hangs {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let state = self.0.state();
        if state.output_fails || !state.objects.contains_key(&id) {
            return Err(SandboxError::NotFound);
        }
        let from: usize = from.map_or(0, |place| place.0.parse().unwrap_or(0));
        let complete = state.gone.contains(&id);
        let last = state.printed_last.iter().filter(|_| complete);
        let all: Vec<&str> = state.printed.iter().chain(last).copied().collect();
        let mut next = from;
        let pieces = all.get(from..).unwrap_or_default().chunks(2).map(|lines| {
            next += lines.len();
            OutputPiece {
                lost: false,
                lines: lines
                    .iter()
                    .map(|line| OutputLine {
                        at: None,
                        text: line.as_bytes().to_vec(),
                    })
                    .collect(),
                next: OutputPlace(next.to_string()),
            }
        });
        Ok(Output {
            pieces: pieces.collect(),
            complete,
        })
    }
}

/// The agents: one per sandbox, which takes its bootstrap credential once.
#[derive(Debug)]
pub(super) struct FakeAgents(pub World);

impl Agents for FakeAgents {
    fn connect<'a>(
        &'a self,
        channel: &'a Endpoint,
        id: SandboxId,
        credential: Credential,
    ) -> SeamFuture<'a, Box<dyn Agent>, AgentError> {
        Box::pin(async move {
            if self.0.state().agent_hangs {
                std::future::pending::<()>().await;
            }
            let Endpoint::Unix(path) = channel else {
                return Err(AgentError::Unavailable("not a socket".to_owned()));
            };
            let mut state = self.0.state();
            if state.agent_down || state.gone.contains(&id) {
                return Err(AgentError::Unavailable("no answer".to_owned()));
            }
            match credential {
                Credential::Bootstrap { bootstrap, control } => {
                    state.said.push("bootstrap".to_owned());
                    let right = state.specs.iter().any(|spec| {
                        self::channel(spec.id) == *path
                            && spec.bootstrap.expose() == bootstrap.expose()
                    });
                    if !right || state.taken.contains_key(path) {
                        return Err(AgentError::NotAllowed);
                    }
                    state
                        .taken
                        .insert(path.clone(), control.expose().to_owned());
                    if std::mem::take(&mut state.lose_first) {
                        return Err(AgentError::Unavailable("the answer was lost".to_owned()));
                    }
                }
                Credential::Control(control) => {
                    state.said.push("control".to_owned());
                    if state.taken.get(path).map(String::as_str) != Some(control.expose()) {
                        return Err(AgentError::NotAllowed);
                    }
                }
            }
            Ok(Box::new(FakeAgent(self.0.clone(), id)) as Box<dyn Agent>)
        })
    }

    fn put_file<'a>(
        &'a self,
        _: &'a Endpoint,
        _: SandboxId,
        path: &'a HomePath,
        content: &'a [u8],
    ) -> SeamFuture<'a, (), AgentError> {
        Box::pin(async move {
            let mut state = self.0.state();
            state.said.push(format!("put {}", path.as_str()));
            state.lost(path)?;
            state
                .home
                .insert(path.as_str().to_owned(), content.to_vec());
            Ok(())
        })
    }

    fn get_file<'a>(
        &'a self,
        _: &'a Endpoint,
        id: SandboxId,
        path: &'a HomePath,
        max_size: u64,
    ) -> SeamFuture<'a, Option<Vec<u8>>, AgentError> {
        Box::pin(async move {
            let mut state = self.0.state();
            state.said.push(format!("get {}", path.as_str()));
            if state.gone.contains(&id) {
                return Err(AgentError::Unavailable("no answer".to_owned()));
            }
            state.lost(path)?;
            let content = state.home.get(path.as_str()).cloned();
            if content.as_ref().is_some_and(|c| c.len() as u64 > max_size) {
                return Err(AgentError::Unavailable("it refused: TooLarge".to_owned()));
            }
            Ok(content)
        })
    }
}

impl State {
    fn log_end(&self) -> KeptOutput {
        let lines = self.log.len();
        KeptOutput {
            at: u64::try_from(lines).unwrap_or(u64::MAX),
            place: (lines > 0).then(|| OutputPlace(lines.to_string())),
            closed_at: None,
            full: lines >= self.log_full,
        }
    }

    fn lost(&mut self, path: &HomePath) -> Result<(), AgentError> {
        if self.lose_file.take_if(|p| *p == path.as_str()).is_some() {
            return Err(AgentError::Unavailable("no answer".to_owned()));
        }
        Ok(())
    }
}

/// The place for the files of tasks.
#[derive(Debug)]
pub(super) struct FakeResults(pub World);

impl Results for FakeResults {
    fn keep<'a>(
        &'a self,
        _: SandboxKey,
        requested_by: &'a RequestedBy,
        name: &'a FileName,
        content: Vec<u8>,
    ) -> SeamFuture<'a, (), ResultsUnavailable> {
        Box::pin(async move {
            if self.0.state().keep_fails == Some(name.as_str()) {
                return Err(ResultsUnavailable("no answer".into()));
            }
            let task = match requested_by {
                RequestedBy::Run { task, .. } => task,
                RequestedBy::Route { attempt, .. } => &attempt.task,
                _ => return Err(ResultsUnavailable("not of a task".into())),
            };
            let at = format!("{task}/{}", name.as_str());
            let hangs = {
                let mut state = self.0.state();
                state.kept.entry(at).or_insert(content);
                state.keep_hangs == Some(name.as_str())
            };
            if hangs {
                tokio::time::pause();
                tokio::time::advance(Duration::from_secs(60)).await;
                tokio::time::resume();
                std::future::pending::<()>().await;
            }
            Ok(())
        })
    }

    fn output_end<'a>(
        &'a self,
        _: SandboxKey,
        _: &'a RequestedBy,
    ) -> SeamFuture<'a, KeptOutput, ResultsUnavailable> {
        Box::pin(async move {
            let mut state = self.0.state();
            state.log_asked += 1;
            Ok(state.log_end())
        })
    }

    fn append_output<'a>(
        &'a self,
        _: SandboxKey,
        _: &'a RequestedBy,
        from: &'a KeptOutput,
        piece: &'a OutputPiece,
    ) -> SeamFuture<'a, Option<KeptOutput>, ResultsUnavailable> {
        Box::pin(async move {
            let mut state = self.0.state();
            if *from != state.log_end() {
                return Ok(None);
            }
            let lines = piece.lines.iter();
            let lines = lines.map(|line| String::from_utf8_lossy(&line.text).into_owned());
            state.log.extend(lines);
            Ok(Some(state.log_end()))
        })
    }
}

struct FakeAgent(World, SandboxId);

impl Agent for FakeAgent {
    fn put_identity(&mut self, identity: PutIdentity) -> SeamFuture<'_, (), AgentError> {
        Box::pin(async move {
            let names: Vec<&str> = identity.files.iter().map(|f| f.name.as_str()).collect();
            let said = format!("files {}", names.join(" "));
            let mut state = self.0.state();
            state.said.push(said);
            if state.identity_answer_lost {
                return Err(AgentError::Unavailable("no answer".to_owned()));
            }
            Ok(())
        })
    }

    fn set_deadline(&mut self, _: Timestamp) -> SeamFuture<'_, (), AgentError> {
        Box::pin(async move {
            self.0.state().said.push("deadline".to_owned());
            Ok(())
        })
    }

    fn status(&mut self) -> SeamFuture<'_, Status, AgentError> {
        Box::pin(async move { Ok(self.0.state().status.clone()) })
    }

    fn stop(&mut self, _: Duration) -> SeamFuture<'_, Status, AgentError> {
        Box::pin(async move {
            let mut state = self.0.state();
            state.said.push("stop".to_owned());
            state.gone.insert(self.1);
            Ok(state.status.clone())
        })
    }
}

/// The identity files: one token.
#[derive(Debug)]
pub(super) struct FakeIdentities(pub World);

impl Identities for FakeIdentities {
    fn check<'a>(&'a self, _: &'a Row) -> SeamFuture<'a, (), IdentityError> {
        Box::pin(async move { self.0.state().identity.clone().map_or(Ok(()), Err) })
    }

    fn files<'a>(
        &'a self,
        _: &'a Row,
        now: Timestamp,
    ) -> SeamFuture<'a, IdentityFiles, IdentityError> {
        Box::pin(async move {
            let state = self.0.state();
            if let Some(error) = &state.identity {
                return Err(error.clone());
            }
            let files = state
                .identity_names
                .iter()
                .map(|name| Ok((name.parse()?, Sensitive::new("t".to_owned()))))
                .collect::<Result<_, FileNameError>>()
                .map_err(|_| IdentityError::Unavailable("no such name".to_owned()))?;
            Ok(IdentityFiles {
                files,
                remove: Vec::new(),
                renew_at: now + state.renew_after,
            })
        })
    }
}

/// The workspaces' settings.
#[derive(Debug)]
pub(super) struct FakeSettings(pub World);

impl Settings for FakeSettings {
    fn workspace<'a>(
        &'a self,
        _: OrgId,
        _: WorkspaceId,
        _: &'a RequestedBy,
    ) -> SeamFuture<'a, WorkspaceSettings, SettingsUnavailable> {
        Box::pin(async move {
            self.0
                .state()
                .settings
                .as_ref()
                .cloned()
                .map_err(|e| SettingsUnavailable(e.0.clone()))
        })
    }
}
