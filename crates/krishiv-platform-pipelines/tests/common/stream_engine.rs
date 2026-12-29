// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! An engine that holds continuous runs and their writer tokens, for the tests of whoever starts them. It can lose
//! an answer, take a start in late, refuse before or after its log entry, and it checks tokens. No engine does all
//! of this yet: it is what the platform needs from one.
//!
//! Time is the test's: a delayed start arrives when the test calls [`StreamEngine::land`]. After every change the
//! engine looks at its own runs and keeps each moment at which more than one of them could have committed, so a
//! test that ends with [`StreamEngine::check`] has checked every step on the way, not only the last one.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use uuid::Uuid;

/// The class of every refusal about a writer token, before its subclass.
pub(crate) const FENCED: &str = "KRISHIV_STREAM_WRITER_FENCED";

/// One generation of one compute.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Generation {
    pub(crate) compute: Uuid,
    pub(crate) number: i64,
}

/// What a start carries.
#[derive(Clone, Debug)]
pub(crate) struct StartAsk {
    /// `krishiv.stream.writerScope`: the pipeline.
    pub(crate) scope: Uuid,
    pub(crate) request_id: Uuid,
    pub(crate) token: Option<u64>,
    pub(crate) generation: Generation,
    /// Each flow of the version has a checkpoint root of its own under the scope.
    pub(crate) flows: Vec<String>,
    pub(crate) sinks: Vec<String>,
    /// `krishiv.stream.stateFormatUpgrade=allow`.
    pub(crate) allow_state_upgrade: bool,
}

/// What the engine does with the next start.
#[derive(Clone, Debug, Default)]
pub(crate) enum Reply {
    /// Takes it in and answers.
    #[default]
    Answers,
    /// Takes it in, and the answer does not arrive.
    LosesAnswer,
    /// No answer, and the start arrives when the test says so, or never.
    Delays,
    /// Refuses before its log entry: the token is not recorded.
    Refuses(&'static str),
    /// Writes its log entry, which uses the token and fences the older run, and then fails.
    FailsAfterLogEntry(&'static str),
}

/// What the caller of a start gets back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Answer {
    Started(Run),
    Refused {
        /// Whether the engine says that the token was not recorded. A refusal that cannot say so is no refusal.
        before_log: bool,
        class: String,
    },
    Silence,
}

/// Where a run is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    AtWork,
    Completed,
    Stopped,
    Failed(String),
}

/// What the engine shows of a run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Run {
    pub(crate) id: String,
    pub(crate) scope: Uuid,
    pub(crate) request_id: Uuid,
    pub(crate) token: Option<u64>,
    pub(crate) generation: Generation,
    pub(crate) status: Status,
    /// Per flow and per sink, whether the token is enforced.
    pub(crate) flows: Vec<(String, bool)>,
    pub(crate) sinks: Vec<(String, bool)>,
}

impl Run {
    /// Every flow and every sink is named as enforced. A version without sinks counts as not enforced.
    pub(crate) fn enforced(&self) -> bool {
        self.token.is_some()
            && !self.flows.is_empty()
            && !self.sinks.is_empty()
            && self.flows.iter().chain(&self.sinks).all(|(_, held)| *held)
    }
}

/// One checkpoint root.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Root {
    /// The highest token that a log entry has used.
    pub(crate) max_token: Option<u64>,
    /// The run that may commit to it, if that run is still at work.
    holder: Option<String>,
    sealed: bool,
}

#[derive(Default)]
struct State {
    replies: VecDeque<Reply>,
    /// Starts that have not arrived, in the order they were sent.
    delayed: Vec<StartAsk>,
    /// Every start that was sent, whether it arrived or not.
    sent: Vec<StartAsk>,
    runs: Vec<Run>,
    /// Runs that the engine no longer knows. Their processes are still here.
    forgotten: BTreeSet<String>,
    roots: BTreeMap<(Uuid, String), Root>,
    stopped: BTreeSet<Generation>,
    cut_off: BTreeSet<Generation>,
    /// Flows and sinks that do not enforce a token.
    unenforced: BTreeSet<String>,
    needs_state_upgrade: bool,
    stops: Vec<String>,
    violations: Vec<String>,
}

#[derive(Clone, Default)]
pub(crate) struct StreamEngine(Arc<Mutex<State>>);

impl State {
    fn fenced(subclass: &str) -> Answer {
        Answer::Refused {
            before_log: true,
            class: format!("{FENCED}.{subclass}"),
        }
    }

    /// Why the engine would refuse this start before its log entry.
    fn refusal(&self, ask: &StartAsk) -> Option<Answer> {
        for flow in &ask.flows {
            let Some(root) = self.roots.get(&(ask.scope, flow.clone())) else {
                continue;
            };
            if root.sealed {
                return Some(Self::fenced("SEALED"));
            }
            if self.unenforced.contains(flow) {
                continue;
            }
            match (ask.token, root.max_token) {
                (None, Some(_)) => return Some(Self::fenced("TOKEN_REQUIRED")),
                (Some(token), Some(max)) if token < max => {
                    return Some(Self::fenced("LOWER_TOKEN"));
                }
                _ => {}
            }
        }
        (self.needs_state_upgrade && ask.token.is_some() && !ask.allow_state_upgrade).then(|| {
            Answer::Refused {
                before_log: true,
                class: "KRISHIV_STREAM_STATE_UPGRADE_REQUIRED".to_owned(),
            }
        })
    }

    /// The log entry: the token is used, and the run that held each root no longer does. A start without a token,
    /// and a flow that does not enforce one, fence nobody.
    fn record(&mut self, ask: &StartAsk, holder: Option<&str>) {
        if ask.token.is_none() {
            return;
        }
        for flow in ask.flows.iter().filter(|f| !self.unenforced.contains(*f)) {
            let root = self.roots.entry((ask.scope, flow.clone())).or_default();
            root.max_token = root.max_token.max(ask.token);
            root.holder = holder.map(str::to_owned);
        }
    }

    fn arrive(&mut self, ask: &StartAsk) -> Answer {
        if self.stopped.contains(&ask.generation) {
            return Answer::Silence;
        }
        if let Some(refused) = self.refusal(ask) {
            return refused;
        }
        let held = |name: &String| (name.clone(), !self.unenforced.contains(name));
        let run = Run {
            id: format!("run-{}", self.runs.len() + 1),
            scope: ask.scope,
            request_id: ask.request_id,
            token: ask.token,
            generation: ask.generation,
            status: Status::AtWork,
            flows: ask.flows.iter().map(held).collect(),
            sinks: ask.sinks.iter().map(held).collect(),
        };
        self.record(ask, Some(&run.id));
        if ask.token.is_some() {
            self.needs_state_upgrade = false;
        }
        self.runs.push(run.clone());
        Answer::Started(run)
    }

    fn could_commit(&self, run: &Run) -> bool {
        let enforced = run.enforced();
        run.status == Status::AtWork
            && ((!enforced && run.flows.is_empty())
                || run.flows.iter().any(|(flow, _)| {
                    match self.roots.get(&(run.scope, flow.clone())) {
                        Some(root) => {
                            !root.sealed
                                && (!enforced || root.holder.as_deref() == Some(run.id.as_str()))
                        }
                        None => !enforced,
                    }
                }))
    }

    fn look(&mut self) {
        let mut writers: BTreeMap<Uuid, Vec<&str>> = BTreeMap::new();
        for run in self.runs.iter().filter(|run| self.could_commit(run)) {
            writers.entry(run.scope).or_default().push(&run.id);
        }
        let found: Vec<String> = writers
            .into_iter()
            .filter(|(_, runs)| runs.len() > 1)
            .map(|(scope, runs)| format!("{} could all commit for {scope}", runs.join(", ")))
            .collect();
        self.violations.extend(found);
    }

    fn end(&mut self, run_id: &str, status: Status) -> bool {
        let run = self
            .runs
            .iter_mut()
            .find(|run| run.id == run_id && run.status == Status::AtWork);
        run.map(|run| run.status = status).is_some()
    }

    fn is_sealed(&self, run: &Run) -> bool {
        run.flows.iter().any(|(flow, _)| {
            let root = self.roots.get(&(run.scope, flow.clone()));
            root.is_some_and(|root| root.sealed)
        })
    }

    fn reaches(&self, generation: Generation) -> bool {
        !self.cut_off.contains(&generation) && !self.stopped.contains(&generation)
    }
}

impl StreamEngine {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What happens to the starts from now on, one reply each; after the last one the engine answers.
    pub(crate) fn will(&self, replies: impl IntoIterator<Item = Reply>) {
        self.state().replies.extend(replies);
    }

    pub(crate) fn start(&self, ask: StartAsk) -> Answer {
        let mut state = self.state();
        state.sent.push(ask.clone());
        let reply = state.replies.pop_front().unwrap_or_default();
        // A generation that nobody reaches answers nothing; whether the start got there is the reply's choice.
        let heard = !state.cut_off.contains(&ask.generation);
        let answer = match reply {
            Reply::Answers if heard => state.arrive(&ask),
            Reply::Answers => Answer::Silence,
            Reply::LosesAnswer => {
                state.arrive(&ask);
                Answer::Silence
            }
            Reply::Delays => {
                state.delayed.push(ask);
                Answer::Silence
            }
            Reply::Refuses(_) | Reply::FailsAfterLogEntry(_) if !state.reaches(ask.generation) => {
                Answer::Silence
            }
            Reply::Refuses(class) => Answer::Refused {
                before_log: true,
                class: class.to_owned(),
            },
            Reply::FailsAfterLogEntry(class) => {
                if let Some(refused) = state.refusal(&ask) {
                    refused
                } else {
                    state.record(&ask, None);
                    Answer::Refused {
                        before_log: false,
                        class: class.to_owned(),
                    }
                }
            }
        };
        state.look();
        answer
    }

    /// A delayed start arrives. `None` when there is none with that request. A generation that nobody reaches
    /// takes the start in and answers nothing.
    pub(crate) fn land(&self, request_id: Uuid) -> Option<Answer> {
        let mut state = self.state();
        let at = state
            .delayed
            .iter()
            .position(|ask| ask.request_id == request_id)?;
        let ask = state.delayed.remove(at);
        let mut answer = state.arrive(&ask);
        if state.cut_off.contains(&ask.generation) {
            answer = Answer::Silence;
        }
        state.look();
        Some(answer)
    }

    /// The runs of a generation. `None` when nobody reaches it.
    pub(crate) fn runs(&self, generation: Generation) -> Option<Vec<Run>> {
        let state = self.state();
        state.reaches(generation).then(|| {
            state
                .runs
                .iter()
                .filter(|run| run.generation == generation && !state.forgotten.contains(&run.id))
                .cloned()
                .collect()
        })
    }

    /// Stops a run. `false` when the engine does not answer.
    pub(crate) fn stop(&self, run_id: &str) -> bool {
        let mut state = self.state();
        state.stops.push(run_id.to_owned());
        let reached = !state.forgotten.contains(run_id)
            && state
                .runs
                .iter()
                .any(|run| run.id == run_id && state.reaches(run.generation));
        if reached {
            state.end(run_id, Status::Stopped);
        }
        reached
    }

    pub(crate) fn stops(&self) -> Vec<String> {
        self.state().stops.clone()
    }

    /// The run commits what it has. A run whose root is sealed, or whose token is no longer the highest, fails as
    /// fenced instead.
    pub(crate) fn commit(&self, run_id: &str) -> bool {
        let mut state = self.state();
        let Some(run) = state.runs.iter().find(|run| run.id == run_id) else {
            return false;
        };
        if state.could_commit(run) {
            return true;
        }
        let subclass = if state.is_sealed(run) {
            "SEALED"
        } else {
            "LOWER_TOKEN"
        };
        let class = format!("{FENCED}.{subclass}");
        state.end(run_id, Status::Failed(class));
        false
    }

    /// A run ends by itself.
    pub(crate) fn ends(&self, run_id: &str, status: Status) {
        let mut state = self.state();
        state.end(run_id, status);
    }

    /// The engine no longer knows the run, though its process may still be at work.
    pub(crate) fn forget(&self, run_id: &str) {
        self.state().forgotten.insert(run_id.to_owned());
    }

    /// The generation is confirmed as stopped: nothing of it runs any more.
    pub(crate) fn stop_generation(&self, generation: Generation) {
        let mut state = self.state();
        state.stopped.insert(generation);
        for run in &mut state.runs {
            if run.generation == generation && run.status == Status::AtWork {
                run.status = Status::Stopped;
            }
        }
    }

    pub(crate) fn is_stopped(&self, generation: Generation) -> bool {
        self.state().stopped.contains(&generation)
    }

    /// Nobody reaches the generation, and its runs go on.
    pub(crate) fn cut_off(&self, generation: Generation) {
        self.state().cut_off.insert(generation);
    }

    pub(crate) fn reconnect(&self, generation: Generation) {
        self.state().cut_off.remove(&generation);
    }

    /// This flow or sink does not enforce a token in runs that start from now on.
    pub(crate) fn does_not_enforce(&self, name: &str) {
        self.state().unenforced.insert(name.to_owned());
    }

    /// The next start with a token raises the state format, so it needs the permission.
    pub(crate) fn needs_state_upgrade(&self) {
        self.state().needs_state_upgrade = true;
    }

    /// The checkpoint root was moved.
    pub(crate) fn seal(&self, scope: Uuid, flow: &str) {
        let mut state = self.state();
        state
            .roots
            .entry((scope, flow.to_owned()))
            .or_default()
            .sealed = true;
    }

    pub(crate) fn root(&self, scope: Uuid, flow: &str) -> Option<Root> {
        self.state().roots.get(&(scope, flow.to_owned())).cloned()
    }

    /// The tokens of the starts that were sent for a scope, in that order.
    pub(crate) fn tokens_sent(&self, scope: Uuid) -> Vec<u64> {
        let state = self.state();
        let of_scope = state.sent.iter().filter(|ask| ask.scope == scope);
        of_scope.filter_map(|ask| ask.token).collect()
    }

    /// Fails when at some moment two runs could have committed, when a token was sent twice, or when a start was
    /// sent without one.
    pub(crate) fn check(&self) -> Result<(), String> {
        let state = self.state();
        let mut wrong = state.violations.clone();
        let mut used = BTreeSet::new();
        for ask in &state.sent {
            match ask.token {
                None => wrong.push(format!("request {} has no token", ask.request_id)),
                Some(token) if !used.insert((ask.scope, token)) => {
                    wrong.push(format!("token {token} was sent twice for {}", ask.scope));
                }
                Some(_) => {}
            }
        }
        if wrong.is_empty() {
            Ok(())
        } else {
            Err(wrong.join("; "))
        }
    }
}
