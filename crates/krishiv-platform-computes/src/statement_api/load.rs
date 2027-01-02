// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! A table load's statement: the row in the person's history, the compute's start, and the engine session that
//! reads a file `platformd` brought over. The caller owns the operation, the file and the table; this module owns
//! the statement from its row to its end.
//!
//! **Once.** A load is submitted at most one time: whatever the submit answers, nothing here sends it again. An
//! append may therefore have written although its end is not [`LoadEnd::Succeeded`]: only the table's snapshots
//! say so, by the load's key.

use std::fmt;
use std::time::Duration;

use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::{Caller, HttpError};
use krishiv_platform_engine_client::SessionMode;
use krishiv_platform_engine_client::load::{LoadPlan, LoadStep};
use krishiv_platform_store::{Store, StoreError, rights_session};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode};
use tokio::time::{Instant, sleep, timeout};
use uuid::Uuid;

use super::engine::{
    ActAs, CANCEL_CALL, EngineFailure, NoAnswer, Progress, SUBMIT_CALL, Submitted, Target,
};
use super::mcp::outcome_unknown;
use super::read::{PROGRESS_SLACK, release};
use super::start_row::{NotAsked, NotRenewed, Renewed, ask_start, not_run, renew, stopped_before};
use super::{RefusalRecord, RestsOn, StatementApi, internal, store_internal};
use crate::claims::ComputeKey;
use crate::start::Outside;
use crate::statement_history::keep_error;
use crate::statements::{
    self, End, ErrorDetail, Inserted, MEMBER_LOST, MEMBER_LOST_MESSAGE, NOT_RUN, NOT_RUN_MESSAGE,
    NewStatement, NotRun, Origin, Owner, StatementError, Submitting, Waiting,
};

/// The longest a load waits for its compute's start: under the time a row may still be submitted in.
pub const LOAD_START_MAX: Duration = Duration::from_mins(4);

/// How long one look at a running load waits for its end.
const LOOK: Duration = Duration::from_secs(45);

/// How long a cancelled load is looked at until its end shows.
const STOP_TIME: Duration = Duration::from_secs(30);

/// One table load, whose file is in place.
pub struct TableLoad {
    /// The person it runs as.
    pub owner: Owner,
    /// The compute it runs on.
    pub compute_id: Uuid,
    /// The operation's id: the statement's id too.
    pub id: Uuid,
    /// The outside causes of the start gate, as the route read them.
    pub outside: Outside,
    /// What the engine does.
    pub plan: LoadPlan,
    /// SHA-256 of the request as the route canonicalises it.
    pub request_hash: [u8; 32],
    /// How long it waits for the compute; at most [`LOAD_START_MAX`].
    pub start_time: Duration,
    /// How long it may run.
    pub time: Duration,
    /// What the request rests on besides the person's `RUN`: its token and the file's volume.
    pub rests: RestsOn,
}

/// Without the plan, which holds the file's path.
impl fmt::Debug for TableLoad {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TableLoad")
            .field("id", &self.id)
            .field("compute_id", &self.compute_id)
            .field("step", &self.plan.step())
            .finish_non_exhaustive()
    }
}

/// A compute the caller may run a load on.
#[derive(Debug)]
pub struct LoadPlace {
    /// The compute.
    pub compute_id: Uuid,
    /// The rows' owner: the caller.
    pub owner: Owner,
    /// The start gate's outside causes.
    pub outside: Outside,
    /// The caller's statements there may write.
    pub may_write: bool,
    /// What the request rests on besides `RUN`.
    pub rests: RestsOn,
}

/// The compute `name` of the workspace, once the caller's `RUN` on it is decided and recorded.
///
/// # Errors
/// As the statements route: `404` with no such compute, `403` with the decision's chain.
pub async fn load_place(
    api: &StatementApi,
    caller: &Caller,
    recorder: &Recorder,
    workspace_id: Uuid,
    name: &str,
) -> Result<LoadPlace, HttpError> {
    let allowed = super::run::allowed(api, caller, recorder, workspace_id, name).await?;
    Ok(allowed.load_place())
}

/// Whether the load `id` was ever given to a compute's member, whoever asked for it. A row names its member before
/// the submit, so `false` says that no engine got it.
///
/// # Errors
/// The store's failure.
pub async fn load_submitted(
    store: &Store,
    (org_id, workspace_id): (Uuid, Uuid),
    id: Uuid,
) -> Result<bool, StoreError> {
    let mut tx = store.workspace(org_id, workspace_id).await?;
    let submitted = sqlx::query_scalar!(
        "SELECT EXISTS (SELECT 1 FROM console_statements WHERE org_id = $1 AND workspace_id = $2 AND id = $3 \
         AND member_id IS NOT NULL) AS \"submitted!\"",
        org_id,
        workspace_id,
        id,
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(submitted)
}

/// How a load ended.
#[derive(Debug)]
pub enum LoadEnd {
    /// The engine finished it.
    Succeeded {
        /// The rows, when the engine said.
        rows: Option<u64>,
    },
    /// It was never submitted: nothing was read or written.
    NotRun(ApiError),
    /// The engine says it failed.
    Failed(EngineFailure),
    /// No answer says how it ended.
    Unknown {
        /// It does not run any more.
        over: bool,
        /// What was seen last.
        cause: Cause,
    },
}

/// Runs `load` to its end. A preview that succeeded keeps its engine session, whose rows
/// [`load_page`](super::load_page) reads until the row expires; every other session is released.
///
/// Run it in a task of its own: a caller that drops it leaves the row to the housekeeping.
pub async fn run_load(api: &StatementApi, load: TableLoad) -> LoadEnd {
    let TableLoad {
        owner,
        compute_id,
        id,
        outside,
        plan,
        request_hash,
        start_time,
        time,
        rests,
    } = load;
    let mode = SessionMode::Load(plan.step());
    let work = Work {
        api,
        owner,
        compute: ComputeKey {
            org_id: owner.org_id,
            workspace_id: owner.workspace_id,
            compute_id,
        },
        id,
        mode,
        rests,
    };
    let target = match work.reach(&outside, request_hash, start_time).await {
        Ok(target) => target,
        Err(end) => return end,
    };
    work.drive(target, plan, time).await
}

/// What the looks at a submitted load saw last.
enum Seen {
    /// The engine's answer; never `Running`.
    Ended(Progress),
    /// Its member is stopped or failed.
    MemberGone,
    /// The time ran out first.
    TimeOver(Cause),
}

struct Work<'a> {
    api: &'a StatementApi,
    owner: Owner,
    compute: ComputeKey,
    id: Uuid,
    mode: SessionMode,
    rests: RestsOn,
}

impl Work<'_> {
    /// Writes the row, asks for the compute's start, waits for a member and records it.
    async fn reach(
        &self,
        outside: &Outside,
        request_hash: [u8; 32],
        start_time: Duration,
    ) -> Result<Target, LoadEnd> {
        let api = self.api;
        let until = Instant::now() + start_time.min(LOAD_START_MAX);
        let session_id = rights_session::new(
            &api.store,
            self.owner.org_id,
            self.owner.workspace_id,
            self.owner.principal,
        )
        .await
        .map_err(|e| LoadEnd::NotRun(store_internal(e).0))?;
        let new = NewStatement {
            id: self.id,
            origin: Origin::Load,
            compute_id: self.compute.compute_id,
            session_id,
            operation_id: Uuid::now_v7(),
            idempotency_key: self.id.to_string(),
            request_hash,
            may_write: self.mode == SessionMode::Load(LoadStep::Append),
            created_at: api.clock.now(),
            query_tag: None,
        };
        match statements::insert(&api.store, &self.owner, &new).await {
            Ok(Inserted::New) => {}
            // Another run of this operation wrote the row, and may have submitted it.
            Ok(Inserted::Repeat(_)) | Err(StatementError::KeyMismatch) => {
                return Err(LoadEnd::Unknown {
                    over: false,
                    cause: Cause::new("the load has a statement already"),
                });
            }
            Err(StatementError::TooManyAtOnce) => {
                return Err(LoadEnd::NotRun(
                    internal("a load was counted as an MCP statement").0,
                ));
            }
            Err(StatementError::Store(e)) => return Err(LoadEnd::NotRun(store_internal(e).0)),
        }
        ask_start(api, &self.owner, &self.compute, self.id, outside)
            .await
            .map_err(|e| {
                LoadEnd::NotRun(match e {
                    NotAsked::Refused(error) => error,
                    NotAsked::Store(e) => store_internal(e).0,
                })
            })?;
        let (member_id, address, act_as_statement) = self.member(outside, until).await?;
        let session_id = self.still_allowed(new.session_id).await?;
        match statements::submitting(
            &api.store,
            &self.owner,
            self.id,
            member_id,
            session_id,
            self.mode,
            api.clock.now(),
        )
        .await
        {
            Ok(Submitting::Recorded | Submitting::Same(_)) => Ok(Target {
                member_id,
                address,
                principal: self.owner.principal,
                session_id,
                operation_id: new.operation_id,
                mode: self.mode,
                engine_handle: None,
                act_as: ActAs::on(act_as_statement, self.id, new.created_at),
            }),
            Ok(Submitting::Other(..) | Submitting::Closed) => Err(LoadEnd::NotRun(not_submitted())),
            Err(e) => {
                // Whether the member was recorded is not known; nothing was submitted.
                self.end(&End::Failed {
                    class: NOT_RUN.to_owned(),
                    error: Some(ErrorDetail::Platform(NOT_RUN_MESSAGE)),
                })
                .await;
                Err(LoadEnd::NotRun(store_internal(e).0))
            }
        }
    }

    /// The session to load in, once the person's rights were read again ([`renew`]). A load that may not go on, an
    /// append also without the right to write, ends its row.
    async fn still_allowed(&self, session_id: Uuid) -> Result<Uuid, LoadEnd> {
        let (api, compute) = (self.api, self.compute.compute_id);
        let record = RefusalRecord::Decision;
        let renewed = renew(
            api,
            &self.owner,
            compute,
            self.id,
            session_id,
            &self.rests,
            record,
        );
        let error = match renewed.await {
            Ok(Renewed {
                session_id,
                may_write,
            }) => {
                if may_write || self.mode != SessionMode::Load(LoadStep::Append) {
                    return Ok(session_id);
                }
                not_run(api, &self.owner, self.id, NotRun::MayNotWrite).await;
                let reason = ErrorCode::PermissionDenied.as_str();
                // The decision allowed the run, so it recorded nothing.
                let recorded = api
                    .access
                    .record_refusal(&self.owner, compute, reason, None)
                    .await;
                recorded.err().unwrap_or_else(|| {
                    ApiError::permission_denied(
                        "You cannot load into tables in this workspace any more.",
                        serde_json::json!([]),
                    )
                })
            }
            Err(NotRenewed::Refused(refused)) => refused.answer,
            Err(NotRenewed::Unanswered(error)) => {
                not_run(api, &self.owner, self.id, NotRun::NoMember).await;
                error
            }
        };
        Err(LoadEnd::NotRun(error))
    }

    /// The member that serves, once there is one, and whether its catalogs act for a statement. A load that gets none
    /// ends its row.
    async fn member(
        &self,
        outside: &Outside,
        until: Instant,
    ) -> Result<(Uuid, String, bool), LoadEnd> {
        let api = self.api;
        loop {
            let (why, error) =
                match statements::waiting_for_start(&api.store, &self.compute, outside).await {
                    Ok(Waiting::Serving {
                        member_id,
                        address,
                        act_as_statement,
                    }) => return Ok((member_id, address, act_as_statement)),
                    Ok(Waiting::Off(why)) => (why, stopped_before()),
                    // A store error is retried at the next poll; the time bounds the retries.
                    Ok(Waiting::Starting | Waiting::Queued) | Err(_) => {
                        if Instant::now() < until {
                            sleep(api.start_poll).await;
                            continue;
                        }
                        (NotRun::NoMember, not_started())
                    }
                };
            not_run(api, &self.owner, self.id, why).await;
            return Err(LoadEnd::NotRun(error));
        }
    }

    /// Submits the load, once, and follows it to its end.
    async fn drive(&self, mut target: Target, plan: LoadPlan, time: Duration) -> LoadEnd {
        let api = self.api;
        let submit = timeout(
            SUBMIT_CALL + PROGRESS_SLACK,
            api.engine.submit_load(&target, plan),
        )
        .await
        .unwrap_or_else(|_| Err(NoAnswer(Cause::new("the submit ran past its bound"))));
        let seen = match submit {
            Ok(Submitted::Refused(failure)) => {
                api.refusals.remember(self.id, &failure);
                Seen::Ended(Progress::Failed(failure))
            }
            Ok(Submitted::Abandoned) => {
                self.stop(&target, Cause::new("the engine gave the load up"))
                    .await
            }
            Err(NoAnswer(cause)) => self.stop(&target, cause).await,
            Ok(answer @ (Submitted::Accepted { .. } | Submitted::Known)) => {
                if let Submitted::Accepted { engine_handle } = answer {
                    target.engine_handle = engine_handle;
                }
                // A row that did not move (it ended, or the write failed) does not stop the load: the engine has it.
                let _ = statements::submitted(
                    &api.store,
                    &self.owner,
                    self.id,
                    target.member_id,
                    target.engine_handle.as_deref(),
                    api.clock.now(),
                )
                .await;
                match self.look(&target, time).await {
                    Seen::TimeOver(cause) => self.stop(&target, cause).await,
                    seen => seen,
                }
            }
        };
        self.conclude(&target, seen).await
    }

    /// Cancels the load and looks at it until its end shows: a cancel the engine took is not an end yet.
    async fn stop(&self, target: &Target, cause: Cause) -> Seen {
        for _ in 0..2 {
            if let Ok(Ok(_)) = timeout(CANCEL_CALL, self.api.engine.cancel(target)).await {
                break;
            }
        }
        match self.look(target, STOP_TIME).await {
            Seen::TimeOver(_) => Seen::TimeOver(cause),
            seen => seen,
        }
    }

    /// Asks the engine for up to `time`. A call without an answer is asked again while the member is there.
    async fn look(&self, target: &Target, time: Duration) -> Seen {
        let until = Instant::now() + time;
        let mut last = Cause::new("the load ran past its time");
        loop {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Seen::TimeOver(last);
            }
            let wait = left.min(LOOK);
            let call = self.api.engine.progress(target, wait);
            match timeout(wait + PROGRESS_SLACK, call).await {
                Ok(Ok(Progress::Running)) => {
                    last = Cause::new("the load ran past its time");
                }
                Ok(Ok(end)) => return Seen::Ended(end),
                Ok(Err(NoAnswer(cause))) => {
                    if self.member_gone(target).await {
                        return Seen::MemberGone;
                    }
                    last = cause;
                }
                Err(_) => {
                    if self.member_gone(target).await {
                        return Seen::MemberGone;
                    }
                    last = Cause::new("the engine did not answer in time");
                }
            }
            sleep(self.api.row_poll).await;
        }
    }

    /// Whether the load's member is stopped or failed. A read that failed says no.
    async fn member_gone(&self, target: &Target) -> bool {
        let placed = statements::placement(
            &self.api.store,
            &self.owner,
            self.compute.compute_id,
            Some(target.member_id),
        )
        .await;
        matches!(placed, Ok(Some(p)) if p.member_address.is_none())
    }

    /// Writes the row's end, frees the session and says how the load ended.
    async fn conclude(&self, target: &Target, seen: Seen) -> LoadEnd {
        if let Seen::Ended(Progress::Failed(failure)) = &seen {
            keep_error(&self.api.store, &self.owner, self.id, failure).await;
        }
        let (row, end) = match seen {
            Seen::Ended(Progress::Succeeded { row_count }) => {
                (Some(End::Succeeded), LoadEnd::Succeeded { rows: row_count })
            }
            Seen::Ended(Progress::Failed(failure)) => (
                Some(End::Failed {
                    class: failure.class.clone(),
                    error: Some(failure.detail()),
                }),
                LoadEnd::Failed(failure),
            ),
            Seen::Ended(Progress::Cancelled) => (
                Some(End::Cancelled),
                unknown(true, "the load was cancelled"),
            ),
            Seen::Ended(Progress::Running | Progress::Unknown) => (
                Some(outcome_unknown()),
                unknown(false, "the engine does not know the load"),
            ),
            Seen::MemberGone => (
                Some(End::Failed {
                    class: MEMBER_LOST.to_owned(),
                    error: Some(ErrorDetail::Platform(MEMBER_LOST_MESSAGE)),
                }),
                unknown(true, MEMBER_LOST_MESSAGE),
            ),
            // It may still run: the row keeps its state, and the housekeeping stops and ends it.
            Seen::TimeOver(cause) => (None, LoadEnd::Unknown { over: false, cause }),
        };
        let ended = match &row {
            Some(row) => self.end(row).await,
            None => false,
        };
        let keeps_rows = matches!(end, LoadEnd::Succeeded { .. })
            && self.mode == SessionMode::Load(LoadStep::Preview);
        if ended && !keeps_rows {
            release(self.api, target).await;
        }
        end
    }

    /// Ends the row, whichever open state it has; `false` when the write failed. The row then stays open with its
    /// session, and the housekeeping reads the end from the engine.
    async fn end(&self, end: &End) -> bool {
        let now = self.api.clock.now();
        statements::finish(&self.api.store, &self.owner, self.id, end, now)
            .await
            .is_ok()
    }
}

fn unknown(over: bool, cause: &'static str) -> LoadEnd {
    LoadEnd::Unknown {
        over,
        cause: Cause::new(cause),
    }
}

fn not_submitted() -> ApiError {
    ApiError::new(
        ErrorCode::NotReady,
        "The load was ended before it was submitted: it did not run.",
    )
    .with_class(NOT_RUN, None)
}

fn not_started() -> ApiError {
    ApiError::new(
        ErrorCode::NotReady,
        "The compute did not start in time: the load did not run.",
    )
    .with_class(NOT_RUN, None)
}
