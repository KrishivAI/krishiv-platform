// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Records ingest, served: [`IngestService`] takes a batch from either path and hands it to
//! [`crate::write::ingest`]:
//!
//! - **The route.** [`mount_ingest`] answers [`INGEST`] on the compute-internal listener. The caller check in
//!   front of it admits only a `collector` token; the member is the token's holder, looked up in
//!   `compute_members` under the token's workspace (a member that is not there is `404`, hidden means absent),
//!   never a field of the body.
//! - **In process.** On `local` and `docker` the collector is a task of `platformd` ([`crate::collect`]) and holds
//!   no token: [`InProcess`] is its [`Post`], calling the same service with the member `platformd` started.
//!
//! **The window**: today by `platformd`'s clock, and the oldest kept day, read as the oldest day partition of
//! `query_history` and cached for a minute (the "partition cache's minute"). A day older than that partition
//! has no partition to take its end, so its records are counted as too old rather than failing the batch for
//! good.
//!
//! **Answers.** `200` with the batch's counts (a replayed batch too: its records are counted as duplicates);
//! `403 permission_denied` when a record names another compute; `400 invalid_request` when the records are out
//! of order; the store's refusal otherwise (`503` while the database is away, so the collector retries).
//!
//! **Counts.** Every accepted batch adds to [`IngestCounters`]; the process reads [`IngestCounters::snapshot`]
//! into its metrics (the names are on [`IngestTotals`]).

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::Extension;
use axum::response::{IntoResponse, Response};
use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use krishiv_platform_api::internal::{InternalCaller, TokenCaller, TokenKind};
use krishiv_platform_api::{ApiJson, ApiRouter, HttpError, MountError, store_error};
use krishiv_platform_collector::run::{IngestBatch, Post, PostError};
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ComputeId, ErrorCode, WorkspaceId};
use serde_json::{Value, json};
use tokio::runtime::Handle;
use uuid::Uuid;

use crate::ingest::{INGEST, Refusal, Window};
use crate::write::{IngestError, Member, Written, ingest};

/// How long the oldest kept day is cached.
pub const WINDOW_CACHE: Duration = Duration::from_secs(60);

/// What ingest has counted since the process started, each field one metric.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IngestTotals {
    /// Batches accepted (`krishiv_ingest_batches_total`).
    pub batches: u64,
    /// Batches refused whole (`krishiv_ingest_refused_batches_total`).
    pub refused: u64,
    /// Reports whose token was not taken (`krishiv_report_refused_tokens_total`).
    pub refused_tokens: u64,
    /// Records that changed a live or history row (`krishiv_ingest_applied_records_total`).
    pub applied: u64,
    /// Records at or below the stored position (`krishiv_ingest_duplicate_records_total`).
    pub duplicates: u64,
    /// Records the seq or ended rule refused (`krishiv_ingest_stale_records_total`).
    pub stale: u64,
    /// A fill or a replace that found no history row, or a record for a deleted live row (`records_late_total`).
    pub late: u64,
    /// Of `late`, the ends for a deleted live row (`records_late_total{kind="query_end"}`).
    pub late_ends: u64,
    /// Records whose values the database refused, rolled back alone (`krishiv_ingest_rejected_records_total`).
    pub rejected: u64,
    /// Engine events of a major ingest does not know (`krishiv_ingest_partial_records_total`).
    pub partial: u64,
    /// Lines that are not engine events (`krishiv_ingest_invalid_records_total`).
    pub invalid: u64,
    /// Records of a dropped day (`krishiv_platform_records_out_of_window_total{reason="records_too_old"}`).
    pub too_old: u64,
    /// Records past the window (`krishiv_platform_records_out_of_window_total{reason="records_clock_ahead"}`).
    pub clock_ahead: u64,
    /// End records whose state `query_history` does not hold (`krishiv_ingest_unknown_state_records_total`).
    pub unknown_state: u64,
}

impl IngestTotals {
    pub(crate) fn add(&mut self, w: &Written) {
        self.batches += 1;
        self.applied += w.applied;
        self.duplicates += w.counts.duplicates;
        self.stale += w.stale;
        self.late += w.late;
        self.late_ends += w.late_ends;
        self.rejected += w.rejected;
        self.partial += w.counts.partial;
        self.invalid += w.counts.invalid;
        self.too_old += w.counts.too_old;
        self.clock_ahead += w.counts.clock_ahead;
        self.unknown_state += w.unknown_state;
    }
}

/// The totals, shared by the service's clones and the process's metrics.
#[derive(Debug, Default)]
pub struct IngestCounters(Mutex<IngestTotals>);

impl IngestCounters {
    /// The totals now.
    #[must_use]
    pub fn snapshot(&self) -> IngestTotals {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn update(&self, f: impl FnOnce(&mut IngestTotals)) {
        f(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner));
    }
}

/// When the oldest kept day was read, and the day (`None` while `query_history` has no partition).
type OldestRead = (Instant, Option<Date>);

/// Records ingest over one store; clones share the window cache and the counters.
#[derive(Debug, Clone)]
pub struct IngestService {
    store: Store,
    /// When the oldest kept day was read, and what it was.
    oldest: Arc<Mutex<Option<OldestRead>>>,
    counters: Arc<IngestCounters>,
}

impl IngestService {
    /// A service writing to `store`, counting into `counters`.
    #[must_use]
    pub fn new(store: Store, counters: Arc<IngestCounters>) -> Self {
        Self {
            store,
            oldest: Arc::new(Mutex::new(None)),
            counters,
        }
    }

    /// The store it writes to.
    pub(crate) fn store(&self) -> &Store {
        &self.store
    }

    /// The counters.
    #[must_use]
    pub fn counters(&self) -> &Arc<IngestCounters> {
        &self.counters
    }

    /// The member a collector token holds: its `compute_members` row under the token's workspace.
    ///
    /// # Errors
    /// `403` for a token that is not a collector's, `404` when the member is not there, the store's refusal.
    pub async fn member_of(&self, caller: &TokenCaller) -> Result<Member, ApiError> {
        if caller.kind != TokenKind::Collector {
            return Err(ApiError::new(
                ErrorCode::PermissionDenied,
                "Only a collector posts records.",
            ));
        }
        let mut tx = self
            .store
            .workspace(caller.org_id, caller.workspace_id)
            .await
            .map_err(store_error)?;
        let compute: Option<Uuid> =
            sqlx::query_scalar("SELECT compute_id FROM compute_members WHERE id = $1")
                .bind(caller.holder_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(|e| store_error(StoreError::from(e)))?;
        tx.rollback().await.map_err(store_error)?;
        let compute = compute.ok_or_else(|| {
            ApiError::new(ErrorCode::NotFound, "The member does not exist.")
                .with_cause(Cause::new("no compute member ").plain(&caller.holder_id.to_string()))
        })?;
        Ok(Member {
            org_id: caller.org_id,
            workspace_id: caller.workspace_id,
            compute_id: compute.to_string(),
            member_id: caller.holder_id.to_string(),
        })
    }

    /// The days ingest takes records for now.
    ///
    /// # Errors
    /// The store, when the cached day is stale and cannot be read again.
    pub async fn window(&self) -> Result<Window, StoreError> {
        let today = Timestamp::now().to_zoned(TimeZone::UTC).date();
        let cached = *self.oldest.lock().unwrap_or_else(PoisonError::into_inner);
        let oldest_kept = match cached {
            Some((at, day)) if at.elapsed() < WINDOW_CACHE => day,
            _ => {
                let day = self.oldest_partition().await?;
                *self.oldest.lock().unwrap_or_else(PoisonError::into_inner) =
                    Some((Instant::now(), day));
                day
            }
        };
        Ok(Window { today, oldest_kept })
    }

    /// The day of `query_history`'s oldest partition; `None` while it has none.
    async fn oldest_partition(&self) -> Result<Option<Date>, StoreError> {
        let mut tx = self.store.cross_organization().await?;
        let day: Option<String> = sqlx::query_scalar(
            "SELECT min(to_date(substring(c.relname FROM '_p([0-9]{8})$'), 'YYYYMMDD'))::text \
             FROM pg_inherits i JOIN pg_class c ON c.oid = i.inhrelid \
             WHERE i.inhparent = 'public.query_history'::regclass",
        )
        .fetch_one(&mut *tx)
        .await?;
        tx.rollback().await?;
        day.map(|d| {
            d.parse::<Date>()
                .map_err(|e| StoreError::Schema(format!("query_history partition day `{d}`: {e}")))
        })
        .transpose()
    }

    /// Checks and writes `member`'s `batch` in the current window, and counts it.
    ///
    /// # Errors
    /// As [`ingest`]; the window's store refusal as [`IngestError::Store`].
    pub async fn write(&self, member: &Member, batch: IngestBatch) -> Result<Written, IngestError> {
        let window = self.window().await?;
        match ingest(&self.store, member, batch, window).await {
            Ok(written) => {
                self.counters.update(|t| t.add(&written));
                Ok(written)
            }
            Err(e) => {
                if matches!(e, IngestError::Refused(_)) {
                    self.counters.update(|t| t.refused += 1);
                }
                Err(e)
            }
        }
    }
}

/// The API's answer to an ingest refusal.
pub(crate) fn api_error(error: IngestError) -> ApiError {
    match error {
        IngestError::Refused(r @ Refusal::OtherMember { .. }) => ApiError::new(
            ErrorCode::PermissionDenied,
            "A record names another compute.",
        )
        .with_cause(refusal_cause(&r)),
        IngestError::Refused(r @ Refusal::OutOfOrder { .. }) => {
            ApiError::new(ErrorCode::InvalidRequest, "The records are out of order.")
                .with_cause(refusal_cause(&r))
        }
        IngestError::Position(e) => {
            ApiError::new(ErrorCode::Internal, "This did not finish. Try again. If it keeps happening, send the support id to your admin.").with_cause(
                Cause::new("stored ingest position: does not parse at line ")
                    .number(e.line())
                    .words(", column ")
                    .number(e.column()),
            )
        }
        IngestError::Store(e) => store_error(e),
    }
}

/// What a refusal was, without the record's text: the record's position, and the named compute only when it parses
/// as a [`ComputeId`], alone or after its workspace's id (else its length in bytes).
fn refusal_cause(refusal: &Refusal) -> Cause {
    let (Refusal::OtherMember { at, .. } | Refusal::OutOfOrder { at }) = refusal;
    let cause = Cause::new("record generation ")
        .number(usize::try_from(at.generation).unwrap_or(usize::MAX))
        .words(" line ")
        .number(usize::try_from(at.line).unwrap_or(usize::MAX));
    match refusal {
        Refusal::OtherMember { named, .. } => match compute_named(named) {
            // Only a real compute id is written: other text of id form (a name, a short token) is the record's own.
            Some(id) => cause.words(" names compute ").plain(&id.to_string()),
            None => cause
                .words(" names a text that is not a compute id, ")
                .number(named.len())
                .words(" bytes"),
        }
        .words(", not the caller's"),
        Refusal::OutOfOrder { .. } => cause.words(" is out of order in its batch"),
    }
}

/// The compute in `named`: a compute id, or the name a compute has at its engine (`<workspace id>/<compute id>`).
fn compute_named(named: &str) -> Option<ComputeId> {
    let compute = match named.split_once('/') {
        Some((workspace, compute)) => {
            workspace.parse::<WorkspaceId>().ok()?;
            compute
        }
        None => named,
    };
    compute.parse().ok()
}

/// The `200` body: what the batch did.
fn answer(w: &Written) -> Value {
    json!({
        "applied": w.applied,
        "stale": w.stale,
        "late": w.late,
        "late_ends": w.late_ends,
        "rejected": w.rejected,
        "unknown_state": w.unknown_state,
        "duplicates": w.counts.duplicates,
        "partial": w.counts.partial,
        "invalid": w.counts.invalid,
        "too_old": w.counts.too_old,
        "clock_ahead": w.counts.clock_ahead,
    })
}

/// Mounts [`INGEST`] on `router`, answered by `service`. The router must be the compute-internal one
/// ([`ApiRouter::internal`]), whose caller check puts the token's [`InternalCaller`] into the request.
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount_ingest<S>(
    router: ApiRouter<S>,
    service: &IngestService,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let service = service.clone();
    router.mount(
        &INGEST,
        move |caller: Option<Extension<InternalCaller>>, ApiJson(batch): ApiJson<IngestBatch>| async move {
            let caller = match caller {
                Some(Extension(InternalCaller::Token(t))) => t,
                _ => {
                    return Err(HttpError(ApiError::new(
                        ErrorCode::PermissionDenied,
                        "Only a collector posts records.",
                    )));
                }
            };
            let member = service.member_of(&caller).await.map_err(HttpError)?;
            service
                .write(&member, batch)
                .await
                .map(|w| -> Response { ApiJson(answer(&w)).into_response() })
                .map_err(|e| HttpError(api_error(e)))
        },
    )
}

/// The one-machine collector's [`Post`]: the batch goes to the service in process, on `handle`'s runtime. It is
/// called on the blocking pool ([`crate::collect::run`]), never on a runtime thread.
#[derive(Debug, Clone)]
pub struct InProcess {
    service: IngestService,
    member: Member,
    handle: Handle,
}

impl InProcess {
    /// Posts `member`'s batches to `service`, running each write on `handle`.
    #[must_use]
    pub fn new(service: IngestService, member: Member, handle: Handle) -> Self {
        Self {
            service,
            member,
            handle,
        }
    }
}

impl Post for InProcess {
    /// A refusal or an unreadable stored position is for good (a person looks); a store refusal is retried.
    fn post(&mut self, batch: &IngestBatch) -> Result<(), PostError> {
        match self
            .handle
            .block_on(self.service.write(&self.member, batch.clone()))
        {
            Ok(_) => Ok(()),
            Err(e @ (IngestError::Refused(_) | IngestError::Position(_))) => {
                Err(PostError::Refused(e.to_string()))
            }
            Err(e @ IngestError::Store(_)) => Err(PostError::Unavailable(e.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use krishiv_platform_collector::reader::Position;
    use krishiv_platform_types::{ComputeId, PlatformId as _, WorkspaceId};
    use uuid::Uuid;

    use super::refusal_cause;
    use crate::ingest::Refusal;

    fn other_member(named: &str) -> String {
        refusal_cause(&Refusal::OtherMember {
            at: Position {
                generation: 3,
                line: 7,
            },
            named: named.to_owned(),
        })
        .to_string()
    }

    #[test]
    fn the_cause_of_another_member_holds_no_record_text() {
        for named in ["alice.smith", "customer-demo", "tok_9f8e7d"] {
            let cause = other_member(named);
            assert!(!cause.contains(named), "{cause}");
            assert!(cause.contains(&format!("{} bytes", named.len())), "{cause}");
            assert!(cause.contains("generation 3 line 7"), "{cause}");
        }
    }

    #[test]
    fn the_cause_of_another_member_names_a_real_compute_id() {
        let id = ComputeId::from_uuid(Uuid::from_u128(0x0193_0000_0000_7000_8000_0000_0000_0001))
            .to_string();
        let workspace = WorkspaceId::from_uuid(Uuid::from_u128(7));
        for named in [id.clone(), format!("{workspace}/{id}")] {
            let cause = other_member(&named);
            assert!(cause.contains(&format!("names compute {id}")), "{cause}");
        }
        let cause = other_member(&format!("alice.smith/{id}"));
        assert!(!cause.contains("alice"), "{cause}");
        assert!(cause.contains("not a compute id"), "{cause}");
    }
}
