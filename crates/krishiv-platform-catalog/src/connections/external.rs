// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The routes from which the data plane's role `external` takes the tasks of connections, on the program-internal
//! listener. That role alone is admitted, and any replica answers any call from the task's row.
//!
//! - `tasks:claim` gives one waiting task to an instance, without any secret. It waits up to [`CLAIM_WAIT`] for one.
//! - `tasks/{op}:resolve` gives that instance the address and the password, once. The release is recorded and
//!   committed before the value is opened, so an answer that is lost costs the test and never makes a second release.
//!   When the value is open, the task's row is asked again: one that ended meanwhile, or whose connection or workspace
//!   is gone, gets nothing.
//! - A task that reads one table is told which one in the same answer: that is in no row and in no claim.
//! - `tasks/{op}:finish` takes what a test found ([`super::verdict`]).
//! - `tasks/{op}:listing` takes what a listing or the read of one table found, or why it could not
//!   ([`super::listing`]).
//!
//! A task that is not there, has ended, is past its deadline or belongs to another instance answers `404` on each.
//! Neither the password nor a body that holds it is logged, printed or stored here.
//!
//! What the person who asked for a task may do was checked when they asked. It is not asked again at the release, which
//! comes at most a claim's wait and [`RUNS`] later; that person never sees the value.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::{Changed, record_for};
use krishiv_platform_api::internal::{CallerKind, Object, Program};
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::{
    ApiJson, ApiRouter, Audit, HttpError, Listener, Method, MountError, RouteEntry,
};
use krishiv_platform_store::Store;
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{
    ApiError, CatalogId, ConnectionId, ErrorCode, ErrorEnvelope, OperationId, PlatformId,
};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::time::{Instant, timeout_at};
use utoipa::ToSchema;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::binding::BindingKind;
use super::check::{AUTH, Holds, Manifest, Options, TLS_CA};
use super::listing::{self, ListingReport, Listings, Opening};
use super::object::{FromObject, object_in, objects};
use super::routes::{changed, object};
use super::tasks::{self, End, Held, Kind, Place, RUNS, TEST};
use super::verdict::{ReportedCheck, judge};
use super::{db_failed, field, internal, store, store_failed};

/// How long a claim waits for a task.
pub const CLAIM_WAIT: Duration = Duration::from_secs(25);

/// How often a waiting claim looks for a task.
const LOOK_EVERY: Duration = Duration::from_millis(500);

/// The audit action of a secret that is given to a task.
const RELEASED: &str = "connection.secret_released";

/// The audit action of a secret that a task may not have.
const REFUSED: &str = "connection.release_refused";

/// What the `409` of an install with several organizations means.
const MORE_ORGANIZATIONS: &str = "The install has more than one organization.";

const CALLERS: &[CallerKind] = &[CallerKind::Program {
    program: Program::Dataplane,
    role: Some("external"),
}];

/// An instance of the data plane, as it names itself in each call.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ExternalInstance {
    /// The id that the instance drew at its start: 1 to 64 letters, digits, `-` or `_`. It tells two copies apart
    /// and gives no right.
    pub instance: String,
}

/// The option that says how many seconds a statement may take.
pub(super) const STATEMENT_TIMEOUT: &str = "read.statement_timeout_seconds";

/// A claimed task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ExternalTask {
    /// The task: for a test, the id of its operation. A listing has no operation.
    pub task: OperationId,
    /// What to do: `test`, `listing`, or `table` for the read of what one table has.
    pub kind: String,
    /// The kind of the connection, which says what the target has: `postgres` or `iceberg_rest`.
    pub connector: String,
    /// The seconds until the task's deadline.
    pub expires_in_seconds: u64,
}

/// Where a task connects, and with what. It is given out once. The claim's `connector` says which one it is.
#[derive(Serialize, ToSchema)]
#[serde(untagged)]
pub enum ExternalTarget<'a> {
    /// Of a connection of kind `postgres`.
    Database(DatabaseTarget<'a>),
    /// Of a connection of kind `iceberg_rest`.
    Catalog(CatalogTarget<'a>),
}

/// A catalog that speaks the Iceberg REST protocol.
#[derive(Serialize, ToSchema)]
pub struct CatalogTarget<'a> {
    /// The `https` address before `/v1`, with no `/` at its end.
    pub uri: &'a str,
    /// The warehouse to ask for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warehouse: Option<&'a str>,
    /// What `credential` is: `bearer` for a token, or `oauth2_client_credentials` for a client's secret.
    pub auth: &'a str,
    /// The client's name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_id: Option<&'a str>,
    /// The scope that the client asks for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<&'a str>,
    /// The `https` address where the client gets its token. Left out: the catalog's own.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_uri: Option<&'a str>,
    /// The token or the client's secret.
    pub credential: &'a str,
    /// The authorities that the servers' certificates may come from, as PEM. Left out: the public ones.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tls_ca: Option<&'a str>,
    /// The platform's own addresses at this moment. No connection is made to them, on any port.
    #[schema(value_type = Vec<String>)]
    pub refuse: &'a [IpAddr],
    /// The only schemas to list, each a namespace with a `.` between its levels. Left out: all of them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schemas: Option<Vec<&'a str>>,
    /// The one table to read. Only the read of a table has it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub table: Option<TableTarget<'a>>,
    /// The seconds until the task's deadline.
    pub expires_in_seconds: f64,
}

/// One table of a catalog.
#[derive(Serialize, ToSchema)]
pub struct TableTarget<'a> {
    /// Its schema, as the listing named it.
    pub schema: &'a str,
    /// Its name.
    pub name: &'a str,
    /// Whether it is a view.
    pub view: bool,
}

/// A database.
#[derive(Serialize, ToSchema)]
pub struct DatabaseTarget<'a> {
    /// The server's name or IP address.
    pub host: &'a str,
    /// Its port.
    pub port: u16,
    /// The database.
    pub database: &'a str,
    /// The user to sign in as.
    pub user: &'a str,
    /// The user's password.
    pub password: &'a str,
    /// How the server's certificate is checked: `verify-full` or `verify-ca`.
    pub tls: &'a str,
    /// The authorities that the server's certificate may come from, as PEM. Left out: the public ones.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tls_ca: Option<&'a str>,
    /// The platform's own addresses at this moment. No connection is made to them, on any port.
    #[schema(value_type = Vec<String>)]
    pub refuse: &'a [IpAddr],
    /// The most seconds that one statement may take.
    pub statement_timeout_seconds: u64,
    /// The seconds until the task's deadline, when its session has to be closed.
    pub expires_in_seconds: f64,
}

impl std::fmt::Debug for CatalogTarget<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CatalogTarget").finish_non_exhaustive()
    }
}

impl std::fmt::Debug for TableTarget<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TableTarget").finish_non_exhaustive()
    }
}

impl std::fmt::Debug for DatabaseTarget<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DatabaseTarget").finish_non_exhaustive()
    }
}

impl std::fmt::Debug for ExternalTarget<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExternalTarget").finish_non_exhaustive()
    }
}

/// What a task found.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ExternalReport {
    /// The instance that has the task.
    pub instance: String,
    /// The checks that were made. One that is left out was not run.
    #[serde(deserialize_with = "objects")]
    pub checks: Vec<ReportedCheck>,
}

/// `POST /internal/v1/external/tasks:claim`.
pub static CLAIM: RouteEntry = RouteEntry::internal(
    Method::Post,
    "/internal/v1/external/tasks:claim",
    Listener::ProgramInternal,
    CALLERS,
    Object::CheckedByHandler("a waiting task of the install's one organization"),
    Audit::ReadNotRecorded,
)
.phase(2)
.deadline(Duration::from_secs(35))
.doc(Doc {
    operation_id: "claim_external_task",
    summary: "Gives a waiting task of a connection to an instance of the data plane, without any secret. It waits up \
              to 25 seconds for one.",
    request: Some(schema::<ExternalInstance>),
    answers: &[
        Answer::json(200, "The task.", schema::<ExternalTask>),
        Answer::empty(204, "No task waits. Ask again."),
        Answer::json(400, "The instance's name cannot be used.", schema::<ErrorEnvelope>),
        Answer::json(409, MORE_ORGANIZATIONS, schema::<ErrorEnvelope>),
    ],
});

/// `POST /internal/v1/external/tasks/{op}:resolve`.
pub static RESOLVE: RouteEntry = RouteEntry::internal(
    Method::Post,
    "/internal/v1/external/tasks/{op}:resolve",
    Listener::ProgramInternal,
    CALLERS,
    Object::CheckedByHandler("a task that the instance in the body has claimed"),
    Audit::AuditedRead(RELEASED),
)
.phase(2)
.doc(Doc {
    operation_id: "resolve_external_task",
    summary: "The address and the password of a claimed task, once.",
    request: Some(schema::<ExternalInstance>),
    answers: &[
        Answer::json(
            200,
            "Where to connect, and with what.",
            schema::<ExternalTarget<'static>>,
        ),
        Answer::json(
            400,
            "The instance's name cannot be used.",
            schema::<ErrorEnvelope>,
        ),
        Answer::json(
            404,
            "The instance has no such task, or the secret was given out already.",
            schema::<ErrorEnvelope>,
        ),
        Answer::json(409, MORE_ORGANIZATIONS, schema::<ErrorEnvelope>),
        Answer::json(
            503,
            "The secret cannot be opened now, or the platform's own addresses cannot be looked up.",
            schema::<ErrorEnvelope>,
        ),
    ],
});

/// `POST /internal/v1/external/tasks/{op}:finish`.
pub static FINISH: RouteEntry = RouteEntry::internal(
    Method::Post,
    "/internal/v1/external/tasks/{op}:finish",
    Listener::ProgramInternal,
    CALLERS,
    Object::CheckedByHandler("a task that the instance in the body has claimed"),
    Audit::Action(TEST),
)
.phase(2)
.doc(Doc {
    operation_id: "finish_external_task",
    summary: "Ends a claimed task with what it found.",
    request: Some(schema::<ExternalReport>),
    answers: &[
        Answer::empty(204, "The task has ended."),
        Answer::json(
            400,
            "The body is not a report, or it has an unknown check or reason, or a malformed SQLSTATE.",
            schema::<ErrorEnvelope>,
        ),
        Answer::json(404, "The instance has no such task.", schema::<ErrorEnvelope>),
        Answer::json(
            409,
            "The test passed, but its secret was never given out.",
            schema::<ErrorEnvelope>,
        ),
    ],
});

/// `POST /internal/v1/external/tasks/{op}:listing`.
pub static LISTED: RouteEntry = RouteEntry::internal(
    Method::Post,
    "/internal/v1/external/tasks/{op}:listing",
    Listener::ProgramInternal,
    CALLERS,
    Object::CheckedByHandler("a listing that the instance in the body has claimed"),
    Audit::ReadNotRecorded,
)
.phase(2)
.body_limit(listing::BODY_LIMIT)
.doc(Doc {
    operation_id: "finish_external_listing",
    summary: "Ends a claimed listing with the schemas, tables and columns that the connection's user may read, or the \
              read of a table with that one table, or either with the reason why there is no answer. They are kept \
              in memory only.",
    request: Some(schema::<ListingReport>),
    answers: &[
        Answer::empty(204, "The listing has ended."),
        Answer::empty(400, "The body has not exactly one of `schemas` and `reason`, or it has an unknown reason."),
        Answer::empty(404, "The instance has no such listing."),
        Answer::empty(409, "The listing has schemas, but its secret was never given out."),
    ],
});

/// The entries [`mount`] mounts.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![&CLAIM, &RESOLVE, &FINISH, &LISTED]
}

/// Why the value of a secret cannot be had.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoValue {
    /// The secret, or this version of it, is gone.
    Gone,
    /// It cannot be opened; the text says why, without the value.
    Unavailable(Cause),
}

/// What [`ConnectionSecrets::open`] answers.
pub type ValueFuture<'a> =
    std::pin::Pin<Box<dyn Future<Output = Result<Zeroizing<Vec<u8>>, NoValue>> + Send + 'a>>;

/// The values of the connections' secrets. `platformd` has them; this crate does not depend on the store of secrets.
pub trait ConnectionSecrets: Send + Sync {
    /// The value of one version of a generic secret.
    fn open(&self, org_id: Uuid, workspace_id: Uuid, secret: Uuid, version: i64)
    -> ValueFuture<'_>;
}

/// What [`PlatformAddresses::now`] answers.
pub type AddressesFuture<'a> =
    std::pin::Pin<Box<dyn Future<Output = Result<Vec<IpAddr>, Cause>> + Send + 'a>>;

/// The addresses at which the platform's own parts are. A connection could name one of them, and the process that
/// connects cannot know them: it has no setting of `platformd`'s.
pub trait PlatformAddresses: Send + Sync {
    /// All of them, as they are now. An error when one cannot be told: then no test may run.
    fn now(&self) -> AddressesFuture<'_>;
}

/// The state of the routes.
#[derive(Clone)]
pub struct External {
    store: Store,
    secrets: Arc<dyn ConnectionSecrets>,
    addresses: Arc<dyn PlatformAddresses>,
    closed: Arc<watch::Sender<bool>>,
    wait: Duration,
    listings: Listings,
}

impl std::fmt::Debug for External {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("External").finish_non_exhaustive()
    }
}

impl External {
    /// The tasks in `store`, whose secrets `secrets` opens, and which connect to none of `addresses`.
    #[must_use]
    pub fn new(
        store: Store,
        secrets: Arc<dyn ConnectionSecrets>,
        addresses: Arc<dyn PlatformAddresses>,
    ) -> Self {
        Self {
            listings: Listings::new(store.clone()),
            store,
            secrets,
            addresses,
            closed: Arc::new(watch::Sender::new(false)),
            wait: CLAIM_WAIT,
        }
    }

    /// Sets how long a claim waits for a task (tests shorten it).
    #[must_use]
    pub fn with_wait(mut self, wait: Duration) -> Self {
        self.wait = wait;
        self
    }

    /// Sets where the listings go: to the ones that the browse routes read.
    #[must_use]
    pub fn with_listings(mut self, listings: Listings) -> Self {
        self.listings = listings;
        self
    }

    /// Lets every waiting claim answer that there is no task, now and from now on: the server stops.
    pub fn close(&self) {
        self.closed.send_replace(true);
    }

    async fn claim(&self, instance: &str) -> Result<Option<ExternalTask>, ApiError> {
        let until = Instant::now() + self.wait;
        let mut closed = self.closed.subscribe();
        loop {
            if *closed.borrow_and_update() {
                return Ok(None);
            }
            let Some(waiting) = tasks::waiting(&self.store).await.map_err(store_failed)? else {
                return Err(more_organizations());
            };
            let mut failed = None;
            for at in waiting {
                match tasks::claim(&self.store, at, instance).await {
                    Ok(Some(claimed)) => {
                        return Ok(Some(ExternalTask {
                            task: OperationId::from_uuid(at.id),
                            kind: claimed.kind,
                            connector: claimed.connector,
                            expires_in_seconds: RUNS
                                .saturating_sub(claimed.from.elapsed())
                                .as_secs(),
                        }));
                    }
                    Ok(None) => {}
                    // One task that cannot be claimed keeps none of the others.
                    Err(e) => failed = failed.or(Some(e)),
                }
            }
            if let Some(e) = failed {
                return Err(e);
            }
            if Instant::now() + LOOK_EVERY >= until {
                return Ok(None);
            }
            // Woken early only by the server's stop.
            let _ = timeout_at(Instant::now() + LOOK_EVERY, closed.changed()).await;
        }
    }

    async fn held(&self, task: Uuid, instance: &str, kinds: &[&str]) -> Result<Held, ApiError> {
        tasks::held_by(&self.store, task, instance, kinds)
            .await
            .map_err(store_failed)?
            .ok_or_else(ApiError::not_found)
    }

    /// Ends a task that cannot go on.
    async fn give_up(&self, at: Place, how: End) -> Result<(), ApiError> {
        let mut tx = tasks::begin(&self.store, at.tenant).await?;
        tasks::end(&mut tx, at, how, None).await?;
        tasks::commit(tx).await
    }

    async fn resolve(&self, task: Uuid, instance: &str) -> Result<Zeroizing<Vec<u8>>, ApiError> {
        let held = self
            .held(task, instance, &[Kind::TEST, Kind::LISTING, Kind::TABLE])
            .await?;
        // Asked again here: another organization may have come since the claim.
        if !held.one_organization {
            return Err(more_organizations());
        }
        let at = held.at;
        let table = self.listings.opening(task);
        if held.opens && table.is_none() {
            // Whoever asked is gone, with the process that knew the table.
            self.give_up(at, End::Lost).await?;
            return Err(ApiError::not_found());
        }
        // Before the release: a test that has nothing to refuse gets no password, and none is on record.
        let refuse = match self.addresses.now().await {
            Ok(addresses) => addresses,
            Err(why) => {
                self.give_up(at, End::AddressesUnknown).await?;
                return Err(ApiError::new(
                    ErrorCode::Unavailable,
                    "The platform's own addresses cannot be looked up now.",
                )
                .with_cause(why));
            }
        };
        let mut tx = tasks::begin(&self.store, at.tenant).await?;
        let release = tasks::release(&mut tx, at, instance)
            .await
            .map_err(db_failed)?
            .ok_or_else(ApiError::not_found)?;
        let there = tasks::there(&mut tx, at.tenant, release.connection)
            .await
            .map_err(db_failed)?;
        let row = store::get(&mut tx, at.tenant, release.connection)
            .await
            .map_err(db_failed)?;
        let Some(row) = row.filter(|_| there) else {
            tasks::end(&mut tx, at, End::Changed, None).await?;
            tasks::commit(tx).await?;
            return Err(ApiError::not_found());
        };
        let binding = if release.catalog.is_some() {
            BindingKind::Listing
        } else {
            BindingKind::Test
        };
        let may_have = Manifest::of(&row.kind).is_some_and(|manifest| {
            let mut slots = manifest.secrets.iter();
            slots.any(|s| s.name == release.slot && binding.may_have(s))
        });
        let connection = ConnectionId::from_uuid(row.id).to_string();
        let why = release.catalog.map_or_else(
            || ("operation", OperationId::from_uuid(task).to_string()),
            |catalog| ("catalog", CatalogId::from_uuid(catalog).to_string()),
        );
        let (secret, version) = (
            release.secret.to_string(),
            release.secret_version.to_string(),
        );
        let on = Changed {
            details: &[
                (why.0, &why.1),
                ("slot", &release.slot),
                ("secret", &secret),
                ("secret_version", &version),
                ("instance", instance),
            ],
            ..changed(object(Some(&connection), Some(&row.name)), &[])
        };
        let action = if may_have { RELEASED } else { REFUSED };
        record_for(&mut tx, release.by, action, &on).await?;
        if !may_have {
            tasks::end(&mut tx, at, End::SecretUnavailable, None).await?;
        }
        // The release is on record before the value is opened.
        tasks::commit(tx).await?;
        if !may_have {
            return Err(ApiError::not_found());
        }
        let opened = self
            .secrets
            .open(
                at.tenant.org_id,
                at.tenant.workspace_id,
                release.secret,
                release.secret_version,
            )
            .await;
        match opened {
            Ok(value) => {
                match target_of(&row.kind, &release.options, &value, &refuse, table.as_ref()) {
                    Some(target) => self.answer(at, instance, release.connection, target).await,
                    None => {
                        self.give_up(at, End::SecretUnavailable).await?;
                        Err(internal(
                            "a connection's task has an option or a secret that cannot be sent"
                                .into(),
                        ))
                    }
                }
            }
            Err(NoValue::Gone) => {
                self.give_up(at, End::Changed).await?;
                Err(ApiError::not_found())
            }
            Err(NoValue::Unavailable(why)) => {
                self.give_up(at, End::SecretUnavailable).await?;
                Err(ApiError::new(
                    ErrorCode::Unavailable,
                    "The connection's secret cannot be opened now.",
                )
                .with_cause(why))
            }
        }
    }

    /// Ends a task whose time was up before its answer went out. By the database's clock it may have a moment left, in
    /// which it must not pass. The caller holds [`tasks::alone`], so no report was read since the value was marked open.
    async fn too_late(&self, at: Place, instance: &str) -> Result<(), ApiError> {
        let mut tx = tasks::begin(&self.store, at.tenant).await?;
        let has = tasks::hold(&mut tx, at, instance)
            .await
            .map_err(db_failed)?;
        if has.is_some() {
            tasks::end(&mut tx, at, End::Lost, None).await?;
            tasks::commit(tx).await?;
        }
        Ok(())
    }

    /// Writes the answer with the open value when the task may have it still. Opening took time: the task may have
    /// ended, its connection or workspace gone, or another organization come, and then the value goes nowhere.
    ///
    /// A refusal before the commit leaves the task without its `opened_at`, so no test passes without its password.
    /// When the commit took longer than the task had, the value goes nowhere either and the task ends.
    async fn answer(
        &self,
        at: Place,
        instance: &str,
        connection: Uuid,
        mut target: ExternalTarget<'_>,
    ) -> Result<Zeroizing<Vec<u8>>, ApiError> {
        // Held until it is certain whether the value goes out: a report waits for that.
        let mut alone = tasks::alone(&self.store, at.id)
            .await
            .map_err(super::store_failed)?;
        let mut tx = tasks::begin(&self.store, at.tenant).await?;
        // Every lock first: a wait for them is over before the clocks are read, so it is not taken off twice. The task's
        // row comes after the connection's, as in a claim.
        tasks::no_organization_comes(&mut tx)
            .await
            .map_err(db_failed)?;
        let there = tasks::there(&mut tx, at.tenant, connection)
            .await
            .map_err(db_failed)?;
        tasks::hold(&mut tx, at, instance)
            .await
            .map_err(db_failed)?
            .ok_or_else(ApiError::not_found)?;
        // Before the database reads its clock, so what is left is never told too long.
        let asked = Instant::now();
        let left = tasks::opened(&mut tx, at, instance)
            .await
            .map_err(db_failed)?
            .ok_or_else(ApiError::not_found)?;
        if !there {
            tasks::end(&mut tx, at, End::Changed, None).await?;
            tasks::commit(tx).await?;
            return Err(ApiError::not_found());
        }
        // The tenant's transaction cannot ask this. Its lock keeps the answer true until it commits.
        if !tasks::one_organization(&mut alone)
            .await
            .map_err(db_failed)?
        {
            return Err(more_organizations());
        }
        let left = move || left - asked.elapsed().as_secs_f64();
        if left() <= 0.0 {
            return Err(ApiError::not_found());
        }
        tasks::commit(tx).await?;
        let left = left();
        target.expires_in(left);
        if left <= 0.0 {
            self.too_late(at, instance).await?;
            return Err(ApiError::not_found());
        }
        body_of(&target).ok_or_else(|| internal("a task's target cannot be written as JSON".into()))
    }

    async fn finish(&self, task: Uuid, report: &ExternalReport) -> Result<(), ApiError> {
        let at = self.held(task, &report.instance, &[Kind::TEST]).await?.at;
        // After a hand-over that is under way, which may still end the task.
        let _alone = tasks::alone(&self.store, task)
            .await
            .map_err(super::store_failed)?;
        let mut tx = tasks::begin(&self.store, at.tenant).await?;
        // A connection never changes its kind.
        let connector = tasks::connector(&mut tx, at)
            .await
            .map_err(db_failed)?
            .ok_or_else(ApiError::not_found)?;
        let names = Manifest::of(&connector).map_or(&[][..], |manifest| manifest.checks);
        let verdict = judge(names, &report.checks)?;
        let opened = tasks::hold(&mut tx, at, &report.instance)
            .await
            .map_err(db_failed)?
            .ok_or_else(ApiError::not_found)?;
        // Nothing signed in without the password.
        if verdict.failure.is_none() && !opened {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                "A test cannot pass before its secret was given out.",
            ));
        }
        let how = verdict.failure.map_or(End::Passed, End::Failed);
        tasks::end(&mut tx, at, how, Some(&verdict.progress)).await?;
        tasks::commit(tx).await
    }

    async fn listed(&self, task: Uuid, report: ListingReport) -> Result<(), ApiError> {
        let at = self
            .held(task, &report.instance, &[Kind::LISTING, Kind::TABLE])
            .await?
            .at;
        // As in `finish`.
        let _alone = tasks::alone(&self.store, task)
            .await
            .map_err(store_failed)?;
        self.listings.take(at, report).await
    }
}

fn more_organizations() -> ApiError {
    ApiError::new(
        ErrorCode::Conflict,
        "The install has more than one organization, and no process of the data plane may have the passwords of all \
         of them.",
    )
}

/// Where a task of a connection of kind `connector` connects, with no time yet. `None`: an option or the secret cannot
/// be sent.
fn target_of<'a>(
    connector: &str,
    options: &'a Options,
    secret: &'a [u8],
    refuse: &'a [IpAddr],
    table: Option<&'a Opening>,
) -> Option<ExternalTarget<'a>> {
    let text = |name: &str| options.get(name)?.as_str();
    let secret = std::str::from_utf8(secret).ok()?;
    match Manifest::of(connector)?.holds {
        Holds::Nothing => None,
        Holds::Databases => Some(ExternalTarget::Database(DatabaseTarget {
            host: text("host")?,
            port: u16::try_from(options.get("port")?.as_u64()?).ok()?,
            database: text("database")?,
            user: text("user")?,
            password: secret,
            tls: text("tls")?,
            tls_ca: text(TLS_CA),
            refuse,
            statement_timeout_seconds: options.get(STATEMENT_TIMEOUT)?.as_u64()?,
            expires_in_seconds: 0.0,
        })),
        Holds::Namespaces => Some(ExternalTarget::Catalog(CatalogTarget {
            uri: text("uri")?,
            warehouse: text("warehouse"),
            auth: text(AUTH)?,
            client_id: text("client_id"),
            scope: text("scope"),
            token_uri: text("token_uri"),
            credential: secret,
            tls_ca: text(TLS_CA),
            refuse,
            schemas: match options.get("schemas") {
                None => None,
                Some(only) => Some(
                    only.as_array()?
                        .iter()
                        .map(serde_json::Value::as_str)
                        .collect::<Option<_>>()?,
                ),
            },
            table: table.map(|table| TableTarget {
                schema: &table.schema,
                name: &table.name,
                view: table.view,
            }),
            expires_in_seconds: 0.0,
        })),
    }
}

impl ExternalTarget<'_> {
    fn expires_in(&mut self, seconds: f64) {
        match self {
            Self::Database(target) => target.expires_in_seconds = seconds,
            Self::Catalog(target) => target.expires_in_seconds = seconds,
        }
    }

    /// The bytes that its JSON takes at most.
    fn room(&self) -> Option<usize> {
        // An address is 39 bytes at most, with quotes and a comma.
        const ADDRESS: usize = 42;
        let some = Option::unwrap_or_default;
        let (texts, refuse) = match self {
            Self::Database(t) => (
                vec![
                    t.host,
                    t.database,
                    t.user,
                    t.password,
                    t.tls,
                    some(t.tls_ca),
                ],
                t.refuse,
            ),
            Self::Catalog(t) => {
                let mut texts = vec![
                    t.uri,
                    some(t.warehouse),
                    t.auth,
                    some(t.client_id),
                    some(t.scope),
                    some(t.token_uri),
                    t.credential,
                    some(t.tls_ca),
                ];
                if let Some(table) = &t.table {
                    texts.extend([table.schema, table.name]);
                }
                for schema in t.schemas.iter().flatten() {
                    // Its quotes and comma: less than one letter counts for.
                    texts.extend([*schema, ","]);
                }
                (texts, t.refuse)
            }
        };
        // JSON writes a byte as six at most.
        let texts = texts.iter().map(|t| t.len()).sum::<usize>();
        texts
            .checked_mul(6)?
            .checked_add(refuse.len().checked_mul(ADDRESS)?)?
            .checked_add(512)
    }
}

/// The answer that holds the secret, written into one buffer that is zeroed when it is dropped. The buffer never
/// grows: a buffer that moves leaves its old bytes behind.
fn body_of(target: &ExternalTarget<'_>) -> Option<Zeroizing<Vec<u8>>> {
    let mut body = Zeroizing::new(Vec::with_capacity(target.room()?));
    serde_json::to_writer(&mut *body, target).ok()?;
    Some(body)
}

/// The report in a body. The refusal does not repeat what was sent: it may be what the customer's server said.
fn report_of(body: &Bytes) -> Result<ExternalReport, ApiError> {
    object_in(body).map_err(|_| {
        field(
            "body",
            "It must be a JSON object with `instance` and `checks`, and nothing else.",
        )
    })
}

pub(super) fn instance_of(text: &str) -> Result<&str, ApiError> {
    let fits = (1..=64).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
    if fits {
        Ok(text)
    } else {
        Err(field(
            "instance",
            "It must be 1 to 64 letters, digits, `-` or `_`.",
        ))
    }
}

fn task_of(text: &str) -> Result<Uuid, ApiError> {
    text.parse::<OperationId>()
        .map(|id| id.as_uuid())
        .map_err(|_| ApiError::not_found())
}

/// Mounts [`entries`].
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount<S>(router: ApiRouter<S>, external: &External) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let [claim, resolve, finish, listed] = std::array::from_fn(|_| external.clone());
    router
        .mount(
            &CLAIM,
            move |ApiJson(FromObject(body)): ApiJson<FromObject<ExternalInstance>>| async move {
                let instance = instance_of(&body.instance).map_err(HttpError)?;
                let task = claim.claim(instance).await.map_err(HttpError)?;
                Ok::<Response, HttpError>(task.map_or_else(
                    || StatusCode::NO_CONTENT.into_response(),
                    |task| ApiJson(task).into_response(),
                ))
            },
        )?
        .mount(
            &RESOLVE,
            move |Path(op): Path<String>,
                  ApiJson(FromObject(body)): ApiJson<FromObject<ExternalInstance>>| async move {
                let instance = instance_of(&body.instance).map_err(HttpError)?;
                let task = task_of(&op).map_err(HttpError)?;
                let body = resolve.resolve(task, instance).await.map_err(HttpError)?;
                Ok::<_, HttpError>((
                    [
                        (CONTENT_TYPE, "application/json"),
                        (CACHE_CONTROL, "no-store"),
                    ],
                    Bytes::from_owner(body),
                ))
            },
        )?
        .mount(
            &FINISH,
            move |Path(op): Path<String>, body: Bytes| async move {
                let body = report_of(&body).map_err(HttpError)?;
                instance_of(&body.instance).map_err(HttpError)?;
                let task = task_of(&op).map_err(HttpError)?;
                finish.finish(task, &body).await.map_err(HttpError)?;
                Ok::<_, HttpError>(StatusCode::NO_CONTENT)
            },
        )?
        .mount(
            &LISTED,
            move |Path(op): Path<String>, body: Bytes| async move {
                let task = task_of(&op).map_err(HttpError)?;
                let report = listing::report_of(body).await.map_err(HttpError)?;
                instance_of(&report.instance).map_err(HttpError)?;
                listed.listed(task, report).await.map_err(HttpError)?;
                Ok::<_, HttpError>(StatusCode::NO_CONTENT)
            },
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_answer_with_the_password_never_outgrows_its_buffer() {
        let options: Options = [
            ("host", "db.example"),
            ("database", "sales"),
            ("user", "krishiv"),
            ("tls", "verify-full"),
            ("tls_ca", "a\nb\n"),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value.into()))
        .chain([
            ("port".to_owned(), 5432.into()),
            (STATEMENT_TIMEOUT.to_owned(), 300.into()),
        ])
        .collect();
        // A control character is the longest that JSON writes.
        let password = "\u{1}".repeat(4096);
        // The longest that an address is written.
        let refuse = vec![IpAddr::from([0xabcd_u16; 8]); 40];
        let bytes = password.as_bytes();
        let mut target = target_of("postgres", &options, bytes, &refuse, None);
        if let Some(target) = &mut target {
            target.expires_in(1.0 / 3.0);
        }
        let body = target.as_ref().and_then(body_of).unwrap_or_default();
        assert!(body.len() > 6 * password.len());
        // Written once, the buffer kept the room it was made with.
        let room = (10 + 5 + 7 + 11 + 4 + password.len()) * 6 + refuse.len() * 42;
        assert!(body.capacity() >= room + 512 && body.capacity() < room + 1024);
        let read: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
        assert_eq!(read["password"], password);
        assert_eq!(read["port"], 5432);
        assert_eq!(read["tls_ca"], "a\nb\n");
        assert_eq!(read["refuse"].as_array().map(Vec::len), Some(40));
        assert_eq!(read["refuse"][0], "abcd:abcd:abcd:abcd:abcd:abcd:abcd:abcd");
        assert_eq!(read["statement_timeout_seconds"], 300);
        // A password that is not text cannot be sent.
        assert!(target_of("postgres", &options, &[0xff], &refuse, None).is_none());
    }

    #[test]
    fn a_catalogs_answer_has_its_own_fields_and_never_outgrows_its_buffer() {
        // The longest that JSON writes, in every text that can have it.
        let long = "\u{1}".repeat(1024);
        let only = vec![long.clone(); 1000];
        let options: Options = [
            ("uri", "https://catalog.example/api".into()),
            (AUTH, "oauth2_client_credentials".into()),
            ("client_id", long.as_str().into()),
            ("scope", long.as_str().into()),
            ("token_uri", "https://login.example/token".into()),
            ("warehouse", long.as_str().into()),
            ("schemas", only.into()),
        ]
        .into_iter()
        .map(|(name, value): (&str, serde_json::Value)| (name.to_owned(), value))
        .collect();
        let refuse = vec![IpAddr::from([0xabcd_u16; 8]); 40];
        let table = Opening {
            schema: long.clone(),
            name: "orders".to_owned(),
            view: true,
        };
        let target = target_of(
            "iceberg_rest",
            &options,
            long.as_bytes(),
            &refuse,
            Some(&table),
        );
        let room = target
            .as_ref()
            .and_then(ExternalTarget::room)
            .unwrap_or_default();
        let body = target.as_ref().and_then(body_of).unwrap_or_default();
        assert!(!body.is_empty() && body.len() <= room && body.capacity() < room + 1024);
        let read: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
        assert_eq!(read["credential"], long);
        assert_eq!(read["schemas"].as_array().map(Vec::len), Some(1000));
        assert_eq!(
            read["table"],
            serde_json::json!({ "schema": long, "name": "orders", "view": true })
        );
        assert!(read.get("tls_ca").is_none() && read.get("password").is_none());
        // A kind that no task is for has no answer.
        assert!(target_of("kafka", &options, b"x", &refuse, None).is_none());
    }

    #[test]
    fn an_instance_names_itself_in_plain_letters() {
        for name in ["a", "0198f1c2-7a", &"x".repeat(64)] {
            assert!(instance_of(name).is_ok(), "{name}");
        }
        for name in ["", "a b", "a\n", "é", &"x".repeat(65)] {
            assert!(instance_of(name).is_err(), "{name}");
        }
    }
}
