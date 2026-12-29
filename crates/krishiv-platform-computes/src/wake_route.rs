// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The router's wake call (task RT-T2): `POST /internal/v1/computes/{compute}:wake` on the program-internal
//! listener, callable by `krishiv-router` only. The path names the compute alone, so the handler finds its
//! organization and workspace ([`crate::claims::locate`]) and checks that the body's `name` is one of the compute's
//! own names ([`name_names`]: the open edition's `<compute>.<workspace>.<region>.<domain>`, or the cloud's
//! `<compute>.<organization host label>.<cell domain>` when the organization has a host label); anything else is
//! `404`, as an unknown id is.
//!
//! The outside causes are read first ([`WakeAccess::outside`]); then **one transaction** under the compute's claim
//! row lock (the lock order of [`crate::claims`]) counts the wake, sets `desired_state = running` with the start
//! path's cause `Wake` ([`crate::start::start_in`]) and writes the `compute.start` record (actor `router`, the
//! source address, the router id): `202 starting`. A refused start rolls back to a savepoint and writes its failed
//! record beside the wake's row: `409 starts_refused` with the gate's error class. A call that fails anywhere
//! commits nothing, so the router's retry is not a second wake. The answer is `202 queued` instead while the start waits
//! in the queue of starts ([`crate::start_queue`]).
//!
//! Answers are **idempotent per compute for 30 s** ([`IDEMPOTENT_FOR`], [`WakeApi::window`]) **and as long as an earlier
//! wake's place in the queue of starts lives** ([`start_queue::woken`]: it waits, is parked or holds a slot) over all
//! copies of `platformd`: a `started` `compute_wakes` row of the compute younger than the window, or such a place, means
//! this call is that wake when `start_in` again makes the start (it leaves the cause): no new row, no second record. A refused call is
//! never that wake: it is counted with its own row and failed record. Each copy also keeps the compute's last `202`
//! or per-compute `429` in memory as the fast path, so ten connections held for one name take the claim row's lock once;
//! a remembered start only reads where it stands.
//!
//! Guard 2 at the manager: a call that would start counts as a wake in `compute_wakes`, over all copies; past
//! [`WAKES_PER_COMPUTE`] in [`COMPUTE_WAKE_WINDOW`] or [`WAKES_PER_SOURCE`] from one source address in
//! [`SOURCE_WAKE_WINDOW`] the answer is `429` and nothing starts or is recorded. A per-source `429` is that
//! source's alone: it is never repeated to another source from memory. A source is an IPv4 address or an IPv6 `/64`
//! (one host is commonly given a whole one); the row and the record keep the full address. Rows past the hour are deleted with each
//! count and by the housekeeping work [`wakes_work`].
//!
//! **Owed in this module**: guard 4 (`api_only`) once `computes` has its `wake` column; the route is mounted by
//! `platformd` with its [`WakeAccess`] in the row that carries's end-to-end test ("ten connections, one start").
//! The path's compute id is the UUID text the router's table carries today; a typed compute id replaces it when
//! the table route spells one.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::Extension;
use axum::extract::rejection::PathRejection;
use axum::extract::{FromRef, Path, State};
use axum::http::StatusCode;
use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::internal::{CallerKind, InternalCaller, Object, Program};
use krishiv_platform_api::{
    ApiJson, ApiRouter, Audit, HttpError, Listener, Method, MountError, RouteEntry,
};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::records::audit::{self, AuditRecord, Outcome, RecordTable};
use krishiv_platform_store::{CrossOrgTx, Store, StoreError, TenantTx};
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_types::{ApiError, ErrorCode};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use uuid::Uuid;

use crate::admission::Admission;
use crate::claims::{self, ComputeKey};
use crate::quota::{KRISHIV_COMPUTE_QUOTA_EXCEEDED, Over};
use crate::refusal::GateRefusal;
use crate::start::{AskError, Asked, AskedStart, Outside, start_in, wake_displaced};
use crate::start_queue::{self, Full};

/// The suffix Flight SQL adds to the compute's label (reading RO1).
pub const FLIGHT_SQL_SUFFIX: &str = "-f";

/// The suffix the statement API over HTTPS adds to the compute's label (HQ14-1): browsers reach it by a name of
/// its own, the engine serves it on the Spark Connect listener.
pub const STATEMENTS_SUFFIX: &str = "-http";

/// `POST /internal/v1/computes/{compute}:wake`.
pub static WAKE: RouteEntry = RouteEntry::internal(
    Method::Post,
    "/internal/v1/computes/{compute}:wake",
    Listener::ProgramInternal,
    &[CallerKind::Program {
        program: Program::Router,
        role: None,
    }],
    Object::CheckedByHandler("the body's name is one of the path's compute's names"),
    Audit::Action("compute.start"),
);

/// The routes' entries, for the route table `platformd` assembles.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![&WAKE]
}

/// How long a compute's answer is repeated without a second start.
pub const IDEMPOTENT_FOR: Duration = Duration::from_secs(30);

/// Guard 2: at most this many wakes of one compute from all sources in [`COMPUTE_WAKE_WINDOW`].
pub const WAKES_PER_COMPUTE: i64 = 20;

/// Guard 2's window for [`WAKES_PER_COMPUTE`].
pub const COMPUTE_WAKE_WINDOW: Duration = Duration::from_secs(60 * 60);

/// Guard 2: at most this many wakes of one compute from one source (an IPv4 address or an IPv6 `/64`) in [`SOURCE_WAKE_WINDOW`].
pub const WAKES_PER_SOURCE: i64 = 3;

/// Guard 2's window for [`WAKES_PER_SOURCE`].
pub const SOURCE_WAKE_WINDOW: Duration = Duration::from_secs(10 * 60);

/// The audit record's action.
const ACTION: &str = "compute.start";

/// The longest `name` taken: a DNS name's 253 characters.
pub const MAX_NAME: usize = 253;

/// The longest `router_id` taken.
pub const MAX_ROUTER_ID: usize = 128;

/// How often the housekeeping work removes wakes past [`COMPUTE_WAKE_WINDOW`].
pub const HOUSEKEEPING_PERIOD: SignedDuration = SignedDuration::from_secs(10 * 60);

/// Rows one housekeeping step removes at most.
const HOUSEKEEPING_BATCH: i64 = 1000;

/// What the wake route asks outside the compute manager: the start gate's outside causes for the compute's
/// organization (the certificate, the operations workspace). `platformd` implements it, as it does the statement
/// routes' access.
pub trait WakeAccess: Send + Sync {
    /// The outside causes for `compute`'s organization, read for this call.
    fn outside<'a>(&'a self, compute: &'a ComputeKey) -> BoxFuture<'a, Result<Outside, ApiError>>;
}

/// The body the router sends.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WakeRequest {
    /// The DNS name the client asked for (its TLS server name).
    pub name: String,
    /// The client's address, as the router saw it.
    pub source_addr: String,
    /// The router copy's id.
    pub router_id: String,
}

/// The `202` body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Woken {
    /// `queued` while the start waits in the queue of starts, else `starting`. The router holds for both until its
    /// table shows the compute running.
    pub state: &'static str,
}

/// A compute's last answer and when it was given.
type Last = Option<(Instant, Answer)>;

/// What a call answered; a `202` or a per-compute `429` is repeated from memory inside [`IDEMPOTENT_FOR`].
#[derive(Debug, Clone, PartialEq, Eq)]
enum Answer {
    /// A start was made, or one made before stands.
    Starting {
        /// It waits in the queue of starts ([`crate::start_queue`]).
        queued: bool,
    },
    Refused(GateRefusal),
    /// The queue of starts is full: the install's state, so no wake is counted and nothing is remembered.
    Full(Full),
    /// The organization's vCPU quota is reached; counted and recorded as a refusal of the gate is.
    Quota(Over),
    /// Guard 2: too many wakes of the compute from all sources (repeated to every source for up to the window).
    Limited,
    /// Guard 2: too many wakes from this source (never repeated to another).
    SourceLimited,
}

/// What the route shares.
#[derive(Clone)]
pub struct WakeApi {
    /// The store.
    pub store: Store,
    /// The outside causes.
    pub access: Arc<dyn WakeAccess>,
    /// How long an answer repeats: [`IDEMPOTENT_FOR`]; shorter in tests.
    pub window: Duration,
    /// The install's bounds and waits of the queue of starts.
    pub admission: Admission,
    /// Counts the starts the full queue refused: the registry that `GET /metrics` answers from.
    pub metrics: Arc<Metrics>,
    /// Per compute, its last `202` or per-compute `429`; the async lock makes concurrent calls for one compute wait for the first.
    recent: Arc<Mutex<HashMap<Uuid, Arc<tokio::sync::Mutex<Last>>>>>,
}

impl std::fmt::Debug for WakeApi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WakeApi")
            .field("store", &self.store)
            .field("window", &self.window)
            .finish_non_exhaustive()
    }
}

impl WakeApi {
    /// The route's state.
    #[must_use]
    pub fn new(
        store: Store,
        access: Arc<dyn WakeAccess>,
        admission: Admission,
        metrics: Arc<Metrics>,
    ) -> Self {
        Self {
            store,
            access,
            window: IDEMPOTENT_FOR,
            admission,
            metrics,
            recent: Arc::default(),
        }
    }

    /// The compute's slot, after dropping the slots nobody holds whose answer is past the window.
    fn slot(&self, compute_id: Uuid, now: Instant) -> Arc<tokio::sync::Mutex<Last>> {
        let mut recent = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
        recent.retain(|id, slot| {
            *id == compute_id
                || Arc::strong_count(slot) > 1
                || slot.try_lock().map_or(true, |last| {
                    last.as_ref()
                        .is_some_and(|(at, _)| now.duration_since(*at) < self.window)
                })
        });
        Arc::clone(recent.entry(compute_id).or_default())
    }
}

/// Mounts the route on an internal router (the program-internal listener) whose state gives a [`WakeApi`].
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount<S>(router: ApiRouter<S>) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
    WakeApi: FromRef<S>,
{
    router.mount(&WAKE, wake)
}

fn not_found() -> HttpError {
    HttpError(ApiError::not_found())
}

/// A start asked of a stopped compute: the wake paths never ask one, so it is `500 internal`.
fn stopped() -> HttpError {
    HttpError(
        ApiError::new(ErrorCode::Internal, "This did not finish. Try again. If it keeps happening, send the support id to your admin.")
            .with_cause(crate::start::STOPPED),
    )
}

fn internal(error: impl Into<StoreError>) -> HttpError {
    HttpError(
        ApiError::new(ErrorCode::Internal, "This did not finish. Try again. If it keeps happening, send the support id to your admin.")
            .with_cause(krishiv_platform_api::store_cause(&error.into())),
    )
}

fn refused(refusal: GateRefusal) -> HttpError {
    HttpError(
        ApiError::new(
            ErrorCode::NotReady,
            format!("starts_refused: the compute cannot start ({refusal})."),
        )
        .with_class(refusal.error_class(), None),
    )
}

/// The compute's name, its endpoint label, and the label its names carry second: the organization's host label
/// (the cloud) where it is set, else the workspace's endpoint label (the open edition).
struct Labels {
    name: String,
    compute: String,
    parent: String,
}

async fn labels(store: &Store, key: &ComputeKey) -> Result<Option<Labels>, HttpError> {
    let mut tx = store
        .workspace(key.org_id, key.workspace_id)
        .await
        .map_err(internal)?;
    let row = sqlx::query!(
        "SELECT c.name, c.endpoint_label, w.endpoint_label AS workspace_label, o.host_label \
         FROM computes c JOIN workspaces w ON w.org_id = c.org_id AND w.id = c.workspace_id \
         JOIN organizations o ON o.id = c.org_id \
         WHERE c.org_id = $1 AND c.workspace_id = $2 AND c.id = $3",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .fetch_optional(&mut *tx)
    .await
    .map_err(internal)?;
    tx.commit().await.map_err(internal)?;
    Ok(row.map(|r| Labels {
        name: r.name,
        compute: r.endpoint_label,
        parent: r.host_label.unwrap_or(r.workspace_label),
    }))
}

/// `POST /internal/v1/computes/{compute}:wake`.
async fn wake(
    State(api): State<WakeApi>,
    caught: Option<Extension<InternalCaller>>,
    path: Result<Path<String>, PathRejection>,
    ApiJson(request): ApiJson<WakeRequest>,
) -> Result<(StatusCode, ApiJson<Woken>), HttpError> {
    // The caller check in front of the handler admitted only the router; without it nothing runs.
    if caught.is_none() {
        return Err(HttpError(ApiError::new(
            ErrorCode::Unauthenticated,
            "Only the router wakes a compute.",
        )));
    }
    let Path(compute) =
        path.map_err(|r| HttpError(ApiError::new(ErrorCode::InvalidRequest, r.body_text())))?;
    let source = request
        .source_addr
        .parse::<IpAddr>()
        .map_err(|_| {
            HttpError(ApiError::new(
                ErrorCode::InvalidRequest,
                "source_addr is not an IP address.",
            ))
        })?
        .to_canonical();
    if request.name.len() > MAX_NAME || request.router_id.len() > MAX_ROUTER_ID {
        return Err(HttpError(ApiError::new(
            ErrorCode::InvalidRequest,
            "name or router_id is too long.",
        )));
    }
    let Ok(compute_id) = compute.parse::<Uuid>() else {
        return Err(not_found());
    };
    let key = claims::locate(&api.store, compute_id)
        .await
        .map_err(internal)?
        .ok_or_else(not_found)?;
    let found = labels(&api.store, &key).await?.ok_or_else(not_found)?;
    if !name_names(&request.name, &found.compute, &found.parent) {
        return Err(not_found());
    }
    let now = Instant::now();
    let slot = api.slot(compute_id, now);
    let mut last = slot.lock().await;
    let remembered = last
        .as_ref()
        .filter(|(at, _)| now.duration_since(*at) < api.window)
        .map(|(_, answer)| answer.clone());
    // A start is repeated only while it stands: one that lost its place in the queue meanwhile is asked again.
    let remembered = match remembered {
        Some(Answer::Starting { .. }) => stands(&api.store, &key).await?,
        other => other,
    };
    let answer = match remembered {
        Some(answer) => answer,
        None => {
            // Read before anything is counted: a failure here spends no wake.
            let outside = api.access.outside(&key).await.map_err(HttpError)?;
            let answer = wake_once(&api, &key, &found.name, &request, source, &outside).await?;
            // Only a start is remembered: a refusal runs the gate again on the next call, so a cause lifted since
            // is seen at once; a source's own limit is not another source's answer.
            if matches!(answer, Answer::Starting { .. } | Answer::Limited) {
                *last = Some((Instant::now(), answer.clone()));
            }
            answer
        }
    };
    drop(last);
    match answer {
        Answer::Starting { queued } => {
            let state = if queued { "queued" } else { "starting" };
            Ok((StatusCode::ACCEPTED, ApiJson(Woken { state })))
        }
        Answer::Refused(refusal) => Err(refused(refusal)),
        Answer::Quota(over) => Err(HttpError(over.error())),
        Answer::Full(full) => {
            full.count(&api.metrics, AskedStart::Wake.class());
            Err(HttpError(full.error()))
        }
        Answer::Limited | Answer::SourceLimited => Err(HttpError(ApiError::new(
            ErrorCode::RateLimited,
            "The compute was woken too often; start it through the API.",
        ))),
    }
}

/// The answer of a start asked before, as it stands now: the compute should run, or its place in the queue of starts is
/// alive and its cause still asked (a person's stop takes the cause at once, the entry goes with the next pass). `None`
/// when neither holds.
async fn stands(store: &Store, key: &ComputeKey) -> Result<Option<Answer>, HttpError> {
    let mut tx = store
        .workspace(key.org_id, key.workspace_id)
        .await
        .map_err(internal)?;
    let row = sqlx::query!(
        "SELECT desired_state = 'running' AND deleted_at IS NULL AS \"running!\", \
             EXISTS (SELECT 1 FROM compute_claims c \
                     WHERE c.org_id = $1 AND c.workspace_id = $2 AND c.compute_id = $3 \
                       AND c.start_cause IS NOT NULL AND c.start_turn IS NOT NULL) AS \"asked!\" \
         FROM computes WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .fetch_optional(&mut *tx)
    .await
    .map_err(internal)?;
    let (running, asked) = row.map_or((false, false), |r| (r.running, r.asked));
    let queued = !running
        && asked
        && start_queue::waits(&mut tx, key.compute_id)
            .await
            .map_err(internal)?;
    tx.commit().await.map_err(internal)?;
    Ok((running || queued).then_some(Answer::Starting { queued }))
}

/// What guard 2 counts as one source, as an `inet` text: an IPv4 address, or an IPv6 address's `/64`. `source` is
/// canonical (an IPv4-mapped address is already the IPv4 one).
fn source_network(source: IpAddr) -> String {
    match source {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => {
            let [a, b, c, d, ..] = v6.segments();
            format!("{}/64", Ipv6Addr::new(a, b, c, d, 0, 0, 0, 0))
        }
    }
}

/// A window in seconds, as Postgres's `make_interval` takes them.
fn secs(window: Duration) -> f64 {
    window.as_secs_f64()
}

/// One wake in one transaction: the claim row lock, then (in order) the repeat of a started wake inside the
/// window or with a place in the queue (a start only: a refused repeat goes on to be counted), guard 2's counts, the start in a savepoint, its record and the wake's row (`started` says which). A
/// refused start still counts its row and writes its failed record; anything that fails commits nothing.
async fn wake_once(
    api: &WakeApi,
    key: &ComputeKey,
    name: &str,
    request: &WakeRequest,
    source: IpAddr,
    outside: &Outside,
) -> Result<Answer, HttpError> {
    let mut tx = api
        .store
        .workspace(key.org_id, key.workspace_id)
        .await
        .map_err(internal)?;
    let claimed = sqlx::query!(
        "SELECT 1 AS \"one!\" FROM compute_claims WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 \
         FOR UPDATE",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .fetch_optional(&mut *tx)
    .await
    .map_err(internal)?;
    // A compute without its claim row has no wake to count and nothing to start.
    if claimed.is_none() {
        return Err(not_found());
    }
    let addr = source.to_string();
    let network = source_network(source);
    let counts = sqlx::query!(
        "WITH gone AS (DELETE FROM compute_wakes WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 \
                       AND at <= now() - make_interval(secs => $4)) \
         SELECT count(*) AS \"all!\", \
                count(*) FILTER (WHERE source_addr <<= $6::text::inet AND at > now() - make_interval(secs => $5)) \
                    AS \"source!\", \
                count(*) FILTER (WHERE started AND at > now() - make_interval(secs => $7)) AS \"recent!\" \
         FROM compute_wakes WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 \
         AND at > now() - make_interval(secs => $4)",
        key.org_id,
        key.workspace_id,
        key.compute_id,
        secs(COMPUTE_WAKE_WINDOW),
        secs(SOURCE_WAKE_WINDOW),
        network,
        secs(api.window),
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(internal)?;
    let same = counts.recent > 0
        || start_queue::woken(&mut tx, key.compute_id)
            .await
            .map_err(internal)?;
    if same {
        // The same started wake, asked again through another copy or after the router's hold: a start answers it
        // with no row and no record. A refusal is not that wake: it takes guard 2's counters and its own failed
        // record below, as every other refused call does.
        savepoint(&mut tx, "SAVEPOINT wake_repeat").await?;
        match start_in(&mut tx, key, AskedStart::Wake, outside, &api.admission).await {
            Ok(asked) => {
                tx.commit().await.map_err(internal)?;
                wake_displaced(&api.store, key, asked).await;
                return Ok(started(asked));
            }
            Err(AskError::Full(full)) => return Ok(Answer::Full(full)),
            Err(AskError::Refused(_) | AskError::Quota(_)) => {
                savepoint(&mut tx, "ROLLBACK TO SAVEPOINT wake_repeat").await?;
            }
            Err(AskError::NotFound) => return Err(not_found()),
            Err(AskError::Store(e)) => return Err(internal(e)),
            Err(AskError::NotRunning) => return Err(stopped()),
        }
    }
    if counts.all >= WAKES_PER_COMPUTE || counts.source >= WAKES_PER_SOURCE {
        tx.commit().await.map_err(internal)?;
        return Ok(if counts.all >= WAKES_PER_COMPUTE {
            Answer::Limited
        } else {
            Answer::SourceLimited
        });
    }
    let id = key.compute_id.to_string();
    let details = [
        ("actor", "router"),
        ("reason", "WakeOnConnect"),
        ("router_id", request.router_id.as_str()),
        ("name", request.name.as_str()),
    ];
    let record = |outcome| {
        let mut record = AuditRecord::new(Uuid::now_v7(), RecordTable::Workspace, ACTION, outcome);
        record.client_ip = Some(source);
        record.object = Some(audit::Object {
            kind: "compute",
            id: Some(&id),
            name: Some(name),
        });
        record.compute_id = Some(&id);
        record.details = &details;
        record
    };
    savepoint(&mut tx, "SAVEPOINT wake_start").await?;
    let mut made = None;
    let answer = match start_in(&mut tx, key, AskedStart::Wake, outside, &api.admission).await {
        Ok(asked) => {
            made = Some(asked);
            audit::write_record(&mut tx, &record(Outcome::Allowed))
                .await
                .map_err(internal)?;
            started(asked)
        }
        Err(AskError::Refused(refusal)) => {
            // The gate's refusal still counts as a wake: undo the start's writes only.
            savepoint(&mut tx, "ROLLBACK TO SAVEPOINT wake_start").await?;
            audit::write_record(
                &mut tx,
                &record(Outcome::Failed {
                    reason_class: refusal.error_class(),
                }),
            )
            .await
            .map_err(internal)?;
            Answer::Refused(refusal)
        }
        Err(AskError::Quota(over)) => {
            savepoint(&mut tx, "ROLLBACK TO SAVEPOINT wake_start").await?;
            audit::write_record(
                &mut tx,
                &record(Outcome::Failed {
                    reason_class: KRISHIV_COMPUTE_QUOTA_EXCEEDED,
                }),
            )
            .await
            .map_err(internal)?;
            Answer::Quota(over)
        }
        // Nothing is committed: not a wake guard 2 counts, and no record either (`Audit` has the request's).
        Err(AskError::Full(full)) => return Ok(Answer::Full(full)),
        Err(AskError::NotFound) => return Err(not_found()),
        Err(AskError::Store(e)) => return Err(internal(e)),
        Err(AskError::NotRunning) => return Err(stopped()),
    };
    // Either way the call counts a wake; only a made start is the same wake for the window.
    sqlx::query!(
        "INSERT INTO compute_wakes (org_id, workspace_id, id, compute_id, source_addr, started) \
         VALUES ($1, $2, $3, $4, $5::text::inet, $6)",
        key.org_id,
        key.workspace_id,
        Uuid::now_v7(),
        key.compute_id,
        addr,
        matches!(answer, Answer::Starting { .. }),
    )
    .execute(&mut *tx)
    .await
    .map_err(internal)?;
    tx.commit().await.map_err(internal)?;
    if let Some(asked) = made {
        wake_displaced(&api.store, key, asked).await;
    }
    Ok(answer)
}

/// The answer of a start just asked: a stopped compute's waits in the queue of starts first.
const fn started(asked: Asked) -> Answer {
    Answer::Starting {
        queued: matches!(asked, Asked::Queued { .. }),
    }
}

async fn savepoint(tx: &mut TenantTx, statement: &'static str) -> Result<(), HttpError> {
    sqlx::query(statement)
        .execute(&mut **tx)
        .await
        .map(drop)
        .map_err(internal)
}

/// The wakes' housekeeping: removes `compute_wakes` rows past [`COMPUTE_WAKE_WINDOW`], one workspace a step,
/// so the client addresses of a compute woken once and never again go within the hour.
#[derive(Debug, Clone, Copy, Default)]
pub struct WakeHousekeeping;

/// The wakes' work, registered by every process that runs the housekeeping loop.
#[must_use]
pub fn wakes_work() -> Vec<Arc<dyn Work>> {
    vec![Arc::new(WakeHousekeeping)]
}

impl WakeHousekeeping {
    async fn step(tx: &mut CrossOrgTx, now: Timestamp) -> Result<Step, StoreError> {
        let window = SignedDuration::try_from(COMPUTE_WAKE_WINDOW)
            .map_err(|e| StoreError::Refused(format!("compute_wakes: window: {e}")))?;
        let before = now
            .checked_sub(window)
            .map_err(|e| StoreError::Refused(format!("compute_wakes: {now} - window: {e}")))?;
        sqlx::query!(
            "SELECT set_config('krishiv.org_id', '', true) AS org, set_config('krishiv.workspace_id', '', true) AS ws"
        )
        .fetch_one(&mut **tx)
        .await?;
        let Some(holder) = sqlx::query!(
            "SELECT org_id, workspace_id FROM compute_wakes \
             WHERE at <= to_timestamp($1::bigint / 1000000.0) LIMIT 1",
            before.as_microsecond(),
        )
        .fetch_optional(&mut **tx)
        .await?
        else {
            return Ok(Step::Done);
        };
        sqlx::query!(
            "SELECT set_config('krishiv.org_id', $1, true) AS org, set_config('krishiv.workspace_id', $2, true) AS ws",
            holder.org_id.to_string(),
            holder.workspace_id.to_string(),
        )
        .fetch_one(&mut **tx)
        .await?;
        let removed = sqlx::query!(
            "DELETE FROM compute_wakes WHERE (org_id, workspace_id, id) IN ( \
                 SELECT org_id, workspace_id, id FROM compute_wakes \
                 WHERE org_id = $1 AND workspace_id = $2 AND at <= to_timestamp($3::bigint / 1000000.0) LIMIT $4)",
            holder.org_id,
            holder.workspace_id,
            before.as_microsecond(),
            HOUSEKEEPING_BATCH,
        )
        .execute(&mut **tx)
        .await?
        .rows_affected();
        Ok(if removed > 0 { Step::More } else { Step::Done })
    }
}

impl Work for WakeHousekeeping {
    fn name(&self) -> &'static str {
        "computes.wakes"
    }

    fn period(&self) -> SignedDuration {
        HOUSEKEEPING_PERIOD
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(Self::step(tx, now))
    }
}

/// Whether `name` (a DNS name, as the client sent it) names the compute whose label is `compute_label` under
/// `parent_label`: its first label is the compute's (Spark Connect), the compute's with [`FLIGHT_SQL_SUFFIX`]
/// (Flight SQL) or the compute's with [`STATEMENTS_SUFFIX`] (the statement API), and its second is `parent_label` (`<compute>.<workspace>.<region>.<domain>`; the
/// organization's host label in the cloud, `<compute>.<organization>.<cell domain>`). Labels compare without
/// case; a trailing dot is allowed; an empty label never matches. The rest is the router's to match: it found
/// the compute by it.
#[must_use]
pub fn name_names(name: &str, compute_label: &str, parent_label: &str) -> bool {
    if compute_label.is_empty() || parent_label.is_empty() {
        return false;
    }
    let name = name.strip_suffix('.').unwrap_or(name);
    let mut labels = name.split('.');
    let (Some(first), Some(second), Some(_)) = (labels.next(), labels.next(), labels.next()) else {
        return false;
    };
    let with = |wanted: &str| {
        first
            .len()
            .checked_sub(wanted.len())
            .and_then(|at| first.split_at_checked(at))
            .is_some_and(|(label, suffix)| {
                label.eq_ignore_ascii_case(compute_label) && suffix.eq_ignore_ascii_case(wanted)
            })
    };
    let compute = first.eq_ignore_ascii_case(compute_label)
        || with(FLIGHT_SQL_SUFFIX)
        || with(STATEMENTS_SUFFIX);
    compute && second.eq_ignore_ascii_case(parent_label)
}

#[cfg(test)]
mod tests {
    use super::{HttpError, StoreError, WAKE, internal, name_names, stopped};
    use krishiv_platform_api::Listener;
    use krishiv_platform_api::internal::Object;
    use krishiv_platform_types::ErrorCode;

    const C: &str = "abcdefghijklmnopqrstuvwxyz";
    const W: &str = "234567abcdefghijklmnopqrst";

    #[test]
    fn names_the_compute_over_either_protocol() {
        assert!(name_names(&format!("{C}.{W}.eu-1.example.com"), C, W));
        assert!(name_names(&format!("{C}-f.{W}.eu-1.example.com"), C, W));
        assert!(name_names(
            &format!(
                "{}.{}.eu-1.example.com.",
                C.to_uppercase(),
                W.to_uppercase()
            ),
            C,
            W
        ));
        assert!(name_names(&format!("{C}-F.{W}.eu-1.example.com"), C, W));
        assert!(name_names(&format!("{C}-http.{W}.eu-1.example.com"), C, W));
        assert!(name_names(&format!("{C}-HTTP.{W}.eu-1.example.com."), C, W));
    }

    #[test]
    fn refuses_another_compute_workspace_or_shape() {
        let other = "zzzzzzzzzzzzzzzzzzzzzzzzzz";
        assert!(!name_names(&format!("{other}.{W}.eu-1.example.com"), C, W));
        assert!(!name_names(&format!("{C}.{other}.eu-1.example.com"), C, W));
        assert!(!name_names(&format!("{C}-g.{W}.eu-1.example.com"), C, W));
        assert!(!name_names(&format!("{C}-f-f.{W}.eu-1.example.com"), C, W));
        assert!(!name_names(
            &format!("{C}-http-http.{W}.eu-1.example.com"),
            C,
            W
        ));
        assert!(!name_names(
            &format!("{C}-f-http.{W}.eu-1.example.com"),
            C,
            W
        ));
        assert!(!name_names(
            &format!("{C}-http-f.{W}.eu-1.example.com"),
            C,
            W
        ));
        assert!(!name_names(&format!("{C}-htt.{W}.eu-1.example.com"), C, W));
        assert!(!name_names(&format!("{C}.{W}"), C, W));
        assert!(!name_names(&format!("x{C}.{W}.eu-1"), C, W));
        assert!(!name_names("", C, W));
        assert!(!name_names("-f.w.r", "", "w"));
        assert!(!name_names(&format!("{C}..eu-1"), C, ""));
        assert!(!name_names(&format!("{W}.{C}.eu-1.example.com"), C, W));
    }

    #[test]
    fn the_cloud_form_names_the_organizations_host_label() {
        let org = "acme";
        assert!(name_names(&format!("{C}.{org}.c1.krishiv.cloud"), C, org));
        assert!(name_names(&format!("{C}-f.ACME.c1.krishiv.cloud."), C, org));
        // Under a host label, the workspace's label in its place is another name.
        assert!(!name_names(&format!("{C}.{W}.c1.krishiv.cloud"), C, org));
    }

    #[test]
    fn the_entry_admits_the_router_on_the_program_listener() {
        assert_eq!(WAKE.listener, Listener::ProgramInternal);
        assert!(matches!(WAKE.object, Some(Object::CheckedByHandler(_))));
        assert_eq!(WAKE.callers.len(), 1);
    }

    #[test]
    fn a_failed_wake_says_what_to_do_and_keeps_its_cause() {
        for HttpError(error) in [
            stopped(),
            internal(StoreError::Database(sqlx::Error::RowNotFound)),
        ] {
            assert_eq!(error.code(), ErrorCode::Internal);
            assert_eq!(
                error.message(),
                "This did not finish. Try again. If it keeps happening, send the support id to your admin."
            );
            assert!(error.cause().is_some());
        }
    }
}
