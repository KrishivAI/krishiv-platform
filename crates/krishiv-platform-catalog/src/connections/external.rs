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
//!   The answer has a receipt, drawn for it, that nothing else tells.
//! - `tasks/{op}:finish` takes what a test found ([`super::verdict`]). A test passes only with the receipt: a
//!   report without it was made without the password, whenever it came and however long it waited.
//! - `tasks/{op}:listing` takes what a listing read, or why it could not ([`super::listing`]). Schemas need the
//!   receipt too.
//!
//! A task that is not there, has ended, is past its deadline or belongs to another instance answers `404` on each.
//! Neither the password nor a body that holds it is logged, printed or stored here.
//!
//! What the person who asked for a task may do was checked when they asked. It is not asked again at the release, which
//! comes at most a claim's wait and [`RUNS`] later; that person never sees the value.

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
use super::check::{Manifest, Options};
use super::listing::{self, ListingReport, Listings};
use super::object::{FromObject, object_in, objects};
use super::routes::{changed, object};
use super::tasks::{self, End, Held, Kind, Place, RUNS, TEST};
use super::test_route::TESTED;
use super::verdict::{ReportedCheck, judge};
use super::{db_failed, field, internal, store, store_failed};

/// How long a claim waits for a task.
pub const CLAIM_WAIT: Duration = Duration::from_secs(25);

/// How often a waiting claim looks for a task.
const LOOK_EVERY: Duration = Duration::from_millis(500);

/// The audit action of a secret that is given to a task.
pub(super) const RELEASED: &str = "connection.secret_released";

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
    /// What to do: `test` or `listing`.
    pub kind: String,
    /// The seconds until the task's deadline.
    pub expires_in_seconds: u64,
}

/// Where a task connects, and with what. It is given out once.
#[derive(Serialize, ToSchema)]
pub struct ExternalTarget<'a> {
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
    /// The most seconds that one statement may take.
    pub statement_timeout_seconds: u64,
    /// The seconds until the task's deadline, when its session has to be closed.
    pub expires_in_seconds: f64,
    /// What the report of a test that passed, or of a listing with schemas, has to repeat: it shows that the task was
    /// done with this answer.
    pub receipt: String,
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
    /// The `receipt` that came with the password. A test cannot pass without it; a failure needs none.
    #[serde(default)]
    pub receipt: Option<String>,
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
            "The secret cannot be opened now.",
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
            "The test passed, but the report does not have the receipt that came with its secret.",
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
    summary: "Ends a claimed listing with the schemas, tables and columns that the connection's user may read, or with \
              the reason why there are none. They are kept in memory only.",
    request: Some(schema::<ListingReport>),
    answers: &[
        Answer::empty(204, "The listing has ended."),
        Answer::empty(400, "The body has not exactly one of `schemas` and `reason`, or it has an unknown reason."),
        Answer::empty(404, "The instance has no such listing."),
        Answer::empty(409, "The listing has schemas, but the report does not have the receipt that came with its secret."),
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

/// The state of the routes.
#[derive(Clone)]
pub struct External {
    store: Store,
    secrets: Arc<dyn ConnectionSecrets>,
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
    /// The tasks in `store`, whose secrets `secrets` opens.
    #[must_use]
    pub fn new(store: Store, secrets: Arc<dyn ConnectionSecrets>) -> Self {
        Self {
            listings: Listings::new(store.clone()),
            store,
            secrets,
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
                    Ok(Some((kind, from))) => {
                        return Ok(Some(ExternalTask {
                            task: OperationId::from_uuid(at.id),
                            kind,
                            expires_in_seconds: RUNS.saturating_sub(from.elapsed()).as_secs(),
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

    async fn held(&self, task: Uuid, instance: &str, kind: Option<&str>) -> Result<Held, ApiError> {
        tasks::held_by(&self.store, task, instance, kind)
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
        let held = self.held(task, instance, None).await?;
        // Asked again here: another organization may have come since the claim.
        if !held.one_organization {
            return Err(more_organizations());
        }
        let at = held.at;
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
            Ok(value) => match target_of(&release.options, &value) {
                Some(target) => self.answer(at, instance, release.connection, target).await,
                None => {
                    self.give_up(at, End::SecretUnavailable).await?;
                    Err(internal(
                        "a connection's task has an option or a secret that cannot be sent".into(),
                    ))
                }
            },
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
        let (left, receipt) = tasks::opened(&mut tx, at, instance)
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
        target.receipt = receipt;
        target.expires_in_seconds = left();
        if target.expires_in_seconds <= 0.0 {
            self.too_late(at, instance).await?;
            return Err(ApiError::not_found());
        }
        body_of(&target).ok_or_else(|| internal("a task's target cannot be written as JSON".into()))
    }

    async fn finish(&self, task: Uuid, report: &ExternalReport) -> Result<(), ApiError> {
        let at = self
            .held(task, &report.instance, Some(Kind::TEST))
            .await?
            .at;
        let names = Manifest::of(TESTED).map_or(&[][..], |manifest| manifest.checks);
        let verdict = judge(names, &report.checks)?;
        // After a hand-over that is under way, which may still end the task.
        let _alone = tasks::alone(&self.store, task)
            .await
            .map_err(super::store_failed)?;
        let mut tx = tasks::begin(&self.store, at.tenant).await?;
        tasks::hold(&mut tx, at, &report.instance)
            .await
            .map_err(db_failed)?
            .ok_or_else(ApiError::not_found)?;
        // Nothing signed in without the password. Whether it is out by now does not tell that the report was made with
        // it: the report may have waited, here or for a connection to the database, while it went out.
        if verdict.failure.is_none() {
            let given = tasks::receipt(&mut tx, at).await.map_err(db_failed)?;
            if given.is_none() || given != report.receipt {
                return Err(ApiError::new(
                    ErrorCode::Conflict,
                    "A test cannot pass without the receipt that came with its secret.",
                ));
            }
        }
        let how = verdict.failure.map_or(End::Passed, End::Failed);
        tasks::end(&mut tx, at, how, Some(&verdict.progress)).await?;
        tasks::commit(tx).await
    }

    async fn listed(&self, task: Uuid, report: ListingReport) -> Result<(), ApiError> {
        let at = self
            .held(task, &report.instance, Some(Kind::LISTING))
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

/// Where a task with these options connects, with no time and no receipt yet. `None`: an option or the password cannot
/// be sent.
fn target_of<'a>(options: &'a Options, password: &'a [u8]) -> Option<ExternalTarget<'a>> {
    let text = |name: &str| options.get(name)?.as_str();
    Some(ExternalTarget {
        host: text("host")?,
        port: u16::try_from(options.get("port")?.as_u64()?).ok()?,
        database: text("database")?,
        user: text("user")?,
        password: std::str::from_utf8(password).ok()?,
        tls: text("tls")?,
        statement_timeout_seconds: options.get(STATEMENT_TIMEOUT)?.as_u64()?,
        expires_in_seconds: 0.0,
        receipt: String::new(),
    })
}

/// The answer that holds the password, written into one buffer that is zeroed when it is dropped. The buffer never
/// grows: a buffer that moves leaves its old bytes behind.
fn body_of(target: &ExternalTarget<'_>) -> Option<Zeroizing<Vec<u8>>> {
    // JSON writes a byte as six at most.
    let texts = [
        target.host,
        target.database,
        target.user,
        target.password,
        target.tls,
    ];
    let room = texts
        .iter()
        .map(|t| t.len())
        .sum::<usize>()
        .checked_mul(6)?;
    let mut body = Zeroizing::new(Vec::with_capacity(room.checked_add(512)?));
    serde_json::to_writer(&mut *body, target).ok()?;
    Some(body)
}

/// The report in a body. The refusal does not repeat what was sent: it may be what the customer's server said.
fn report_of(body: &Bytes) -> Result<ExternalReport, ApiError> {
    object_in(body).map_err(|_| {
        field(
            "body",
            "It must be a JSON object with `instance`, `checks` and, for a pass, `receipt`, and nothing else.",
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
        let target = target_of(&options, password.as_bytes()).map(|target| ExternalTarget {
            expires_in_seconds: 1.0 / 3.0,
            ..target
        });
        let body = target.as_ref().and_then(body_of).unwrap_or_default();
        assert!(body.len() > 6 * password.len());
        // Written once, the buffer kept the room it was made with.
        let texts = 10 + 5 + 7 + 11 + password.len();
        assert!(body.capacity() >= texts * 6 + 512 && body.capacity() < texts * 6 + 1024);
        let read: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
        assert_eq!(read["password"], password);
        assert_eq!(read["port"], 5432);
        assert_eq!(read["statement_timeout_seconds"], 300);
        // A password that is not text cannot be sent.
        assert!(target_of(&options, &[0xff]).is_none());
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
