// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `GET .../connections/{con}/sessions`: who has the connection's sessions now, for whoever wonders why it is busy.

use axum::Extension;
use axum::extract::{Path, RawQuery};
use krishiv_platform_api::openapi::{Answer, Doc, page_of};
use krishiv_platform_api::operation_routes::{signed_in, workspace_of};
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Audit, Caller, HttpError, Method, MountError, RouteEntry, page,
    time_text,
};
use krishiv_platform_types::{ApiError, ComputeId, Page, PlatformId};
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

use super::routes::{ListQuery, MANAGER, allowed, connection_of};
use super::tasks::{self, Kind};
use super::{Connections, Need, db_failed, store, store_failed};
use crate::context::paging::Paging;
use crate::context::store::{Position, Tenant};

/// Some sessions of a connection that are in use, or were a moment ago.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct ConnectionSession {
    /// Tells it from the others.
    pub id: String,
    /// The compute that has them; `null` for the platform's own.
    pub compute: Option<String>,
    /// What they are for: `check` (a test of the connection), `listing` (the schemas and tables of a catalog) or `read`
    /// (a query that reads a table in place).
    pub kind: String,
    /// How many of the connection's sessions they count for.
    pub slots: u32,
    /// When they were given out.
    #[schema(value_type = String, format = DateTime)]
    pub granted_at: String,
}

/// `GET /api/v1/w/{ws}/connections/{con}/sessions`.
pub(crate) static CONNECTION_SESSIONS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/connections/{con}/sessions",
    MANAGER,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["granted_at", "id"])
.doc(Doc {
    operation_id: "list_connection_sessions",
    summary: "What has the connection's sessions now, the oldest first. Needs `MANAGE` on the connection. A session \
              whose end nobody told counts until 10 seconds after its deadline.",
    request: None,
    answers: &[Answer::json(
        200,
        "The sessions.",
        page_of::<ConnectionSession>,
    )],
});

/// When and as what a task got its session. The text sorts as the time does.
fn position(id: Uuid, at: i64) -> Position {
    Position {
        name_key: format!("{at:020}"),
        id,
    }
}

impl Connections {
    async fn sessions(
        &self,
        caller: &Caller,
        workspace_id: Uuid,
        id: Uuid,
        paging: &Paging,
    ) -> Result<Page<ConnectionSession>, ApiError> {
        let tenant = Tenant {
            org_id: caller.org_id,
            workspace_id,
        };
        let mut tx = self.begin(caller, workspace_id).await?;
        let view = self.view(&mut tx, caller, workspace_id).await?;
        let row = store::get(&mut tx, tenant, id)
            .await
            .map_err(db_failed)?
            .ok_or_else(ApiError::hidden)?;
        allowed(view.connection(row.id, row.owner_id, Need::Manage))?;
        let held = tasks::held(&mut tx, tenant, id).await.map_err(db_failed)?;
        tx.rollback().await.map_err(store_failed)?;
        let after = |p: &Position| {
            let from = paging.after.as_ref();
            from.is_none_or(|a| (&p.name_key, p.id) > (&a.name_key, a.id))
        };
        let mut rest = held
            .into_iter()
            .map(|task| (position(task.id, task.claimed_at), task))
            .filter(|(at, _)| after(at));
        let (mut items, mut last) = (Vec::new(), None);
        for (at, task) in rest.by_ref().take(paging.size) {
            items.push(ConnectionSession {
                id: task.id.to_string(),
                compute: task
                    .compute
                    .map(|compute| ComputeId::from_uuid(compute).to_string()),
                kind: if task.kind == Kind::TEST {
                    "check".to_owned()
                } else {
                    task.kind
                },
                slots: 1,
                granted_at: time_text(task.claimed_at)?,
            });
            last = Some(at);
        }
        Ok(match last.filter(|_| rest.next().is_some()) {
            Some(last) => Page::with_next(items, paging.token(&last)),
            None => Page::last(items),
        })
    }
}

pub(super) fn mount<S>(
    router: ApiRouter<S>,
    connections: &Connections,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let connections = connections.clone();
    router.mount(
        &CONNECTION_SESSIONS,
        move |caller: Option<Extension<Caller>>,
              Path((ws, id)): Path<(String, String)>,
              RawQuery(raw): RawQuery,
              ApiQuery(query): ApiQuery<ListQuery>| async move {
            let caller = signed_in(caller).map_err(HttpError)?;
            let ws = workspace_of(&ws).map_err(HttpError)?;
            let id = connection_of(&id).map_err(HttpError)?;
            let filters = page::filters_of(raw.as_deref());
            let paging = Paging::new(filters, query.page_size, query.page_token.as_ref())
                .map_err(HttpError)?;
            let page = connections.sessions(&caller, ws, id, &paging).await;
            page.map(ApiJson).map_err(HttpError)
        },
    )
}
