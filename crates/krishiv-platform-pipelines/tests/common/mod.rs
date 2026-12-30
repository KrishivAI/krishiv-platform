// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A workspace with the pipelines routes over it, and people who call them.

use std::error::Error;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::{Extension, Router};
use krishiv_platform_api::access::{AccessCheck, CheckFuture, HoldsCheck, HoldsFuture};
use krishiv_platform_api::denials::Denials;
use krishiv_platform_api::idempotency::Idempotency;
use krishiv_platform_api::lineage::LineageSink;
use krishiv_platform_api::volumes::VolumeReader;
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteEntry, RouteTable};
use krishiv_platform_pipelines::rewrite::SqlParser;
use krishiv_platform_pipelines::seams::{
    Calendar, CopyGraphs, CopySchemas, CopyTargets, Engine, Queue, Runs, SeamFuture, Sources,
    Storage, Tables, Watch,
};
use krishiv_platform_pipelines::storage::StorageUri;
use krishiv_platform_pipelines::{Pipelines, entries, mount};
use krishiv_platform_store::TenantTx;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::clock::SystemClock;
use krishiv_platform_types::{ApiError, PlatformId as _, WorkspaceId};
use serde_json::Value;
use tower::ServiceExt as _;
use uuid::Uuid;

pub(crate) type Fallible<T = ()> = Result<T, Box<dyn Error>>;

/// Every verb on a pipeline.
pub(crate) const ALL: &[&str] = &["read", "write", "manage"];

struct Allow;

impl AccessCheck for Allow {
    fn check<'a>(
        &'a self,
        _caller: &'a Caller,
        _verb: &'static str,
        _resource_kind: &'static str,
        _entry: &'static RouteEntry,
        _params: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        Box::pin(async { Ok(()) })
    }
}

/// A caller who holds these verbs on every pipeline of the workspace.
struct Holds(&'static [&'static str]);

impl HoldsCheck for Holds {
    fn holds<'a>(
        &'a self,
        _caller: &'a Caller,
        verb: &'static str,
        resource_kind: &'static str,
        params: &'a [(String, String)],
    ) -> HoldsFuture<'a> {
        let in_workspace = params
            .iter()
            .any(|(name, value)| name == "ws" && value.starts_with("ws_"));
        let held = in_workspace && resource_kind == "pipeline" && self.0.contains(&verb);
        Box::pin(async move { Ok(held) })
    }
}

/// Managed storage in `s3://managed`, and `s3://team` as the one external location of everybody.
struct Folders {
    managed: bool,
}

impl Storage for Folders {
    fn managed(&self, org: Uuid, workspace: Uuid) -> Result<Option<StorageUri>, ApiError> {
        if !self.managed {
            return Ok(None);
        }
        Ok(StorageUri::parse(&format!("s3://managed/o/{org}/w/{workspace}/_pipelines")).ok())
    }

    fn may_keep<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _caller: &'a Caller,
        _workspace: Uuid,
        folder: &'a StorageUri,
    ) -> SeamFuture<'a, bool> {
        Box::pin(async move { Ok(folder.as_str().starts_with("s3://team/")) })
    }
}

/// The schemas of copies: each has one, `scratch`, and every call is kept.
#[derive(Debug, Default)]
pub(crate) struct Scratch(Mutex<Vec<(&'static str, Uuid)>>);

impl Scratch {
    fn note(&self, what: &'static str, copy: Uuid) -> Vec<String> {
        if let Ok(mut calls) = self.0.lock() {
            calls.push((what, copy));
        }
        vec!["main.scratch".to_owned()]
    }

    /// What was asked so far.
    pub(crate) fn calls(&self) -> Vec<(&'static str, Uuid)> {
        self.0.lock().map(|calls| calls.clone()).unwrap_or_default()
    }
}

impl CopySchemas for Scratch {
    fn drop<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        copy: Uuid,
        _by: Uuid,
    ) -> SeamFuture<'a, Vec<String>> {
        Box::pin(async move { Ok(self.note("drop", copy)) })
    }

    fn restore<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        copy: Uuid,
        _deleted_us: i64,
    ) -> SeamFuture<'a, Vec<String>> {
        Box::pin(async move { Ok(self.note("restore", copy)) })
    }
}

/// One answer of the API.
#[derive(Debug)]
pub(crate) struct Answer {
    pub(crate) status: StatusCode,
    pub(crate) etag: Option<String>,
    pub(crate) location: Option<String>,
    pub(crate) body: Value,
}

impl Answer {
    pub(crate) fn text(&self, field: &str) -> Fallible<String> {
        Ok(self.body[field]
            .as_str()
            .ok_or_else(|| format!("no `{field}` in {}", self.body))?
            .to_owned())
    }

    pub(crate) fn class(&self) -> &str {
        self.body["error"]["class"].as_str().unwrap_or_default()
    }

    pub(crate) fn message(&self) -> &str {
        self.body["error"]["message"].as_str().unwrap_or_default()
    }
}

/// One workspace of one organization.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Workspace {
    pub(crate) org: Uuid,
    pub(crate) ws: Uuid,
}

impl Workspace {
    /// An organization with one workspace.
    pub(crate) async fn make(db: &TestDb, label: &str) -> Fallible<Self> {
        let org = Uuid::now_v7();
        let mut tx = db.store.organization(org).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, $2, $2)")
            .bind(org)
            .bind(label)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Self::beside(db, org, label).await
    }

    /// One more workspace of `org`.
    pub(crate) async fn beside(db: &TestDb, org: Uuid, label: &str) -> Fallible<Self> {
        let ws = Uuid::now_v7();
        let mut tx = db.store.organization(org).await?;
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
            .bind(label)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, $3, $3, $3, 'local')",
        )
        .bind(org)
        .bind(ws)
        .bind(label)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Self { org, ws })
    }

    pub(crate) fn person(&self) -> Caller {
        Caller {
            org_id: self.org,
            principal_id: Uuid::new_v4(),
        }
    }

    /// The path of the workspace's pipelines, with `rest` after it.
    pub(crate) fn path(&self, rest: &str) -> String {
        format!(
            "/api/v1/w/{}/pipelines{rest}",
            WorkspaceId::from_uuid(self.ws)
        )
    }

    /// The rows of a one-column query, read as the workspace.
    pub(crate) async fn texts(&self, db: &TestDb, query: &'static str) -> Fallible<Vec<String>> {
        let mut tx = db.store.workspace(self.org, self.ws).await?;
        let rows = sqlx::query_scalar(query).fetch_all(&mut *tx).await?;
        tx.rollback().await?;
        Ok(rows)
    }
}

/// What a deploy asks: the engine, the sources and the tables.
pub(crate) type Deploys = (Arc<dyn Engine>, Arc<dyn Sources>, Arc<dyn Tables>);

/// What rewrites the graph of a copy, reads its SQL and makes its schemas.
pub(crate) type Copying = (
    Arc<dyn CopyGraphs>,
    Arc<dyn SqlParser>,
    Arc<dyn CopyTargets>,
);

/// The compute, the job queue and the lineage records behind the runs of a test.
pub(crate) type Working = (Arc<dyn Runs>, Arc<dyn Queue>, Arc<dyn LineageSink>);

/// How the routes are put together for one caller.
pub(crate) struct Setup {
    pub(crate) holds: &'static [&'static str],
    pub(crate) managed: bool,
    pub(crate) most_stored: Option<i64>,
    pub(crate) keys: Option<Idempotency>,
    pub(crate) deploys: Option<Deploys>,
    pub(crate) copies: Option<Arc<Scratch>>,
    pub(crate) copying: Option<Copying>,
    pub(crate) runs: Option<Working>,
    pub(crate) calendar: Option<Arc<dyn Calendar>>,
    pub(crate) events: Option<(Arc<dyn Watch>, Arc<dyn VolumeReader>)>,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            holds: &[],
            managed: true,
            most_stored: None,
            keys: None,
            deploys: None,
            copies: None,
            copying: None,
            runs: None,
            calendar: None,
            events: None,
        }
    }
}

/// The pipelines behind the routes.
pub(crate) fn pipelines(db: &TestDb, setup: &Setup) -> Pipelines {
    let mut pipelines = Pipelines::new(
        db.store.clone(),
        Arc::new(Holds(setup.holds)),
        Arc::new(Folders {
            managed: setup.managed,
        }),
    );
    if let Some(bytes) = setup.most_stored {
        pipelines = pipelines.with_most_stored(bytes);
    }
    if let Some((engine, sources, tables)) = &setup.deploys {
        pipelines = pipelines.with_deploy(engine.clone(), sources.clone(), tables.clone());
    }
    if let Some(copies) = &setup.copies {
        pipelines = pipelines.with_copies(copies.clone());
    }
    if let Some((graphs, parser, targets)) = &setup.copying {
        pipelines = pipelines.with_copying(graphs.clone(), parser.clone(), targets.clone());
    }
    if let Some((runs, queue, lineage)) = &setup.runs {
        pipelines = pipelines.with_runs(runs.clone(), queue.clone(), lineage.clone());
    }
    if let Some(calendar) = &setup.calendar {
        pipelines = pipelines.with_calendar(calendar.clone());
    }
    if let Some((watch, volumes)) = &setup.events {
        pipelines = pipelines.with_events(watch.clone(), volumes.clone());
    }
    pipelines
}

/// The routes as `caller` meets them.
pub(crate) fn app(db: &TestDb, caller: Caller, setup: Setup) -> Fallible<Router> {
    let pipelines = pipelines(db, &setup);
    let table = RouteTable::new(entries()).map_err(|problems| format!("{problems:?}"))?;
    let mut router = ApiRouter::new(table, Listener::Public)
        .access(Arc::new(Allow))
        .authenticate(Extension(caller))
        .denials(Denials::new(db.store.clone(), Arc::new(SystemClock)));
    if let Some(keys) = setup.keys {
        router = router.idempotency(keys);
    }
    Ok(mount(router, &pipelines)?.finish((), FrameConfig::default())?)
}

/// The routes for someone who holds `verbs` on every pipeline.
pub(crate) fn app_with(
    db: &TestDb,
    caller: Caller,
    holds: &'static [&'static str],
) -> Fallible<Router> {
    app(
        db,
        caller,
        Setup {
            holds,
            ..Setup::default()
        },
    )
}

/// Sends one call, with these headers.
pub(crate) async fn send_with(
    app: &Router,
    method: &str,
    uri: &str,
    body: Option<&Value>,
    headers: &[(&str, &str)],
) -> Fallible<Answer> {
    let mut request = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let body = match body {
        Some(body) => {
            request = request.header(header::CONTENT_TYPE, "application/json");
            Body::from(body.to_string())
        }
        None => Body::empty(),
    };
    let response = app.clone().oneshot(request.body(body)?).await?;
    let header_of = |name| {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    };
    let (status, etag, location) = (
        response.status(),
        header_of(header::ETAG),
        header_of(header::LOCATION),
    );
    let bytes = axum::body::to_bytes(response.into_body(), 32 << 20).await?;
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)?
    };
    Ok(Answer {
        status,
        etag,
        location,
        body,
    })
}

pub(crate) async fn send(
    app: &Router,
    method: &str,
    uri: &str,
    body: Option<&Value>,
) -> Fallible<Answer> {
    send_with(app, method, uri, body, &[]).await
}

pub(crate) async fn get(app: &Router, uri: &str) -> Fallible<Answer> {
    send(app, "GET", uri, None).await
}
