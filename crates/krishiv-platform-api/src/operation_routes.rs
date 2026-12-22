// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The operations resource (`api.md` section 1 item 7; API1-1): `GET .../operations/{op}`, which may wait up to
//! 30 seconds with `wait_seconds` for the operation to end, and `POST .../operations/{op}:cancel` where the kind
//! allows it ([`CancelRule`]), for a workspace's operations and the organization's.
//!
//! **Waiting holds no transaction:** each read is its own short transaction, and between reads the handler waits
//! for a move of **its own** operation (a notification on [`MOVES_CHANNEL`] names the operation; one `LISTEN` per
//! process through [`Operations::listen`] wakes only that operation's waiters, and a cut listener wakes all) or the
//! fallback tick, whichever is first: a wait of 30 seconds is at most a read per move of its operation plus one per
//! tick. The wait ends [`WAIT_MARGIN`] before the request deadline, so the last read always answers.
//!
//! The four entries need a grant, so they are mounted only on a router with the access check ([`crate::access`]),
//! which decides before the handler runs. `:cancel` honours `Idempotency-Key`: its answer is stored in the cancel's
//! own transaction ([`crate::idempotency::commit`]), so a retry is a replay. A cancel that
//! cancels leaves two audit records in that transaction, its own and the one of the operation's end; a cancel of an
//! operation that is cancelled already changes nothing and leaves none.
//!
//! `{ws}` takes the workspace's id here; a workspace's name in the path resolves with the frame's workspace
//! resolver (TN1-1), which every `/w/{ws}/` route shares.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Extension;
use axum::body::Bytes;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use krishiv_platform_store::records::audit::{Change, Object, RecordTable};
use krishiv_platform_store::{Store, TenantTx, Wakes};
use krishiv_platform_types::{ApiError, ErrorCode, OperationId, PlatformId, WorkspaceId};
use serde::Deserialize;
use tokio::sync::watch;
use tokio::time::Instant;

use crate::audited::{Attempt, Changed, Recorder, record_operation_end};
use crate::caller::Caller;
use crate::db::{not_a_workspace_id, store_error};
use crate::extract::{ApiJson, ApiQuery};
use crate::idempotency::{self, IdempotentRequest, Reservation, StoredAnswer};
use crate::openapi::{Answer, Doc, schema};
use crate::operation::{
    self, CancelRule, MOVES_CHANNEL, Operation, OperationState, Outcome, Scope,
};
use crate::respond::{HttpError, REQUEST_DEADLINE};
use crate::route::{Audit, Credential, Method, QueryParam, RouteEntry};
use crate::router::{ApiRouter, MountError};

/// The longest `wait_seconds`.
pub const MAX_WAIT_SECONDS: u32 = 30;

/// How long before the request deadline a wait stops, so its last read and the answer fit in the deadline.
pub const WAIT_MARGIN: Duration = Duration::from_secs(2);

/// The fallback between reads while waiting, for a wake that did not come (a cut listener).
pub const WAIT_TICK: Duration = Duration::from_secs(5);

/// `wait_seconds`, as both `GET` entries declare it.
const WAIT_QUERY: &[QueryParam] = &[QueryParam::integer(
    "wait_seconds",
    "Seconds to wait for the operation to end before answering; it answers as soon as it ends.",
    0,
    MAX_WAIT_SECONDS,
    0,
)];

const WORKSPACE_READ: Credential = Credential::Needs {
    verb: "use",
    resource_kind: "workspace",
};
const ORG_ADMIN: Credential = Credential::Needs {
    verb: "manage",
    resource_kind: "organization",
};

/// `GET /api/v1/w/{ws}/operations/{op}`.
pub static GET_WORKSPACE_OPERATION: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/operations/{op}",
    WORKSPACE_READ,
    Audit::ReadNotRecorded,
)
.phase(1)
.query(WAIT_QUERY)
.doc(Doc {
    operation_id: "get_operation",
    summary: "A workspace's operation; with `wait_seconds`, waits up to 30 seconds for it to end.",
    request: None,
    answers: &[Answer::json(200, "The operation.", schema::<Operation>)],
});

/// `POST /api/v1/w/{ws}/operations/{op}:cancel`.
pub static CANCEL_WORKSPACE_OPERATION: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/operations/{op}:cancel",
    WORKSPACE_READ,
    Audit::Action("operation.cancel"),
)
.phase(1)
.doc(Doc {
    operation_id: "cancel_operation",
    summary: "Cancels a workspace's operation, where its kind allows it.",
    request: None,
    answers: &[Answer::json(
        200,
        "The cancelled operation.",
        schema::<Operation>,
    )],
});

/// `GET /api/v1/org/operations/{op}`.
pub static GET_ORG_OPERATION: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/org/operations/{op}",
    ORG_ADMIN,
    Audit::ReadNotRecorded,
)
.phase(1)
.query(WAIT_QUERY)
.doc(Doc {
    operation_id: "get_org_operation",
    summary: "An organization's operation; with `wait_seconds`, waits up to 30 seconds for it to end.",
    request: None,
    answers: &[Answer::json(200, "The operation.", schema::<Operation>)],
});

/// `POST /api/v1/org/operations/{op}:cancel`.
pub static CANCEL_ORG_OPERATION: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/org/operations/{op}:cancel",
    ORG_ADMIN,
    Audit::Action("org_operation.cancel"),
)
.phase(1)
.doc(Doc {
    operation_id: "cancel_org_operation",
    summary: "Cancels an organization's operation, where its kind allows it.",
    request: None,
    answers: &[Answer::json(
        200,
        "The cancelled operation.",
        schema::<Operation>,
    )],
});

/// The operations resource's entries, which every public table includes.
#[must_use]
pub fn operation_entries() -> Vec<&'static RouteEntry> {
    vec![
        &GET_WORKSPACE_OPERATION,
        &CANCEL_WORKSPACE_OPERATION,
        &GET_ORG_OPERATION,
        &CANCEL_ORG_OPERATION,
    ]
}

/// The query of an operation's `GET`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WaitQuery {
    /// Seconds to wait for the operation to end, 0 to [`MAX_WAIT_SECONDS`].
    #[serde(default)]
    wait_seconds: u32,
}

/// The waiting reads by operation: each operation's waiters share one watch, which a notification naming it
/// raises.
#[derive(Debug, Default)]
struct Waiters {
    by_id: Mutex<HashMap<uuid::Uuid, (watch::Sender<u64>, usize)>>,
}

impl Waiters {
    /// Registers a waiter of `id`; the guard removes it.
    fn register(self: &Arc<Self>, id: uuid::Uuid) -> Option<Waiting> {
        let mut map = self.by_id.lock().ok()?;
        let entry = map.entry(id).or_insert_with(|| (watch::channel(0).0, 0));
        entry.1 += 1;
        Some(Waiting {
            moves: entry.0.subscribe(),
            waiters: Arc::clone(self),
            id,
        })
    }

    /// A notification: `Some(id)` wakes that operation's waiters; `None` (a cut listener, which may have missed
    /// one) or a payload that is no id wakes every waiter.
    fn wake(&self, payload: Option<&str>) {
        let Ok(map) = self.by_id.lock() else {
            return;
        };
        match payload.and_then(|p| uuid::Uuid::try_parse(p).ok()) {
            Some(id) => {
                if let Some((send, _)) = map.get(&id) {
                    send.send_modify(|n| *n = n.wrapping_add(1));
                }
            }
            None => {
                for (send, _) in map.values() {
                    send.send_modify(|n| *n = n.wrapping_add(1));
                }
            }
        }
    }
}

/// One registered waiter.
struct Waiting {
    moves: watch::Receiver<u64>,
    waiters: Arc<Waiters>,
    id: uuid::Uuid,
}

impl Drop for Waiting {
    fn drop(&mut self) {
        if let Ok(mut map) = self.waiters.by_id.lock()
            && let Some(entry) = map.get_mut(&self.id)
        {
            entry.1 -= 1;
            if entry.1 == 0 {
                map.remove(&self.id);
            }
        }
    }
}

/// The operations resource: the store, each kind's cancel rule, and the process's wake for moves.
#[derive(Debug, Clone)]
pub struct Operations {
    store: Store,
    kinds: Arc<BTreeMap<String, CancelRule>>,
    waiters: Option<(Arc<Waiters>, Arc<Wakes>)>,
    deadline: Duration,
    tick: Duration,
    reads: Arc<AtomicU64>,
}

impl Operations {
    /// Over `store`, with no kind cancellable and no wake (a waiting read re-reads on [`WAIT_TICK`]).
    #[must_use]
    pub fn new(store: Store) -> Self {
        Self {
            store,
            kinds: Arc::new(BTreeMap::new()),
            waiters: None,
            deadline: REQUEST_DEADLINE,
            tick: WAIT_TICK,
            reads: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Registers the cancel rule of a kind (`workspace.create`).
    #[must_use]
    pub fn kind(mut self, kind: &str, rule: CancelRule) -> Self {
        Arc::make_mut(&mut self.kinds).insert(kind.to_owned(), rule);
        self
    }

    /// The fallback between reads while waiting ([`WAIT_TICK`]; longer only in tests, which count reads).
    #[must_use]
    pub const fn tick(mut self, tick: Duration) -> Self {
        self.tick = tick;
        self
    }

    /// The request deadline the wait ends before ([`REQUEST_DEADLINE`]; the frame's, shorter only in tests).
    #[must_use]
    pub const fn deadline(mut self, deadline: Duration) -> Self {
        self.deadline = deadline;
        self
    }

    /// Wakes each waiting read when its own operation moves ([`MOVES_CHANNEL`]): one listener for the process,
    /// holding one cross-organization connection, which stops when the last clone of this resource is dropped.
    #[must_use]
    pub async fn listen(mut self) -> Self {
        let waiters = Arc::new(Waiters::default());
        let wake = Arc::clone(&waiters);
        let wakes = Wakes::start_with(
            &self.store,
            MOVES_CHANNEL,
            WAIT_TICK,
            Arc::new(move |payload| wake.wake(payload)),
        )
        .await;
        self.waiters = Some((waiters, Arc::new(wakes)));
        self
    }

    /// The operation reads this resource made (each a transaction of one statement); a metric, and how a test
    /// sees that a move of another operation woke no one.
    #[must_use]
    pub fn reads(&self) -> u64 {
        self.reads.load(Ordering::Relaxed)
    }

    fn rule(&self, kind: &str) -> CancelRule {
        self.kinds.get(kind).copied().unwrap_or(CancelRule::Never)
    }

    /// Reads the operation once in its own transaction.
    async fn read(
        &self,
        caller: Caller,
        scope: Scope,
        id: OperationId,
    ) -> Result<Operation, ApiError> {
        let mut tx = self.begin(caller, scope).await?;
        self.reads.fetch_add(1, Ordering::Relaxed);
        let found = operation::get(&mut tx, scope, id).await;
        tx.rollback().await.map_err(store_error)?;
        found
    }

    async fn begin(
        &self,
        caller: Caller,
        scope: Scope,
    ) -> Result<krishiv_platform_store::TenantTx, ApiError> {
        match scope {
            Scope::Workspace(ws) => self.store.workspace(caller.org_id, ws).await,
            Scope::Organization => self.store.organization(caller.org_id).await,
        }
        .map_err(store_error)
    }

    /// The operation, after waiting up to `wait` for it to end.
    async fn read_waiting(
        &self,
        caller: Caller,
        scope: Scope,
        id: OperationId,
        wait: Duration,
    ) -> Result<Operation, ApiError> {
        let budget = self.deadline.saturating_sub(WAIT_MARGIN);
        let until = Instant::now() + wait.min(budget);
        // Registered before the first read, so a move that commits after it wakes the wait.
        let mut waiting = match &self.waiters {
            Some((waiters, _)) if !wait.is_zero() => waiters.register(id.as_uuid()),
            _ => None,
        };
        loop {
            // Marked seen before the read, so a move that commits after it wakes the next wait.
            if let Some(w) = waiting.as_mut() {
                w.moves.borrow_and_update();
            }
            let found = self.read(caller, scope, id).await?;
            let now = Instant::now();
            if found.state.is_finished() || now >= until {
                return Ok(found);
            }
            let pause = tokio::time::sleep((until - now).min(self.tick));
            match waiting.as_mut() {
                Some(w) => {
                    tokio::select! {
                        changed = w.moves.changed() => {
                            // The sender is gone (it never is while registered): the tick alone from here.
                            if changed.is_err() {
                                waiting = None;
                            }
                        }
                        () = pause => {}
                    }
                }
                None => pause.await,
            }
        }
    }

    /// Cancels by the kind's rule and stores the answer with the request's key in the same transaction.
    async fn cancel(
        &self,
        caller: Caller,
        scope: Scope,
        id: OperationId,
        (recorder, reservation): (&Recorder, Option<&Reservation>),
    ) -> Result<Response, ApiError> {
        let mut attempt = Attempt::begin(self.begin(caller, scope).await?)
            .await
            .map_err(|e| e.0)?;
        let made = self
            .cancel_in(attempt.tx(), caller, scope, id, (recorder, reservation))
            .await;
        let (table, entry) = recorded_in(scope);
        let object = id.to_string();
        let on = Changed {
            table,
            object: Object {
                kind: OperationId::KIND.name,
                id: Some(&object),
                name: None,
            },
            changes: &[],
            details: &[],
            compute_id: None,
        };
        attempt
            .end(recorder, entry, &on, made.map_err(HttpError))
            .await
            .map(IntoResponse::into_response)
            .map_err(|e| e.0)
    }

    /// The cancel, in its transaction.
    async fn cancel_in(
        &self,
        tx: &mut TenantTx,
        caller: Caller,
        scope: Scope,
        id: OperationId,
        (recorder, reservation): (&Recorder, Option<&Reservation>),
    ) -> Result<StoredAnswer, ApiError> {
        let (cancelled, left) =
            operation::cancel(tx, scope, id, caller.principal_id, |kind| self.rule(kind)).await?;
        if let Some(left) = left {
            record_cancel(recorder, tx, scope, &cancelled, left).await?;
        }
        let body = serde_json::to_value(&cancelled).map_err(|_| {
            ApiError::new(ErrorCode::Internal, "This did not finish. Try again. If it keeps happening, send the support id to your admin.")
                .with_cause("an operation's answer does not serialise")
        })?;
        let answer = StoredAnswer::new(StatusCode::OK, body);
        idempotency::store_answer(tx, reservation, &answer).await?;
        Ok(answer)
    }
}

/// The table of a cancel's records and the entry that names their action.
const fn recorded_in(scope: Scope) -> (RecordTable, &'static RouteEntry) {
    match scope {
        Scope::Workspace(_) => (RecordTable::Workspace, &CANCEL_WORKSPACE_OPERATION),
        Scope::Organization => (RecordTable::Organization, &CANCEL_ORG_OPERATION),
    }
}

/// The two records of a cancel that moved `operation` from `left` to `cancelled`.
async fn record_cancel(
    recorder: &Recorder,
    tx: &mut TenantTx,
    scope: Scope,
    operation: &Operation,
    left: OperationState,
) -> Result<(), ApiError> {
    let (table, entry) = recorded_in(scope);
    recorder
        .record(
            tx,
            entry,
            &Changed {
                table,
                object: Object {
                    kind: OperationId::KIND.name,
                    id: Some(&operation.id.to_string()),
                    name: None,
                },
                changes: &[Change {
                    field: "state",
                    before: Some(left.as_str()),
                    after: Some(operation.state.as_str()),
                    secret: false,
                }],
                details: &[("kind", &operation.kind)],
                compute_id: None,
            },
        )
        .await
        .map_err(|e| e.0)?;
    record_operation_end(tx, scope, operation, &Outcome::Cancelled, None).await
}

/// An action that takes no fields (a `:cancel`): an absent body and `{}` pass, anything else is `400` (`api.md`
/// section 1 item 2).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NoFields {}

/// Refuses a body other than nothing or `{}` (an action without fields, `api.md` section 1 item 2).
///
/// # Errors
/// `400 invalid_request` naming `body`.
pub fn no_fields(body: &Bytes) -> Result<(), ApiError> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(());
    }
    // An object with no member: `[]` would deserialize into a struct without fields, so the shape is read first.
    serde_json::from_slice::<serde_json::Value>(body)
        .map_err(|e| e.to_string())
        .and_then(|v| {
            if v.is_object() {
                serde_json::from_value::<NoFields>(v).map_err(|e| e.to_string())
            } else {
                Err("a JSON object".to_owned())
            }
        })
        .map(|_| ())
        .map_err(|e| {
            ApiError::invalid_fields(
                "A field of the request is not accepted; `details` says which.",
                vec![krishiv_platform_types::FieldProblem {
                    field: "body".to_owned(),
                    problem: format!("takes no fields ({e})"),
                }],
            )
        })
}

fn wait_of(query: &WaitQuery) -> Result<Duration, ApiError> {
    if query.wait_seconds > MAX_WAIT_SECONDS {
        return Err(ApiError::invalid_fields(
            "A field of the request is not accepted; `details` says which.",
            vec![krishiv_platform_types::FieldProblem {
                field: "wait_seconds".to_owned(),
                problem: format!("is at most {MAX_WAIT_SECONDS}"),
            }],
        ));
    }
    Ok(Duration::from_secs(u64::from(query.wait_seconds)))
}

/// The workspace id of a `{ws}` path parameter; any other text is `404` (a name resolves with TN1-1's resolver).
///
/// # Errors
/// `404 not_found`.
pub fn workspace_of(text: &str) -> Result<uuid::Uuid, ApiError> {
    text.parse::<WorkspaceId>()
        .map(|ws| ws.as_uuid())
        .map_err(|_| ApiError::not_found().with_cause(not_a_workspace_id(text)))
}

fn operation_of(text: &str) -> Result<OperationId, ApiError> {
    text.parse::<OperationId>().map_err(ApiError::from)
}

/// The request's caller; none is `401 unauthenticated`.
///
/// # Errors
/// `401 unauthenticated`.
pub fn signed_in(caller: Option<Extension<Caller>>) -> Result<Caller, ApiError> {
    caller
        .map(|Extension(c)| c)
        .ok_or_else(|| ApiError::new(ErrorCode::Unauthenticated, "Sign in to continue."))
}

/// Mounts the four entries of [`operation_entries`] on `router`, answered from `operations`. The router needs the
/// access check ([`ApiRouter::access`]) and, for `:cancel`'s keys, the idempotency middleware
/// ([`ApiRouter::idempotency`]).
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`]; [`MountError::NoAccessCheck`] without the access check.
pub fn mount_operations<S>(
    router: ApiRouter<S>,
    operations: &Operations,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let get_ws = operations.clone();
    let cancel_ws = operations.clone();
    let get_org = operations.clone();
    let cancel_org = operations.clone();
    router
        .mount(
            &GET_WORKSPACE_OPERATION,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, op)): Path<(String, String)>,
                  ApiQuery(query): ApiQuery<WaitQuery>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let wait = wait_of(&query).map_err(HttpError)?;
                let scope = Scope::Workspace(workspace_of(&ws).map_err(HttpError)?);
                let id = operation_of(&op).map_err(HttpError)?;
                get_ws
                    .read_waiting(caller, scope, id, wait)
                    .await
                    .map(ApiJson)
                    .map_err(HttpError)
            },
        )?
        .mount(
            &CANCEL_WORKSPACE_OPERATION,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, op)): Path<(String, String)>,
                  recorder: Recorder,
                  IdempotentRequest(reservation): IdempotentRequest,
                  body: Bytes| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                no_fields(&body).map_err(HttpError)?;
                let scope = Scope::Workspace(workspace_of(&ws).map_err(HttpError)?);
                let id = operation_of(&op).map_err(HttpError)?;
                cancel_ws
                    .cancel(caller, scope, id, (&recorder, reservation.as_ref()))
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            &GET_ORG_OPERATION,
            move |caller: Option<Extension<Caller>>,
                  Path(op): Path<String>,
                  ApiQuery(query): ApiQuery<WaitQuery>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let wait = wait_of(&query).map_err(HttpError)?;
                let id = operation_of(&op).map_err(HttpError)?;
                get_org
                    .read_waiting(caller, Scope::Organization, id, wait)
                    .await
                    .map(ApiJson)
                    .map_err(HttpError)
            },
        )?
        .mount(
            &CANCEL_ORG_OPERATION,
            move |caller: Option<Extension<Caller>>,
                  Path(op): Path<String>,
                  recorder: Recorder,
                  IdempotentRequest(reservation): IdempotentRequest,
                  body: Bytes| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                no_fields(&body).map_err(HttpError)?;
                let id = operation_of(&op).map_err(HttpError)?;
                cancel_org
                    .cancel(
                        caller,
                        Scope::Organization,
                        id,
                        (&recorder, reservation.as_ref()),
                    )
                    .await
                    .map_err(HttpError)
            },
        )
}
