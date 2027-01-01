// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A statement's whole result as one file: `GET …/statements/{statement}/result?download=csv|parquet`.
//!
//! **The order:** the lookup, the first page from the member, the audit record (`result.download`), then the
//! answer. A refusal before the record leaves a `failed` one; without a record no byte is sent. The rest of the
//! pages are read as the client takes the file, and nothing is kept here.
//!
//! **A file that cannot be finished** (a later page is refused, or the result passes the workspace's
//! `results.download_max_rows`) ends without the last chunk, so the client sees a broken transfer and never a file
//! that looks whole. It is counted and logged with the request's support id; its record stays `allowed`.
//!
//! **CSV** is RFC 4180: a header row, CRLF, UTF-8 without a byte order mark. `NULL` is an empty field and an empty
//! string is `""`, so a `NULL` in a result of one column is an empty line; every value is the text the result page
//! shows, also one that a spreadsheet would read as a formula. **Parquet** has the engine's own types.

use axum::body::Body;
use axum::http::HeaderValue;
use axum::http::header::{CONTENT_DISPOSITION, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS};
use axum::response::Response;
use bytes::Bytes;
use krishiv_platform_api::HttpError;
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_store::records::audit::{Object, RecordTable};
use krishiv_platform_store::settings::download_max_rows;
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ComputeId, ErrorCode, PlatformId, StatementId};
use parquet::arrow::ArrowWriter;
use parquet::basic::Compression;
use parquet::file::properties::WriterProperties;
use serde_json::Value;
use uuid::Uuid;

use super::engine::{Column, Page};
use super::read::{
    PAGE_GONE, TYPE_NOT_SHOWN, begin, expired, is_expired, not_succeeded, own_row, read_page,
};
use super::{DownloadFormat, StatementApi, internal, store_internal};
use crate::statements::{self, Origin, Owner, Statement, StatementState};

/// The class of a download whose result is known to have more rows than the workspace allows.
pub const TOO_LARGE: &str = "KRISHIV_RESULT_DOWNLOAD_TOO_LARGE";

/// The class of a Parquet download of a result without columns, which the format cannot hold.
pub const NO_COLUMNS: &str = "KRISHIV_RESULT_DOWNLOAD_NO_COLUMNS";

/// The class of a download whose first page the compute has dropped. The engine can repeat a result from its start only
/// while the pages sent so far fit its buffer, so reading on in a large one, or downloading it once, ends that.
pub const START_GONE: &str = "KRISHIV_RESULT_DOWNLOAD_START_GONE";

/// A row group is written once its rows take this much memory.
const ROW_GROUP_BYTES: usize = 16 * 1024 * 1024;

/// This many pages in a row without a row end the download: a succeeded result has nothing more to wait for.
const EMPTY_PAGES: u32 = 12;

/// The answer to `download`, for the caller's own console statement `id`.
pub(super) async fn download(
    api: &StatementApi,
    owner: &Owner,
    id: Uuid,
    format: DownloadFormat,
    recorder: Recorder,
) -> Result<Response, HttpError> {
    let Some(row) = own_row(api, owner, id, &Origin::Console).await? else {
        let theirs = statements::belongs_to_another(&api.store, owner, id)
            .await
            .map_err(store_internal)?;
        // The access check records the refusal of another person's statement.
        return Err(HttpError(if theirs {
            ApiError::hidden()
        } else {
            ApiError::not_found()
        }));
    };
    let recorder = recorder.ran(
        Some(row.session_id.to_string()),
        Some(row.operation_id.to_string()),
    );
    let first = match first(api, owner, &row, format).await {
        Ok(first) => first,
        Err(e) => return Err(failed(api, owner, &recorder, &row, format, e).await),
    };
    let named = Named::of(&row);
    // No row count: the statement's row stores none, and the record is made before the pages are read.
    let details = [("format", format.name())];
    let mut tx = begin(api, owner).await?;
    recorder
        .record(&mut tx, &super::RESULT, &named.on(&details))
        .await?;
    tx.commit().await.map_err(store_internal)?;

    let rest = Rest {
        api: api.clone(),
        owner: *owner,
        id,
        support: recorder.support().map(str::to_owned),
        format,
        file: first,
        ended: false,
    };
    let body = Body::from_stream(futures_util::stream::unfold(rest, Rest::chunk));
    let mut response = Response::new(body);
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(format.media_type()));
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    // No file name: one here would win over the name of the query, which the console gives its link.
    headers.insert(CONTENT_DISPOSITION, HeaderValue::from_static("attachment"));
    Ok(response)
}

/// The ids a record of the download names.
struct Named {
    id: String,
    compute: String,
}

impl Named {
    fn of(row: &Statement) -> Self {
        Self {
            id: StatementId::from_uuid(row.id).to_string(),
            compute: ComputeId::from_uuid(row.compute_id).to_string(),
        }
    }

    fn on<'a>(&'a self, details: &'a [(&'a str, &'a str)]) -> Changed<'a> {
        Changed {
            table: RecordTable::Workspace,
            object: Object {
                kind: StatementId::KIND.name,
                id: Some(&self.id),
                name: None,
            },
            changes: &[],
            details,
            compute_id: Some(&self.compute),
        }
    }
}

/// The `failed` record of a download refused with `error`, and the answer: `error`, or why the record could not be
/// written ([`Attempt::failed`]).
async fn failed(
    api: &StatementApi,
    owner: &Owner,
    recorder: &Recorder,
    row: &Statement,
    format: DownloadFormat,
    error: HttpError,
) -> HttpError {
    let attempt = match begin(api, owner).await {
        Ok(tx) => Attempt::begin(tx).await,
        Err(e) => Err(e),
    };
    let attempt = match attempt {
        Ok(attempt) => attempt,
        Err(unrecorded) if error.0.status() < 500 => return unrecorded,
        Err(_) => return error,
    };
    let named = Named::of(row);
    let details = [("format", format.name())];
    attempt
        .failed(recorder, &super::RESULT, &named.on(&details), error)
        .await
}

/// The file as far as it is read.
struct File {
    /// Taken while a page is encoded, and at the end.
    encoder: Option<Encoder>,
    /// What is encoded and not sent.
    ready: Vec<u8>,
    /// The next page; `None` after the last.
    next: Option<String>,
    /// The rows so far.
    sent: u64,
    /// The most rows the file may have.
    limit: u64,
}

/// The general answer for a dropped page says to read forward, which a file cannot do.
fn start_gone() -> HttpError {
    HttpError(
        ApiError::new(
            ErrorCode::Conflict,
            "The compute no longer holds the start of this result, because its later pages were already read or \
             downloaded: run the statement again and download the result first.",
        )
        .with_class(START_GONE, None),
    )
}

/// Everything that can refuse the download: the statement's state, its first page, the workspace's limit, the format.
async fn first(
    api: &StatementApi,
    owner: &Owner,
    row: &Statement,
    format: DownloadFormat,
) -> Result<File, HttpError> {
    if is_expired(api, row) {
        return Err(expired());
    }
    if row.state != StatementState::Succeeded {
        return Err(not_succeeded(row));
    }
    let mut tx = begin(api, owner).await?;
    let limit = download_max_rows(&mut tx)
        .await
        .map_err(|e| store_internal(e.into()))?;
    tx.commit().await.map_err(store_internal)?;
    let limit = u64::try_from(limit).unwrap_or(0);
    let page = match read_page(api, owner, row.id, None).await {
        Err(e) if e.0.class() == Some(PAGE_GONE) => return Err(start_gone()),
        page => page?,
    };
    let sent = count(&page);
    if sent > limit {
        return Err(HttpError(
            ApiError::unprocessable(format!(
                "The result has more than {limit} rows, the most this workspace lets one download have: add a \
                 LIMIT, or ask a workspace admin to raise the limit."
            ))
            .with_class(TOO_LARGE, None),
        ));
    }
    let next = page.next_cursor.clone();
    let encoder = Encoder::new(format, &page)?;
    let (encoder, ready) = encode(encoder, page, next.is_none())
        .await
        .map_err(|_| internal("a result page could not be encoded"))?;
    Ok(File {
        encoder,
        ready,
        next,
        sent,
        limit,
    })
}

fn count(page: &Page) -> u64 {
    u64::try_from(page.rows.len()).unwrap_or(u64::MAX)
}

/// The body's error: what makes the server end the transfer without its last chunk.
#[derive(Debug, thiserror::Error)]
#[error("the download ended before the file was whole")]
struct Cut;

/// What is left of a download while the client takes it.
struct Rest {
    api: StatementApi,
    owner: Owner,
    id: Uuid,
    support: Option<String>,
    format: DownloadFormat,
    file: File,
    ended: bool,
}

impl Rest {
    /// The body's next chunk: what is ready, else pages until there is something to send or the result ends.
    async fn chunk(mut self) -> Option<(Result<Bytes, Cut>, Self)> {
        if self.ended {
            return None;
        }
        if self.file.ready.is_empty()
            && let Err(why) = self.fill().await
        {
            self.ended = true;
            self.api.metrics.result_download_cut(self.format.name());
            let cause = Cause::new("statement ")
                .plain(&self.id.to_string())
                .words(" as ")
                .words(self.format.name())
                .words(" after ")
                .number(usize::try_from(self.file.sent).unwrap_or(usize::MAX))
                .words(" rows: ")
                .cause(&why);
            tracing::warn!(
                trace_id = self.support.as_deref().unwrap_or_default(),
                cause = %cause,
                "a result download was cut short"
            );
            return Some((Err(Cut), self));
        }
        let ready = std::mem::take(&mut self.file.ready);
        if ready.is_empty() {
            return None;
        }
        self.api.metrics.result_download_bytes(
            self.format.name(),
            u64::try_from(ready.len()).unwrap_or(u64::MAX),
        );
        Some((Ok(Bytes::from(ready)), self))
    }

    /// Reads pages until something is ready or the result ends; the error is the reason for the log, never a value.
    async fn fill(&mut self) -> Result<(), Cause> {
        let mut empty = 0;
        while self.file.ready.is_empty() {
            let Some(token) = self.file.next.take() else {
                return Ok(());
            };
            let page = read_page(&self.api, &self.owner, self.id, Some(token))
                .await
                .map_err(|e| {
                    Cause::new("a later page was refused, class ")
                        .plain(e.0.class().unwrap_or("none"))
                })?;
            let rows = count(&page);
            empty = if rows == 0 { empty + 1 } else { 0 };
            self.file.sent = self.file.sent.saturating_add(rows);
            if self.file.sent > self.file.limit {
                return Err(Cause::from("the result passed the workspace's row limit"));
            }
            if empty >= EMPTY_PAGES && page.next_cursor.is_some() {
                return Err(Cause::from("the compute sent no more rows"));
            }
            self.file.next.clone_from(&page.next_cursor);
            let Some(encoder) = self.file.encoder.take() else {
                return Err(Cause::from("the file was already finished"));
            };
            let last = self.file.next.is_none();
            (self.file.encoder, self.file.ready) = encode(encoder, page, last)
                .await
                .map_err(|_| Cause::from("a page could not be encoded"))?;
        }
        Ok(())
    }
}

/// Encodes `page` on a blocking thread, and after the `last` one the file's end: the encoder for the next page, and
/// the bytes to send.
async fn encode(
    mut encoder: Encoder,
    page: Page,
    last: bool,
) -> Result<(Option<Encoder>, Vec<u8>), Cut> {
    tokio::task::spawn_blocking(move || {
        let mut out = encoder.page(&page)?;
        if last {
            out.extend(encoder.end()?);
            return Ok((None, out));
        }
        Ok((Some(encoder), out))
    })
    .await
    .map_err(|_| Cut)?
}

/// A file being written.
enum Encoder {
    /// The header row, until it is written.
    Csv { header: Option<Vec<u8>> },
    /// The writer drains into the chunks after each page; it keeps the row group it fills.
    Parquet(Box<ArrowWriter<Vec<u8>>>),
}

impl Encoder {
    /// The encoder of a file whose columns are the first `page`'s.
    fn new(format: DownloadFormat, page: &Page) -> Result<Self, HttpError> {
        match format {
            DownloadFormat::Csv => Ok(Self::Csv {
                header: Some(csv_header(&page.columns)),
            }),
            DownloadFormat::Parquet => {
                if page.columns.is_empty() {
                    return Err(HttpError(
                        ApiError::unprocessable(
                            "The result has no columns, which a Parquet file cannot hold.",
                        )
                        .with_class(NO_COLUMNS, None),
                    ));
                }
                let schema = page
                    .arrow
                    .first()
                    .map(arrow_array::RecordBatch::schema)
                    .ok_or_else(|| internal("a result page has columns and no schema"))?;
                let properties = WriterProperties::builder()
                    .set_compression(Compression::SNAPPY)
                    .build();
                // The writer's error names a type; the answer says only what to do instead.
                ArrowWriter::try_new(Vec::new(), schema, Some(properties))
                    .map(|w| Self::Parquet(Box::new(w)))
                    .map_err(|_| {
                        HttpError(
                            ApiError::unprocessable(
                                "The result has a column of a type a Parquet file cannot hold: download it as CSV.",
                            )
                            .with_class(TYPE_NOT_SHOWN, None),
                        )
                    })
            }
        }
    }

    /// The bytes that are ready after `page`; Parquet may keep all of it for its row group.
    fn page(&mut self, page: &Page) -> Result<Vec<u8>, Cut> {
        match self {
            Self::Csv { header } => {
                let mut out = header.take().unwrap_or_default();
                for row in &page.rows {
                    csv_row(&mut out, row);
                }
                Ok(out)
            }
            Self::Parquet(writer) => {
                for batch in page.arrow.iter().filter(|b| b.num_rows() > 0) {
                    writer.write(batch).map_err(|_| Cut)?;
                }
                if writer.in_progress_size() > ROW_GROUP_BYTES {
                    writer.flush().map_err(|_| Cut)?;
                }
                Ok(std::mem::take(writer.inner_mut()))
            }
        }
    }

    /// The file's end.
    fn end(self) -> Result<Vec<u8>, Cut> {
        match self {
            Self::Csv { header } => Ok(header.unwrap_or_default()),
            Self::Parquet(writer) => writer.into_inner().map_err(|_| Cut),
        }
    }
}

/// The header row; nothing for a result without columns.
fn csv_header(columns: &[Column]) -> Vec<u8> {
    let mut out = Vec::new();
    for (i, column) in columns.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        csv_text(&mut out, &column.name);
    }
    if !columns.is_empty() {
        out.extend_from_slice(b"\r\n");
    }
    out
}

fn csv_row(out: &mut Vec<u8>, row: &[Value]) {
    if row.is_empty() {
        return;
    }
    for (i, value) in row.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        match value {
            Value::Null => {}
            Value::String(s) => csv_text(out, s),
            other => csv_text(out, &other.to_string()),
        }
    }
    out.extend_from_slice(b"\r\n");
}

/// One field: quoted when it is empty (so it is not a `NULL`) or has a comma, a quote or a line break.
fn csv_text(out: &mut Vec<u8>, text: &str) {
    if !text.is_empty() && !text.contains([',', '"', '\r', '\n']) {
        out.extend_from_slice(text.as_bytes());
        return;
    }
    out.push(b'"');
    out.extend_from_slice(text.replace('"', "\"\"").as_bytes());
    out.push(b'"');
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_csv_field_is_quoted_only_when_it_must_be() {
        let mut out = Vec::new();
        csv_row(
            &mut out,
            &[
                Value::Null,
                json!(""),
                json!("plain"),
                json!("a,b"),
                json!("say \"hi\""),
                json!("two\r\nlines"),
                json!(1.5),
                json!(true),
                json!("{\"k\":1}"),
            ],
        );
        assert_eq!(
            String::from_utf8(out).unwrap_or_default(),
            ",\"\",plain,\"a,b\",\"say \"\"hi\"\"\",\"two\r\nlines\",1.5,true,\"{\"\"k\"\":1}\"\r\n"
        );
    }

    #[test]
    fn a_result_without_columns_is_an_empty_csv() {
        assert!(csv_header(&[]).is_empty());
        let mut out = Vec::new();
        csv_row(&mut out, &[]);
        assert!(out.is_empty());
    }
}
