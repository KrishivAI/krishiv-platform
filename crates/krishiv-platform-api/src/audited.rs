// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The audit record of a change: a handler takes [`Recorder`] from the
//! request and calls [`Recorder::record`] in the change's own transaction, so a change that commits has its record
//! and one that rolls back has none. A record that cannot be written fails the change.
//!
//! A change that was allowed and then fails leaves a `failed` record: the handler makes it in an [`Attempt`], which
//! rolls back to a savepoint and commits that record alone, so the rollback and the record are one commit.
//!
//! The record names the action of the route's entry, the caller, the token, the client, its address and the support
//! id. The caller's kind is read from its row, so an agent is recorded as one.

use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};

use axum::extract::FromRequestParts;
use axum::extract::connect_info::ConnectInfo;
use axum::http::header::USER_AGENT;
use axum::http::request::Parts;
use axum::http::{Extensions, HeaderMap};
use krishiv_platform_store::records::audit::{
    AuditRecord, Change, Client, Object, Outcome, Party, PrincipalKind, RecordTable, write_record,
};
use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_types::{
    ApiError, ComputeId, ErrorCode, PersonId, PlatformId, ServicePrincipalId, StatementId,
    SupportId, audit_action,
};

use uuid::Uuid;

use crate::db::{INTERNAL_MESSAGE, store_error};
use crate::denials::refuses;
use crate::operation::{self, Operation, Scope};
use crate::{Audit, Caller, CallerClient, CallerSession, CallerToken, HttpError, RouteEntry};

/// What a record needs from the request. Extracting it never fails; a request with no caller cannot record.
#[derive(Debug, Clone, Default)]
pub struct Recorder {
    caller: Option<Caller>,
    token: Option<String>,
    caller_token: Option<CallerToken>,
    caller_session: Option<CallerSession>,
    client: Option<CallerClient>,
    address: Option<IpAddr>,
    user_agent: Option<String>,
    support: Option<String>,
    session: Option<String>,
    query: Option<String>,
}

impl<S: Send + Sync> FromRequestParts<S> for Recorder {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Infallible> {
        Ok(Self::of(&parts.extensions, &parts.headers))
    }
}

/// What a change did: where its record goes and what it says.
#[derive(Debug, Clone, Copy)]
pub struct Changed<'a> {
    /// The table: the workspace's, or the organization's for what belongs to no one workspace.
    pub table: RecordTable,
    /// The object changed.
    pub object: Object<'a>,
    /// The fields that changed, each one of the action's registry entry.
    pub changes: &'a [Change<'a>],
    /// Other facts, each key once; never a secret.
    pub details: &'a [(&'a str, &'a str)],
    /// The compute's id, when the change is one of a compute or ran on one.
    pub compute_id: Option<&'a str>,
}

/// A change in its transaction, behind a savepoint, so that a failure takes back the change and keeps its record
/// ([the module](self)).
#[derive(Debug)]
pub struct Attempt {
    tx: TenantTx,
    kept: bool,
}

impl Attempt {
    /// Takes `tx` before the first statement of the change.
    ///
    /// # Errors
    /// `503` when the database cannot be reached.
    pub async fn begin(mut tx: TenantTx) -> Result<Self, HttpError> {
        sql(&mut tx, "SAVEPOINT attempt").await?;
        Ok(Self { tx, kept: false })
    }

    /// Keeps what the transaction did so far, also when the attempt fails: a one-time challenge stays used up by the
    /// answer it refused.
    ///
    /// # Errors
    /// `503` when the database cannot be reached.
    pub async fn keep(&mut self) -> Result<(), HttpError> {
        // A later savepoint of the same name hides the earlier one.
        sql(&mut self.tx, "SAVEPOINT attempt").await?;
        self.kept = true;
        Ok(())
    }

    /// The transaction to make the change in. The change does not commit it.
    pub const fn tx(&mut self) -> &mut TenantTx {
        &mut self.tx
    }

    /// Ends the attempt with what the change answered. `Ok` commits it (the change wrote its own allowed record);
    /// `Err` is [`Attempt::failed`].
    ///
    /// # Errors
    /// The answer of [`Attempt::failed`], or why the commit failed.
    pub async fn end<T>(
        self,
        recorder: &Recorder,
        entry: &'static RouteEntry,
        on: &Changed<'_>,
        made: Result<T, HttpError>,
    ) -> Result<T, HttpError> {
        match made {
            Ok(done) => {
                self.commit().await?;
                Ok(done)
            }
            Err(error) => Err(self.failed(recorder, entry, on, error).await),
        }
    }

    /// Takes the change back, commits one `failed` record of `entry`'s action on `on` with the class of `error` as its
    /// reason (its code when it has no class), and gives what to answer: `error`, or why the record could not be
    /// written, so no refusal goes out without its record. An error of ours (`500`, `503`) is answered as it is: its
    /// record may fail of the same cause.
    ///
    /// A `403` of the access rules leaves no record here, nor does the `404` of a hidden object: the access check writes
    /// both ([`crate::denials`]). A `404` of an object that is not there leaves none at all. A `410` leaves one.
    pub async fn failed(
        self,
        recorder: &Recorder,
        entry: &'static RouteEntry,
        on: &Changed<'_>,
        error: HttpError,
    ) -> HttpError {
        if refuses(&error.0) {
            // Dropped, the transaction rolls back.
            return match self.kept {
                true => self.commit().await.err().unwrap_or(error),
                false => error,
            };
        }
        let reason = error.0.class().unwrap_or(error.0.code().as_str());
        match self.fail(recorder, entry, on, reason).await {
            Err(unrecorded) if error.0.status() < 500 => unrecorded,
            _ => error,
        }
    }

    async fn commit(self) -> Result<(), HttpError> {
        self.tx
            .commit()
            .await
            .map_err(|e| HttpError(store_error(e)))
    }

    async fn fail(
        mut self,
        recorder: &Recorder,
        entry: &'static RouteEntry,
        on: &Changed<'_>,
        reason_class: &str,
    ) -> Result<(), HttpError> {
        sql(&mut self.tx, "ROLLBACK TO SAVEPOINT attempt").await?;
        let outcome = Outcome::Failed { reason_class };
        recorder.write(&mut self.tx, entry, outcome, on).await?;
        self.commit().await
    }
}

async fn sql(tx: &mut TenantTx, statement: &'static str) -> Result<(), HttpError> {
    sqlx::query(statement)
        .execute(&mut **tx)
        .await
        .map(|_| ())
        .map_err(|e| HttpError(store_error(StoreError::from(e))))
}

/// The reason a record gives for an operation that ended `cancelled`: the tables have no outcome of that name.
const CANCELLED: &str = "cancelled";

/// Writes the second record of an operation, the one of its end, in `tx`, the transaction that ended it with
/// `outcome`; the first is written at its accept. Its action is the operation's kind, its principal who started it and
/// its object the operation's target, named `name` when the caller knows its name. Whoever ends an operation may be no
/// request (a loop of the platform), so the record has no token, client or support id; `details.operation` ties it to
/// the first.
///
/// A failed one gives the error's class as its reason, or its code when it has no class. One that ended with
/// the code `permission_denied`, because its principal may not do it any more, is recorded as `denied`.
///
/// # Errors
/// `503` when the database cannot be reached; `500` when it refuses the row. The caller then rolls back.
pub async fn record_operation_end(
    tx: &mut TenantTx,
    scope: Scope,
    operation: &Operation,
    outcome: &operation::Outcome,
    name: Option<&str>,
) -> Result<(), ApiError> {
    let by = operation::started_by(tx, scope, operation.id).await?;
    let (kind, principal) = party(tx, by).await?;
    let (state, recorded) = match outcome {
        operation::Outcome::Succeeded(_) => ("succeeded", Outcome::Allowed),
        operation::Outcome::Failed(error) => {
            let code = error["code"].as_str();
            let reason = error["class"].as_str().or(code).unwrap_or("internal");
            let recorded = if code == Some(ErrorCode::PermissionDenied.as_str()) {
                Outcome::Denied {
                    chain: None,
                    reason_class: Some(reason),
                }
            } else {
                Outcome::Failed {
                    reason_class: reason,
                }
            };
            ("failed", recorded)
        }
        operation::Outcome::Cancelled => (
            "cancelled",
            Outcome::Failed {
                reason_class: CANCELLED,
            },
        ),
    };
    let table = match scope {
        Scope::Workspace(_) => RecordTable::Workspace,
        Scope::Organization => RecordTable::Organization,
    };
    let target = operation.target;
    let id = target.kind.format(target.id);
    let mut record = AuditRecord::new(Uuid::new_v4(), table, &operation.kind, recorded);
    record.principal = Some(Party {
        id: &principal,
        name: None,
        kind,
    });
    write(
        tx,
        record,
        &Changed {
            table,
            object: Object {
                kind: target.kind.name,
                id: Some(&id),
                name,
            },
            changes: &[],
            details: &[("operation", &operation.id.to_string()), ("state", state)],
            compute_id: (target.kind == ComputeId::KIND).then_some(id.as_str()),
        },
    )
    .await
}

/// Records that a budget cancelled the statement `id` of the compute `compute`: `query.cancel`, by the platform's
/// budget itself and not by a person. `budget` and `month` name the budget (its id) and the month (`2026-12`)
/// that was used up; `owner` is the principal the statement ran for.
///
/// # Errors
/// [`ErrorCode::Internal`] when the record cannot be written.
pub async fn record_budget_cancel(
    tx: &mut TenantTx,
    id: Uuid,
    compute: Uuid,
    owner: Uuid,
    (budget, month): (&str, &str),
) -> Result<(), ApiError> {
    let id = StatementId::from_uuid(id).to_string();
    let compute = ComputeId::from_uuid(compute).to_string();
    let (_, owner) = party(tx, owner).await?;
    let mut record = AuditRecord::new(
        Uuid::new_v4(),
        RecordTable::Workspace,
        "query.cancel",
        Outcome::Allowed,
    );
    record.principal = Some(Party {
        id: "krishiv-budget",
        name: Some("Budget"),
        kind: PrincipalKind::Service,
    });
    write(
        tx,
        record,
        &Changed {
            table: RecordTable::Workspace,
            object: Object {
                kind: StatementId::KIND.name,
                id: Some(&id),
                name: None,
            },
            changes: &[],
            details: &[
                ("budget_id", budget),
                ("month", month),
                ("owner", &owner),
                ("reason", "budget"),
            ],
            compute_id: Some(&compute),
        },
    )
    .await
}

/// Writes the record of `action` that work without a request finished for the principal `by`, in the work's transaction.
///
/// # Errors
/// The principal is not in the organization, or the row cannot be written.
pub async fn record_for(
    tx: &mut TenantTx,
    by: Uuid,
    action: &str,
    on: &Changed<'_>,
) -> Result<(), ApiError> {
    let (kind, principal) = party(tx, by).await?;
    let mut record = AuditRecord::new(Uuid::new_v4(), on.table, action, Outcome::Allowed);
    record.principal = Some(Party {
        id: &principal,
        name: None,
        kind,
    });
    write(tx, record, on).await
}

/// The kind of the principal `id`, read from its row, and the id a record names it by.
pub(crate) async fn party(
    tx: &mut TenantTx,
    id: Uuid,
) -> Result<(PrincipalKind, String), ApiError> {
    let kind: Option<String> = sqlx::query_scalar("SELECT kind FROM principals WHERE id = $1")
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|e| store_error(StoreError::from(e)))?;
    Ok(match kind.as_deref() {
        Some("service") => (
            PrincipalKind::Service,
            ServicePrincipalId::from_uuid(id).to_string(),
        ),
        Some("agent") => (
            PrincipalKind::Agent,
            ServicePrincipalId::from_uuid(id).to_string(),
        ),
        _ => (PrincipalKind::Person, PersonId::from_uuid(id).to_string()),
    })
}

/// Writes `record` with what `changed` says.
async fn write<'a>(
    tx: &mut TenantTx,
    mut record: AuditRecord<'a>,
    changed: &Changed<'a>,
) -> Result<(), ApiError> {
    debug_assert!(
        audit_action(record.action).is_none_or(|entry| {
            changed.changes.iter().all(|c| {
                entry
                    .changes
                    .iter()
                    .any(|f| f.name == c.field && f.secret == c.secret)
            })
        }),
        "a `{}` record changes a field its registry entry does not list: {:?}",
        record.action,
        changed.changes.iter().map(|c| c.field).collect::<Vec<_>>()
    );
    record.object = Some(changed.object);
    record.changes = changed.changes;
    record.details = changed.details;
    record.compute_id = changed.compute_id;
    write_record(tx, &record)
        .await
        .map(|_| ())
        .map_err(store_error)
}

impl Recorder {
    /// What a record needs from a request with these `extensions` and `headers`.
    pub(crate) fn of(extensions: &Extensions, headers: &HeaderMap) -> Self {
        Self {
            caller: extensions.get::<Caller>().copied(),
            token: extensions.get::<CallerToken>().map(|t| t.0.to_string()),
            caller_token: extensions.get::<CallerToken>().copied(),
            caller_session: extensions.get::<CallerSession>().copied(),
            client: extensions.get::<CallerClient>().copied(),
            address: extensions
                .get::<ConnectInfo<SocketAddr>>()
                .map(|c| c.0.ip()),
            user_agent: headers
                .get(USER_AGENT)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned),
            support: extensions.get::<SupportId>().map(ToString::to_string),
            session: None,
            query: None,
        }
    }

    /// This recorder for `caller`: a public route's, where the frame takes a restricted session's [`Caller`] off the
    /// request and the handler found who it is by itself.
    #[must_use]
    pub const fn by(mut self, caller: Caller) -> Self {
        self.caller = Some(caller);
        self
    }

    /// The request's support id, for a log line written after the answer began.
    #[must_use]
    pub fn support(&self) -> Option<&str> {
        self.support.as_deref()
    }

    /// The API token the request came with, for work that outlives the request and asks again whether the token lives.
    #[must_use]
    pub const fn token(&self) -> Option<CallerToken> {
        self.caller_token
    }

    /// The browser session the request came with, for the same work: it asks again whether the person is still signed in.
    #[must_use]
    pub const fn signed_in(&self) -> Option<CallerSession> {
        self.caller_session
    }

    /// This recorder for a statement: its records name the engine session and the query it ran as.
    #[must_use]
    pub fn ran(mut self, session: Option<String>, query: Option<String>) -> Self {
        self.session = session;
        self.query = query;
        self
    }

    /// The request's caller.
    pub(crate) const fn caller(&self) -> Option<Caller> {
        self.caller
    }

    /// Puts the request's token, client, address and support id on `record`: for a module that writes records of its own
    /// shape.
    pub fn fill<'a>(&'a self, record: &mut AuditRecord<'a>) {
        record.token_id = self.token.as_deref();
        record.client = self.client.map(|c| match c {
            CallerClient::Console => Client::Console,
            CallerClient::Cli => Client::Cli,
            CallerClient::Api => Client::Api,
        });
        record.client_ip = self.address;
        record.user_agent = self.user_agent.as_deref();
        record.support_id = self.support.as_deref();
        if self.session.is_some() {
            record.session_id = self.session.as_deref();
        }
        if self.query.is_some() {
            record.query_id = self.query.as_deref();
        }
    }

    /// Writes the record of `entry`'s action on `changed`, allowed, in `tx`: the change's own transaction, before its
    /// commit, or an audited read's, before its answer.
    ///
    /// # Errors
    /// `503` when the database cannot be reached; `500` when it refuses the row, when `entry` makes no record or when
    /// the request has no caller. The caller then rolls back.
    pub async fn record(
        &self,
        tx: &mut TenantTx,
        entry: &'static RouteEntry,
        changed: &Changed<'_>,
    ) -> Result<(), HttpError> {
        self.write(tx, entry, Outcome::Allowed, changed).await
    }

    async fn write(
        &self,
        tx: &mut TenantTx,
        entry: &'static RouteEntry,
        outcome: Outcome<'_>,
        changed: &Changed<'_>,
    ) -> Result<(), HttpError> {
        let (Audit::Action(action) | Audit::AuditedRead(action), Some(caller)) =
            (entry.makes(), self.caller)
        else {
            return Err(HttpError(
                ApiError::new(ErrorCode::Internal, INTERNAL_MESSAGE)
                    .with_cause("a change with no audit action or no caller was recorded"),
            ));
        };
        let (kind, principal) = party(tx, caller.principal_id).await.map_err(HttpError)?;
        let mut record = AuditRecord::new(Uuid::new_v4(), changed.table, action, outcome);
        record.principal = Some(Party {
            id: &principal,
            name: None,
            kind,
        });
        self.fill(&mut record);
        write(tx, record, changed).await.map_err(HttpError)
    }
}
