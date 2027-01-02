// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The relay's storage: `platformd` says whether the person of a ticket may still read or save the notebook and where
//! its bytes are, and the program reads or uploads them with the URL it is given. It has no right of its own on either.
//!
//! A save is three steps: `platformd` cuts a URL for exactly these bytes, the program uploads them, and `platformd`
//! makes the upload the current version. Only the current version is read. An earlier version and stored outputs
//! answer [`FilesError::Unavailable`].

use std::path::PathBuf;
use std::time::Duration;

use axum::body::Bytes;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use http_body_util::{BodyExt as _, Full, Limited};
use hyper::header::{HeaderMap, HeaderName, HeaderValue};
use hyper::{Method, Request, StatusCode, header};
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
use sha2::{Digest as _, Sha256};
use tokio::net::UnixStream;
use tokio::time::timeout;

use crate::config::DataplaneConfig;

/// `platformd`'s internal route: may this ticket's person read or save the notebook, and where.
const AUTHORIZE_PATH: &str = "/internal/v1/notebook-files:authorize";

/// `platformd`'s internal route: an upload becomes the notebook's current version.
const COMMIT_PATH: &str = "/internal/v1/notebook-files:commit";

/// The bytes an answer of that route may have.
const MAX_ANSWER: usize = 64 * 1024;

/// The bound on asking `platformd`.
const PLATFORMD_TIMEOUT: Duration = Duration::from_secs(5);

/// The bound on reading or uploading a notebook.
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

/// Where a save is uploaded. The URL is a credential, so this is never printed.
#[derive(Deserialize)]
struct Upload {
    url: String,
    headers: Vec<(String, String)>,
    handle_id: String,
}

#[derive(Deserialize)]
struct Committed {
    version: String,
}

/// The part of a refusal of `platformd` that says which conflict it is.
#[derive(Deserialize)]
struct Refused {
    error: RefusedError,
}

#[derive(Deserialize)]
struct RefusedError {
    code: Option<String>,
    class: Option<String>,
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
            StatusCode::FORBIDDEN if over_quota(&answer) => Err(FilesError::OverQuota),
            // A right lost since the ticket was cut answers the same as a file that is gone.
            StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => Err(FilesError::NotFound),
            other => Err(conflict(other, &answer).unwrap_or_else(|| {
                unavailable(&Cause::new("platformd answered status ").number(other.as_u16().into()))
            })),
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

    async fn replace(
        &self,
        ticket: &Ticket,
        base: &str,
        bytes: Vec<u8>,
    ) -> Result<String, FilesError> {
        let Subject::File(file) = ticket.subject else {
            return Err(FilesError::NotFound);
        };
        let file = FileId::from_uuid(file).to_string();
        let ticket = ticket.presented.reveal();
        let upload: Upload = self
            .ask(
                AUTHORIZE_PATH,
                &json!({
                    "file_id": file, "verb": "write", "ticket": ticket, "base_version": base,
                    "size": bytes.len(), "checksum_sha256": STANDARD.encode(Sha256::digest(&bytes)),
                }),
            )
            .await?;
        self.put(upload.url, &upload.headers, bytes.into()).await?;
        let committed: Committed = self
            .ask(
                COMMIT_PATH,
                &json!({ "file_id": file, "ticket": ticket, "handle_id": upload.handle_id }),
            )
            .await?;
        Ok(committed.version)
    }

    /// Uploads `body` with the headers the URL was signed with.
    async fn put(
        &self,
        url: String,
        signed: &[(String, String)],
        body: Bytes,
    ) -> Result<(), FilesError> {
        let mut headers = HeaderMap::new();
        for (name, value) in signed {
            let (Ok(name), Ok(value)) = (
                HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_str(value),
            ) else {
                return Err(unavailable(&Cause::new("a signed header is not a header")));
            };
            headers.append(name, value);
        }
        let request = StorageRequest {
            method: Method::PUT,
            url,
            headers,
            body,
        };
        // The error's text is not logged: it may name the URL.
        let status = self
            .storage
            .send_for_status(&request)
            .await
            .map_err(|_| unavailable(&Cause::new("the storage did not take the notebook")))?;
        if status.as_u16() != StatusCode::OK.as_u16() {
            return Err(unavailable(
                &Cause::new("the storage answered status ").number(status.as_u16().into()),
            ));
        }
        Ok(())
    }
}

/// Whether a `403` of `platformd` is for the schema's storage quota and not for a right.
fn over_quota(answer: &[u8]) -> bool {
    serde_json::from_slice::<Refused>(answer)
        .is_ok_and(|refused| refused.error.code.as_deref() == Some("quota_exceeded"))
}

/// The refusal of a save that another save or another editor caused.
fn conflict(status: StatusCode, answer: &[u8]) -> Option<FilesError> {
    if status != StatusCode::CONFLICT {
        return None;
    }
    let refused: Refused = serde_json::from_slice(answer).ok()?;
    match refused.error.class.as_deref()? {
        // `platformd` does not say who wrote the newer version.
        "KRISHIV_NOTEBOOK_CHANGED" => Some(FilesError::Changed { by: None, at: None }),
        "KRISHIV_NOTEBOOK_BEING_EDITED" => Some(FilesError::BeingEdited),
        _ => None,
    }
}

fn unavailable(cause: &Cause) -> FilesError {
    tracing::warn!(cause = %cause, "a notebook was not read or saved");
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

    fn save<'a>(
        &'a self,
        ticket: &'a Ticket,
        base: &'a str,
        bytes: Vec<u8>,
    ) -> FilesFuture<'a, String> {
        Box::pin(self.replace(ticket, base, bytes))
    }

    fn outputs<'a>(&'a self, _ticket: &'a Ticket) -> FilesFuture<'a, Box<dyn OutputStore>> {
        Box::pin(async { Err(FilesError::Unavailable) })
    }

    fn ended(&self, _ticket: &Ticket, _cell: &CellId, _order: &KernelOrder) -> bool {
        true
    }
}
