// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `POST /api/v1/w/{ws}/connections/{con}:rotate`: a new password for a connection, which is tried before it is kept.
//! The data plane signs in with it as a test of the connection does ([`super::external`]), and only a test that
//! passes makes it the secret's value ([`super::rotation`]). Until then every reader gets the old one.
//!
//! It needs `MANAGE` on the connection and on the secret, as a rotation of the secret itself does, and the caller to
//! be in the workspace, whose operations only its members read.

use axum::Extension;
use axum::body::Bytes;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::idempotency::StoredAnswer;
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::operation::{self, Operation, ResourceRef, Scope};
use krishiv_platform_api::operation_routes::{signed_in, workspace_of};
use krishiv_platform_api::{
    ApiRouter, Audit, Caller, HttpError, IfMatch, Method, MountError, RouteEntry, VersionField,
};
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{
    ApiError, ConnectionId, ErrorCode, ErrorEnvelope, PlatformId, Secret, WorkspaceId,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use super::binding::BindingKind;
use super::object::object_in;
use super::rotation::{self, NewValue, SealingKey};
use super::routes::{Asked, MANAGER, changed, connection_of, manifest_of, object};
use super::tasks::{self, Kind, NewTask, ROTATE, SECRET_UNAVAILABLE};
use super::test_route::{PER_MINUTE, TESTED, WAITING, too_many};
use super::{Connections, Right, RightsView, db_failed, field, internal, store_failed};
use crate::api::secrets::{SECRET_TOO_LARGE, VALUE_MAX_BYTES};
use crate::api::securable::securables;
use crate::api::wire::SecurableKind;

/// How often a rotation starts over because the organization's key was replaced meanwhile.
const TRIES: usize = 4;

/// The most other connections that an answer names.
const MOST_NAMED: usize = 20;

/// The new password.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RotateConnection {
    /// The new password, at most 64 KiB. It must be the user's password in the database already, or the rotation
    /// fails.
    pub value: Secret,
}

/// A rotation that began.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct RotationStarted {
    /// The rotation's operation.
    #[serde(flatten)]
    pub operation: Operation,
    /// The other connections with the same secret that the caller manages, by name, at most 20 of them. They get the
    /// new password too, and it is not tested for them. Connections that the caller does not manage may have the secret
    /// as well; the answer does not say so.
    pub shared_with: Vec<String>,
}

/// `POST /api/v1/w/{ws}/connections/{con}:rotate`.
pub static ROTATE_CONNECTION: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/connections/{con}:rotate",
    MANAGER,
    Audit::Action(ROTATE),
)
.phase(2)
.versioned(VersionField::Version)
.needs_version()
.secret_request()
.doc(Doc {
    operation_id: "rotate_connection",
    summary: "Replaces the password of the connection's secret, when a test of the connection passes with the new \
              one. Until then, and when the test does not pass, the old password stays in use. It needs `MANAGE` on \
              the connection and on its secret, and to be a member of the workspace or hold a role there; a grant of \
              `USE` on the workspace is not enough. Every connection with the same secret gets the new password and \
              is not tested with it; the answer names those that the caller manages. The \
              password for replication is not rotated here. A repeat while the rotation has not ended is `409`. The \
              operation's `progress` is the one of a test, and a rotation counts as one of the 10 tests that a \
              workspace may begin a minute.",
    request: Some(schema::<RotateConnection>),
    answers: &[
        Answer::json(202, "The rotation's operation.", schema::<RotationStarted>),
        Answer::json(
            400,
            "This kind of connection has no test yet, the value is empty, or `If-Match` is missing or `*`.",
            schema::<ErrorEnvelope>,
        ),
        Answer::json(
            409,
            "The connection has no secret to sign in with, its secret is gone or not a generic one, the \
             connection has the same secret for replication too, or a rotation of the secret has not ended.",
            schema::<ErrorEnvelope>,
        ),
        Answer::json(412, "The connection was changed since the version in `If-Match`.", schema::<ErrorEnvelope>),
        Answer::json(413, "`KRISHIV_SECRET_TOO_LARGE`: the value is past 64 KiB.", schema::<ErrorEnvelope>),
        Answer::json(429, "Too many tests; `Retry-After` says when the next one may begin.", schema::<ErrorEnvelope>),
        Answer::json(503, "`KRISHIV_CONNECTION_SECRET_UNAVAILABLE`: no value can be stored now.", schema::<ErrorEnvelope>),
    ],
});

/// The new password. The text of a refusal does not repeat the body.
fn asked_value(body: &Bytes) -> Result<Secret, ApiError> {
    let asked: RotateConnection = object_in(body).map_err(|_| {
        field(
            "body",
            "It must be a JSON object with the new password in `value`, and nothing else.",
        )
    })?;
    match asked.value.expose().len() {
        0 => Err(field("value", "It must not be empty.")),
        len if len > VALUE_MAX_BYTES => {
            Err(ApiError::payload_too_large().with_class(SECRET_TOO_LARGE, None))
        }
        _ => Ok(asked.value),
    }
}

fn conflict(text: &str) -> ApiError {
    ApiError::new(ErrorCode::Conflict, text)
}

fn no_key(text: &str) -> ApiError {
    ApiError::new(ErrorCode::Unavailable, text).with_class(SECRET_UNAVAILABLE, None)
}

impl Connections {
    async fn rotate(
        &self,
        asked: &Asked<'_>,
        id: Uuid,
        value: &Secret,
        if_match: &IfMatch,
    ) -> Result<Response, HttpError> {
        let con = ConnectionId::from_uuid(id).to_string();
        let on = changed(object(Some(&con), None), &[]);
        let mut key: Option<Box<dyn SealingKey>> = None;
        for _ in 0..TRIES {
            let tx = self
                .begin(asked.caller, asked.workspace_id)
                .await
                .map_err(HttpError)?;
            let mut attempt = Attempt::begin(tx).await?;
            let made = self
                .rotate_in(attempt.tx(), asked, id, (key.as_deref(), value), if_match)
                .await;
            if let Some(made) = made.transpose() {
                let answer = attempt
                    .end(asked.recorder, &ROTATE_CONNECTION, &on, made)
                    .await?;
                return Ok(answer.into_response());
            }
            // The key takes transactions of its own; this one did nothing that is kept.
            drop(attempt);
            key = match self.new_key(asked.caller.org_id).await {
                Ok(key) => Some(key),
                Err(error) => return Err(self.not_begun(asked, &on, error).await),
            };
        }
        let error = no_key("The organization's key was replaced again and again. Try again.");
        Err(self.not_begun(asked, &on, error).await)
    }

    async fn new_key(&self, org_id: Uuid) -> Result<Box<dyn SealingKey>, ApiError> {
        let secrets = self
            .secrets
            .as_ref()
            .ok_or_else(|| no_key("This install has no secrets store to keep a password in."))?;
        secrets.key(org_id).await
    }

    /// Records a rotation that failed between two transactions, and returns the refusal.
    async fn not_begun(&self, asked: &Asked<'_>, on: &Changed<'_>, error: ApiError) -> HttpError {
        let tx = match self.begin(asked.caller, asked.workspace_id).await {
            Ok(tx) => tx,
            Err(error) => return HttpError(error),
        };
        match Attempt::begin(tx).await {
            Ok(attempt) => {
                attempt
                    .failed(asked.recorder, &ROTATE_CONNECTION, on, HttpError(error))
                    .await
            }
            Err(error) => error,
        }
    }

    /// Begins the rotation. `None`: everything about the request is right, and it needs a key, or a newer one.
    async fn rotate_in(
        &self,
        tx: &mut TenantTx,
        asked: &Asked<'_>,
        id: Uuid,
        (key, value): (Option<&dyn SealingKey>, &Secret),
        if_match: &IfMatch,
    ) -> Result<Option<StoredAnswer>, HttpError> {
        let (row, view) = self.locked(tx, asked, id, if_match).await?;
        let tenant = asked.tenant();
        // An organization admin manages every connection, and reads the operations of a workspace only from inside.
        if !view.uses_workspace() {
            return Err(HttpError(ApiError::new(
                ErrorCode::PermissionDenied,
                "The result of a rotation is read in the workspace, so you must be a member of it or hold a role there.",
            )));
        }
        if row.kind != TESTED {
            return Err(HttpError(field(
                "kind",
                "This kind of connection has no test yet, so its password cannot be rotated here.",
            )));
        }
        let manifest = manifest_of(&row).map_err(HttpError)?;
        let filled = manifest
            .secrets
            .iter()
            .filter(|slot| BindingKind::Test.may_have(slot))
            .find_map(|slot| Some((slot.name, *row.secret_refs.get(slot.name)?)));
        let Some((slot, secret)) = filled else {
            return Err(HttpError(conflict(
                "The connection has no secret to sign in with.",
            )));
        };
        may_rotate(tx, view.as_ref(), secret)
            .await
            .map_err(HttpError)?;
        let twice = |(name, held): (&String, &Uuid)| name.as_str() != slot && *held == secret;
        if row.secret_refs.iter().any(twice) {
            return Err(HttpError(conflict(
                "The connection has the same secret for replication too, and that password would change without a \
                 test. Give each its own secret.",
            )));
        }
        let failed = |e| HttpError(db_failed(e));
        // From here on no other rotation of the secret begins, nor does one end.
        let kind = rotation::lock_kind(tx, tenant, secret)
            .await
            .map_err(failed)?;
        if kind.as_deref() != Some("generic") {
            return Err(HttpError(conflict(
                "The connection's secret is not a generic one. Give the connection another one.",
            )));
        }
        if rotation::is_open(tx, tenant, secret)
            .await
            .map_err(failed)?
        {
            return Err(HttpError(conflict(
                "A rotation of the connection's secret has not ended yet.",
            )));
        }
        tasks::count_alone(tx, tenant, Kind::TEST)
            .await
            .map_err(failed)?;
        let full = tasks::full_queue(tx, tenant, id, Kind::TEST, WAITING)
            .await
            .map_err(failed)?;
        if let Some(seconds) = full {
            return Err(HttpError(too_many(
                seconds,
                "Two tests of this connection are waiting already.",
            )));
        }
        let full = tasks::full_minute(tx, tenant, Kind::TEST, PER_MINUTE)
            .await
            .map_err(failed)?;
        if let Some(seconds) = full {
            return Err(HttpError(too_many(
                seconds,
                "The workspace began 10 tests within a minute.",
            )));
        }
        let Some(key) = key else { return Ok(None) };
        let by = asked.caller.principal_id;
        let new = NewValue {
            workspace_id: tenant.workspace_id,
            secret,
            by,
            value,
        };
        let Some(secret_version) = key.store(tx, new).await.map_err(HttpError)? else {
            return Ok(None);
        };
        let made = operation::create(
            tx,
            tenant.org_id,
            Scope::Workspace(tenant.workspace_id),
            ROTATE,
            ResourceRef::of(ConnectionId::from_uuid(id)),
            by,
        )
        .await
        .map_err(HttpError)?;
        let task = NewTask {
            kind: Kind::Test,
            id: made.id.as_uuid(),
            connection: id,
            connection_version: row.version,
            options: &manifest.answered(&row.options, true),
            slot,
            secret,
            secret_version,
            rotates: true,
            by,
        };
        tasks::insert(tx, tenant, &task).await.map_err(failed)?;
        let (con, op) = (ConnectionId::from_uuid(id).to_string(), made.id.to_string());
        let (held, version) = (secret.to_string(), secret_version.to_string());
        let on = Changed {
            details: &[
                ("operation", &op),
                ("state", "accepted"),
                ("slot", slot),
                ("secret", &held),
                ("secret_version", &version),
            ],
            ..changed(object(Some(&con), Some(&row.name)), &[])
        };
        asked.recorder.record(tx, &ROTATE_CONNECTION, &on).await?;
        let shared_with = rotation::also_with(tx, tenant, view.as_ref(), (secret, id), MOST_NAMED)
            .await
            .map_err(failed)?;
        let started = RotationStarted {
            operation: made,
            shared_with,
        };
        let body = serde_json::to_value(&started)
            .map_err(|_| HttpError(internal("the operation cannot be written as JSON".into())))?;
        let ws = WorkspaceId::from_uuid(tenant.workspace_id);
        Ok(Some(
            StoredAnswer::new(StatusCode::ACCEPTED, body)
                .location(format!("/api/v1/w/{ws}/operations/{op}")),
        ))
    }
}

/// Refuses a caller who may not rotate the secret itself. Whoever manages the connection learns that it has a secret,
/// and no more of one that they do not see.
async fn may_rotate(
    tx: &mut TenantTx,
    view: &dyn RightsView,
    secret: Uuid,
) -> Result<(), ApiError> {
    let found = securables(tx, SecurableKind::Secret, &[secret], jiff::Timestamp::now())
        .await
        .map_err(store_failed)?;
    let Some(there) = found.get(&secret).filter(|s| s.in_trash.is_none()) else {
        return Err(conflict(
            "The connection's secret is gone. Give the connection another one.",
        ));
    };
    if view.may_rotate(&there.path) == Right::Allowed {
        Ok(())
    } else {
        Err(ApiError::new(
            ErrorCode::PermissionDenied,
            "This needs MANAGE on the connection's secret.",
        ))
    }
}

/// Mounts [`ROTATE_CONNECTION`].
pub(super) fn mount<S>(
    router: ApiRouter<S>,
    connections: &Connections,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let connections = connections.clone();
    router.mount(
        &ROTATE_CONNECTION,
        move |caller: Option<Extension<Caller>>,
              Path((ws, id)): Path<(String, String)>,
              recorder: Recorder,
              if_match: IfMatch,
              body: Bytes| async move {
            let caller = signed_in(caller).map_err(HttpError)?;
            let asked = Asked {
                caller: &caller,
                workspace_id: workspace_of(&ws).map_err(HttpError)?,
                recorder: &recorder,
            };
            // The version says where the password goes: to the host that the caller saw.
            if !if_match.is_present() {
                return Err(HttpError(
                    ApiError::new(
                        ErrorCode::InvalidRequest,
                        "A rotation of a connection's password needs `If-Match`.",
                    )
                    .with_hint("Send the `ETag` of the connection as you read it."),
                ));
            }
            let id = connection_of(&id).map_err(HttpError)?;
            let value = asked_value(&body).map_err(HttpError)?;
            connections.rotate(&asked, id, &value, &if_match).await
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_body_that_cannot_be_used_is_refused_without_repeating_it() {
        for body in [
            "hunter2",
            "\"hunter2\"",
            "{\"password\":\"hunter2\"}",
            "{\"value\":[\"hunter2\"]}",
            "[\"hunter2\"]",
            "{\"value\":\"hunter2\",\"slot\":\"replication_password\"}",
            "{\"value\":\"\"}",
        ] {
            let refusal = asked_value(&Bytes::copy_from_slice(body.as_bytes()));
            assert!(
                matches!(&refusal, Err(e) if e.code() == ErrorCode::InvalidRequest
                    && !format!("{e:?}").contains("hunter2")),
                "{refusal:?}"
            );
        }
    }

    #[test]
    fn a_value_may_have_64_kib() {
        let of = |len: usize| {
            let body = serde_json::json!({ "value": "v".repeat(len) }).to_string();
            asked_value(&Bytes::from(body))
        };
        assert!(of(VALUE_MAX_BYTES).is_ok());
        let refusal = of(VALUE_MAX_BYTES.saturating_add(1));
        assert!(
            matches!(&refusal, Err(e) if e.class() == Some(SECRET_TOO_LARGE)),
            "{refusal:?}"
        );
    }
}
