// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The install's health (OP-1 piece 4, second half): `GET /api/v1/org/system/health`, for an organization admin
//! of a self-hosted install. Whether the install itself works: its database, storage, signing key, collector, free
//! disk and backups, and its version.
//!
//! **Self-hosted only.** The entry is here so the OpenAPI document and the SDKs carry it, but it is not in
//! [`crate::router::frame_entries`]: only `platformd serve` (the open edition's binary) adds
//! [`system_health_entries`] to its table and mounts [`mount_system_health`]. A self-hosted install has one
//! organization, so its admins are the people who run the install.
//!
//! **Parts:** each implements [`SystemPart`] in `platformd`, which reads its own state (its pool, its authority,
//! its folders). The page has the workspace page's shape ([`crate::health`]) plus [`VersionFacts`], and a `fix`
//! line on each part that is not `ok`.
//!
//! - **Reads that cannot pile up.** The page is single flight with the same [`crate::health::CACHE_FOR`] cache,
//!   keyed by organization. Each part runs in a task of its own with [`SystemPart::limit`]; past it the part
//!   answers `unavailable` with reason `timeout` and its task goes on. **A part whose earlier read has not ended is
//!   not started again** (`unavailable`, `timeout`, until it ends): a read stuck on a hung mount holds one blocking
//!   thread, never one per refresh.
//! - The parts run at the same time, so the page takes the longest part's time, not their sum.
//! - The answer holds no path, host, address, key or error text: a `fix` names a setting, a command or a log word.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::Extension;
use jiff::Timestamp;
use serde::Serialize;
use uuid::Uuid;

use crate::caller::Caller;
use crate::extract::ApiJson;
use crate::health::{
    CACHE_FOR, Flights, HealthState, PartReason, PartReport, page_state, rfc3339, signed_in,
};
use crate::openapi::{Answer, Doc, schema};
use crate::respond::HttpError;
use crate::route::{Audit, Credential, Method, RouteEntry};
use crate::router::{ApiRouter, MountError};

/// A part's time unless it says otherwise ([`SystemPart::limit`]).
pub const PART_LIMIT: Duration = Duration::from_millis(500);

/// `GET /api/v1/org/system/health`.
pub static GET_SYSTEM_HEALTH: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/org/system/health",
    Credential::Needs {
        verb: "manage",
        resource_kind: "organization",
    },
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "get_system_health",
    summary: "Self-hosted installs only: whether the install works, part by part (database, storage, signing_key, \
              collector, disk, backup), with a `fix` line on each part that is not `ok`, and the version. The pool, \
              authority and collector figures are those of the `platformd` process that answered: with more than \
              one behind a balancer, two calls may differ. A database that does not answer cannot reach this route \
              (`/readyz` and `platformd status` say so), and the database's own disk is not read.",
    request: None,
    answers: &[Answer::json(
        200,
        "The install's health, at most 10 seconds old.",
        schema::<SystemHealthBody>,
    )],
});

/// The system health's entries: `platformd serve` adds them to its table; [`crate::router::frame_entries`] does not.
#[must_use]
pub fn system_health_entries() -> Vec<&'static RouteEntry> {
    vec![&GET_SYSTEM_HEALTH]
}

/// The install's version: facts, no state (the open edition has no update check).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct VersionFacts {
    /// This `platformd`'s package version.
    pub platform: String,
    /// This binary's release (`<major>.<minor>`).
    pub release: String,
    /// The release whose migrations made the schema; absent when the database part did not read it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schema_release: Option<String>,
    /// The oldest release the schema serves; absent when the database part did not read it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oldest_release: Option<String>,
}

/// The answer of `GET /api/v1/org/system/health`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct SystemHealthBody {
    /// The worst of the parts' states, where `unavailable` does not count; `unavailable` when every part is.
    pub state: HealthState,
    /// When the parts were read (RFC 3339).
    #[serde(serialize_with = "rfc3339")]
    #[schema(value_type = String, format = DateTime)]
    pub checked_at: Timestamp,
    /// The parts, in the order `platformd` registers them.
    pub parts: Vec<PartReport>,
    /// The version.
    pub version: VersionFacts,
}

/// What a [`SystemPart`] read: its report and, for the database part, the schema's releases.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemReading {
    /// The part's report.
    pub report: PartReport,
    /// The schema's `schema_release` and `oldest_release`, when this part read them.
    pub schema: Option<(String, String)>,
}

impl From<PartReport> for SystemReading {
    fn from(report: PartReport) -> Self {
        Self {
            report,
            schema: None,
        }
    }
}

/// The future a [`SystemPart`] answers with; it owns what it reads, since it may outlive the request.
pub type SystemPartFuture = std::pin::Pin<Box<dyn Future<Output = SystemReading> + Send + 'static>>;

/// One part of the system health, read by `platformd` from its own state.
pub trait SystemPart: Send + Sync + 'static {
    /// The part's name (`database`), also when it cannot be read.
    fn name(&self) -> &'static str;

    /// How long the page waits for it.
    fn limit(&self) -> Duration {
        PART_LIMIT
    }

    /// Reads the part for the organization `org_id`. It answers every outcome itself (a read that fails is a
    /// report, `unavailable` or `failing`); the page adds only `timeout` past [`SystemPart::limit`].
    fn read(&self, org_id: Uuid) -> SystemPartFuture;
}

/// Set while a part's read runs; cleared when the read ends, however it ends.
struct Running(Arc<AtomicBool>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[derive(Clone)]
struct Guarded {
    part: Arc<dyn SystemPart>,
    running: Arc<AtomicBool>,
}

/// The system health resource: the parts, this binary's version and the answers kept for [`CACHE_FOR`].
#[derive(Clone)]
pub struct SystemHealth {
    parts: Vec<Guarded>,
    platform: String,
    release: String,
    kept: Arc<Flights<Uuid, SystemHealthBody>>,
}

impl std::fmt::Debug for SystemHealth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SystemHealth")
            .field(
                "parts",
                &self.parts.iter().map(|g| g.part.name()).collect::<Vec<_>>(),
            )
            .field("release", &self.release)
            .finish_non_exhaustive()
    }
}

impl SystemHealth {
    /// For a binary of package version `platform` and release `release`, with no part yet.
    #[must_use]
    pub fn new(platform: &str, release: &str) -> Self {
        Self {
            parts: Vec::new(),
            platform: platform.to_owned(),
            release: release.to_owned(),
            kept: Arc::new(Flights::new(CACHE_FOR)),
        }
    }

    /// Adds a part; parts are answered in the order they are added.
    #[must_use]
    pub fn part(mut self, part: Arc<dyn SystemPart>) -> Self {
        self.parts.push(Guarded {
            part,
            running: Arc::new(AtomicBool::new(false)),
        });
        self
    }

    /// Keeps each answer for `keep_for` instead of [`CACHE_FOR`] (zero keeps none; for tests).
    #[must_use]
    pub fn keep_for(mut self, keep_for: Duration) -> Self {
        self.kept = Arc::new(Flights::new(keep_for));
        self
    }

    /// The install's health as `org_id`'s admin sees it: the kept answer while it is fresh, else read again, one
    /// read at a time.
    ///
    /// The read runs in a task of its own: a request that goes away does not cut it short (which would leave its
    /// parts' reads running, and the next page would find them all busy).
    pub async fn read(&self, org_id: Uuid) -> SystemHealthBody {
        let this = self.clone();
        let read = self
            .kept
            .get_detached(org_id, move || async move { this.read_parts(org_id).await })
            .await;
        match read {
            Some(body) => body,
            // The read panicked: every part unavailable, nothing kept.
            None => self.unavailable(),
        }
    }

    fn unavailable(&self) -> SystemHealthBody {
        let parts: Vec<_> = self
            .parts
            .iter()
            .map(|g| PartReport::unavailable(g.part.name(), PartReason::Error))
            .collect();
        SystemHealthBody {
            state: page_state(&parts),
            checked_at: Timestamp::now(),
            parts,
            version: VersionFacts {
                platform: self.platform.clone(),
                release: self.release.clone(),
                schema_release: None,
                oldest_release: None,
            },
        }
    }

    async fn read_parts(&self, org_id: Uuid) -> SystemHealthBody {
        let checked_at = Timestamp::now();
        let started = tokio::time::Instant::now();
        // Every part starts before any is waited for: they run at the same time.
        let tasks: Vec<_> = self
            .parts
            .iter()
            .map(|g| {
                let name = g.part.name();
                if g.running
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
                {
                    // The earlier read has not ended: it is not started again.
                    return (name, None);
                }
                let running = Running(Arc::clone(&g.running));
                let read = g.part.read(org_id);
                let task = tokio::spawn(async move {
                    let _running = running;
                    read.await
                });
                (name, Some((started + g.part.limit(), task)))
            })
            .collect();
        let mut parts = Vec::with_capacity(tasks.len());
        let mut schema = None;
        for (name, task) in tasks {
            let reading = match task {
                None => PartReport::unavailable(name, PartReason::Timeout).into(),
                Some((until, task)) => match tokio::time::timeout_at(until, task).await {
                    Ok(Ok(reading)) => reading,
                    // The part's task ended without an answer (it panicked).
                    Ok(Err(_)) => PartReport::unavailable(name, PartReason::Error).into(),
                    // Past its time; the task goes on and clears its flag when it ends.
                    Err(_) => PartReport::unavailable(name, PartReason::Timeout).into(),
                },
            };
            let mut report = reading.report;
            report.part = name.to_owned();
            if report.state == HealthState::Ok {
                report.fix = None;
            }
            if reading.schema.is_some() {
                schema = reading.schema;
            }
            parts.push(report);
        }
        let (schema_release, oldest_release) = schema.unzip();
        SystemHealthBody {
            state: page_state(&parts),
            checked_at,
            parts,
            version: VersionFacts {
                platform: self.platform.clone(),
                release: self.release.clone(),
                schema_release,
                oldest_release,
            },
        }
    }
}

/// Mounts [`GET_SYSTEM_HEALTH`] on `router`, answered from `health`. The router needs the access check
/// ([`ApiRouter::access`]) and [`system_health_entries`] in its table.
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`]; [`MountError::NoAccessCheck`] without the access check.
pub fn mount_system_health<S>(
    router: ApiRouter<S>,
    health: &SystemHealth,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let health = health.clone();
    router.mount(
        &GET_SYSTEM_HEALTH,
        move |caller: Option<Extension<Caller>>| async move {
            let caller = signed_in(caller).map_err(HttpError)?;
            Ok::<_, HttpError>(ApiJson(health.read(caller.org_id).await))
        },
    )
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    struct Fixed(&'static str, HealthState, Option<(String, String)>);

    impl SystemPart for Fixed {
        fn name(&self) -> &'static str {
            self.0
        }

        fn read(&self, _org_id: Uuid) -> SystemPartFuture {
            let mut report = PartReport::new("ignored", self.1);
            report.fix = Some("do this".to_owned());
            let schema = self.2.clone();
            Box::pin(async move { SystemReading { report, schema } })
        }
    }

    /// Never ends until told; counts its starts.
    struct Hung {
        starts: Arc<AtomicUsize>,
        release: Arc<tokio::sync::Notify>,
    }

    impl SystemPart for Hung {
        fn name(&self) -> &'static str {
            "storage"
        }

        fn limit(&self) -> Duration {
            Duration::from_millis(20)
        }

        fn read(&self, _org_id: Uuid) -> SystemPartFuture {
            self.starts.fetch_add(1, Ordering::SeqCst);
            let release = Arc::clone(&self.release);
            Box::pin(async move {
                release.notified().await;
                PartReport::new("storage", HealthState::Ok).into()
            })
        }
    }

    #[tokio::test]
    async fn a_page_names_its_parts_keeps_fix_off_ok_and_carries_the_schema() {
        let health = SystemHealth::new("0.2.0", "0.2")
            .part(Arc::new(Fixed(
                "database",
                HealthState::Ok,
                Some(("0.2".to_owned(), "0.1".to_owned())),
            )))
            .part(Arc::new(Fixed("disk", HealthState::Attention, None)));
        let body = health.read(Uuid::nil()).await;
        assert_eq!(body.state, HealthState::Attention);
        assert_eq!(body.parts[0].part, "database");
        assert_eq!(body.parts[0].fix, None);
        assert_eq!(body.parts[1].fix.as_deref(), Some("do this"));
        assert_eq!(body.version.schema_release.as_deref(), Some("0.2"));
        assert_eq!(body.version.oldest_release.as_deref(), Some("0.1"));
        assert_eq!(body.version.platform, "0.2.0");
    }

    #[tokio::test]
    async fn a_hung_part_times_out_and_is_not_started_again_until_it_ends() {
        let starts = Arc::new(AtomicUsize::new(0));
        let release = Arc::new(tokio::sync::Notify::new());
        let health = SystemHealth::new("0.2.0", "0.2")
            .part(Arc::new(Hung {
                starts: Arc::clone(&starts),
                release: Arc::clone(&release),
            }))
            .keep_for(Duration::ZERO);
        for _ in 0..3 {
            let body = health.read(Uuid::nil()).await;
            assert_eq!(body.parts[0].state, HealthState::Unavailable);
            assert_eq!(body.parts[0].reason, Some(PartReason::Timeout));
        }
        assert_eq!(starts.load(Ordering::SeqCst), 1);
        assert_eq!(health.read(Uuid::nil()).await.version.schema_release, None);
        // Once it ends, the next page starts it again.
        release.notify_one();
        for _ in 0..100 {
            if !health.parts[0].running.load(Ordering::Acquire) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let _ = health.read(Uuid::nil()).await;
        assert_eq!(starts.load(Ordering::SeqCst), 2);
    }

    /// Ends after a while; counts its starts.
    struct Slow(Arc<AtomicUsize>);

    impl SystemPart for Slow {
        fn name(&self) -> &'static str {
            "database"
        }

        fn read(&self, _org_id: Uuid) -> SystemPartFuture {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async {
                tokio::time::sleep(Duration::from_millis(50)).await;
                PartReport::new("database", HealthState::Ok).into()
            })
        }
    }

    #[tokio::test]
    async fn a_caller_that_goes_away_does_not_leave_its_parts_busy_for_the_next() {
        let starts = Arc::new(AtomicUsize::new(0));
        let health = SystemHealth::new("0.2.0", "0.2").part(Arc::new(Slow(Arc::clone(&starts))));
        // The first caller goes away while its read runs.
        let gone = tokio::time::timeout(Duration::from_millis(10), health.read(Uuid::nil())).await;
        assert!(gone.is_err());
        // The next joins that read: `ok`, not `timeout`, and the part was started once.
        let body = health.read(Uuid::nil()).await;
        assert_eq!(body.parts[0].state, HealthState::Ok, "{body:?}");
        assert_eq!(starts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn no_part_is_unavailable() {
        let body = SystemHealth::new("0.2.0", "0.2").read(Uuid::nil()).await;
        assert_eq!(body.state, HealthState::Unavailable);
        assert!(body.parts.is_empty());
    }
}
