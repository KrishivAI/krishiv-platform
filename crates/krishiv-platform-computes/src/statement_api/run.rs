// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `POST /statements` and the task that submits: the row first, then the gate, then the submit to the
//! serving member, or a wait on the start that gives up `NOT_RUN` before the resubmit window closes.

use std::time::Duration;

use axum::Extension;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::idempotency::{IDEMPOTENCY_KEY, MAX_KEY_LEN};
use krishiv_platform_api::{ApiJson, Caller, CapScope, HttpError, TokenCap, TraceContext, trace};
use krishiv_platform_engine_client::{Parameters, SessionMode};
use krishiv_platform_store::{cost_tags, rights_session};
use krishiv_platform_types::{ApiError, ComputeId, ErrorCode, PlatformId};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::engine::{ActAs, CANCEL_CALL, SUBMIT_CALL, Submission, Submitted, Target};
use super::load::LoadPlace;
use super::params;
use super::read::{
    Followed, PROGRESS_SLACK, Sent, console_row, follow, reattach, refusal_text, release,
};
use super::start_row::{NotRenewed, renew};
use super::turns::Turn;
use super::{
    Caught, DEFAULT_RUN_WAIT_SECONDS, KEPT_RESULTS, RefusalRecord, RestsOn, RunDecision,
    RunRequest, StatementApi, StatementBody, body, caller, internal, invalid, store_internal, wait,
    workspace,
};
use crate::claims::ComputeKey;
use crate::quota::KRISHIV_COMPUTE_QUOTA_EXCEEDED;
use crate::refusal::GateRefusal;
use crate::start::{AskError, AskedStart, Outside};
use crate::statement_history::keep_error;
use crate::statements::{
    self, End, ErrorDetail, Inserted, NOT_RUN, NewStatement, NotRun, OUTCOME_UNKNOWN,
    OUTCOME_UNKNOWN_MESSAGE, Origin, Owner, RESUBMIT_WINDOW, Statement, StatementError,
    StatementState, Submitting, Unsubmitted, Waiting,
};

/// `POST /api/v1/w/{ws}/statements`. A request with `read_only` cannot write; with a token, only the scope `write` lets
/// the statement write.
pub(super) async fn run(
    State(api): State<StatementApi>,
    caught: Caught,
    recorder: Recorder,
    cap: Option<Extension<TokenCap>>,
    path: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<RunRequest>,
) -> Result<ApiJson<StatementBody>, HttpError> {
    let caller = caller(caught)?;
    let Path(ws) = path.map_err(|r| invalid(r.body_text()))?;
    let workspace_id = workspace(&ws)?;
    let wait = wait(request.wait_timeout, DEFAULT_RUN_WAIT_SECONDS)?;
    if request.text.trim().is_empty() {
        return Err(invalid("The statement's text is empty."));
    }
    let parameters = params::parse(request.wire_parameters().map_err(invalid)?).map_err(invalid)?;
    if request
        .query_tag
        .as_deref()
        .is_some_and(|tag| !cost_tags::is_value(tag))
    {
        return Err(invalid(
            "The query_tag is 1 to 128 characters, none of them a control character.",
        ));
    }
    let key = idempotency_key(&headers)?;

    let compute = allowed(&api, &caller, &recorder, workspace_id, &request.compute).await?;
    let only_reads =
        request.read_only || cap.is_some_and(|Extension(cap)| cap.scope != CapScope::Write);
    let request_hash = request_hash(&request, compute.id, only_reads);
    let row = begin(
        &api,
        &compute,
        NewRun {
            key,
            request_hash,
            text: request.text,
            catalog: request.catalog,
            schema: request.schema,
            parameters,
            query_tag: request.query_tag,
            only_reads,
            only_running: false,
        },
    )
    .await?;

    let (row, mut live) = follow(&api, &compute.owner, row, wait).await?;
    if live.message.is_none() {
        live.message = refusal_text(&api, &row);
    }
    Ok(ApiJson(body(&row, &compute.name, live)))
}

/// A compute the caller may run statements on.
pub(super) struct Allowed {
    /// The compute.
    pub(super) id: Uuid,
    /// Its name.
    pub(super) name: String,
    /// The rows' owner: the caller.
    pub(super) owner: Owner,
    /// The start gate's outside causes.
    outside: Outside,
    /// The caller's statements may write.
    may_write: bool,
    /// What else the request rests on.
    rests: RestsOn,
}

impl Allowed {
    /// The same, for a table load.
    pub(super) fn load_place(self) -> LoadPlace {
        LoadPlace {
            compute_id: self.id,
            owner: self.owner,
            outside: self.outside,
            may_write: self.may_write,
            rests: self.rests,
        }
    }
}

/// The `404` of a compute a statement names: no live one has the name, or the caller may not see it. The answer and
/// the record of the refusal are the same.
fn unseen() -> ApiError {
    ApiError::unseen_name(ComputeId::KIND.name, "RUN")
}

/// The compute `name` of the workspace, once the caller's `RUN` on it is decided.
pub(super) async fn allowed(
    api: &StatementApi,
    caller: &Caller,
    recorder: &Recorder,
    workspace_id: Uuid,
    name: &str,
) -> Result<Allowed, HttpError> {
    let name_key = api.access.name_key(name);
    let Some((id, name)) =
        statements::compute_named(&api.store, caller.org_id, workspace_id, &name_key)
            .await
            .map_err(store_internal)?
    else {
        return Err(HttpError(unseen()));
    };
    let may_write = match api
        .access
        .run(caller, recorder, workspace_id, id)
        .await
        .map_err(HttpError)?
    {
        RunDecision::Allowed { may_write } => may_write,
        RunDecision::Hidden => {
            return Err(HttpError(unseen()));
        }
        RunDecision::Denied { chain } => {
            return Err(HttpError(ApiError::permission_denied(
                "You cannot run queries on this compute. Ask your admin for access to it.",
                chain,
            )));
        }
    };
    let outside = api.access.outside(caller.org_id).await.map_err(HttpError)?;
    let owner = Owner {
        org_id: caller.org_id,
        workspace_id,
        principal: caller.principal_id,
    };

    Ok(Allowed {
        id,
        name,
        owner,
        outside,
        may_write,
        rests: RestsOn {
            token: recorder.token(),
            session: recorder.signed_in(),
            ..RestsOn::default()
        },
    })
}

/// A statement to begin.
pub(super) struct NewRun {
    /// Its idempotency key.
    pub(super) key: String,
    /// What a repeat of the key must match.
    pub(super) request_hash: [u8; 32],
    /// The text.
    pub(super) text: String,
    /// The session's current catalog.
    pub(super) catalog: Option<String>,
    /// The session's current schema.
    pub(super) schema: Option<String>,
    /// The text's parameters, checked.
    pub(super) parameters: Parameters,
    /// The query's tag, checked.
    pub(super) query_tag: Option<String>,
    /// Whether it only reads, whatever its owner may: its session is then never one that writes.
    pub(super) only_reads: bool,
    /// Whether it is refused where it would start its compute.
    pub(super) only_running: bool,
}

/// Commits the statement's row and hands its submit to a task of its own; the row, or the gate's refusal.
pub(super) async fn begin(
    api: &StatementApi,
    allowed: &Allowed,
    run: NewRun,
) -> Result<Statement, HttpError> {
    let owner = &allowed.owner;
    let session_id = rights_session::new(
        &api.store,
        owner.org_id,
        owner.workspace_id,
        owner.principal,
    )
    .await
    .map_err(store_internal)?;
    // The row first, so a repeat finds it; the gate's refusal then ends it with the refusal's class, which a
    // repeat answers.
    let now = api.clock.now();
    let new = NewStatement {
        id: Uuid::now_v7(),
        origin: Origin::Console,
        compute_id: allowed.id,
        session_id,
        operation_id: Uuid::now_v7(),
        idempotency_key: run.key,
        request_hash: run.request_hash,
        query_tag: run.query_tag,
        may_write: allowed.may_write && !run.only_reads,
        created_at: now,
    };
    // Before the row can be seen: a repeat waits for this request's task.
    let turn = api.turns.first(new.id);
    let (row, turn) = match statements::insert(&api.store, owner, &new).await {
        Ok(Inserted::New) => (console_row(api, owner, new.id).await?, turn),
        Ok(Inserted::Repeat(row)) => (*row, None),
        Err(StatementError::KeyMismatch) => {
            return Err(HttpError(ApiError::new(
                ErrorCode::IdempotencyMismatch,
                "This Idempotency-Key was used with another request.",
            )));
        }
        // Only an MCP statement is counted.
        Err(StatementError::TooManyAtOnce) => {
            return Err(internal("a console statement met the MCP limit"));
        }
        Err(StatementError::Store(e)) => return Err(store_internal(e)),
    };

    let text = RunText {
        text: run.text,
        catalog: run.catalog,
        schema: run.schema,
        parameters: run.parameters,
        may_write: new.may_write,
        only_running: run.only_running,
        rests: allowed.rests.clone(),
        turn,
    };
    go_on(api, owner, allowed.outside, &row, text, now).await?;
    Ok(row)
}

/// What a submit sends.
pub(super) struct RunText {
    /// The text.
    pub(super) text: String,
    /// The session's current catalog.
    pub(super) catalog: Option<String>,
    /// The session's current schema.
    pub(super) schema: Option<String>,
    /// The text's parameters, checked.
    pub(super) parameters: Parameters,
    /// Whether it may write.
    pub(super) may_write: bool,
    /// What the request rests on besides the owner's `RUN`.
    pub(super) rests: RestsOn,
    /// Whether it is refused where it would start its compute.
    pub(super) only_running: bool,
    /// The row's turn, when the request wrote the row; else its task waits for it.
    pub(super) turn: Option<Turn>,
}

/// A committed row's way on: the start gate, then its submit in a task of its own. A refusal ends the row and is the
/// answer.
pub(super) async fn go_on(
    api: &StatementApi,
    owner: &Owner,
    outside: Outside,
    row: &Statement,
    run: RunText,
    now: Timestamp,
) -> Result<(), HttpError> {
    // A repeat submits only while the window has more left than a submit's bound: past that edge it neither
    // asks the gate (which may write a start) nor submits; it answers the row.
    if row.may_submit(now) && submit_edge(row.created_at).is_some_and(|edge| now < edge) {
        let compute = ComputeKey {
            org_id: owner.org_id,
            workspace_id: owner.workspace_id,
            compute_id: row.compute_id,
        };
        let asked = if run.only_running {
            statements::serves_statements(&api.store, &compute, &outside).await
        } else {
            statements::start_for_statement(&api.store, &compute, &outside, &api.admission)
                .await
                .map(|_| ())
        };
        match asked {
            Ok(()) => {
                // The task waits and never asks for a start: a compute that stops now ends the row.
                let task = Task {
                    api: api.clone(),
                    owner: *owner,
                    compute,
                    outside,
                    row: row.clone(),
                    text: run.text,
                    catalog: run.catalog,
                    schema: run.schema,
                    parameters: run.parameters,
                    trace: trace::current(),
                    may_write: run.may_write,
                    rests: run.rests,
                    turn: run.turn,
                };
                // Detached: the console's `wait_timeout: 0` answers before the submit, and a client gone does
                // not stop it.
                tokio::spawn(task.drive());
            }
            Err(AskError::Refused(refusal)) => {
                // Only a row that names no member was never submitted: one with a member may have run, so it
                // is answered as it is and the reattach settles it.
                let end = End::Failed {
                    class: refusal.error_class().to_owned(),
                    error: Some(ErrorDetail::Platform(refusal_message(refusal))),
                };
                let ended = statements::end_pending(
                    &api.store,
                    owner,
                    row.id,
                    &end,
                    now,
                    Unsubmitted::Only,
                )
                .await
                .map_err(store_internal)?;
                if ended {
                    return Err(HttpError(gate_error(refusal)));
                }
            }
            Err(AskError::Quota(over)) => {
                // As a refusal of the gate: only a row that names no member was never submitted.
                let end = End::Failed {
                    class: KRISHIV_COMPUTE_QUOTA_EXCEEDED.to_owned(),
                    error: Some(ErrorDetail::Platform(
                        "the organization's vCPU quota is full: it did not run and is safe to run again",
                    )),
                };
                let ended = statements::end_pending(
                    &api.store,
                    owner,
                    row.id,
                    &end,
                    now,
                    Unsubmitted::Only,
                )
                .await
                .map_err(store_internal)?;
                if ended {
                    return Err(HttpError(over.error()));
                }
            }
            Err(AskError::NotFound) => {
                // Deleted since the lookup: the row never ran.
                statements::not_run(&api.store, owner, row.id, NotRun::NoMember, now)
                    .await
                    .map_err(store_internal)?;
                return Err(HttpError(ApiError::not_found()));
            }
            Err(AskError::Full(full)) => {
                full.count(&api.metrics, AskedStart::Statement.class());
                // Only a row that names no member never ran: the caller sends the statement again later, with
                // a new key (this one answers the ended row). A row with a member may have run, so it is
                // answered as it is and the reattach settles it.
                let ended = statements::not_run(&api.store, owner, row.id, NotRun::QueueFull, now)
                    .await
                    .map_err(store_internal)?;
                if ended {
                    return Err(HttpError(full.statement_error()));
                }
            }
            Err(AskError::Store(e)) => return Err(store_internal(e)),
            Err(AskError::NotRunning) => {
                statements::not_run(&api.store, owner, row.id, NotRun::NoMember, now)
                    .await
                    .map_err(store_internal)?;
                return Err(HttpError(
                    ApiError::new(
                        ErrorCode::NotReady,
                        "The compute does not run, and the statement was not to start it: it did not run.",
                    )
                    .with_class(NOT_RUN, None),
                ));
            }
        }
    }
    Ok(())
}

/// The request's `Idempotency-Key` (the frame's middleware checked its form), or a fresh one.
fn idempotency_key(headers: &HeaderMap) -> Result<String, HttpError> {
    match headers.get(IDEMPOTENCY_KEY) {
        None => Ok(Uuid::new_v4().to_string()),
        Some(value) => {
            let key = value
                .to_str()
                .map_err(|_| invalid("The Idempotency-Key is not text."))?;
            if key.is_empty() || key.chars().count() > MAX_KEY_LEN {
                return Err(invalid(format!(
                    "The Idempotency-Key is 1 to {MAX_KEY_LEN} characters."
                )));
            }
            Ok(key.to_owned())
        }
    }
}

/// SHA-256 of the request as the route reads it: the text, the compute, the catalog, the schema, and the parameters
/// and the tag as sent (each only when there is one, so a request without any hashes as it did before they were
/// taken). The wait is not part of it (a repeat may wait another time). That it only reads is, by its `read_only` or its
/// token's scope: a repeat that may write is another request, never the first one run in the other mode.
fn request_hash(request: &RunRequest, compute_id: Uuid, only_reads: bool) -> [u8; 32] {
    let mut canonical = serde_json::json!({
        "text": request.text,
        "compute": compute_id.to_string(),
        "catalog": request.catalog,
        "schema": request.schema,
    });
    if let Some(map) = canonical.as_object_mut() {
        if only_reads {
            map.insert("only_reads".to_owned(), serde_json::Value::Bool(true));
        }
        if let Some(named) = request.parameters.as_ref().filter(|p| !p.is_empty()) {
            map.insert(
                "parameters".to_owned(),
                serde_json::Value::Object(named.clone()),
            );
        }
        if let Some(positional) = request
            .positional_parameters
            .as_ref()
            .filter(|p| !p.is_empty())
        {
            map.insert(
                "positional_parameters".to_owned(),
                serde_json::Value::Array(positional.clone()),
            );
        }
        if let Some(tag) = &request.query_tag {
            map.insert("query_tag".to_owned(), tag.as_str().into());
        }
    }
    // A map of JSON values always serialises.
    let bytes = serde_json::to_vec(&canonical).unwrap_or_default();
    Sha256::digest(&bytes).into()
}

/// The answer to a start the gate refused: its class, `409 not_ready`; the projection's word as a fact.
pub(super) fn gate_error(refusal: GateRefusal) -> ApiError {
    let message = match refusal {
        GateRefusal::Stopped(word) => format!("The compute does not start now ({word})."),
        GateRefusal::WorkloadNotAllowed => {
            "This compute does not take statements in this workspace.".to_owned()
        }
        GateRefusal::LocalUsersExhausted => "The compute's last start found no free user of \
            compute.local_users (local_users_exhausted); try again in a minute."
            .to_owned(),
    };
    ApiError::new(ErrorCode::NotReady, message).with_class(refusal.error_class(), None)
}

/// The row's fixed text of a gate refusal: the statement never reached the compute.
pub(super) const fn refusal_message(refusal: GateRefusal) -> &'static str {
    match refusal {
        GateRefusal::Stopped(_) => {
            "the compute did not start for the statement: it did not run and is safe to run again"
        }
        GateRefusal::WorkloadNotAllowed => {
            "this compute does not take statements in this workspace: the statement did not run"
        }
        GateRefusal::LocalUsersExhausted => {
            "the compute's start found no free user of compute.local_users (local_users_exhausted): the \
             statement did not run and is safe to run again"
        }
    }
}

/// The last instant a submit may start: the resubmit window's end less one submit's bound.
fn submit_edge(created_at: Timestamp) -> Option<Timestamp> {
    let submit = SignedDuration::try_from(SUBMIT_CALL).ok()?;
    created_at
        .checked_add(RESUBMIT_WINDOW)
        .ok()?
        .checked_sub(submit)
        .ok()
}

/// How long a submit waits for older sessions to be released before it opens its own.
const ROOM_WAIT: Duration = Duration::from_secs(2);

/// One statement's submit, outliving its request.
struct Task {
    api: StatementApi,
    owner: Owner,
    compute: ComputeKey,
    outside: Outside,
    row: Statement,
    /// The owner's statements may write (the decision of this request), and this one was not started as one that
    /// only reads.
    may_write: bool,
    /// What the request rests on besides the owner's `RUN`.
    rests: RestsOn,
    /// Held until the submit was answered and the row says so; `None` until the task has it.
    turn: Option<Turn>,
    text: String,
    catalog: Option<String>,
    schema: Option<String>,
    parameters: Parameters,
    /// The trace of the request, taken before the task leaves it.
    trace: Option<TraceContext>,
}

impl Task {
    /// Ends the row as never submitted. A store error leaves it to the housekeeping.
    async fn not_run(&self, why: NotRun, at: Timestamp) {
        let _ = statements::not_run(&self.api.store, &self.owner, self.row.id, why, at).await;
    }

    /// Ends the row as refused, which [`renew`] tried once: again after a store error, until `edge`. The turn is held
    /// meanwhile: a repeat that found the row `pending` would take the refused statement on under its own rights. Past
    /// `edge` nobody submits it.
    async fn refused(&self, edge: Timestamp) {
        let (api, id) = (&self.api, self.row.id);
        loop {
            let now = api.clock.now();
            let ended =
                statements::not_run(&api.store, &self.owner, id, NotRun::NotAllowed, now).await;
            if ended.is_ok() || now >= edge {
                return;
            }
            tokio::time::sleep(api.start_poll).await;
        }
    }

    /// The turn, once the tasks before have given it up. A submit has no time limit, so meanwhile a row that names its
    /// member is followed there: an answer that got lost does not leave it `pending`. That sends and decides nothing.
    /// `None`: the row is not `pending` any more.
    async fn wait_for_turn(&self) -> Option<Turn> {
        let api = &self.api;
        let mut turn = std::pin::pin!(api.turns.wait(self.row.id));
        loop {
            if let Ok(turn) = tokio::time::timeout(api.start_poll, &mut turn).await {
                return Some(turn);
            }
            match statements::get(&api.store, &self.owner, self.row.id).await {
                Ok(Some(row)) if row.state == StatementState::Pending => {
                    if let Some(member) = row.member_id {
                        reattach(api, &self.owner, &row, member, Sent::Maybe).await;
                    }
                }
                Ok(_) => return None,
                Err(_) => {}
            }
        }
    }

    /// The row as the task before this one left it, asked until the store answers or `edge` passes. `None`: nothing is
    /// left to submit.
    async fn left(&self, edge: Timestamp) -> Option<Statement> {
        let api = &self.api;
        loop {
            match statements::get(&api.store, &self.owner, self.row.id).await {
                Ok(row) => return row.filter(|r| r.state == StatementState::Pending),
                Err(_) if api.clock.now() >= edge => return None,
                Err(_) => tokio::time::sleep(api.start_poll).await,
            }
        }
    }

    /// Follows a row that the task before this one submitted without an answer: what the engine has of it was allowed
    /// then. `true` when nothing was submitted, or when it may go again, which then rests on this request: a read that
    /// the engine says it does not know. Without that answer the engine is asked again, until `edge` leaves the row to
    /// the housekeeping.
    async fn follow_first(&mut self, edge: Timestamp) -> bool {
        while let Some(member) = self.row.member_id {
            let found = reattach(&self.api, &self.owner, &self.row, member, Sent::Maybe).await;
            let Some(row) = self.left(edge).await else {
                return false;
            };
            self.row = row;
            if found == Followed::NotThere {
                // One that may have written is never sent again.
                return self.row.mode != SessionMode::Write;
            }
            if self.api.clock.now() >= edge {
                return false;
            }
            tokio::time::sleep(self.api.start_poll).await;
        }
        true
    }

    /// Waits for a serving member and submits to it; past the edge, or when the start is off, the row ends
    /// with the [`NotRun`] class of why (only while it names no member: a member recorded elsewhere is that caller's).
    async fn drive(mut self) {
        let Some(edge) = submit_edge(self.row.created_at) else {
            return;
        };
        if self.turn.is_none() {
            let Some(turn) = self.wait_for_turn().await else {
                return;
            };
            self.turn = Some(turn);
            let Some(row) = self.left(edge).await else {
                return;
            };
            self.row = row;
            if !self.follow_first(edge).await {
                return;
            }
        }
        loop {
            let now = self.api.clock.now();
            let waiting =
                statements::waiting_for_start(&self.api.store, &self.compute, &self.outside).await;
            if now >= edge {
                let why = match waiting {
                    Ok(Waiting::Queued) => NotRun::QueueTimeout,
                    Ok(Waiting::Off(why)) => why,
                    Ok(Waiting::Starting | Waiting::Serving { .. }) | Err(_) => NotRun::NoMember,
                };
                self.not_run(why, now).await;
                return;
            }
            match waiting {
                Ok(Waiting::Serving {
                    member_id,
                    address,
                    act_as_statement,
                }) => {
                    let mut target = Target {
                        member_id,
                        address,
                        principal: self.owner.principal,
                        session_id: self.row.session_id,
                        operation_id: self.row.operation_id,
                        mode: SessionMode::Read,
                        engine_handle: self.row.engine_handle.clone(),
                        act_as: ActAs::on(act_as_statement, self.row.id, self.row.created_at),
                    };
                    // Before `mode`, which opens the new statement's session.
                    self.make_room(&target, act_as_statement).await;
                    let (id, session) = (self.row.id, self.row.session_id);
                    let compute = self.compute.compute_id;
                    let record = RefusalRecord::Decision;
                    let renewed = renew(
                        &self.api,
                        &self.owner,
                        compute,
                        id,
                        session,
                        &self.rests,
                        record,
                    );
                    match renewed.await {
                        Ok(now) => {
                            target.session_id = now.session_id;
                            let may_write = self.may_write && now.may_write;
                            if let Some(mode) = self.mode(&target, may_write).await {
                                target.mode = mode;
                                self.submit(target).await;
                                return;
                            }
                        }
                        Err(NotRenewed::Refused(_)) => {
                            self.refused(edge).await;
                            return;
                        }
                        Err(NotRenewed::Unanswered(_)) => {}
                    }
                    // Nothing was recorded or sent: ask again, the member may be replaced meanwhile.
                    tokio::time::sleep(self.api.start_poll).await;
                }
                Ok(Waiting::Off(why)) => {
                    self.not_run(why, now).await;
                    return;
                }
                // A store error is retried at the next poll; the edge bounds the retries.
                Ok(Waiting::Starting | Waiting::Queued) | Err(_) => {
                    tokio::time::sleep(self.api.start_poll).await;
                    // A row that left `pending` meanwhile (a cancel) needs no submit.
                    if let Ok(row) =
                        statements::get(&self.api.store, &self.owner, self.row.id).await
                        && row.is_none_or(|r| r.state != StatementState::Pending)
                    {
                        return;
                    }
                }
            }
        }
    }

    /// Releases the sessions of the owner's older results on the member ([`KEPT_RESULTS`]). A store error releases
    /// nothing: the engine then refuses the statement only if the person is at its cap. The releases run in a task of
    /// their own, waited for at most [`ROOM_WAIT`]: a slow member must not use up the time left to submit.
    async fn make_room(&self, new: &Target, act_as_statement: bool) {
        let api = &self.api;
        let Ok(taken) = statements::take_sessions_beyond(
            &api.store,
            &self.owner,
            new.member_id,
            KEPT_RESULTS - 1,
        )
        .await
        else {
            return;
        };
        let mut olds = Vec::with_capacity(taken.len());
        for old in taken {
            let created =
                Timestamp::from_microsecond(old.created_us).unwrap_or(self.row.created_at);
            let target = Target {
                session_id: old.session_id,
                operation_id: old.operation_id,
                mode: if old.writes {
                    SessionMode::Write
                } else {
                    SessionMode::Read
                },
                engine_handle: old.engine_handle,
                act_as: ActAs::on(act_as_statement, old.id, created),
                ..new.clone()
            };
            olds.push(target);
        }
        let api = api.clone();
        let releases = tokio::spawn(async move {
            for target in olds {
                release(&api, &target).await;
            }
        });
        let _ = tokio::time::timeout(ROOM_WAIT, releases).await;
    }

    /// What the statement's session may do on `target`'s member: it writes when the owner's statements `may_write` and the
    /// member takes such sessions, else it only reads (so a read runs on every engine, and a write is refused with the
    /// reason). `None`: the member gave no answer.
    async fn mode(&self, target: &Target, may_write: bool) -> Option<SessionMode> {
        if !may_write {
            return Some(SessionMode::Read);
        }
        let asked = tokio::time::timeout(PROGRESS_SLACK, self.api.engine.takes_writes(target));
        Some(if asked.await.ok()?.ok()? {
            SessionMode::Write
        } else {
            SessionMode::Read
        })
    }

    /// Records the member with the session's mode, then submits under the row's ids. The turn is held until the row says
    /// what came of it.
    async fn submit(self, mut target: Target) {
        let api = &self.api;
        let owner = &self.owner;
        let id = self.row.id;
        let member_id = target.member_id;
        let now = api.clock.now();
        let (session, mode) = (target.session_id, target.mode);
        let found =
            statements::submitting(&api.store, owner, id, member_id, session, mode, now).await;
        let (at, mode) = match found {
            Ok(Submitting::Recorded) => (None, mode),
            Ok(Submitting::Same(mode)) => (Some(member_id), mode),
            Ok(Submitting::Other(stored, mode)) => (Some(stored), mode),
            Ok(Submitting::Closed) | Err(_) => return,
        };
        let mut row = Statement {
            session_id: session,
            mode,
            ..self.row.clone()
        };
        if let Some(stored) = at {
            // The row's session was written with its member, by the submit that was first.
            let Ok(Some(first)) = statements::get(&api.store, owner, id).await else {
                return;
            };
            row.session_id = first.session_id;
            if first.session_id != session {
                // `mode` may have opened it on this member; nothing runs in it.
                release(api, &target).await;
            }
            // It goes again only to the same member, when it only reads, and under the rights it was sent with. One that
            // may have written could write the same rows again, and a row's member is written once: follow the
            // operation where it went.
            let same_rights =
                rights_session::mark(first.session_id) == rights_session::mark(session);
            if stored != member_id || mode == SessionMode::Write || !same_rights {
                reattach(api, owner, &row, stored, Sent::Maybe).await;
                return;
            }
            target.session_id = first.session_id;
            target.mode = mode;
        }
        let submission = Submission {
            target,
            text: self.text,
            catalog: self.catalog,
            schema: self.schema,
            parameters: self.parameters,
            trace: self.trace,
        };
        // Not bounded: this task outlives its request, and an answer later than [`SUBMIT_CALL`] (an analysis against a
        // slow catalog) still says how the row goes on. A row that moved on meanwhile is guarded below.
        let answer = api.engine.submit(&submission).await;
        let now = api.clock.now();
        match answer {
            Ok(Submitted::Accepted { engine_handle }) => {
                let recorded = statements::submitted(
                    &api.store,
                    owner,
                    id,
                    member_id,
                    engine_handle.as_deref(),
                    now,
                )
                .await;
                // `false`: the row is not `pending` any more. Cancel what was just submitted only when the row
                // ended meanwhile (a cancel, the housekeeping), never when a repeat's reattach moved it to
                // `running` on this member. A succeeded row keeps its operation: a repeat attaches to it, so this
                // answer can come after a read settled the row, and a release would drop the results its pages
                // read.
                if matches!(recorded, Ok(false)) && ended_without_result(api, owner, id).await {
                    let target = Target {
                        engine_handle,
                        ..submission.target
                    };
                    stop_ended(api, &target).await;
                }
            }
            // Another call took this submit's stream over, or the operation was there before. The engine has it, so a
            // cancel from here on reaches it; one from before may have found nothing to cancel.
            Ok(Submitted::Known) => {
                if ended_without_result(api, owner, id).await {
                    stop_ended(api, &submission.target).await;
                } else {
                    reattach(api, owner, &row, member_id, Sent::Known).await;
                }
            }
            Ok(Submitted::Abandoned) => {
                let end = End::Failed {
                    class: OUTCOME_UNKNOWN.to_owned(),
                    error: Some(ErrorDetail::Platform(OUTCOME_UNKNOWN_MESSAGE)),
                };
                let ended =
                    statements::end_pending(&api.store, owner, id, &end, now, Unsubmitted::Any)
                        .await;
                if ended.is_ok_and(|ended| ended) {
                    release(api, &submission.target).await;
                }
            }
            Ok(Submitted::Refused(failure)) => {
                let end = failure.end();
                // Before the row's end, which a waiting call or a state read answers with it.
                api.refusals.remember(id, &failure);
                keep_error(&api.store, owner, id, &failure).await;
                let ended =
                    statements::end_pending(&api.store, owner, id, &end, now, Unsubmitted::Any)
                        .await;
                if ended.is_ok_and(|ended| ended) {
                    release(api, &submission.target).await;
                }
            }
            // No answer: the submit may have reached the engine, so the row keeps its member and stays
            // `pending`; the housekeeping's reattach ends it past the window.
            Err(_) => {}
        }
    }
}

/// Whether the row ended meanwhile with nothing left to read of its operation.
async fn ended_without_result(api: &StatementApi, owner: &Owner, id: Uuid) -> bool {
    matches!(
        statements::get(&api.store, owner, id).await,
        Ok(Some(row)) if row.state.is_final() && row.state != StatementState::Succeeded
    )
}

/// Cancels the operation of a row that ended while it was submitted, and releases its session.
async fn stop_ended(api: &StatementApi, target: &Target) {
    let _ = tokio::time::timeout(CANCEL_CALL, api.engine.cancel(target)).await;
    release(api, target).await;
}
