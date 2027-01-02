// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The relay's HTTP side: a notebook, its download and one person's stored outputs.
//!
//! Every request carries a ticket as `Authorization: Bearer …`. A session cookie is taken off before anything looks at
//! the request. The order of the checks is fixed: the ticket, the origin, the file of the path, the right, the
//! parameters, and only then is a body read.
//!
//! The origin: a ticket that a signed-in browser asked for works only on a page of the console. Browsers leave `Origin`
//! out of a same-origin `GET`, so such a read shows `Sec-Fetch-Site: same-origin` instead, which a page cannot set. A
//! ticket that a personal token asked for needs no origin, and the console's is the only one it may have.
//!
//! The service holds a fixed amount of notebook content at a time, with a part of it for each person, and further
//! requests wait for their turn. A body has its share before it arrives, so a slow one holds the share until the frame's
//! deadline. That deadline covers the whole upload: the program sets it for a save of [`MAX_OPENED_BYTES`]. How many
//! connections there are, and how slowly one may read its answer, is for the program to limit too.

use std::sync::Arc;
use std::time::SystemTime;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{MatchedPath, Path, Query, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, header};
use axum::middleware::{Next, from_fn, from_fn_with_state};
use axum::response::{IntoResponse as _, Response};
use axum::routing::get;
use krishiv_notebook_format::{CellId, CellKey, CellRun, Document};
use krishiv_platform_http::{FrameConfig, HttpError, RouteSlot, frame};
use krishiv_platform_types::{ApiError, ErrorCode, FileId, PlatformId as _};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::budget::{Budget, Share};
use crate::condition::version as version_tag;
use crate::{
    CellOutputs, EmbeddedOutputs, KernelOrder, MAX_BODY_BYTES, MAX_CELL_BYTES, MAX_NOTEBOOK_BYTES,
    MAX_OPENED_BYTES, NotebookError, NotebookFiles, NotebookView, Right, Subject, Ticket,
    TicketError, TicketKeys, VersionName, WriteCondition, clear_output, clear_outputs,
    read_outputs, refusal, saved_bytes, write_sql_output,
};

/// The route of a notebook.
const FILE: &str = "/k/notebooks/{file}";

/// The media type of a notebook file.
const NOTEBOOK_TYPE: &str = "application/x-ipynb+json";

const FETCH_SITE: HeaderName = HeaderName::from_static("sec-fetch-site");

/// The settings of the [`service`].
#[derive(Clone, Debug)]
pub struct ServiceConfig {
    /// The console's origin, as a browser writes it: `https://console.example.com`.
    pub console_origin: HeaderValue,
    /// The frame around every request. Its allowed origins are replaced by the console's.
    pub frame: FrameConfig,
}

struct Relay {
    files: Arc<dyn NotebookFiles>,
    keys: Arc<TicketKeys>,
    console: HeaderValue,
    budget: Budget,
}

type Shared = State<Arc<Relay>>;

/// The routes below `/k/notebooks/`, with the platform's error envelope around them.
pub fn service(
    files: Arc<dyn NotebookFiles>,
    keys: Arc<TicketKeys>,
    config: ServiceConfig,
) -> Router {
    let ServiceConfig {
        console_origin,
        frame: mut framed,
    } = config;
    framed.allowed_origins = vec![console_origin.clone()];
    let relay = Arc::new(Relay {
        files,
        keys,
        console: console_origin,
        budget: Budget::new(),
    });
    Router::new()
        .route(FILE, get(read).put(save))
        .route(
            "/k/notebooks/{file}/outputs",
            get(outputs).put(write_output).delete(clear),
        )
        .route_layer(from_fn(record_route))
        .with_state(relay)
        .layer(from_fn_with_state(framed, frame))
        .layer(from_fn(without_cookie))
}

/// Takes the session cookie off: the relay shares the console's origin and must never use, log or pass it on.
async fn without_cookie(mut request: Request, next: Next) -> Response {
    request.headers_mut().remove(header::COOKIE);
    next.run(request).await
}

/// Tells the frame the route's template, for its logs and counts.
async fn record_route(request: Request, next: Next) -> Response {
    let extensions = request.extensions();
    if let (Some(slot), Some(matched)) = (
        extensions.get::<RouteSlot>(),
        extensions.get::<MatchedPath>(),
    ) {
        // The router has one route for a segment and for the same segment with an action.
        if matched.as_str() == FILE && request.uri().path().ends_with(":download") {
            slot.set("/k/notebooks/{file}:download");
        } else {
            slot.set(matched.as_str());
        }
    }
    next.run(request).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadQuery {
    version: Option<String>,
    #[serde(default)]
    embedded_outputs: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DownloadQuery {
    version: Option<String>,
    outputs: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CellQuery {
    cell: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoQuery {}

async fn read(
    State(relay): Shared,
    Path(name): Path<String>,
    request: Request,
) -> Result<Response, HttpError> {
    let (parts, _) = request.into_parts();
    match name.split_once(':') {
        None => Ok(relay.view(&parts, &name).await?),
        Some((file, "download")) => Ok(relay.download(&parts, file).await?),
        Some(_) => Err(ApiError::not_found().into()),
    }
}

async fn save(
    State(relay): Shared,
    Path(file): Path<String>,
    request: Request,
) -> Result<Response, HttpError> {
    let (parts, body) = request.into_parts();
    Ok(relay.save(&parts, &file, body).await?)
}

async fn outputs(
    State(relay): Shared,
    Path(file): Path<String>,
    request: Request,
) -> Result<Response, HttpError> {
    let (parts, _) = request.into_parts();
    Ok(relay.outputs(&parts, &file).await?)
}

async fn write_output(
    State(relay): Shared,
    Path(file): Path<String>,
    request: Request,
) -> Result<Response, HttpError> {
    let (parts, body) = request.into_parts();
    Ok(relay.write_output(&parts, &file, body).await?)
}

async fn clear(
    State(relay): Shared,
    Path(file): Path<String>,
    request: Request,
) -> Result<Response, HttpError> {
    let (parts, _) = request.into_parts();
    Ok(relay.clear(&parts, &file).await?)
}

impl Relay {
    async fn view(&self, parts: &Parts, file: &str) -> Result<Response, ApiError> {
        let ticket = self.admit(parts, file)?;
        let query: ReadQuery = query(parts)?;
        let version = named(query.version.as_deref())?;
        let embedded = if query.embedded_outputs {
            EmbeddedOutputs::Shown
        } else {
            EmbeddedOutputs::LeftOut
        };
        let mut held = self.reserve(&ticket, MAX_OPENED_BYTES).await?;
        let opened = self
            .files
            .open(&ticket, &version, MAX_OPENED_BYTES)
            .await
            .map_err(refusal::files)?;
        held.shrink(opened.bytes.len());
        let saves = self.files.saves();
        let bytes = blocking(held, move || {
            NotebookView::new(opened.place, opened.version, &opened.bytes, embedded)
                .map_err(|e| refusal::notebook(&e))
                .and_then(|mut view| {
                    if !saves {
                        view.without_saving();
                    }
                    encoded(&view)
                })
        })
        .await?;
        Ok(json_bytes(bytes))
    }

    async fn download(&self, parts: &Parts, file: &str) -> Result<Response, ApiError> {
        let ticket = self.admit(parts, file)?;
        let query: DownloadQuery = query(parts)?;
        let version = named(query.version.as_deref())?;
        let mine = match query.outputs.as_deref() {
            None => false,
            Some("mine") => true,
            Some(_) => return Err(invalid("`outputs` is `mine` or left out.")),
        };
        let kept = if mine { kept_bytes() } else { 0 };
        let mut held = self.reserve(&ticket, MAX_OPENED_BYTES + kept).await?;
        let opened = self
            .files
            .open(&ticket, &version, MAX_OPENED_BYTES)
            .await
            .map_err(refusal::files)?;
        held.shrink(opened.bytes.len() + kept);
        let runs = if mine {
            let store = self.files.outputs(&ticket).await.map_err(refusal::files)?;
            read_outputs(&*store, None)
                .await
                .map_err(refusal::outputs)?
        } else {
            CellOutputs::default()
        };
        let bytes = blocking(held, move || {
            downloaded(&opened.bytes, runs).map_err(|e| refusal::notebook(&e))
        })
        .await?;
        let headers = [
            (header::CONTENT_TYPE, NOTEBOOK_TYPE),
            (header::CONTENT_DISPOSITION, "attachment"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ];
        Ok((headers, bytes).into_response())
    }

    async fn save(&self, parts: &Parts, file: &str, body: Body) -> Result<Response, ApiError> {
        let ticket = self.admit(parts, file)?;
        if ticket.right != Right::Edit {
            return Err(denied("A save needs a ticket to edit."));
        }
        let NoQuery {} = query(parts)?;
        let base = single(&parts.headers, &header::IF_MATCH)?
            .and_then(|tag| version_tag(tag).ok())
            .ok_or_else(|| {
                invalid(
                    "A save takes `If-Match` with the version token of the notebook it changes.",
                )
            })?;
        let size = announced(&parts.headers, MAX_OPENED_BYTES, refusal::save_too_large)?;
        let held = self.reserve(&ticket, size).await?;
        let body = received(body, size, refusal::save_too_large).await?;
        let (held, bytes) = blocking_held(held, move || {
            saved_bytes(&body).map_err(|e| refusal::notebook(&e))
        })
        .await?;
        let token = self
            .files
            .save(&ticket, &base, bytes)
            .await
            .map_err(refusal::files)?;
        drop(held);
        answer(&json!({ "version_token": token }))
    }

    async fn outputs(&self, parts: &Parts, file: &str) -> Result<Response, ApiError> {
        let ticket = self.admit(parts, file)?;
        let cell = cell(query::<CellQuery>(parts)?)?;
        let size = if cell.is_some() {
            MAX_BODY_BYTES
        } else {
            kept_bytes()
        };
        let held = self.reserve(&ticket, size).await?;
        let store = self.files.outputs(&ticket).await.map_err(refusal::files)?;
        let found = read_outputs(&*store, cell.as_ref())
            .await
            .map_err(refusal::outputs)?;
        Ok(json_bytes(blocking(held, move || encoded(&found)).await?))
    }

    async fn write_output(
        &self,
        parts: &Parts,
        file: &str,
        body: Body,
    ) -> Result<Response, ApiError> {
        let ticket = self.admit(parts, file)?;
        // With a kernel it is the kernel's output, and that comes from the kernel and never from a page.
        if ticket.right != Right::Run || ticket.kernel.is_some() {
            return Err(denied(
                "A write of an output needs a ticket to run, without a kernel.",
            ));
        }
        let cell = cell(query::<CellQuery>(parts)?)?
            .ok_or_else(|| invalid("A write of an output names its `cell`."))?;
        let condition = WriteCondition::parse(
            single(&parts.headers, &header::IF_MATCH)?,
            single(&parts.headers, &header::IF_NONE_MATCH)?,
        )
        .map_err(|e| invalid(&format!("Not a condition: {e}.")))?;
        let too_large = || refusal::outputs(crate::OutputError::BodyTooLarge.into());
        let size = announced(&parts.headers, MAX_BODY_BYTES, too_large)?;
        let _held = self.reserve(&ticket, size).await?;
        let body = received(body, size, too_large).await?;
        let store = self.files.outputs(&ticket).await.map_err(refusal::files)?;
        let version = write_sql_output(&*store, &cell, &body, &condition)
            .await
            .map_err(refusal::outputs)?;
        answer(&json!({ "object_version": version }))
    }

    async fn clear(&self, parts: &Parts, file: &str) -> Result<Response, ApiError> {
        let ticket = self.admit(parts, file)?;
        let cell = cell(query::<CellQuery>(parts)?)?;
        // One object is read at a time.
        let _held = self.reserve(&ticket, MAX_BODY_BYTES).await?;
        let store = self.files.outputs(&ticket).await.map_err(refusal::files)?;
        let ended = |cell: &CellId, order: &KernelOrder| self.files.ended(&ticket, cell, order);
        let refused = match cell {
            Some(cell) => clear_output(&*store, &cell, &ended)
                .await
                .map(|()| Vec::new()),
            None => clear_outputs(&*store, &ended).await,
        }
        .map_err(refusal::outputs)?;
        let refused: Vec<&str> = refused.iter().map(CellId::as_str).collect();
        answer(&json!({ "refused_cells": refused }))
    }

    /// The request's ticket, if it is for this file and may be used from where the request comes.
    fn admit(&self, parts: &Parts, file: &str) -> Result<Ticket, ApiError> {
        let ticket = bearer(&parts.headers)
            .ok_or(TicketError::Form)
            .and_then(|token| self.keys.verify(token, SystemTime::now()))
            .map_err(refusal::ticket)?;
        if !self.origin_fits(&parts.method, &parts.headers, ticket.by_token) {
            return Err(denied("This ticket is not valid from here."));
        }
        // A Git copy's ticket opens no notebook: its conflicts have their own route.
        match file.parse::<FileId>() {
            Ok(file) if ticket.subject == Subject::File(file.as_uuid()) => Ok(ticket),
            _ => Err(ApiError::not_found()),
        }
    }

    fn origin_fits(&self, method: &Method, headers: &HeaderMap, by_token: bool) -> bool {
        let mut origins = headers.get_all(header::ORIGIN).iter();
        match (origins.next(), origins.next()) {
            (Some(origin), None) => *origin == self.console,
            (None, _) => {
                let same_site = headers
                    .get(&FETCH_SITE)
                    .is_some_and(|site| site == "same-origin");
                by_token || (matches!(*method, Method::GET | Method::HEAD) && same_site)
            }
            (Some(_), Some(_)) => false,
        }
    }

    /// Waits until the ticket's person may hold `bytes` more.
    async fn reserve(&self, ticket: &Ticket, bytes: usize) -> Result<Share, ApiError> {
        self.budget
            .reserve(ticket.person, bytes)
            .await
            .map_err(|_| internal())
    }
}

/// What one person's outputs of a notebook may take, with the last cell that was let in.
fn kept_bytes() -> usize {
    usize::try_from(MAX_NOTEBOOK_BYTES).map_or(usize::MAX, |b| b.saturating_add(MAX_CELL_BYTES))
}

/// The ticket of `Authorization: Bearer …`, if there is exactly one such header.
fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = single(headers, &header::AUTHORIZATION).ok()??;
    let (scheme, token) = value.split_once(' ')?;
    scheme
        .eq_ignore_ascii_case("bearer")
        .then(|| token.trim_matches(' '))
}

/// A header's one value.
fn single<'a>(headers: &'a HeaderMap, name: &HeaderName) -> Result<Option<&'a str>, ApiError> {
    let mut values = headers.get_all(name).iter();
    match (values.next(), values.next()) {
        (None, _) => Ok(None),
        (Some(value), None) => value
            .to_str()
            .map(Some)
            .map_err(|_| invalid(&format!("`{name}` has characters it cannot have."))),
        (Some(_), Some(_)) => Err(invalid(&format!("`{name}` comes more than once."))),
    }
}

fn query<T: DeserializeOwned>(parts: &Parts) -> Result<T, ApiError> {
    Query::try_from_uri(&parts.uri)
        .map(|Query(query)| query)
        .map_err(|e| invalid(&format!("{}.", e.body_text())))
}

fn named(version: Option<&str>) -> Result<VersionName, ApiError> {
    version.map_or(Ok(VersionName::Head), |text| {
        VersionName::parse(text).ok_or_else(|| invalid("`version` names no version."))
    })
}

fn cell(query: CellQuery) -> Result<Option<CellId>, ApiError> {
    query
        .cell
        .map(|text| CellId::parse(&text).ok_or_else(|| invalid("`cell` is not a cell id.")))
        .transpose()
}

/// The bytes the body says it has, or the limit if it does not say.
fn announced(
    headers: &HeaderMap,
    limit: usize,
    too_large: impl Fn() -> ApiError,
) -> Result<usize, ApiError> {
    let Some(length) = single(headers, &header::CONTENT_LENGTH)? else {
        return Ok(limit);
    };
    match length.parse() {
        Ok(size) if size <= limit => Ok(size),
        Ok(_) => Err(too_large()),
        Err(_) => Err(invalid("`content-length` is not a size.")),
    }
}

/// The whole body, read up to `limit`.
async fn received(
    body: Body,
    limit: usize,
    too_large: impl Fn() -> ApiError,
) -> Result<Vec<u8>, ApiError> {
    to_bytes(body, limit).await.map(Vec::from).map_err(|e| {
        let over = std::error::Error::source(&e)
            .is_some_and(|s| s.is::<http_body_util::LengthLimitError>());
        if over {
            too_large()
        } else {
            invalid("The request body did not arrive whole.")
        }
    })
}

/// The file with a person's outputs in their cells. An output that cannot be read, or whose cell is gone, is left out.
fn downloaded(file: &[u8], runs: CellOutputs) -> Result<Vec<u8>, NotebookError> {
    let mut runs: std::collections::HashMap<String, CellRun> = runs
        .cells
        .into_iter()
        .map(|cell| {
            let run = CellRun {
                outputs: cell.outputs,
                execution_count: cell.exec_no.and_then(|n| u32::try_from(n).ok()),
            };
            (cell.cell_id, run)
        })
        .collect();
    let document = Document::read(file)?;
    Ok(document.to_download(|key| match key {
        CellKey::Id(id) => runs.remove(id.as_str()),
        CellKey::Position(_) => None,
    })?)
}

/// Runs the work on a notebook off the request threads, and gives its share of the budget back after it. The share
/// goes along, since the work goes on when the request ends early.
async fn blocking<T: Send + 'static>(
    held: Share,
    work: impl FnOnce() -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    blocking_held(held, work).await.map(|(_, done)| done)
}

/// [`blocking`], for work whose result still takes the share.
async fn blocking_held<T: Send + 'static>(
    held: Share,
    work: impl FnOnce() -> Result<T, ApiError> + Send + 'static,
) -> Result<(Share, T), ApiError> {
    tokio::task::spawn_blocking(move || work().map(|done| (held, done)))
        .await
        .map_err(|_| internal())?
}

fn encoded(value: &impl Serialize) -> Result<Vec<u8>, ApiError> {
    serde_json::to_vec(value).map_err(|_| internal())
}

fn json_bytes(bytes: Vec<u8>) -> Response {
    ([(header::CONTENT_TYPE, "application/json")], bytes).into_response()
}

fn answer(value: &serde_json::Value) -> Result<Response, ApiError> {
    encoded(value).map(json_bytes)
}

fn invalid(message: &str) -> ApiError {
    ApiError::new(ErrorCode::InvalidRequest, message)
}

fn denied(message: &str) -> ApiError {
    ApiError::new(ErrorCode::PermissionDenied, message)
}

fn internal() -> ApiError {
    ApiError::new(ErrorCode::Internal, "The request failed inside the relay.")
}
