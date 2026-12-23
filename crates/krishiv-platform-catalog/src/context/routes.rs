// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! The four routes of the context items. A workspace admin writes them and sees all of them, drafts too; every
//! other member sees the published ones whose tables they may all see.

use axum::Extension;
use axum::body::Bytes;
use axum::extract::{Path, RawQuery};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use krishiv_platform_agent::api::{ContextDocument, ContextItem, WriteContextItem};
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::idempotency::{self, IdempotentRequest, Reservation, StoredAnswer};
use krishiv_platform_api::openapi::{Answer, Doc, page_of, schema};
use krishiv_platform_api::operation_routes::{no_fields, signed_in, workspace_of};
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Audit, Caller, Credential, ETag, HttpError, IfMatch, Method,
    MountError, RouteEntry, VersionField, page,
};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::records::audit::{Change, Object, RecordTable};
use krishiv_platform_types::{
    ApiError, ContextItemId, ErrorCode, Page, PageToken, PlatformId, TableId, WorkspaceId,
};
use serde::Deserialize;
use uuid::Uuid;

use super::check::{Checked, checked, kind_of};
use super::paging::Paging;
use super::store::{self, Author, Filter, ItemRow};
use super::{ContextItems, Tables, collect, db_failed, field, internal, load_tables, store_failed};
use crate::iceberg::store::is_unique_violation;

const WS_USER: Credential = Credential::Needs {
    verb: "use",
    resource_kind: "workspace",
};
const WS_ADMIN: Credential = Credential::Needs {
    verb: "manage",
    resource_kind: "workspace",
};

/// Lists the context items.
pub static LIST_CONTEXT_ITEMS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/context",
    WS_USER,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["name", "id"])
.doc(Doc {
    operation_id: "list_context_items",
    summary: "Lists the workspace's context items: all of them for a workspace admin, and for any other member \
              the published ones whose tables they may all see. A page can hold fewer items than asked for, or \
              none, and still name a next page.",
    request: None,
    answers: &[Answer::json(200, "The context items.", page_of::<ContextItem>)],
});

/// Writes a new context item.
pub static CREATE_CONTEXT_ITEM: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/context",
    WS_ADMIN,
    Audit::Action("context_item.create"),
)
.phase(2)
.doc(Doc {
    operation_id: "create_context_item",
    summary: "Adds a context item: a business term, how two tables join, or a verified query. It is a draft \
              unless `published` is true. The tables it names must exist; their columns are not checked.",
    request: Some(schema::<WriteContextItem>),
    answers: &[Answer::json(201, "The context item.", schema::<ContextItem>)],
});

/// Replaces a context item.
pub static UPDATE_CONTEXT_ITEM: RouteEntry = RouteEntry::new(
    Method::Put,
    "/api/v1/w/{ws}/context/{item}",
    WS_ADMIN,
    Audit::Action("context_item.update"),
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "update_context_item",
    summary: "Replaces a context item. Its kind cannot change.",
    request: Some(schema::<WriteContextItem>),
    answers: &[Answer::json(
        200,
        "The context item.",
        schema::<ContextItem>,
    )],
});

/// Deletes a context item.
pub static DELETE_CONTEXT_ITEM: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/w/{ws}/context/{item}",
    WS_ADMIN,
    Audit::Action("context_item.delete"),
)
.phase(2)
.doc(Doc {
    operation_id: "delete_context_item",
    summary: "Deletes a context item.",
    request: None,
    answers: &[Answer::empty(204, "It is deleted.")],
});

/// The entries of this module.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![
        &LIST_CONTEXT_ITEMS,
        &CREATE_CONTEXT_ITEM,
        &UPDATE_CONTEXT_ITEM,
        &DELETE_CONTEXT_ITEM,
    ]
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    page_size: Option<u32>,
    page_token: Option<PageToken>,
}

/// What the API says about one item.
fn answered(row: ItemRow) -> ContextItem {
    ContextItem {
        id: ContextItemId::from_uuid(row.id),
        name: row.name,
        document: row.document,
        source: row.source,
        tables: row.tables.into_iter().map(TableId::from_uuid).collect(),
        published: row.published,
        version: row.version,
    }
}

fn body_of(item: &ContextItem) -> Result<serde_json::Value, ApiError> {
    serde_json::to_value(item).map_err(|_| internal("a context item is not JSON".into()))
}

/// An item's id in a path: a text that is no such id names nothing.
fn item_of(text: &str) -> Result<Uuid, ApiError> {
    text.parse::<ContextItemId>()
        .map(|id| id.as_uuid())
        .map_err(|_| ApiError::not_found())
}

fn version_of(row: &ItemRow) -> Result<u64, ApiError> {
    u64::try_from(row.version).map_err(|_| internal("a version is below zero".into()))
}

/// Every table that `new` names and `old` did not must be there. An item keeps naming a table that was dropped
/// since, so that it can still be edited or made a draft.
async fn tables_exist(
    tx: &mut TenantTx,
    new: &Checked,
    old: Option<&ItemRow>,
) -> Result<(), ApiError> {
    let known = old.map_or(&[][..], |row| &row.tables);
    let added = || new.tables.iter().filter(|id| !known.contains(id));
    let mut tables = Tables::new();
    load_tables(tx, &mut tables, added().copied()).await?;
    match added().find(|id| tables.get(id).and_then(Option::as_ref).is_none()) {
        Some(id) => Err(field(
            if new.kind == "relationship" {
                "document"
            } else {
                "tables"
            },
            &format!("There is no table {}.", TableId::from_uuid(*id)),
        )),
        None => Ok(()),
    }
}

/// The unique index's refusal is `409`; any other error is ours.
fn write_failed(error: sqlx::Error, new: &Checked) -> ApiError {
    if is_unique_violation(&error) {
        return ApiError::new(
            ErrorCode::Conflict,
            format!(
                "The workspace already has a context item of this kind named \"{}\".",
                new.name
            ),
        );
    }
    db_failed(error)
}

/// What an edit changed, as its record tells it.
struct Edit {
    fields: Vec<(&'static str, String, String)>,
    document: bool,
}

impl Edit {
    fn of(old: &ItemRow, new: &ItemRow) -> Self {
        let tables = |row: &ItemRow| {
            let ids: Vec<String> = row
                .tables
                .iter()
                .map(|id| TableId::from_uuid(*id).to_string())
                .collect();
            ids.join(", ")
        };
        let mut fields = vec![
            ("name", old.name.clone(), new.name.clone()),
            ("source", old.source.clone(), new.source.clone()),
            ("tables", tables(old), tables(new)),
            (
                "published",
                old.published.to_string(),
                new.published.to_string(),
            ),
        ];
        fields.retain(|(_, before, after)| before != after);
        Self {
            fields,
            document: old.document != new.document,
        }
    }

    fn is_empty(&self) -> bool {
        self.fields.is_empty() && !self.document
    }

    fn changes(&self) -> Vec<Change<'_>> {
        self.fields
            .iter()
            .map(|(name, before, after)| Change {
                field: name,
                before: Some(before),
                after: Some(after),
                secret: false,
            })
            .collect()
    }

    /// The document's text stays out of the record: it can be long and can quote data.
    const fn details(&self) -> &'static [(&'static str, &'static str)] {
        if self.document {
            &[("document", "changed")]
        } else {
            &[]
        }
    }
}

fn object<'a>(id: Option<&'a str>, name: Option<&'a str>) -> Object<'a> {
    Object {
        kind: ContextItemId::KIND.name,
        id,
        name,
    }
}

const fn changed<'a>(
    object: Object<'a>,
    changes: &'a [Change<'a>],
    details: &'a [(&'a str, &'a str)],
) -> Changed<'a> {
    Changed {
        table: RecordTable::Workspace,
        object,
        changes,
        details,
        compute_id: None,
    }
}

impl ContextItems {
    async fn list(
        &self,
        caller: &Caller,
        ws: &str,
        paging: &Paging,
    ) -> Result<Page<ContextItem>, ApiError> {
        let workspace_id = workspace_of(ws)?;
        let place = [("ws".to_owned(), ws.to_owned())];
        let admin = self
            .holds
            .holds(caller, "manage", "workspace", &place)
            .await?;
        let view = if admin {
            None
        } else {
            Some(self.view(caller, workspace_id).await?)
        };
        let mut tx = self.begin(caller, workspace_id).await?;
        let filter = Filter {
            published: !admin,
            after: paging.after.clone(),
            ..Filter::default()
        };
        let found = collect(&mut tx, filter, view.as_deref(), paging.size, &|_| true).await?;
        tx.rollback().await.map_err(store_failed)?;
        let items = found.rows.into_iter().map(answered).collect();
        Ok(match &found.next {
            Some(next) => Page::with_next(items, paging.token(next)),
            None => Page::last(items),
        })
    }

    async fn create(
        &self,
        caller: &Caller,
        workspace_id: Uuid,
        item: WriteContextItem,
        (recorder, reservation): (&Recorder, Option<&Reservation>),
    ) -> Result<Response, HttpError> {
        let new = checked(item).map_err(HttpError)?;
        let tx = self.begin(caller, workspace_id).await.map_err(HttpError)?;
        let mut attempt = Attempt::begin(tx).await?;
        let made = create_in(
            attempt.tx(),
            caller,
            workspace_id,
            &new,
            (recorder, reservation),
        )
        .await;
        let on = changed(object(None, Some(&new.name)), &[], &[]);
        let answer = attempt
            .end(recorder, &CREATE_CONTEXT_ITEM, &on, made)
            .await?;
        Ok(answer.into_response())
    }

    async fn update(
        &self,
        caller: &Caller,
        (workspace_id, id): (Uuid, Uuid),
        item: WriteContextItem,
        if_match: &IfMatch,
        recorder: &Recorder,
    ) -> Result<Response, HttpError> {
        let new = checked(item).map_err(HttpError)?;
        let tx = self.begin(caller, workspace_id).await.map_err(HttpError)?;
        let mut attempt = Attempt::begin(tx).await?;
        let made = update_in(attempt.tx(), id, &new, if_match, recorder).await;
        let id = ContextItemId::from_uuid(id).to_string();
        let on = changed(object(Some(&id), Some(&new.name)), &[], &[]);
        let row = attempt
            .end(recorder, &UPDATE_CONTEXT_ITEM, &on, made)
            .await?;
        let tag = ETag(version_of(&row).map_err(HttpError)?);
        Ok((tag, ApiJson(answered(row))).into_response())
    }

    async fn delete(
        &self,
        caller: &Caller,
        (workspace_id, id): (Uuid, Uuid),
        if_match: &IfMatch,
        recorder: &Recorder,
    ) -> Result<StatusCode, HttpError> {
        let tx = self.begin(caller, workspace_id).await.map_err(HttpError)?;
        let mut attempt = Attempt::begin(tx).await?;
        let made = delete_in(attempt.tx(), id, if_match, recorder).await;
        let id = ContextItemId::from_uuid(id).to_string();
        let on = changed(object(Some(&id), None), &[], &[]);
        attempt
            .end(recorder, &DELETE_CONTEXT_ITEM, &on, made)
            .await?;
        Ok(StatusCode::NO_CONTENT)
    }
}

async fn create_in(
    tx: &mut TenantTx,
    caller: &Caller,
    workspace_id: Uuid,
    new: &Checked,
    (recorder, reservation): (&Recorder, Option<&Reservation>),
) -> Result<StoredAnswer, HttpError> {
    tables_exist(tx, new, None).await.map_err(HttpError)?;
    let author = Author {
        org_id: caller.org_id,
        workspace_id,
        principal_id: caller.principal_id,
    };
    let row = store::insert(tx, author, new)
        .await
        .map_err(|e| HttpError(write_failed(e, new)))?;
    let tag = ETag(version_of(&row).map_err(HttpError)?).text();
    let item = answered(row);
    let id = item.id.to_string();
    let on = changed(object(Some(&id), Some(&item.name)), &[], &[]);
    recorder.record(tx, &CREATE_CONTEXT_ITEM, &on).await?;
    let ws = WorkspaceId::from_uuid(workspace_id);
    let answer = StoredAnswer::new(StatusCode::CREATED, body_of(&item).map_err(HttpError)?)
        .location(format!("/api/v1/w/{ws}/context/{id}"))
        .etag(tag);
    idempotency::store_answer(tx, reservation, &answer)
        .await
        .map_err(HttpError)?;
    Ok(answer)
}

/// The item, locked, at the version the caller names.
async fn locked(tx: &mut TenantTx, id: Uuid, if_match: &IfMatch) -> Result<ItemRow, HttpError> {
    let row = store::lock(tx, id)
        .await
        .map_err(|e| HttpError(db_failed(e)))?
        .ok_or_else(|| HttpError(ApiError::not_found()))?;
    if_match.check(version_of(&row).map_err(HttpError)?)?;
    Ok(row)
}

/// Replaces the item `id` in `tx` and records it, as `PUT /w/{ws}/context/{item}` does.
pub(crate) async fn update_in(
    tx: &mut TenantTx,
    id: Uuid,
    new: &Checked,
    if_match: &IfMatch,
    recorder: &Recorder,
) -> Result<ItemRow, HttpError> {
    let old = locked(tx, id, if_match).await?;
    if kind_of(&old.document) != new.kind {
        return Err(HttpError(field(
            "document",
            "An item's kind cannot change. Delete this item and add another.",
        )));
    }
    tables_exist(tx, new, Some(&old)).await.map_err(HttpError)?;
    let document: ContextDocument = serde_json::from_str(&new.document)
        .map_err(|_| HttpError(internal("a checked document is not JSON".into())))?;
    let next = ItemRow {
        id: old.id,
        name: new.name.clone(),
        name_key: new.name_key.clone(),
        document,
        source: new.source.clone(),
        tables: new.tables.clone(),
        published: new.published,
        version: old.version,
    };
    let edit = Edit::of(&old, &next);
    if edit.is_empty() {
        return Ok(old);
    }
    let row = store::update(tx, id, new)
        .await
        .map_err(|e| HttpError(write_failed(e, new)))?;
    let id = ContextItemId::from_uuid(id).to_string();
    let changes = edit.changes();
    let on = changed(object(Some(&id), Some(&row.name)), &changes, edit.details());
    recorder.record(tx, &UPDATE_CONTEXT_ITEM, &on).await?;
    Ok(row)
}

/// Removes the item `id` in `tx` and records it, as `DELETE /w/{ws}/context/{item}` does.
pub(crate) async fn delete_in(
    tx: &mut TenantTx,
    id: Uuid,
    if_match: &IfMatch,
    recorder: &Recorder,
) -> Result<(), HttpError> {
    let old = locked(tx, id, if_match).await?;
    store::delete(tx, id)
        .await
        .map_err(|e| HttpError(db_failed(e)))?;
    let id = ContextItemId::from_uuid(id).to_string();
    let on = changed(object(Some(&id), Some(&old.name)), &[], &[]);
    recorder.record(tx, &DELETE_CONTEXT_ITEM, &on).await
}

/// Mounts the four routes.
///
/// # Errors
/// [`MountError`] when a route cannot be mounted.
pub fn mount_context<S>(
    router: ApiRouter<S>,
    items: &ContextItems,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let (list, create, update, delete) =
        (items.clone(), items.clone(), items.clone(), items.clone());
    router
        .mount(
            &LIST_CONTEXT_ITEMS,
            move |caller: Option<Extension<Caller>>,
                  Path(ws): Path<String>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(query): ApiQuery<ListQuery>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let filters = page::filters_of(raw.as_deref());
                let paging = Paging::new(filters, query.page_size, query.page_token.as_ref())
                    .map_err(HttpError)?;
                let page = list.list(&caller, &ws, &paging).await;
                page.map(ApiJson).map_err(HttpError)
            },
        )?
        .mount(
            &CREATE_CONTEXT_ITEM,
            move |caller: Option<Extension<Caller>>,
                  Path(ws): Path<String>,
                  recorder: Recorder,
                  IdempotentRequest(reservation): IdempotentRequest,
                  ApiJson(item): ApiJson<WriteContextItem>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                create
                    .create(&caller, ws, item, (&recorder, reservation.as_ref()))
                    .await
            },
        )?
        .mount(
            &UPDATE_CONTEXT_ITEM,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, id)): Path<(String, String)>,
                  recorder: Recorder,
                  if_match: IfMatch,
                  ApiJson(item): ApiJson<WriteContextItem>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let place = (
                    workspace_of(&ws).map_err(HttpError)?,
                    item_of(&id).map_err(HttpError)?,
                );
                update
                    .update(&caller, place, item, &if_match, &recorder)
                    .await
            },
        )?
        .mount(
            &DELETE_CONTEXT_ITEM,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, id)): Path<(String, String)>,
                  recorder: Recorder,
                  if_match: IfMatch,
                  body: Bytes| async move {
                no_fields(&body).map_err(HttpError)?;
                let caller = signed_in(caller).map_err(HttpError)?;
                let place = (
                    workspace_of(&ws).map_err(HttpError)?,
                    item_of(&id).map_err(HttpError)?,
                );
                delete.delete(&caller, place, &if_match, &recorder).await
            },
        )
}
