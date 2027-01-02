// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! One look at a claimed sandbox: what has come due, how its code is, whether its files are old, and its end.

use std::time::Duration;

use krishiv_platform_api::sandboxes::{SandboxState, StopReason};
use krishiv_platform_sandbox_backend::{Observed, ObservedState, SandboxError};
use krishiv_platform_store::StoreError;
use krishiv_sandbox_protocol::{Credential, End, Status, UserState};

use super::results::has_results;
use super::start::{LOOK_EVERY, put_identity};
use super::{Inner, after, agent_time};
use crate::backend::{AnyBackend, within};
use crate::cause;
use crate::due::{due, hard_stop, metered_end};
use crate::row::{FAILED, Row, TIMEOUT, problem};
use crate::seams::{Agent, AgentError, IdentityError};
use crate::state::Event;
use crate::store::{self, Claim, Fenced};

/// How long an agent may take to connect and answer.
const AGENT_LIMIT: Duration = Duration::from_secs(5);
/// How long a sandbox's code has to end by itself.
const GRACE: Duration = Duration::from_secs(10);
/// How long after the end of a task a result that was not kept is asked for again, and the end of its processes when
/// neither the agent nor the backend gave it. Shorter than a runner waits for a
/// sandbox that ended, so the output that comes after it is still in front of the log's last line.
const RESULTS_AGAIN: Duration = Duration::from_secs(20);
/// How long after nothing of a sandbox runs any more its backend is asked again how its code ended, when it gave no
/// answer. Not from when the sandbox began to stop: the results are kept first, and that can take long.
const END_AGAIN: Duration = Duration::from_secs(120);
/// How long a backend may take to say how a sandbox is.
const OBSERVE_LIMIT: Duration = Duration::from_secs(10);
/// How long a backend may take to halt or to destroy a sandbox.
const DESTROY_LIMIT: Duration = Duration::from_secs(20);
/// How often one look tries to halt a sandbox whose code has ended. What is left of [`RESULTS_AGAIN`] does not count
/// for these: the results may have used it up.
const HALTS: u32 = 3;
/// The time between two of them.
const HALT_AGAIN: Duration = Duration::from_secs(1);
/// When a starting sandbox whose agent does not answer is looked at again.
const START_AGAIN: Duration = Duration::from_secs(2);

impl Inner {
    /// Does what is due for the sandbox of `claim`, and frees the claim.
    ///
    /// # Errors
    /// The database's. The claim then lapses, and the next look does the same.
    pub(super) async fn look(&self, claim: &Claim) -> Result<(), StoreError> {
        let Some(fenced) = self.fence(claim).await? else {
            return Ok(());
        };
        let ending = match fenced.row().state {
            SandboxState::Requested => self.look_requested(fenced).await?,
            SandboxState::Starting => self.look_starting(claim, fenced).await?,
            SandboxState::Running => self.look_running(claim, fenced).await?,
            SandboxState::Stopping => Some(fenced.commit().await?),
            SandboxState::Failed => {
                let row = fenced.commit().await?;
                if self.kept_for_undo(&row).await? {
                    let Some(fenced) = self.fence(claim).await? else {
                        return Ok(());
                    };
                    fenced.finish(after(self.now(), LOOK_EVERY)).await?;
                    return Ok(());
                }
                Some(row)
            }
            // Final: nothing claims one.
            SandboxState::Refused | SandboxState::Destroyed => {
                return self.release(fenced).await;
            }
        };
        match ending {
            Some(row) => self.end(claim, row).await,
            None => Ok(()),
        }
    }

    /// Whether a restore ended this sandbox and the install is still held: it is open in the database that
    /// `restore --undo` goes back to, so its files stay until the hold ends.
    async fn kept_for_undo(&self, row: &Row) -> Result<bool, StoreError> {
        Ok(row.restored() && store::held(&self.parts.store).await?)
    }

    /// A requested sandbox is claimed by its start. The loop has it only when that start is gone, and the secrets
    /// with it.
    async fn look_requested(&self, mut fenced: Fenced) -> Result<Option<Row>, StoreError> {
        match self.due(fenced.row()) {
            Some(event) => self.settle(fenced, event).await.map(Some),
            None => {
                fenced
                    .problem(&problem(
                        FAILED,
                        "the platform stopped before the sandbox was made",
                    ))
                    .await?;
                fenced.take(Event::StartFailed).await?;
                fenced.commit().await.map(Some)
            }
        }
    }

    async fn look_starting(
        &self,
        claim: &Claim,
        fenced: Fenced,
    ) -> Result<Option<Row>, StoreError> {
        if let Some(event) = self.due(fenced.row()) {
            return self.settle(fenced, event).await.map(Some);
        }
        let row = fenced.commit().await?;
        let status = self.status(&row).await;
        let Some(mut fenced) = self.fence(claim).await? else {
            return Ok(None);
        };
        if fenced.row().state != SandboxState::Starting {
            return fenced.commit().await.map(Some);
        }
        match status.as_ref().map(|(_, status)| status.state) {
            // It has its files: the start was lost after them. The next look brings the rest.
            Ok(UserState::Ready | UserState::Ended) => {
                fenced.take(Event::Ready).await?;
                fenced.open_interval().await?;
                let row = fenced.finish(self.now()).await?;
                self.count_start(&row);
                Ok(None)
            }
            Ok(UserState::Waiting) => {
                fenced
                    .problem(&problem(
                        FAILED,
                        "the platform stopped before the sandbox was ready",
                    ))
                    .await?;
                fenced.take(Event::StartFailed).await?;
                fenced.commit().await.map(Some)
            }
            Ok(UserState::Unknown) | Err(_) => {
                fenced.finish(after(self.now(), START_AGAIN)).await?;
                Ok(None)
            }
        }
    }

    async fn look_running(&self, claim: &Claim, fenced: Fenced) -> Result<Option<Row>, StoreError> {
        let row = fenced.commit().await?;
        let mut reached = self.status(&row).await;
        let observed = match &reached {
            Ok(_) => None,
            Err(error) => {
                tracing::info!(sandbox_id = %row.key.id, cause = %cause::of_agent(error), "a running sandbox's agent does not answer");
                self.observe(&row).await
            }
        };
        let Some(mut fenced) = self.fence(claim).await? else {
            return Ok(None);
        };
        if fenced.row().state != SandboxState::Running {
            return fenced.commit().await.map(Some);
        }
        let now = self.now();
        if let Ok((_, status)) = &reached {
            let active = if status.busy {
                Some(now)
            } else {
                agent_time(status.last_activity_ms, now)
            };
            if let Some(at) = active {
                fenced.active(at).await?;
            }
            if status.state == UserState::Ended {
                fenced
                    .ended(status.end, agent_time(status.ended_at_ms, now))
                    .await?;
                let event = at_limit(fenced.row(), status.end).unwrap_or(Event::Ended);
                fenced.take(event).await?;
                return fenced.commit().await.map(Some);
            }
        }
        if let Some(o) = observed
            && matches!(o.state, ObservedState::Ended | ObservedState::Absent)
        {
            fenced.ended(o.end, o.finished_at).await?;
            let event = at_limit(fenced.row(), o.end);
            fenced
                .take(event.unwrap_or(Event::Stop(StopReason::BackendLost)))
                .await?;
            return fenced.commit().await.map(Some);
        }
        match self.due(fenced.row()) {
            // Not known to be idle: only its agent says what it does.
            Some(Event::Stop(StopReason::Idle)) if reached.is_err() => {}
            Some(event) => return self.settle(fenced, event).await.map(Some),
            None => {}
        }
        if self.renewals.due(fenced.row(), now) {
            let row = fenced.commit().await?;
            let renewed = match &mut reached {
                Ok((agent, _)) => self.renew(&row, agent.as_mut()).await,
                Err(_) => self.ask_again(&row).await,
            };
            let Some(again) = self.fence(claim).await? else {
                return Ok(None);
            };
            fenced = again;
            if fenced.row().state != SandboxState::Running {
                return fenced.commit().await.map(Some);
            }
            if renewed == Err(IdentityError::Refused) {
                return self
                    .settle(fenced, Event::Stop(StopReason::Admin))
                    .await
                    .map(Some);
            }
        }
        if self.ships(fenced.row()) {
            // Last: output that is slow to read or to store holds up neither the task's end nor a limit.
            let row = fenced.commit().await?;
            self.ship(&row).await;
            let Some(again) = self.fence(claim).await? else {
                return Ok(None);
            };
            fenced = again;
            if fenced.row().state != SandboxState::Running {
                return fenced.commit().await.map(Some);
            }
        }
        fenced.finish(after(now, LOOK_EVERY)).await?;
        Ok(None)
    }

    fn due(&self, row: &Row) -> Option<Event> {
        due(&row.times(), self.since, self.now())
    }

    /// Writes an event that came due.
    async fn settle(&self, mut fenced: Fenced, event: Event) -> Result<Row, StoreError> {
        if event == Event::StartFailed {
            fenced
                .problem(&problem(TIMEOUT, "the sandbox was not ready in time"))
                .await?;
        }
        fenced.take(event).await?;
        fenced.commit().await
    }

    /// The control channel of a sandbox and how its code is.
    async fn status(&self, row: &Row) -> Result<(Box<dyn Agent>, Status), AgentError> {
        let ask = async {
            let mut agent = self.connect(row).await?;
            let status = agent.status().await?;
            Ok((agent, status))
        };
        in_time(AGENT_LIMIT, ask).await
    }

    async fn connect(&self, row: &Row) -> Result<Box<dyn Agent>, AgentError> {
        let Some(sandbox) = &row.sandbox else {
            return Err(AgentError::Unavailable("it was never made".to_owned()));
        };
        if row.control_key != Some(self.parts.control_key_id) {
            return Err(AgentError::Unavailable(
                "its control credential is of another key".to_owned(),
            ));
        }
        let credential = Credential::Control(self.parts.control_key.credential(row.key.id));
        self.parts
            .agents
            .connect(&sandbox.channel, row.key.id, credential)
            .await
    }

    /// New identity files for a running sandbox. Without an answer the old ones stay, until they expire.
    async fn renew(&self, row: &Row, agent: &mut dyn Agent) -> Result<(), IdentityError> {
        let unavailable = |e: AgentError| IdentityError::Unavailable(e.to_string());
        let epoch = self.renewals.epoch();
        let renewing = async {
            let files = self.identity(row).await?;
            let renew_at = files.renew_at;
            agent
                .put_identity(put_identity(files))
                .await
                .map_err(unavailable)?;
            // Again here, for a sandbox whose start was lost between the two.
            agent
                .set_deadline(row.hard_limit_at)
                .await
                .map_err(unavailable)?;
            Ok(renew_at)
        };
        let answer = tokio::time::timeout(OBSERVE_LIMIT, renewing)
            .await
            .unwrap_or_else(|_| Err(IdentityError::Unavailable("no answer in time".to_owned())));
        match answer {
            Ok(renew_at) => {
                self.renewals.put(row, renew_at, epoch);
                Ok(())
            }
            Err(error) => {
                tracing::warn!(sandbox_id = %row.key.id, cause = %cause::of_identity(&error), "a sandbox's identity was not renewed");
                Err(error)
            }
        }
    }

    /// Asks whether a sandbox whose agent does not answer may still run. Its new files reach nobody, so nothing is
    /// kept of the answer but a refusal: code that cannot be reached must not outlive its owner's rights.
    async fn ask_again(&self, row: &Row) -> Result<(), IdentityError> {
        let asking = self.parts.identities.files(row, self.now());
        match tokio::time::timeout(OBSERVE_LIMIT, asking).await {
            Ok(answer) => answer.map(|_| ()),
            Err(_) => Err(IdentityError::Unavailable("no answer in time".to_owned())),
        }
    }

    /// What the backend knows of a sandbox; nothing when it does not answer.
    async fn observe(&self, row: &Row) -> Option<Observed> {
        let backend = self.backend(row.backend.as_deref()?)?;
        let call = backend.observe(row.sandbox.as_ref()?);
        match within(OBSERVE_LIMIT, call).await {
            Ok(observed) => Some(observed),
            Err(error) => {
                tracing::warn!(sandbox_id = %row.key.id, cause = %cause::of_backend(&error), "a sandbox cannot be observed");
                None
            }
        }
    }

    /// Ends the processes of a sandbox that its agent did not end.
    async fn halt(&self, row: &Row) -> Result<(), SandboxError> {
        let parts = row.backend.as_deref().and_then(|kind| self.backend(kind));
        let (Some(backend), Some(sandbox)) = (parts, &row.sandbox) else {
            return Ok(());
        };
        match within(DESTROY_LIMIT, backend.halt(sandbox)).await {
            Err(SandboxError::NotFound) => Ok(()),
            answer => answer,
        }
    }

    /// Ends a sandbox that is stopping or failed: its code, then itself, then its usage.
    async fn end(&self, claim: &Claim, row: Row) -> Result<(), StoreError> {
        let mut row = row;
        let mut stopped = false;
        // Whether its code is known to have ended. Code that may still run is not left to print meanwhile.
        let mut over = row.end.is_some() || row.finished_at.is_some() || row.halted_at.is_some();
        // Whether none of its processes is left, so that its output has an end.
        let mut closed = false;
        // Whether its backend says now that it has ended, and so that nothing of it runs.
        let mut gone = false;
        // Whether a later look may still get a result from the agent.
        let mut missed = false;
        if row.state == SandboxState::Stopping && row.sandbox.is_some() && row.end.is_none() {
            let stopping = async {
                let mut agent = in_time(AGENT_LIMIT, self.connect(&row)).await?;
                in_time(GRACE + AGENT_LIMIT, agent.stop(GRACE)).await
            };
            stopped = true;
            let (end, finished_at) = match stopping.await {
                Ok(status) => {
                    over = true;
                    closed = true;
                    (status.end, agent_time(status.ended_at_ms, self.now()))
                }
                Err(error) => {
                    tracing::info!(sandbox_id = %row.key.id, cause = %cause::of_agent(&error), "a sandbox's agent did not end it");
                    let seen = self.observe(&row).await;
                    gone = seen.is_some_and(|o| o.state == ObservedState::Ended);
                    over |= gone;
                    (seen.and_then(|o| o.end), seen.and_then(|o| o.finished_at))
                }
            };
            let Some(mut fenced) = self.fence(claim).await? else {
                return Ok(());
            };
            fenced.ended(end, finished_at).await?;
            if gone {
                fenced.halted(self.now()).await?;
            }
            row = fenced.commit().await?;
        }
        if has_results(&row) {
            let kept = self.keep_results(&row).await;
            // That can take long. The claim starts anew, or another manager has the sandbox.
            let Some(mut fenced) = self.fence(claim).await? else {
                return Ok(());
            };
            missed = kept.missed;
            fenced.kept(kept.names).await?;
            row = fenced.commit().await?;
        }
        let now = self.now();
        let again = |row: &Row, now| {
            row.finished_at
                .is_some_and(|ended| now < after(ended, RESULTS_AGAIN))
        };
        if missed && over && !stopped && again(&row, now) {
            // The agent gives the results, and while it is there the output has no end: both wait for the next look.
            let Some(fenced) = self.fence(claim).await? else {
                return Ok(());
            };
            fenced.finish(after(now, LOOK_EVERY)).await?;
            return Ok(());
        }
        // Its start may have failed after the code had what it starts with: the code may have run to its end.
        let unread = row.end.is_none() && row.sandbox.is_some() && !row.restored();
        if !stopped && (unread || self.ships(&row)) {
            // The output is complete once the agent, which holds it open, is gone. What it still has of the results is
            // given up by now.
            let stopping = async {
                let mut agent = in_time(AGENT_LIMIT, self.connect(&row)).await?;
                in_time(GRACE + AGENT_LIMIT, agent.stop(GRACE)).await
            };
            let (end, finished_at) = match stopping.await {
                Ok(status) => {
                    closed = true;
                    over = true;
                    (status.end, agent_time(status.ended_at_ms, self.now()))
                }
                Err(error) => {
                    tracing::info!(sandbox_id = %row.key.id, cause = %cause::of_agent(&error), "an ended sandbox's agent does not stop");
                    let seen = if unread {
                        self.observe(&row).await
                    } else {
                        None
                    };
                    gone = seen.is_some_and(|o| o.state == ObservedState::Ended);
                    over |= gone;
                    // A backend says `Unknown` too when no code ever started, and then the failed start says more.
                    match seen {
                        Some(seen) if seen.end.is_some_and(|end| end != End::Unknown) => {
                            (seen.end, seen.finished_at)
                        }
                        _ => (None, None),
                    }
                }
            };
            if unread {
                let Some(mut fenced) = self.fence(claim).await? else {
                    return Ok(());
                };
                fenced.ended(end, finished_at).await?;
                if gone {
                    fenced.halted(self.now()).await?;
                }
                row = fenced.commit().await?;
            }
        }
        // Nobody has said how its code ended. A backend may know that only once nothing of the sandbox runs.
        let unknown = !closed && row.end.is_none() && row.sandbox.is_some() && !row.restored();
        // It is not halted twice. Only now: how its code ended is still asked.
        closed |= row.halted_at.is_some();
        if unknown || self.ships(&row) {
            if !closed {
                // What the agent does not end holds the output open, and its last line may still have no end.
                // Code that may still run gets no second try: it is destroyed.
                let mut tries = if over { HALTS } else { 1 };
                loop {
                    match self.halt(&row).await {
                        Ok(()) => closed = true,
                        Err(error) => {
                            tracing::warn!(sandbox_id = %row.key.id, cause = %cause::of_backend(&error), "a sandbox was not halted");
                        }
                    }
                    tries -= 1;
                    // As after the results.
                    let Some(mut fenced) = self.fence(claim).await? else {
                        return Ok(());
                    };
                    let now = self.now();
                    // Without its backend nothing was halted.
                    if closed
                        && row
                            .backend
                            .as_deref()
                            .is_some_and(|kind| self.backend(kind).is_some())
                    {
                        fenced.halted(now).await?;
                    }
                    if !closed && tries == 0 && again(&row, now) {
                        fenced.finish(after(now, LOOK_EVERY)).await?;
                        return Ok(());
                    }
                    row = fenced.commit().await?;
                    if closed || tries == 0 {
                        break;
                    }
                    tokio::time::sleep(HALT_AGAIN).await;
                }
            }
            if unknown {
                match self.observe(&row).await {
                    Some(seen) => {
                        // Also when the halt gave no answer: it may have worked.
                        over |= seen.state == ObservedState::Ended;
                        // Code that the halt ended has no end of its own, and the backend says `Unknown` of it.
                        if seen.end.is_some_and(|end| end != End::Unknown) {
                            let Some(mut fenced) = self.fence(claim).await? else {
                                return Ok(());
                            };
                            fenced.ended(seen.end, seen.finished_at).await?;
                            row = fenced.commit().await?;
                        }
                    }
                    // The backend forgets the end with the sandbox, and nothing runs in it: the next look asks again.
                    None if (closed || over)
                        && self.now()
                            < after(row.halted_at.unwrap_or(row.state_since), END_AGAIN) =>
                    {
                        let Some(fenced) = self.fence(claim).await? else {
                            return Ok(());
                        };
                        fenced.finish(after(self.now(), LOOK_EVERY)).await?;
                        return Ok(());
                    }
                    // The time is over, or no halt is known to have worked. The answer of one that did may be lost,
                    // or a manager ended before it wrote it down: neither can be told from code that still runs,
                    // and that is destroyed at once.
                    None => {}
                }
            }
            if (closed || over) && self.ships(&row) {
                self.ship_rest(&row).await;
            }
            // As after the results.
            let Some(fenced) = self.fence(claim).await? else {
                return Ok(());
            };
            row = fenced.commit().await?;
        }
        let destroyed = match row.backend.as_deref() {
            // No backend was ever asked for it.
            None => Ok(()),
            Some(kind) => match self.backend(kind) {
                Some(backend) => destroy(backend.as_ref(), &row).await,
                None => Err(SandboxError::Unavailable {
                    reason: format!("this install has no backend {kind:?} now"),
                }),
            },
        };
        if let Err(error) = destroyed {
            let Some(fenced) = self.fence(claim).await? else {
                return Ok(());
            };
            tracing::warn!(sandbox_id = %row.key.id, cause = %cause::of_backend(&error), "a sandbox was not destroyed");
            fenced.finish(after(self.now(), LOOK_EVERY)).await?;
            return Ok(());
        }
        let Some(mut fenced) = self.fence_ended(claim).await? else {
            return Ok(());
        };
        let now = self.now();
        if let Some(started) = fenced.interval_started().await? {
            let row = fenced.row();
            // Never past what the owner asked for, however late the sandbox was destroyed.
            let recorded = row
                .finished_at
                .unwrap_or(now)
                .min(row.lease_until)
                .min(row.hard_limit_at);
            fenced
                .close_interval(metered_end(started, Some(recorded), now))
                .await?;
        }
        fenced.take(Event::Destroyed).await?;
        let row = fenced.finish(now).await?;
        self.count_stop(&row);
        self.renewals.forget(row.key.id);
        self.shipped.forget(row.key.id);
        Ok(())
    }

    /// The fence of a destroyed sandbox, once the operation of the person who stopped it has ended.
    ///
    /// The operation ends in a transaction of its own, so before the row says `destroyed`: a manager that is cut
    /// short in between finds the row still ending and comes again, and the operation ends once. The other way round
    /// nobody would look at the row again. For that moment the operation is done and the sandbox still `stopping`.
    async fn fence_ended(&self, claim: &Claim) -> Result<Option<Fenced>, StoreError> {
        let mut ended = None;
        loop {
            let Some(fenced) = self.fence(claim).await? else {
                return Ok(None);
            };
            // A person may ask while the backend destroys it; a row names one operation and never another.
            let asked = fenced.row().operation;
            let (Some(id), true) = (asked, asked != ended) else {
                return Ok(Some(fenced));
            };
            let key = fenced.row().key;
            // The row's lock goes first: the request that asks takes the row and then the operation.
            drop(fenced);
            store::end_operation(&self.parts.store, &key, id).await?;
            ended = Some(id);
        }
    }
}

/// The stop of a sandbox whose own agent ended its code at the hard limit, before a look found the limit passed;
/// `None` when the code ended in another way.
fn at_limit(row: &Row, end: Option<End>) -> Option<Event> {
    (end == Some(End::Deadline)).then(|| hard_stop(row.deadline))
}

/// Destroys a sandbox, by its id when its start did not record it. One that is gone already is destroyed.
async fn destroy(backend: &dyn AnyBackend, row: &Row) -> Result<(), SandboxError> {
    let call = match &row.sandbox {
        Some(sandbox) => backend.destroy(sandbox),
        None => backend.destroy_id(row.key.id),
    };
    match within(DESTROY_LIMIT, call).await {
        Err(SandboxError::NotFound) => Ok(()),
        answer => answer,
    }
}

async fn in_time<T>(
    limit: Duration,
    call: impl Future<Output = Result<T, AgentError>>,
) -> Result<T, AgentError> {
    tokio::time::timeout(limit, call)
        .await
        .unwrap_or_else(|_| Err(AgentError::Unavailable("no answer in time".to_owned())))
}
