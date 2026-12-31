// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The test plug-in: a workspace's notes. It adds what a [`Plugin`] can: a table, routes, audit actions, an
//! event, a parameter's kind and work.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::Extension;
use axum::extract::Path;
use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::audited::{Changed, Recorder};
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::{
    ApiJson, ApiRouter, Audit, Caller, Credential, HttpError, Method, MountError, RouteEntry,
    store_error,
};
use krishiv_platform_store::plugin::{PluginSchema, PluginTable, Purge};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::records::audit::{Object, RecordTable};
use krishiv_platform_store::restore::{Rule, TableRule};
use krishiv_platform_store::{CrossOrgTx, Store, StoreError};
use krishiv_platform_types::events::EventDef;
use krishiv_platform_types::{
    ApiError, AuditAction, AuditRecords, ErrorCode, PlatformId as _, WorkspaceId,
};
use platformd::PublicState;
use platformd::ext::Plugin;
use serde::{Deserialize, Serialize};
use sqlx::migrate::Migrator;
use uuid::Uuid;

use crate::people::{self, SYNC_PERSON, TestPerson};

/// The plug-in's table.
pub(crate) const TABLE: &str = "ext_test_notes";
/// The action a written note is recorded with.
pub(crate) const SET: &str = "test_note.set";

static MIGRATOR: Migrator = sqlx::migrate!("tests/plugin/migrations");

const USE: Credential = Credential::Needs {
    verb: "use",
    resource_kind: "workspace",
};

/// A note.
#[derive(Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct TestNote {
    /// Its text, 1 to 200 characters.
    text: String,
}

/// A workspace's notes.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct TestNotes {
    /// Their texts, in order.
    texts: Vec<String>,
}

/// `GET /api/v1/w/{ws}/test-notes`.
pub(crate) static LIST_NOTES: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/test-notes",
    USE,
    Audit::ReadNotRecorded,
)
.doc(Doc {
    operation_id: "list_test_notes",
    summary: "The workspace's notes.",
    request: None,
    answers: &[Answer::json(200, "The notes.", schema::<TestNotes>)],
});

/// `PUT /api/v1/w/{ws}/test-notes/{note}`.
pub(crate) static SET_NOTE: RouteEntry = RouteEntry::new(
    Method::Put,
    "/api/v1/w/{ws}/test-notes/{note}",
    USE,
    Audit::Action(SET),
)
.doc(Doc {
    operation_id: "set_test_note",
    summary: "Writes a note.",
    request: Some(schema::<TestNote>),
    answers: &[Answer::json(200, "The note.", schema::<TestNote>)],
});

/// The plug-in.
#[derive(Default)]
pub(crate) struct Notes {
    /// Whether the work of this one has run.
    pub(crate) counted: Arc<AtomicBool>,
}

impl Plugin for Notes {
    fn name(&self) -> &'static str {
        "test"
    }

    fn schema(&self) -> Option<PluginSchema> {
        const TABLES: &[PluginTable] = &[PluginTable {
            rule: TableRule::new(TABLE, Rule::Delete).restore(&["DELETE FROM ext_test_notes"]),
            purge: Purge::Rows,
        }];
        Some(PluginSchema {
            name: self.name(),
            migrator: &MIGRATOR,
            tables: TABLES,
        })
    }

    fn entries(&self) -> Vec<&'static RouteEntry> {
        vec![&LIST_NOTES, &SET_NOTE, &SYNC_PERSON]
    }

    fn mount(
        &self,
        router: ApiRouter<PublicState>,
        store: &Store,
    ) -> Result<ApiRouter<PublicState>, MountError> {
        let (reads, writes, people) = (store.clone(), store.clone(), store.clone());
        router
            .mount(
                &LIST_NOTES,
                move |caller: Option<Extension<Caller>>, Path(ws): Path<String>| async move {
                    list(&reads, caller, &ws).await
                },
            )?
            .mount(
                &SET_NOTE,
                move |caller: Option<Extension<Caller>>,
                      Path((ws, note)): Path<(String, String)>,
                      recorder: Recorder,
                      ApiJson(body): ApiJson<TestNote>| async move {
                    set(&writes, caller, (&ws, &note), &recorder, body).await
                },
            )?
            .mount(
                &SYNC_PERSON,
                move |caller: Option<Extension<Caller>>,
                      recorder: Recorder,
                      ApiJson(body): ApiJson<TestPerson>| async move {
                    people::sync(&people, caller, &recorder, body).await
                },
            )
    }

    fn work(&self, _: &Store) -> Vec<Arc<dyn Work>> {
        vec![Arc::new(Count(Arc::clone(&self.counted)))]
    }

    fn audit_actions(&self) -> &'static [AuditAction] {
        const ACTIONS: &[AuditAction] = &[
            AuditAction {
                action: SET,
                operations: &["set_test_note"],
                audited_read: false,
                changes: &[],
                records: AuditRecords::One,
            },
            people::ACTION,
        ];
        ACTIONS
    }

    fn events(&self) -> &'static [EventDef] {
        &[EventDef {
            name: "test_note.opened",
            beacon: true,
            props: &[],
        }]
    }

    fn object_params(&self) -> &'static [(&'static str, &'static str)] {
        &[("note", "test_note")]
    }
}

fn not_found() -> ApiError {
    ApiError::new(ErrorCode::NotFound, "There is nothing here.")
}

fn at(caller: Option<Extension<Caller>>, ws: &str) -> Result<(Caller, Uuid), HttpError> {
    let Some(Extension(caller)) = caller else {
        return Err(HttpError(ApiError::new(
            ErrorCode::Unauthenticated,
            "Sign in to continue.",
        )));
    };
    let ws: WorkspaceId = ws.parse().map_err(|_| HttpError(not_found()))?;
    Ok((caller, ws.as_uuid()))
}

fn sql(error: sqlx::Error) -> HttpError {
    HttpError(store_error(error.into()))
}

async fn list(
    store: &Store,
    caller: Option<Extension<Caller>>,
    ws: &str,
) -> Result<ApiJson<TestNotes>, HttpError> {
    let (caller, ws) = at(caller, ws)?;
    let mut tx = store
        .workspace(caller.org_id, ws)
        .await
        .map_err(store_error)?;
    // No condition on the workspace: the table's policy alone keeps the others' rows out.
    let texts = sqlx::query_scalar("SELECT text FROM ext_test_notes ORDER BY text")
        .fetch_all(&mut *tx)
        .await
        .map_err(sql)?;
    Ok(ApiJson(TestNotes { texts }))
}

async fn set(
    store: &Store,
    caller: Option<Extension<Caller>>,
    (ws, note): (&str, &str),
    recorder: &Recorder,
    body: TestNote,
) -> Result<ApiJson<TestNote>, HttpError> {
    let (caller, ws) = at(caller, ws)?;
    let note = Uuid::parse_str(note).map_err(|_| HttpError(not_found()))?;
    let mut tx = store
        .workspace(caller.org_id, ws)
        .await
        .map_err(store_error)?;
    sqlx::query(
        "INSERT INTO ext_test_notes (org_id, workspace_id, id, text) VALUES ($1, $2, $3, $4) \
         ON CONFLICT (org_id, workspace_id, id) DO UPDATE SET text = EXCLUDED.text",
    )
    .bind(caller.org_id)
    .bind(ws)
    .bind(note)
    .bind(&body.text)
    .execute(&mut *tx)
    .await
    .map_err(sql)?;
    let id = note.to_string();
    let changed = Changed {
        table: RecordTable::Workspace,
        object: Object {
            kind: "test_note",
            id: Some(&id),
            name: None,
        },
        changes: &[],
        details: &[],
        compute_id: None,
    };
    recorder.record(&mut tx, &SET_NOTE, &changed).await?;
    tx.commit().await.map_err(store_error)?;
    Ok(ApiJson(body))
}

/// Reads the notes of every organization.
struct Count(Arc<AtomicBool>);

impl Work for Count {
    fn name(&self) -> &'static str {
        "test.count"
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_hours(1)
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        _: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(async move {
            sqlx::query("SELECT count(*) FROM ext_test_notes")
                .execute(&mut **tx)
                .await?;
            self.0.store(true, Ordering::Relaxed);
            Ok(Step::Done)
        })
    }
}
