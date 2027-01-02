// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `POST /api/v1/w/{ws}/connections/{con}:test`: whether a connection can reach and read its database, as it is saved
//! or with changes that are not saved. The data plane does the test ([`super::external`]); the answer is an operation.
//!
//! The saved connection needs `USE`, and the caller to be in the workspace, whose operations only its members read.
//! Changes need `MANAGE`, and `READ` on the secret when they send it to another
//! place, as saving them would. A test tells which addresses answer in the platform's network, so a workspace has
//! [`PER_MINUTE`] of them a minute.

use axum::Extension;
use axum::body::Bytes;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::idempotency::{self, IdempotentRequest, Reservation, StoredAnswer};
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::operation::{self, Operation, ResourceRef, Scope};
use krishiv_platform_api::operation_routes::{signed_in, workspace_of};
use krishiv_platform_api::{ApiRouter, Audit, Caller, HttpError, Method, MountError, RouteEntry};
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{
    ApiError, ConnectionId, ErrorCode, ErrorEnvelope, PlatformId, WorkspaceId,
};
use serde::Deserialize;
use serde_json::Value;
use utoipa::ToSchema;
use uuid::Uuid;

use super::binding::BindingKind;
use super::check::{self, Checked, SecretNames};
use super::object::object_in;
use super::routes::{
    Asked, ConnectionOptions, USER, allowed, changed, connection_of, manifest_of, object,
    put_secrets, reads_all, secrets,
};
use super::tasks::{self, Kind, NewTask, TEST};
use super::{Connections, Need, Right, db_failed, field, internal, store};

/// The kind of connection that has a test.
pub(super) const TESTED: &str = "postgres";

/// The tests that a workspace may begin in a minute.
pub const PER_MINUTE: i64 = 10;

/// The tests of one connection that may wait at once.
pub const WAITING: i64 = 2;

/// What to test in place of what is saved. Nothing of it is saved.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TestConnection {
    /// The options to test with in place of the saved ones. `null` puts an option back to its default. This needs
    /// `MANAGE` on the connection.
    #[serde(default)]
    #[schema(value_type = Option<ConnectionOptions>)]
    pub options: Option<Value>,
    /// The secrets to test with in place of the saved ones: the full name of a secret, on which the caller needs
    /// `READ`. This needs `MANAGE` on the connection.
    #[serde(default)]
    #[schema(value_type = Option<std::collections::BTreeMap<String, Option<String>>>)]
    pub secret_refs: Option<Value>,
}

/// `POST /api/v1/w/{ws}/connections/{con}:test`.
pub static TEST_CONNECTION: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/connections/{con}:test",
    USER,
    Audit::Action(TEST),
)
.phase(2)
.optional_body()
.doc(Doc {
    operation_id: "test_connection",
    summary: "Tests whether the connection reaches its database, signs in and may read, from the platform's data \
              plane. It needs `USE` on the connection, and the caller must be in the workspace. A body tests changes that are not saved, which needs `MANAGE`, \
              and `READ` on the secret when they send it to another place. `read.replica_host` is not tested. The \
              operation's `progress` has `checked_from` and `checks`: each with `name`, `result` (`passed`, `failed` \
              or `not_run`) and, when it failed, `reason`, `message`, `fix` and perhaps `sqlstate`. A workspace may begin 10 \
              tests a minute.",
    request: Some(schema::<TestConnection>),
    answers: &[
        Answer::json(202, "The test's operation.", schema::<Operation>),
        Answer::json(
            400,
            "This kind of connection has no test yet, or a change cannot be used.",
            schema::<ErrorEnvelope>,
        ),
        Answer::json(
            409,
            "The connection has no secret to sign in with, or its secret is gone.",
            schema::<ErrorEnvelope>,
        ),
        Answer::json(
            429,
            "Too many tests; `Retry-After` says when the next one may begin.",
            schema::<ErrorEnvelope>,
        ),
    ],
});

/// The changes to test with; an empty body has none. The text of a refusal does not repeat the body, which may hold
/// a password in the wrong field.
fn asked_changes(body: &Bytes) -> Result<TestConnection, ApiError> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(TestConnection::default());
    }
    object_in(body).map_err(|_| {
        field(
            "body",
            "It must be a JSON object with `options`, `secret_refs`, both or neither.",
        )
    })
}

pub(super) fn too_many(seconds: u32, text: &str) -> ApiError {
    ApiError::new(ErrorCode::RateLimited, text).with_retry_after(seconds)
}

impl Connections {
    async fn test(
        &self,
        asked: &Asked<'_>,
        id: Uuid,
        item: TestConnection,
        reservation: Option<&Reservation>,
    ) -> Result<Response, HttpError> {
        let tx = self
            .begin(asked.caller, asked.workspace_id)
            .await
            .map_err(HttpError)?;
        let mut attempt = Attempt::begin(tx).await?;
        let made = self
            .test_in(attempt.tx(), asked, id, item, reservation)
            .await;
        let id = ConnectionId::from_uuid(id).to_string();
        let on = changed(object(Some(&id), None), &[]);
        let answer = attempt
            .end(
                asked.recorder,
                &TEST_CONNECTION,
                &on,
                made.map_err(HttpError),
            )
            .await?;
        Ok(answer.into_response())
    }

    async fn test_in(
        &self,
        tx: &mut TenantTx,
        asked: &Asked<'_>,
        id: Uuid,
        item: TestConnection,
        reservation: Option<&Reservation>,
    ) -> Result<StoredAnswer, ApiError> {
        let (tenant, caller) = (asked.tenant(), asked.caller);
        let view = self.held_view(tx, caller, asked.workspace_id).await?;
        let row = store::lock(tx, tenant, id).await.map_err(db_failed)?;
        let row = row.ok_or_else(ApiError::not_found)?;
        // Whoever may not see the connection learns nothing else about it.
        match view.connection(row.id, row.owner_id, Need::Use) {
            Right::Hidden => return Err(ApiError::not_found()),
            Right::Denied => {
                return Err(ApiError::new(
                    ErrorCode::PermissionDenied,
                    "This needs USE on the connection.",
                ));
            }
            Right::Allowed => {}
        }
        // An organization admin manages every connection, and reads the operations of a workspace only from inside.
        if !view.uses_workspace() {
            return Err(ApiError::new(
                ErrorCode::PermissionDenied,
                "The result of a test is read in the workspace, so you must be a member of it, or hold a role there. A grant is not enough.",
            ));
        }
        let changes = item.options.is_some() || item.secret_refs.is_some();
        if changes {
            allowed(view.connection(row.id, row.owner_id, Need::Manage))?;
        }
        if row.kind != TESTED {
            return Err(field("kind", "This kind of connection has no test yet."));
        }
        let manifest = manifest_of(&row)?;
        let before = Checked {
            name: row.name.clone(),
            name_key: row.name_key.clone(),
            manifest,
            options: row.options.clone(),
            secrets: SecretNames::new(),
        };
        let new = check::changed(before, None, item.options, item.secret_refs.as_ref())?;
        let mut refs = row.secret_refs.clone();
        put_secrets(tx, tenant, view.as_ref(), &new, &mut refs).await?;
        let filled = manifest
            .secrets
            .iter()
            .filter(|slot| BindingKind::Test.may_have(slot))
            .find_map(|slot| Some((slot.name, *refs.get(slot.name)?)));
        let Some((slot, secret)) = filled else {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                "The connection has no secret to sign in with.",
            ));
        };
        // A secret that the request names was checked where it was put in.
        if manifest.moves_secret(&row.options, &new.options)
            && !new.secrets.contains_key(slot)
            && !reads_all(tx, tenant, view.as_ref(), &[secret]).await?
        {
            // One answer for a secret that is gone, hidden or not readable.
            return Err(ApiError::new(
                ErrorCode::PermissionDenied,
                "This test sends the connection's secret to another place, so it needs READ on it. Name a secret \
                 that you may read in `secret_refs`, or ask someone who may read this one.",
            ));
        }
        let live = secrets(tx, tenant, view.as_ref(), &[secret]).await?;
        let version = store::secret_version(tx, tenant, secret)
            .await
            .map_err(db_failed)?
            .filter(|_| live.contains_key(&secret));
        let Some(secret_version) = version else {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                "The connection's secret is gone. Give the connection another one.",
            ));
        };
        tasks::count_alone(tx, tenant, Kind::TEST)
            .await
            .map_err(db_failed)?;
        if let Some(seconds) = tasks::full_queue(tx, tenant, id, Kind::TEST, WAITING)
            .await
            .map_err(db_failed)?
        {
            return Err(too_many(
                seconds,
                "Two tests of this connection are waiting already.",
            ));
        }
        if let Some(seconds) = tasks::full_minute(tx, tenant, Kind::TEST, PER_MINUTE)
            .await
            .map_err(db_failed)?
        {
            return Err(too_many(
                seconds,
                "The workspace began 10 tests within a minute.",
            ));
        }
        let made = operation::create(
            tx,
            tenant.org_id,
            Scope::Workspace(tenant.workspace_id),
            TEST,
            ResourceRef::of(ConnectionId::from_uuid(id)),
            caller.principal_id,
        )
        .await?;
        let task = NewTask {
            kind: Kind::Test,
            id: made.id.as_uuid(),
            connection: id,
            connection_version: row.version,
            options: &manifest.answered(&new.options, true),
            slot,
            secret,
            secret_version,
            rotates: false,
            by: caller.principal_id,
        };
        tasks::insert(tx, tenant, &task).await.map_err(db_failed)?;
        let (con, op) = (ConnectionId::from_uuid(id).to_string(), made.id.to_string());
        let on = Changed {
            details: &[("operation", &op), ("state", "accepted")],
            ..changed(object(Some(&con), Some(&row.name)), &[])
        };
        asked
            .recorder
            .record(tx, &TEST_CONNECTION, &on)
            .await
            .map_err(|e| e.0)?;
        let body = serde_json::to_value(&made)
            .map_err(|_| internal("the operation cannot be written as JSON".into()))?;
        let ws = WorkspaceId::from_uuid(tenant.workspace_id);
        let answer = StoredAnswer::new(StatusCode::ACCEPTED, body)
            .location(format!("/api/v1/w/{ws}/operations/{op}"));
        idempotency::store_answer(tx, reservation, &answer).await?;
        Ok(answer)
    }
}

/// Mounts [`TEST_CONNECTION`].
pub(super) fn mount<S>(
    router: ApiRouter<S>,
    connections: &Connections,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let connections = connections.clone();
    router.mount(
        &TEST_CONNECTION,
        move |caller: Option<Extension<Caller>>,
              Path((ws, id)): Path<(String, String)>,
              recorder: Recorder,
              IdempotentRequest(reservation): IdempotentRequest,
              body: Bytes| async move {
            let caller = signed_in(caller).map_err(HttpError)?;
            let asked = Asked {
                caller: &caller,
                workspace_id: workspace_of(&ws).map_err(HttpError)?,
                recorder: &recorder,
            };
            let id = connection_of(&id).map_err(HttpError)?;
            let item = asked_changes(&body).map_err(HttpError)?;
            connections
                .test(&asked, id, item, reservation.as_ref())
                .await
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_body_that_is_none_is_refused_without_repeating_it() {
        assert_eq!(
            asked_changes(&Bytes::from_static(b" \n")).ok(),
            Some(TestConnection::default())
        );
        assert_eq!(
            asked_changes(&Bytes::from_static(b"{}")).ok(),
            Some(TestConnection::default())
        );
        for body in [
            "{\"password\":\"hunter2\"}",
            "\"hunter2\"",
            "hunter2",
            "[]",
            "[{\"host\": \"hunter2\"}]",
        ] {
            let refusal = asked_changes(&Bytes::copy_from_slice(body.as_bytes()));
            assert!(
                matches!(&refusal, Err(e) if e.code() == ErrorCode::InvalidRequest
                    && !format!("{e:?}").contains("hunter2")),
                "{refusal:?}"
            );
        }
    }
}
