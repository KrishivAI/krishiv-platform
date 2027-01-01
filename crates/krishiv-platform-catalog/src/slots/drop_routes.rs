// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a person does about an orphaned slot: ask for its drop again, or say that they dropped it themselves.
//!
//! Both repeat the slot's name, need `MANAGE` on the connection, and take the connection's lock before the slot's. A
//! deploy takes them in the same order, so after a deploy has taken the record away these answer `404`.

use axum::Extension;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::idempotency::{IdempotentRequest, Reservation, StoredAnswer};
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::operation::Operation;
use krishiv_platform_api::operation_routes::{signed_in, workspace_of};
use krishiv_platform_api::{
    ApiJson, ApiRouter, Audit, Caller, HttpError, Method, MountError, RouteEntry,
};
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{
    ApiError, CdcSlotId, ConnectionId, ErrorCode, ErrorEnvelope, PlatformId,
};
use serde::Deserialize;
use utoipa::ToSchema;
use uuid::Uuid;

use super::life::{self, DROP_KIND, LifeRow, SLOT_ORPHANED};
use super::routes::slot_changed;
use super::setup_check::{accepted, follower, no_worker};
use super::{life_store, store};
use crate::connections::routes::{Asked, WS_USER};
use crate::connections::store::ConnectionRow;
use crate::connections::{Connections, db_failed, field};

/// The slot that the caller means, by its name.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ConfirmCdcSlot {
    /// The slot's name, typed again.
    pub slot_name: String,
}

static DROP_CDC_SLOT: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/cdc/slots/{slot}:drop",
    WS_USER,
    Audit::Action(DROP_KIND),
)
.phase(2)
.doc(Doc {
    operation_id: "drop_cdc_slot",
    summary: "Drops an orphaned replication slot on its source, and the publication if the platform made it. It is \
              left alone when it is not the one that was recorded, or while a reader holds it. Needs MANAGE on the \
              connection.",
    request: Some(schema::<ConfirmCdcSlot>),
    answers: &[
        Answer::json(202, "The drop is asked for.", schema::<Operation>),
        Answer::json(
            409,
            "The slot is not orphaned, a drop of it runs, or nothing here can drop it.",
            schema::<ErrorEnvelope>,
        ),
    ],
});

static MARK_CDC_SLOT_HANDLED: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/cdc/slots/{slot}:mark-handled",
    WS_USER,
    Audit::Action("cdc_slot.mark_handled"),
)
.phase(2)
.doc(Doc {
    operation_id: "mark_cdc_slot_handled",
    summary: "Says that an orphaned slot was dropped by hand. The platform forgets it and does not look at the source: \
              a slot that is still there keeps the source's log. Needs MANAGE on the connection.",
    request: Some(schema::<ConfirmCdcSlot>),
    answers: &[
        Answer::empty(204, "It is forgotten."),
        Answer::json(409, "The slot is not orphaned.", schema::<ErrorEnvelope>),
    ],
});

/// The routes.
pub(crate) fn entries() -> [&'static RouteEntry; 2] {
    [&DROP_CDC_SLOT, &MARK_CDC_SLOT_HANDLED]
}

fn not_now(message: &str) -> ApiError {
    ApiError::new(ErrorCode::Conflict, message)
}

/// The refusal of a drop that could hit a slot of someone else.
fn by_hand(why: &str) -> ApiError {
    not_now(why).with_class(SLOT_ORPHANED, None).with_hint(
        "Look at the slot on the source, drop it there if it is yours, then mark it as handled.",
    )
}

impl Connections {
    /// The orphaned slot `id` and its connection, both locked, for a caller who manages the connection.
    async fn orphan(
        &self,
        tx: &mut TenantTx,
        asked: &Asked<'_>,
        id: Uuid,
        item: &ConfirmCdcSlot,
    ) -> Result<(ConnectionRow, LifeRow), ApiError> {
        let at = asked.tenant();
        let seen = store::get(tx, at, id)
            .await
            .map_err(db_failed)?
            .ok_or_else(ApiError::not_found)?;
        let connection = self.lock_managed(tx, asked, seen.connection_id).await?;
        let row = life_store::lock(tx, at, id)
            .await
            .map_err(db_failed)?
            .ok_or_else(ApiError::not_found)?;
        if row.state != "orphaned" {
            return Err(not_now("This slot is not orphaned."));
        }
        if row.slot_name != item.slot_name {
            return Err(field("slot_name", "It is not the name of this slot."));
        }
        Ok((connection, row))
    }

    async fn drop_slot(
        &self,
        asked: &Asked<'_>,
        id: Uuid,
        item: &ConfirmCdcSlot,
        reservation: Option<&Reservation>,
    ) -> Result<Response, HttpError> {
        let tx = self
            .begin(asked.caller, asked.workspace_id)
            .await
            .map_err(HttpError)?;
        let mut attempt = Attempt::begin(tx).await?;
        let made = self
            .drop_slot_in(attempt.tx(), asked, id, item, reservation)
            .await;
        let shown = CdcSlotId::from_uuid(id).to_string();
        let on = slot_changed(&shown, &item.slot_name);
        let answer = attempt
            .end(asked.recorder, &DROP_CDC_SLOT, &on, made)
            .await?;
        Ok(answer.into_response())
    }

    async fn drop_slot_in(
        &self,
        tx: &mut TenantTx,
        asked: &Asked<'_>,
        id: Uuid,
        item: &ConfirmCdcSlot,
        reservation: Option<&Reservation>,
    ) -> Result<StoredAnswer, HttpError> {
        let (connection, row) = self.orphan(tx, asked, id, item).await.map_err(HttpError)?;
        if row.drop_task_id.is_some() {
            return Err(HttpError(not_now("A drop of this slot is running.")));
        }
        if row.orphan_cause.as_deref() == Some("not_ours") {
            return Err(HttpError(by_hand(
                "The platform did not make what has this name on the source.",
            )));
        }
        follower(&connection).map_err(HttpError)?;
        if !self.tasks().ready() {
            return Err(HttpError(no_worker()));
        }
        let by = asked.caller.principal_id;
        let operation = life::ask_drop(tx, self.tasks(), asked.tenant(), &row, by)
            .await
            .map_err(HttpError)?
            .ok_or_else(|| {
                HttpError(by_hand(
                    "The platform does not know on which server it made this slot.",
                ))
            })?;
        let shown = CdcSlotId::from_uuid(id).to_string();
        let started = operation.id.to_string();
        let details = [("operation", started.as_str()), ("state", "accepted")];
        let on = Changed {
            details: &details,
            ..slot_changed(&shown, &row.slot_name)
        };
        asked.recorder.record(tx, &DROP_CDC_SLOT, &on).await?;
        accepted(tx, asked.workspace_id, &operation, reservation).await
    }

    async fn mark_handled(
        &self,
        asked: &Asked<'_>,
        id: Uuid,
        item: &ConfirmCdcSlot,
    ) -> Result<Response, HttpError> {
        let tx = self
            .begin(asked.caller, asked.workspace_id)
            .await
            .map_err(HttpError)?;
        let mut attempt = Attempt::begin(tx).await?;
        let made = self.mark_handled_in(attempt.tx(), asked, id, item).await;
        let shown = CdcSlotId::from_uuid(id).to_string();
        let on = slot_changed(&shown, &item.slot_name);
        attempt
            .end(asked.recorder, &MARK_CDC_SLOT_HANDLED, &on, made)
            .await?;
        Ok(StatusCode::NO_CONTENT.into_response())
    }

    async fn mark_handled_in(
        &self,
        tx: &mut TenantTx,
        asked: &Asked<'_>,
        id: Uuid,
        item: &ConfirmCdcSlot,
    ) -> Result<(), HttpError> {
        let (_, row) = self.orphan(tx, asked, id, item).await.map_err(HttpError)?;
        life::forget(tx, asked.tenant(), &row)
            .await
            .map_err(HttpError)?;
        let shown = CdcSlotId::from_uuid(id).to_string();
        let connection = ConnectionId::from_uuid(row.connection_id).to_string();
        let details = [
            ("connection_id", connection.as_str()),
            ("database", row.database_name.as_deref().unwrap_or_default()),
            (
                "confirmed_lsn",
                row.confirmed_lsn.as_deref().unwrap_or_default(),
            ),
        ];
        let on = Changed {
            details: &details,
            ..slot_changed(&shown, &row.slot_name)
        };
        asked.recorder.record(tx, &MARK_CDC_SLOT_HANDLED, &on).await
    }
}

fn slot_of(text: &str) -> Result<Uuid, HttpError> {
    text.parse::<CdcSlotId>()
        .map(|id| id.as_uuid())
        .map_err(|_| HttpError(ApiError::not_found()))
}

/// Mounts the routes.
pub(crate) fn mount<S>(
    router: ApiRouter<S>,
    connections: &Connections,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let [dropped, handled] = std::array::from_fn(|_| connections.clone());
    router
        .mount(
            &DROP_CDC_SLOT,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, slot)): Path<(String, String)>,
                  recorder: Recorder,
                  IdempotentRequest(reservation): IdempotentRequest,
                  ApiJson(item): ApiJson<ConfirmCdcSlot>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let asked = Asked {
                    caller: &caller,
                    workspace_id: workspace_of(&ws).map_err(HttpError)?,
                    recorder: &recorder,
                };
                let slot = slot_of(&slot)?;
                dropped
                    .drop_slot(&asked, slot, &item, reservation.as_ref())
                    .await
            },
        )?
        .mount(
            &MARK_CDC_SLOT_HANDLED,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, slot)): Path<(String, String)>,
                  recorder: Recorder,
                  ApiJson(item): ApiJson<ConfirmCdcSlot>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let asked = Asked {
                    caller: &caller,
                    workspace_id: workspace_of(&ws).map_err(HttpError)?,
                    recorder: &recorder,
                };
                handled.mark_handled(&asked, slot_of(&slot)?, &item).await
            },
        )
}
