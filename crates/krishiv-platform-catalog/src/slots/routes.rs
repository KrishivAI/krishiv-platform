// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The routes of the replication slots: list them, watch one that someone else made, stop watching it.
//!
//! Watching records the slot for the monitor to read. No route here opens a session to the source, and nothing here makes
//! or drops a slot: [`super::life`] does.

use axum::Extension;
use axum::body::Bytes;
use axum::extract::{Path, RawQuery};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::idempotency::{self, IdempotentRequest, Reservation, StoredAnswer};
use krishiv_platform_api::openapi::{Answer, Doc, page_of, schema};
use krishiv_platform_api::operation_routes::{no_fields, signed_in, workspace_of};
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Audit, Caller, HttpError, Method, MountError, RouteEntry, page,
};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::records::audit::Object;
use krishiv_platform_types::{
    ApiError, CdcSlotId, ConnectionId, ErrorCode, Page, PipelineId, PlatformId,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use super::monitor::{self, CdcSlotAlert};
use super::store::{self, SlotRow};
use crate::connections::routes::{
    Asked, ListQuery, MANAGER, WS_USER, allowed, changed, connection_of,
};
use crate::connections::store as connections_store;
use crate::connections::{
    Connections, Need, ROUND, ROUNDS, Right, db_failed, field, internal, store_failed,
};
use crate::context::paging::Paging;
use crate::context::store::{Author, Tenant};
use crate::iceberg::store::is_unique_violation;

/// The type that an audit record names a slot by.
const OBJECT: &str = "cdc_slot";

/// The longest name that Postgres gives a replication slot.
const MAX_SLOT_NAME: usize = 63;

/// A replication slot of a source that the platform keeps an eye on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CdcSlot {
    /// Its id.
    #[schema(value_type = String)]
    pub id: CdcSlotId,
    /// The connection of its source.
    #[schema(value_type = String)]
    pub connection_id: ConnectionId,
    /// Its name in the source.
    pub slot_name: String,
    /// `managed` for a slot that the platform made, `watched` for one that someone else made.
    pub origin: String,
    /// Where it is in its life: `creating`, `created`, `active`, `idle`, `lost`, `dropping` or `orphaned`. A slot that
    /// was dropped is not listed.
    pub state: String,
    /// The pipeline that it was made for.
    #[schema(value_type = Option<String>)]
    pub pipeline_id: Option<PipelineId>,
    /// The publication it is read with, when the platform knows it.
    pub publication: Option<String>,
    /// `managed` when the platform made the publication, and drops it with the slot; else `provided`.
    pub publication_mode: Option<String>,
    /// The database of the source that it is in.
    pub database: Option<String>,
    /// The position up to which the source may forget its log, as far as this slot is concerned.
    pub confirmed_lsn: Option<String>,
    /// When the platform lost control of it.
    pub orphaned_at: Option<String>,
    /// Why it is orphaned: `unreachable`, `in_use`, `check_refused` or `not_ours`.
    pub orphan_cause: Option<String>,
    /// For `check_refused`, what differs from the record: `system_identifier`, `database`, `plugin` or `owner`.
    pub orphan_field: Option<String>,
    /// What is wrong with it now.
    pub alerts: Vec<CdcSlotAlert>,
    /// Whether a reader was connected at the last check.
    pub active: Option<bool>,
    /// The bytes of write-ahead log that the source keeps for it.
    pub retained_wal_bytes: Option<i64>,
    /// The bytes that can still be written before the source drops the log that the slot needs.
    pub safe_wal_size: Option<i64>,
    /// The source's limit on the log kept for a slot, in bytes.
    pub wal_bound: Option<i64>,
    /// The bytes of log written per second, from the last checks.
    pub wal_rate: Option<i64>,
    /// What Postgres says of the slot's log: `reserved`, `extended`, `unreserved` or `lost`.
    pub wal_status: Option<String>,
    /// When the slot was last checked.
    pub checked_at: Option<String>,
    /// Why the last check failed, if it did.
    pub last_check_error: Option<String>,
    /// When it was recorded.
    pub created_at: String,
}

impl From<SlotRow> for CdcSlot {
    fn from(row: SlotRow) -> Self {
        let alerts = monitor::alerts(&row, jiff::Timestamp::now());
        Self {
            id: CdcSlotId::from_uuid(row.id),
            connection_id: ConnectionId::from_uuid(row.connection_id),
            slot_name: row.slot_name,
            origin: row.origin,
            state: row.state,
            pipeline_id: row.pipeline_id.map(PipelineId::from_uuid),
            publication: row.publication,
            publication_mode: row.publication_mode,
            database: row.database_name,
            confirmed_lsn: row.confirmed_lsn,
            orphaned_at: row.orphaned_at,
            orphan_cause: row.orphan_cause,
            orphan_field: row.orphan_field,
            alerts,
            active: row.active,
            retained_wal_bytes: row.retained_wal_bytes,
            safe_wal_size: row.safe_wal_size,
            wal_bound: row.wal_bound,
            wal_rate: row.wal_rate,
            wal_status: row.wal_status,
            checked_at: row.checked_at,
            last_check_error: row.last_check_error,
            created_at: row.created_at,
        }
    }
}

/// A slot to watch.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WatchCdcSlot {
    /// The slot's name in the source: 1 to 63 lower-case letters, digits and underscores.
    pub slot_name: String,
}

const LIST_PATH: &str = "/api/v1/w/{ws}/cdc/slots";
const ONE_PATH: &str = "/api/v1/w/{ws}/connections/{con}/slots/{slot}";
const WATCH_PATH: &str = "/api/v1/w/{ws}/connections/{con}/slots";

static LIST_CDC_SLOTS: RouteEntry = RouteEntry::new(
    Method::Get,
    LIST_PATH,
    WS_USER,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["slot_name", "id"])
.doc(Doc {
    operation_id: "list_cdc_slots",
    summary: "Lists the replication slots of the connections that the caller sees, by name.",
    request: None,
    answers: &[Answer::json(200, "The slots.", page_of::<CdcSlot>)],
});

static WATCH_CDC_SLOT: RouteEntry = RouteEntry::new(
    Method::Post,
    WATCH_PATH,
    MANAGER,
    Audit::Action("cdc_slot.watch"),
)
.phase(2)
.doc(Doc {
    operation_id: "watch_cdc_slot",
    summary: "Watches a replication slot that someone else made on the connection's source. The platform reads it and \
              never drops it. Needs MANAGE on the connection.",
    request: Some(schema::<WatchCdcSlot>),
    answers: &[Answer::json(201, "It is watched.", schema::<CdcSlot>)],
});

static UNWATCH_CDC_SLOT: RouteEntry = RouteEntry::new(
    Method::Delete,
    ONE_PATH,
    MANAGER,
    Audit::Action("cdc_slot.unwatch"),
)
.phase(2)
.doc(Doc {
    operation_id: "unwatch_cdc_slot",
    summary: "Stops watching a slot. The slot stays in the source. Refused for a slot that the platform made. Needs \
              MANAGE on the connection.",
    request: None,
    answers: &[Answer::empty(204, "It is no longer watched.")],
});

/// The routes.
pub(crate) fn entries() -> [&'static RouteEntry; 3] {
    [&LIST_CDC_SLOTS, &WATCH_CDC_SLOT, &UNWATCH_CDC_SLOT]
}

fn object<'a>(id: Option<&'a str>, name: Option<&'a str>) -> Object<'a> {
    Object {
        kind: OBJECT,
        id,
        name,
    }
}

/// What an audit record says of a change of the slot `id`.
pub(super) const fn slot_changed<'a>(id: &'a str, name: &'a str) -> Changed<'a> {
    changed(
        Object {
            kind: OBJECT,
            id: Some(id),
            name: Some(name),
        },
        &[],
    )
}

fn checked_name(name: &str) -> Result<(), ApiError> {
    let fits = (1..=MAX_SLOT_NAME).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    if fits {
        Ok(())
    } else {
        Err(field(
            "slot_name",
            "It is 1 to 63 lower-case letters, digits and underscores.",
        ))
    }
}

impl Connections {
    async fn list_slots(
        &self,
        caller: &Caller,
        workspace_id: Uuid,
        paging: &Paging,
    ) -> Result<Page<CdcSlot>, ApiError> {
        let tenant = Tenant {
            org_id: caller.org_id,
            workspace_id,
        };
        let mut tx = self.begin(caller, workspace_id).await?;
        let view = self.view(&mut tx, caller, workspace_id).await?;
        let mut after = paging.after.clone();
        let mut rows: Vec<SlotRow> = Vec::new();
        let mut more = true;
        'rounds: for _ in 0..ROUNDS {
            let round = store::list(&mut tx, tenant, after.as_ref(), ROUND)
                .await
                .map_err(db_failed)?;
            let last = i64::try_from(round.len()).unwrap_or(i64::MAX) < ROUND;
            for row in round {
                let seen = view.connection(row.connection_id, row.connection_owner_id, Need::Use)
                    != Right::Hidden;
                if seen && rows.len() == paging.size {
                    after = rows.last().map(SlotRow::list_position);
                    break 'rounds;
                }
                after = Some(row.list_position());
                if seen {
                    rows.push(row);
                }
            }
            if last {
                more = false;
                break;
            }
        }
        tx.rollback().await.map_err(store_failed)?;
        let items = rows.into_iter().map(CdcSlot::from).collect();
        Ok(match after.filter(|_| more) {
            Some(next) => Page::with_next(items, paging.token(&next)),
            None => Page::last(items),
        })
    }

    /// Locks the connection for a caller who manages it: the rights first and the row second, as for a change of the
    /// connection, so that it is not deleted under this request.
    pub(crate) async fn lock_managed(
        &self,
        tx: &mut TenantTx,
        asked: &Asked<'_>,
        connection_id: Uuid,
    ) -> Result<connections_store::ConnectionRow, ApiError> {
        let view = self.held_view(tx, asked.caller, asked.workspace_id).await?;
        let row = connections_store::lock(tx, asked.tenant(), connection_id)
            .await
            .map_err(db_failed)?
            .ok_or_else(ApiError::not_found)?;
        allowed(view.connection(row.id, row.owner_id, Need::Manage))?;
        Ok(row)
    }

    async fn watch(
        &self,
        asked: &Asked<'_>,
        connection_id: Uuid,
        item: WatchCdcSlot,
        reservation: Option<&Reservation>,
    ) -> Result<Response, HttpError> {
        checked_name(&item.slot_name).map_err(HttpError)?;
        let tx = self
            .begin(asked.caller, asked.workspace_id)
            .await
            .map_err(HttpError)?;
        let mut attempt = Attempt::begin(tx).await?;
        let made = self
            .watch_in(attempt.tx(), asked, connection_id, &item, reservation)
            .await;
        let on = changed(object(None, Some(&item.slot_name)), &[]);
        let answer = attempt
            .end(asked.recorder, &WATCH_CDC_SLOT, &on, made)
            .await?;
        Ok(answer.into_response())
    }

    async fn watch_in(
        &self,
        tx: &mut TenantTx,
        asked: &Asked<'_>,
        connection_id: Uuid,
        item: &WatchCdcSlot,
        reservation: Option<&Reservation>,
    ) -> Result<StoredAnswer, HttpError> {
        let connection = self
            .lock_managed(tx, asked, connection_id)
            .await
            .map_err(HttpError)?;
        if connection.kind != "postgres" {
            return Err(HttpError(field(
                "con",
                "Only a connection of kind postgres has replication slots.",
            )));
        }
        let author = Author {
            org_id: asked.caller.org_id,
            workspace_id: asked.workspace_id,
            principal_id: asked.caller.principal_id,
        };
        let id = store::insert_watched(tx, author, connection_id, &item.slot_name)
            .await
            .map_err(|e| {
                HttpError(if is_unique_violation(&e) {
                    ApiError::new(
                        ErrorCode::Conflict,
                        "This slot is already recorded on the connection.",
                    )
                } else {
                    db_failed(e)
                })
            })?;
        let shown: CdcSlot = store::get(tx, asked.tenant(), id)
            .await
            .map_err(|e| HttpError(db_failed(e)))?
            .ok_or_else(|| HttpError(internal("a new slot is not there".into())))?
            .into();
        let id = shown.id.to_string();
        let on = changed(object(Some(&id), Some(&shown.slot_name)), &[]);
        asked.recorder.record(tx, &WATCH_CDC_SLOT, &on).await?;
        let body = serde_json::to_value(&shown)
            .map_err(|_| HttpError(internal("a slot is not JSON".into())))?;
        let answer = StoredAnswer::new(StatusCode::CREATED, body);
        idempotency::store_answer(tx, reservation, &answer)
            .await
            .map_err(HttpError)?;
        Ok(answer)
    }

    async fn unwatch(
        &self,
        asked: &Asked<'_>,
        connection_id: Uuid,
        id: Uuid,
    ) -> Result<Response, HttpError> {
        let tx = self
            .begin(asked.caller, asked.workspace_id)
            .await
            .map_err(HttpError)?;
        let mut attempt = Attempt::begin(tx).await?;
        let made = self
            .unwatch_in(attempt.tx(), asked, connection_id, id)
            .await;
        let id = CdcSlotId::from_uuid(id).to_string();
        let on = changed(object(Some(&id), None), &[]);
        attempt
            .end(asked.recorder, &UNWATCH_CDC_SLOT, &on, made)
            .await?;
        Ok(StatusCode::NO_CONTENT.into_response())
    }

    async fn unwatch_in(
        &self,
        tx: &mut TenantTx,
        asked: &Asked<'_>,
        connection_id: Uuid,
        id: Uuid,
    ) -> Result<(), HttpError> {
        self.lock_managed(tx, asked, connection_id)
            .await
            .map_err(HttpError)?;
        // A slot of another connection is not found here: the right was checked on the connection in the path.
        let found = store::get(tx, asked.tenant(), id)
            .await
            .map_err(|e| HttpError(db_failed(e)))?
            .filter(|slot| slot.connection_id == connection_id)
            .ok_or_else(|| HttpError(ApiError::not_found()))?;
        if found.origin != "watched" {
            return Err(HttpError(ApiError::new(
                ErrorCode::Conflict,
                "The platform made this slot, so it cannot be only unwatched.",
            )));
        }
        let removed = store::delete_watched(tx, asked.tenant(), id)
            .await
            .map_err(|e| HttpError(db_failed(e)))?;
        if !removed {
            return Err(HttpError(ApiError::not_found()));
        }
        let id = CdcSlotId::from_uuid(id).to_string();
        let on = changed(object(Some(&id), Some(&found.slot_name)), &[]);
        asked.recorder.record(tx, &UNWATCH_CDC_SLOT, &on).await
    }
}

/// Mounts the routes.
pub(crate) fn mount<S>(
    router: ApiRouter<S>,
    connections: &Connections,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let [list, watch, unwatch] = std::array::from_fn(|_| connections.clone());
    router
        .mount(
            &LIST_CDC_SLOTS,
            move |caller: Option<Extension<Caller>>,
                  Path(ws): Path<String>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(query): ApiQuery<ListQuery>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                let filters = page::filters_of(raw.as_deref());
                let paging = Paging::new(filters, query.page_size, query.page_token.as_ref())
                    .map_err(HttpError)?;
                let page = list.list_slots(&caller, ws, &paging).await;
                page.map(ApiJson).map_err(HttpError)
            },
        )?
        .mount(
            &WATCH_CDC_SLOT,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, con)): Path<(String, String)>,
                  recorder: Recorder,
                  IdempotentRequest(reservation): IdempotentRequest,
                  ApiJson(item): ApiJson<WatchCdcSlot>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let asked = Asked {
                    caller: &caller,
                    workspace_id: workspace_of(&ws).map_err(HttpError)?,
                    recorder: &recorder,
                };
                let con = connection_of(&con).map_err(HttpError)?;
                watch.watch(&asked, con, item, reservation.as_ref()).await
            },
        )?
        .mount(
            &UNWATCH_CDC_SLOT,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, con, slot)): Path<(String, String, String)>,
                  recorder: Recorder,
                  body: Bytes| async move {
                no_fields(&body).map_err(HttpError)?;
                let caller = signed_in(caller).map_err(HttpError)?;
                let asked = Asked {
                    caller: &caller,
                    workspace_id: workspace_of(&ws).map_err(HttpError)?,
                    recorder: &recorder,
                };
                let slot = slot
                    .parse::<CdcSlotId>()
                    .map_err(|_| HttpError(ApiError::not_found()))?;
                let con = connection_of(&con).map_err(HttpError)?;
                unwatch.unwatch(&asked, con, slot.as_uuid()).await
            },
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slot_name_is_what_postgres_takes() {
        for name in ["debezium", "krishiv_01", &"a".repeat(MAX_SLOT_NAME)] {
            assert!(checked_name(name).is_ok(), "{name}");
        }
        for name in ["", "Debezium", "a-b", "a b", &"a".repeat(MAX_SLOT_NAME + 1)] {
            assert!(checked_name(name).is_err(), "{name}");
        }
    }
}
