// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The workspace's health (OP-1 piece 4): `GET /api/v1/w/{ws}/health`, for every member. One page that says
//! whether the workspace is healthy, and what to look at first.
//!
//! **Parts:** this crate is layer 2 and cannot read the modules' tables, so each module that has something to say
//! implements [`HealthPart`] and `platformd` hands the parts to [`Health::part`], as for Home. The handler runs every
//! part in one read transaction of the workspace, each in a savepoint of its own, and rolls it back: no write.
//!
//! - **A part that cannot be read says `unavailable`, never zero.** A database error answers the part `unavailable`
//!   with the reason `error`; the others are still answered. When the workspace's transaction cannot even be opened,
//!   every part is `unavailable`, and so is the page.
//! - **Each statement has 500 ms** ([`PART_STATEMENT_TIMEOUT`]), set as the transaction's `statement_timeout`, so a
//!   slow read is stopped in the database too. Its part is then `unavailable` with the reason `timeout`.
//! - The page's state is the worst of its parts', where `unavailable` does not count; when every part is
//!   `unavailable` (or there is none), the page is `unavailable`.
//! - Parts hold numbers, fixed words and error classes: no names and no text. **The answer is the same for every
//!   member**, so [`Health`] keeps it for [`CACHE_FOR`] for each workspace, and reads each workspace's once at a
//!   time (the callers that arrive meanwhile take its answer).
//!
//! The parts on main: `computes` (the compute manager's) and `queries` (records', over `records::figures`). Alerts,
//! jobs, pipelines and cost add theirs with their modules.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::future::Future;
use std::hash::Hash;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::Extension;
use axum::extract::Path;
use jiff::Timestamp;
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::{ApiError, ErrorCode, PlatformId, WorkspaceId};
use serde::{Serialize, Serializer};
use tokio::sync::OnceCell;
use uuid::Uuid;

use crate::caller::Caller;
use crate::extract::ApiJson;
use crate::openapi::{Answer, Doc, schema};
use crate::respond::HttpError;
use crate::route::{Audit, Credential, Method, RouteEntry};
use crate::router::{ApiRouter, MountError};

/// Each statement of a part has this long (the transaction's `statement_timeout`).
pub const PART_STATEMENT_TIMEOUT: &str = "500ms";

/// How long [`Health`] keeps a workspace's answer.
pub const CACHE_FOR: Duration = Duration::from_secs(10);

/// `GET /api/v1/w/{ws}/health`.
pub static GET_HEALTH: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/health",
    Credential::Needs {
        verb: "use",
        resource_kind: "workspace",
    },
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "get_workspace_health",
    summary: "Whether the workspace is healthy, part by part: computes, queries. A part that cannot be read is \
              `unavailable`, never zero.",
    request: None,
    answers: &[Answer::json(
        200,
        "The workspace's health; the same for every member, at most 10 seconds old.",
        schema::<HealthBody>,
    )],
});

/// The health resource's entries, which every public table includes.
#[must_use]
pub fn health_entries() -> Vec<&'static RouteEntry> {
    vec![&GET_HEALTH]
}

/// A part's or the page's state, from the best to the worst; `unavailable` is not on that scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum HealthState {
    /// Nothing to look at.
    Ok,
    /// Something to look at.
    Attention,
    /// Something does not work.
    Failing,
    /// It could not be read.
    Unavailable,
}

/// Why a part is in its state (a closed list; adding one is an API change).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PartReason {
    /// A statement ran past [`PART_STATEMENT_TIMEOUT`].
    Timeout,
    /// The database refused.
    Error,
    /// Failed or cancelled queries that ended more than 5 minutes ago have no diagnosis yet (count `undiagnosed`).
    DiagnosisBehind,
    /// Queries failed for a cause that is not their own (count `not_own`).
    Failures,
    /// A compute failed.
    ComputeFailed,
    /// System health, `database`: no connection of the app pool came within the part's time.
    PoolFull,
    /// System health, `database`: `SELECT 1` took 200 ms or more.
    Slow,
    /// System health, `database`: the schema is older than this binary's release.
    MigrationsBehind,
    /// System health, `database`: the schema no longer serves this binary's release.
    BinaryTooOld,
    /// System health: the setting the part reads is unset.
    NotConfigured,
    /// System health, `storage`: the storage root cannot be written.
    NotWritable,
    /// System health, `storage`: the storage root is not a folder (or is a symbolic link).
    NotAFolder,
    /// System health, `storage`: the storage root is another folder than the one `platformd` started with.
    Replaced,
    /// System health, `storage`: the disk or the quota holding the storage root is full.
    Full,
    /// System health, `signing_key`: no install authority is held yet.
    NotInstalled,
    /// System health, `signing_key`: the issuing certificates end soon and were not renewed.
    RenewalDue,
    /// System health, `signing_key`: the issuing certificates have ended.
    Expired,
    /// System health, `collector`: this process runs no collector.
    NotRunning,
    /// System health, `disk`: less free space than the attention limits.
    Low,
    /// System health, `disk`: less free space than the failing limits.
    VeryLow,
    /// System health, `backup`: two scheduled backups were missed since the newest good one.
    Overdue,
    /// System health, `backup`: the install authority has changed since the backup kit was made.
    KitOutdated,
}

/// An error class and how many failed queries had it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct FailureCount {
    /// The engine's error class.
    pub error_class: String,
    /// How many failed queries in the window had it.
    pub count: i64,
}

/// One part of the page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct PartReport {
    /// The part's name (`computes`, `queries`).
    pub part: String,
    /// Its state.
    pub state: HealthState,
    /// Why, when it is not `ok`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<PartReason>,
    /// The window its counts cover (ISO 8601, `PT24H`); absent for a count of now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    /// What to do about it, when it is not `ok` (system health only): a setting, a command or a log word to look
    /// for, never a value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
    /// Its counts, by name; absent when it is `unavailable`.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub counts: BTreeMap<String, i64>,
    /// The 95th percentile of the queue wait in the window, in milliseconds (`queries`); absent without a query.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue_wait_p95_ms: Option<i64>,
    /// The most frequent error classes of the window's failed queries, the most frequent first (`queries`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub top_failures: Vec<FailureCount>,
}

impl PartReport {
    /// A part in `state` with nothing else yet.
    #[must_use]
    pub fn new(part: &str, state: HealthState) -> Self {
        Self {
            part: part.to_owned(),
            state,
            reason: None,
            fix: None,
            window: None,
            counts: BTreeMap::new(),
            queue_wait_p95_ms: None,
            top_failures: Vec::new(),
        }
    }

    /// The part `unavailable` for `reason`.
    #[must_use]
    pub fn unavailable(part: &str, reason: PartReason) -> Self {
        let mut report = Self::new(part, HealthState::Unavailable);
        report.reason = Some(reason);
        report
    }
}

/// The answer of `GET /api/v1/w/{ws}/health`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct HealthBody {
    /// The worst of the parts' states, where `unavailable` does not count; `unavailable` when every part is.
    pub state: HealthState,
    /// When the parts were read (RFC 3339).
    #[serde(serialize_with = "rfc3339")]
    #[schema(value_type = String, format = DateTime)]
    pub checked_at: Timestamp,
    /// The parts, in the order `platformd` registers them.
    pub parts: Vec<PartReport>,
}

pub(crate) fn rfc3339<S: Serializer>(at: &Timestamp, s: S) -> Result<S::Ok, S::Error> {
    s.collect_str(at)
}

/// The page's state: the worst part's, where `unavailable` does not count; `unavailable` when no part counts.
#[must_use]
pub fn page_state(parts: &[PartReport]) -> HealthState {
    parts
        .iter()
        .map(|p| p.state)
        .filter(|s| *s != HealthState::Unavailable)
        .max()
        .unwrap_or(HealthState::Unavailable)
}

/// The future a [`HealthPart`] answers with.
pub type PartFuture<'a> = Pin<Box<dyn Future<Output = Result<PartReport, StoreError>> + Send + 'a>>;

/// A module's part of the health page: it reads its own tables in the workspace transaction and answers its report.
pub trait HealthPart: Send + Sync + 'static {
    /// The part's name (`computes`), also when it cannot be read.
    fn name(&self) -> &'static str;

    /// Reads the part in the workspace transaction `tx` of `org_id` (the workspace is the transaction's setting).
    ///
    /// # Errors
    /// A database refusal or a statement past its time; the part is then `unavailable`.
    fn read<'a>(&'a self, tx: &'a mut TenantTx, org_id: Uuid) -> PartFuture<'a>;
}

impl fmt::Debug for dyn HealthPart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Whether the database stopped the statement (`query_canceled`: the `statement_timeout`).
fn timed_out(error: &StoreError) -> bool {
    match error {
        StoreError::Database(sqlx::Error::Database(d)) => d.code().as_deref() == Some("57014"),
        _ => false,
    }
}

/// A read kept by its key: one read at a time for each key, its answer kept for `keep_for`.
type Cell<V> = Arc<OnceCell<(Instant, V)>>;

/// **Single flight with a cache.** For each key one read runs at a time: a caller that arrives while it runs waits
/// for it and takes its answer (when the caller running it goes away, a waiter runs it). The answer is then kept for
/// `keep_for`; zero keeps none past the callers already waiting.
#[derive(Debug)]
pub(crate) struct Flights<K, V> {
    keep_for: Duration,
    cells: Mutex<HashMap<K, Cell<V>>>,
}

impl<K: Eq + Hash + Clone, V: Clone> Flights<K, V> {
    pub(crate) fn new(keep_for: Duration) -> Self {
        Self {
            keep_for,
            cells: Mutex::new(HashMap::new()),
        }
    }

    /// The kept answer of `key` while it is fresh, the running read's once it ends, else `read`'s.
    pub(crate) async fn get<F, Fut>(&self, key: K, read: F) -> V
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = V>,
    {
        let cell = self.cell(key);
        let (_, value) = cell
            .get_or_init(|| async { (Instant::now(), read().await) })
            .await;
        value.clone()
    }

    /// The key's cell: an ended read past its time goes; a running one stays, so the callers still to come join it.
    fn cell(&self, key: K) -> Cell<V> {
        let mut cells = self.cells.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        let keep_for = self.keep_for;
        cells.retain(|_, cell| {
            cell.get()
                .is_none_or(|(at, _)| now.duration_since(*at) < keep_for)
        });
        Arc::clone(cells.entry(key).or_default())
    }
}

impl<K: Eq + Hash + Clone, V: Clone + Send + Sync + 'static> Flights<K, V> {
    /// As [`Flights::get`], but the read runs in a task of its own: **a caller that goes away does not stop it**,
    /// so the callers after it join that read instead of starting another. `None` only when the read panicked.
    pub(crate) async fn get_detached<F, Fut>(&self, key: K, read: F) -> Option<V>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = V> + Send + 'static,
    {
        let cell = self.cell(key);
        if let Some((_, value)) = cell.get() {
            return Some(value.clone());
        }
        // Every caller's task waits on the same cell; the first runs `read` to its end whatever its caller does,
        // and the others' reads run only if that one panicked.
        tokio::spawn(async move {
            let (_, value) = cell
                .get_or_init(|| async { (Instant::now(), read().await) })
                .await;
            value.clone()
        })
        .await
        .ok()
    }
}

/// The health resource: the store, the modules' parts and the answers kept for [`CACHE_FOR`].
#[derive(Debug, Clone)]
pub struct Health {
    store: Store,
    parts: Vec<Arc<dyn HealthPart>>,
    kept: Arc<Flights<(Uuid, Uuid), HealthBody>>,
}

impl Health {
    /// Over `store`, with no part (the page is then `unavailable`), keeping answers for [`CACHE_FOR`].
    #[must_use]
    pub fn new(store: Store) -> Self {
        Self {
            store,
            parts: Vec::new(),
            kept: Arc::new(Flights::new(CACHE_FOR)),
        }
    }

    /// Adds a module's part; parts run and are answered in the order they are added.
    #[must_use]
    pub fn part(mut self, part: Arc<dyn HealthPart>) -> Self {
        self.parts.push(part);
        self
    }

    /// Keeps each answer for `keep_for` instead of [`CACHE_FOR`] (zero keeps none; for tests).
    #[must_use]
    pub fn keep_for(mut self, keep_for: Duration) -> Self {
        self.kept = Arc::new(Flights::new(keep_for));
        self
    }

    /// The health of the workspace `ws` of `org_id`: the kept answer while it is fresh, else read again; one read
    /// at a time for each workspace, which the callers that arrive while it runs wait for.
    pub async fn read(&self, org_id: Uuid, ws: WorkspaceId) -> HealthBody {
        self.kept
            .get((org_id, ws.as_uuid()), || self.read_parts(org_id, ws))
            .await
    }

    async fn read_parts(&self, org_id: Uuid, ws: WorkspaceId) -> HealthBody {
        let checked_at = Timestamp::now();
        let parts = match self.store.workspace(org_id, ws.as_uuid()).await {
            Ok(mut tx) => {
                let parts = self.parts_in(&mut tx, org_id).await;
                // A read transaction: its end changes nothing, and an error here changes no part's answer.
                let _ = tx.rollback().await;
                parts
            }
            Err(_) => self
                .parts
                .iter()
                .map(|p| PartReport::unavailable(p.name(), PartReason::Error))
                .collect(),
        };
        HealthBody {
            state: page_state(&parts),
            checked_at,
            parts,
        }
    }

    async fn parts_in(&self, tx: &mut TenantTx, org_id: Uuid) -> Vec<PartReport> {
        let mut reports = Vec::with_capacity(self.parts.len());
        let set = sqlx::query("SELECT set_config('statement_timeout', $1, true)")
            .bind(PART_STATEMENT_TIMEOUT)
            .execute(&mut **tx)
            .await;
        // Without its time limit no part is read: a slow read would hold the page.
        let mut usable = set.is_ok();
        for part in &self.parts {
            if !usable {
                reports.push(PartReport::unavailable(part.name(), PartReason::Error));
                continue;
            }
            if sqlx::query("SAVEPOINT health_part")
                .execute(&mut **tx)
                .await
                .is_err()
            {
                usable = false;
                reports.push(PartReport::unavailable(part.name(), PartReason::Error));
                continue;
            }
            match part.read(tx, org_id).await {
                Ok(mut report) => {
                    report.part = part.name().to_owned();
                    usable = sqlx::query("RELEASE SAVEPOINT health_part")
                        .execute(&mut **tx)
                        .await
                        .is_ok();
                    reports.push(report);
                }
                Err(error) => {
                    let reason = if timed_out(&error) {
                        PartReason::Timeout
                    } else {
                        PartReason::Error
                    };
                    // After a refusal the transaction takes statements again only past the savepoint's rollback.
                    usable = sqlx::query("ROLLBACK TO SAVEPOINT health_part")
                        .execute(&mut **tx)
                        .await
                        .is_ok();
                    reports.push(PartReport::unavailable(part.name(), reason));
                }
            }
        }
        reports
    }
}

fn workspace_of(text: &str) -> Result<WorkspaceId, ApiError> {
    text.parse::<WorkspaceId>()
        .map_err(|_| ApiError::not_found().with_cause(crate::not_a_workspace_id(text)))
}

pub(crate) fn signed_in(caller: Option<Extension<Caller>>) -> Result<Caller, ApiError> {
    caller
        .map(|Extension(c)| c)
        .ok_or_else(|| ApiError::new(ErrorCode::Unauthenticated, "Sign in to continue."))
}

/// Mounts [`GET_HEALTH`] on `router`, answered from `health`. The router needs the access check
/// ([`ApiRouter::access`]).
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`]; [`MountError::NoAccessCheck`] without the access check.
pub fn mount_health<S>(router: ApiRouter<S>, health: &Health) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let health = health.clone();
    router.mount(
        &GET_HEALTH,
        move |caller: Option<Extension<Caller>>, Path(ws): Path<String>| async move {
            let caller = signed_in(caller).map_err(HttpError)?;
            let ws = workspace_of(&ws).map_err(HttpError)?;
            Ok::<_, HttpError>(ApiJson(health.read(caller.org_id, ws).await))
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(state: HealthState) -> PartReport {
        PartReport::new("p", state)
    }

    #[test]
    fn the_page_is_its_worst_counted_part() {
        assert_eq!(page_state(&[]), HealthState::Unavailable);
        assert_eq!(
            page_state(&[part(HealthState::Unavailable)]),
            HealthState::Unavailable
        );
        assert_eq!(
            page_state(&[part(HealthState::Ok), part(HealthState::Unavailable)]),
            HealthState::Ok
        );
        assert_eq!(
            page_state(&[
                part(HealthState::Attention),
                part(HealthState::Ok),
                part(HealthState::Unavailable)
            ]),
            HealthState::Attention
        );
        assert_eq!(
            page_state(&[part(HealthState::Attention), part(HealthState::Failing)]),
            HealthState::Failing
        );
    }

    #[test]
    fn an_unavailable_part_answers_no_counts() -> Result<(), serde_json::Error> {
        let v = serde_json::to_value(PartReport::unavailable("jobs", PartReason::Timeout))?;
        assert_eq!(
            v,
            serde_json::json!({"part": "jobs", "state": "unavailable", "reason": "timeout"})
        );
        Ok(())
    }

    #[test]
    fn a_body_answers_rfc3339() -> Result<(), serde_json::Error> {
        let body = HealthBody {
            state: HealthState::Ok,
            checked_at: Timestamp::UNIX_EPOCH,
            parts: vec![],
        };
        let v = serde_json::to_value(body)?;
        assert_eq!(v["checked_at"], "1970-01-01T00:00:00Z");
        assert_eq!(v["state"], "ok");
        Ok(())
    }

    #[tokio::test]
    async fn one_read_at_a_time_for_a_key_and_its_waiters_take_its_answer() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let flights = Arc::new(Flights::<u8, usize>::new(Duration::ZERO));
        let reads = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(tokio::sync::Notify::new());
        let call = |flights: Arc<Flights<u8, usize>>| {
            let reads = Arc::clone(&reads);
            let gate = Arc::clone(&gate);
            tokio::spawn(async move {
                flights
                    .get(1, || async move {
                        gate.notified().await;
                        reads.fetch_add(1, Ordering::SeqCst) + 1
                    })
                    .await
            })
        };
        let first = call(Arc::clone(&flights));
        let second = call(Arc::clone(&flights));
        tokio::task::yield_now().await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        gate.notify_one();
        assert_eq!(first.await.ok(), Some(1));
        assert_eq!(second.await.ok(), Some(1));
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        // Nothing kept with zero: the next caller reads again.
        assert_eq!(flights.get(1, || async { 7 }).await, 7);
    }

    #[tokio::test]
    async fn a_kept_answer_is_given_until_it_is_old() {
        let flights = Flights::<u8, u8>::new(Duration::from_secs(60));
        assert_eq!(flights.get(1, || async { 1 }).await, 1);
        assert_eq!(flights.get(1, || async { 2 }).await, 1);
        assert_eq!(flights.get(2, || async { 3 }).await, 3);
    }

    #[test]
    fn a_bad_workspace_is_not_found() {
        let e = workspace_of("op_00000000000000000000000000").err();
        assert_eq!(e.map(|e| e.code()), Some(ErrorCode::NotFound));
    }
}
