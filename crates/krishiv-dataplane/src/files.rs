// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The relay's storage: `platformd` says whether the person of a ticket may still read the notebook and where its
//! bytes are, and the program reads them with the URL it is given. It has no right of its own on either.
//!
//! Only the current version is read, and it is answered read-only. A save, an earlier version and stored outputs answer
//! [`FilesError::Unavailable`]: `platformd` has no route that makes an upload the current version yet.

use std::path::PathBuf;
use std::time::Duration;

use axum::body::Bytes;
use http_body_util::{BodyExt as _, Full, Limited};
use hyper::header::HeaderValue;
use hyper::{Request, StatusCode, header};
use hyper_util::rt::TokioIo;
use krishiv_notebook_format::CellId;
use krishiv_platform_kernel_relay::{
    FilePlace, FilesError, FilesFuture, KernelOrder, MAX_OPENED_BYTES, NotebookFiles, OpenedFile,
    OutputStore, ReadVersion, Subject, Ticket, VersionName, Writer,
};
use krishiv_platform_outbound::{
    Client, Egress, Http, Limits, OutboundError, Request as StorageRequest, Rules,
};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{FileId, PlatformId as _};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::net::UnixStream;
use tokio::time::timeout;

use crate::config::DataplaneConfig;

/// `platformd`'s internal route: may this ticket's person read the notebook, and where.
const AUTHORIZE_PATH: &str = "/internal/v1/notebook-files:authorize";

/// The bytes an answer of that route may have.
const MAX_ANSWER: usize = 64 * 1024;

/// The bound on asking `platformd`.
const PLATFORMD_TIMEOUT: Duration = Duration::from_secs(5);

/// The bound on reading a notebook.
const STORAGE_TIMEOUT: Duration = Duration::from_secs(60);

/// What `platformd` answers. The URL is a credential, so this is never printed.
#[derive(Deserialize)]
struct Authorized {
    /// Absent from the answer to `check`.
    url: Option<String>,
    /// The object's `ETag`, when the catalog records one.
    etag: Option<String>,
    volume: String,
    volume_id: String,
    path: String,
    size: u64,
    version: String,
    modified_at: String,
    modified_by: Option<Author>,
}

#[derive(Deserialize)]
struct Author {
    id: String,
    name: String,
}

/// The notebooks of the workspaces, reached through `platformd`'s program socket.
#[derive(Clone, Debug)]
pub struct PlatformdFiles {
    socket: PathBuf,
    storage: Client,
}

impl PlatformdFiles {
    /// The files of the program configured by `config`. `egress` says which private hosts the storage may be on.
    ///
    /// # Errors
    /// The TLS configuration is refused (the provider supports it).
    pub fn new(config: &DataplaneConfig, egress: Egress) -> Result<Self, OutboundError> {
        let rules = Rules {
            egress,
            http: if config.allow_http_storage {
                Http::Always
            } else {
                Http::Never
            },
        };
        let limits = Limits {
            deadline: STORAGE_TIMEOUT,
            max_body: MAX_OPENED_BYTES,
        };
        Ok(Self::with_client(
            config.platformd_socket.clone(),
            Client::with_tls12(rules, limits)?,
        ))
    }

    /// The files over `storage`, a client of the caller's own (tests).
    #[must_use]
    pub const fn with_client(socket: PathBuf, storage: Client) -> Self {
        Self { socket, storage }
    }

    /// Sends `body` to `path` of `platformd` and reads its answer.
    async fn ask<T: DeserializeOwned>(&self, path: &str, body: &Value) -> Result<T, FilesError> {
        let body = Bytes::from(body.to_string());
        let (status, answer) = timeout(PLATFORMD_TIMEOUT, self.post(path, body))
            .await
            .map_err(|_| unavailable(&Cause::new("platformd did not answer in time")))?
            .map_err(|cause| unavailable(&cause))?;
        match status {
            StatusCode::OK => serde_json::from_slice(&answer)
                .map_err(|_| unavailable(&Cause::new("not an answer of platformd's route"))),
            // A right lost since the ticket was cut answers the same as a file that is gone.
            StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => Err(FilesError::NotFound),
            other => Err(unavailable(
                &Cause::new("platformd answered status ").number(other.as_u16().into()),
            )),
        }
    }

    async fn post(&self, path: &str, body: Bytes) -> Result<(StatusCode, Bytes), Cause> {
        let stream = UnixStream::connect(&self.socket)
            .await
            .map_err(|e| Cause::new("connect: ").io_kind(e.kind()))?;
        let (mut sender, driver) =
            hyper::client::conn::http1::handshake::<_, Full<Bytes>>(TokioIo::new(stream))
                .await
                .map_err(|_| Cause::new("handshake"))?;
        let exchange = async {
            let request = Request::post(path)
                .header(header::HOST, "platformd")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Full::new(body))
                .map_err(|_| Cause::new("request"))?;
            let answer = sender
                .send_request(request)
                .await
                .map_err(|_| Cause::new("no answer"))?;
            let status = answer.status();
            let body = Limited::new(answer.into_body(), MAX_ANSWER)
                .collect()
                .await
                .map_err(|_| Cause::new("the body ended early or is too large"))?;
            Ok((status, body.to_bytes()))
        };
        // Both in this task, as in the loading of the keys.
        let mut exchange = std::pin::pin!(exchange);
        tokio::select! {
            answer = &mut exchange => answer,
            _ = driver => exchange.await,
        }
    }

    async fn current(&self, ticket: &Ticket, limit: usize) -> Result<OpenedFile, FilesError> {
        let Subject::File(file) = ticket.subject else {
            return Err(FilesError::NotFound);
        };
        let file = FileId::from_uuid(file).to_string();
        let read = json!({ "file_id": file, "verb": "read", "ticket": ticket.presented.reveal() });
        let found: Authorized = self.ask(AUTHORIZE_PATH, &read).await?;
        let size = usize::try_from(found.size).unwrap_or(usize::MAX);
        if size > limit.min(MAX_OPENED_BYTES) {
            return Err(FilesError::TooLarge { bytes: size });
        }
        let url = found
            .url
            .ok_or_else(|| unavailable(&Cause::new("platformd gave no URL")))?;
        // The error's text is not logged: it may name the URL.
        let answer = self
            .storage
            .send(&StorageRequest::get(url))
            .await
            .map_err(|_| unavailable(&Cause::new("the storage did not give the notebook")))?;
        // Another length is another version than the token names: the reader asks again.
        if answer.status.as_u16() != StatusCode::OK.as_u16() || answer.body.len() != size {
            return Err(unavailable(
                &Cause::new("the storage answered status ").number(answer.status.as_u16().into()),
            ));
        }
        // An object written outside the platform keeps the path and may keep the length, not the `ETag`.
        let sent = answer.headers.get(header::ETAG).map(HeaderValue::as_bytes);
        if found
            .etag
            .as_deref()
            .is_some_and(|etag| sent != Some(etag.as_bytes()))
        {
            return Err(unavailable(&Cause::new(
                "the object is not the one the catalog recorded",
            )));
        }
        // A URL may name the file's path, which a later save writes over, and after a move another file. So the file
        // is asked for again: the bytes are its own only while it has the same version at the same place (a move keeps
        // the version). `check` signs no URL and records no second download.
        let check =
            json!({ "file_id": file, "verb": "check", "ticket": ticket.presented.reveal() });
        let after: Authorized = self.ask(AUTHORIZE_PATH, &check).await?;
        if (&after.version, &after.volume_id, &after.path)
            != (&found.version, &found.volume_id, &found.path)
        {
            return Err(unavailable(&Cause::new("saved or moved while it was read")));
        }
        Ok(OpenedFile {
            place: FilePlace {
                file_id: file,
                volume: found.volume,
                volume_id: found.volume_id,
                path: found.path,
                written_by: found.modified_by.map(|by| Writer {
                    id: by.id,
                    name: by.name,
                }),
                written_at: Some(found.modified_at),
            },
            version: ReadVersion::Head {
                token: found.version,
            },
            bytes: answer.body.into(),
        })
    }
}

fn unavailable(cause: &Cause) -> FilesError {
    tracing::warn!(cause = %cause, "a notebook was not read");
    FilesError::Unavailable
}

impl NotebookFiles for PlatformdFiles {
    fn open<'a>(
        &'a self,
        ticket: &'a Ticket,
        version: &'a VersionName,
        limit: usize,
    ) -> FilesFuture<'a, OpenedFile> {
        Box::pin(async move {
            match version {
                VersionName::Head => self.current(ticket, limit).await,
                VersionName::Numbered(_) | VersionName::Stored(_) => Err(FilesError::Unavailable),
            }
        })
    }

    fn saves(&self) -> bool {
        false
    }

    fn save<'a>(
        &'a self,
        _ticket: &'a Ticket,
        _base: &'a str,
        _bytes: Vec<u8>,
    ) -> FilesFuture<'a, String> {
        Box::pin(async { Err(FilesError::Unavailable) })
    }

    fn outputs<'a>(&'a self, _ticket: &'a Ticket) -> FilesFuture<'a, Box<dyn OutputStore>> {
        Box::pin(async { Err(FilesError::Unavailable) })
    }

    fn ended(&self, _ticket: &Ticket, _cell: &CellId, _order: &KernelOrder) -> bool {
        true
    }
}
