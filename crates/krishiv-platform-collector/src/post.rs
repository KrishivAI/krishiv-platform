// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! [`Post`] over HTTPS, for the sidecar on `kubernetes` (`computes.md` "compute-internal tokens"): the batch goes to
//! records ingest on the compute-internal listener, with the collector's own token.
//!
//! - The token file is renewed while the member runs, so it is read for every batch.
//! - The listener's certificate is the installation's own, so only the given CA is trusted, and only `https` is
//!   requested. The listener's name may be a cluster address: it is the one private host the client reaches.
//! - The batch is refused for good on `400`, `403` and `404` (its records, its token's kind or its member). Every
//!   other failure is retried: a `401` is a token about to be renewed.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http::header::{AUTHORIZATION, CONTENT_TYPE};
use http::{HeaderMap, HeaderValue, Method, StatusCode, Uri};
use krishiv_platform_outbound::client::tls_config;
use krishiv_platform_outbound::{
    Client, Dial, Egress, Limits, Request, Resolve, Rules, SystemResolver, TcpDial,
};
use rustls::RootCertStore;
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject as _;
use tokio::runtime::Handle;

use crate::run::{IngestBatch, Post, PostError};

/// Records ingest's path on the compute-internal listener.
pub const INGEST_PATH: &str = "/internal/compute/v1/records:ingest";

/// The time one batch may take.
const DEADLINE: Duration = Duration::from_secs(30);

/// The most bytes of ingest's answer: a few counts, or an error.
const MAX_ANSWER: usize = 64 * 1024;

/// Why the client is not built.
#[derive(Debug, thiserror::Error)]
pub enum HttpError {
    /// The address of the listener is not an `https` URL with a host.
    #[error("not an https address: {0}")]
    Url(String),
    /// The CA file does not read or holds no certificate the client can trust.
    #[error("the CA file {}: {reason}", .path.display())]
    Ca {
        /// The file.
        path: PathBuf,
        /// What is wrong with it.
        reason: String,
    },
}

/// Posts batches to records ingest. [`Post::post`] blocks on `handle`, so it is called outside the runtime.
#[derive(Debug)]
pub struct HttpPost {
    client: Client,
    url: String,
    token_file: PathBuf,
    handle: Handle,
    last_error: Option<String>,
}

impl HttpPost {
    /// A poster to the listener at `base` (`https://host[:port]`), trusting the certificates in `ca_file`, that
    /// authenticates with the token in `token_file`.
    ///
    /// # Errors
    /// [`HttpError`] for an address or a CA file that cannot be used.
    pub fn new(
        base: &str,
        ca_file: &Path,
        token_file: PathBuf,
        handle: Handle,
    ) -> Result<Self, HttpError> {
        Self::with_parts(
            base,
            ca_roots(ca_file)?,
            token_file,
            handle,
            Arc::new(SystemResolver),
            Arc::new(TcpDial),
        )
    }

    /// [`HttpPost::new`] from its parts (tests give roots, a resolver and a dial of their own).
    ///
    /// # Errors
    /// [`HttpError`] for an address that cannot be used.
    pub fn with_parts(
        base: &str,
        roots: RootCertStore,
        token_file: PathBuf,
        handle: Handle,
        resolver: Arc<dyn Resolve>,
        dial: Arc<dyn Dial>,
    ) -> Result<Self, HttpError> {
        let bad = || HttpError::Url(base.to_owned());
        let base_url = base.trim_end_matches('/');
        let uri: Uri = base_url.parse().map_err(|_| bad())?;
        if uri.scheme_str() != Some("https") {
            return Err(bad());
        }
        let host = uri.host().ok_or_else(bad)?;
        let rules = Rules {
            egress: Egress {
                cell_ranges: Vec::new(),
                allow_private_hosts: vec![host.trim_end_matches('.').to_ascii_lowercase()],
            },
            allow_http: false,
        };
        let limits = Limits {
            deadline: DEADLINE,
            max_body: MAX_ANSWER,
        };
        let tls = tls_config(roots).map_err(|e| HttpError::Url(e.to_string()))?;
        Ok(Self {
            client: Client::with_parts(rules, limits, resolver, dial, tls),
            url: format!("{base_url}{INGEST_PATH}"),
            token_file,
            handle,
            last_error: None,
        })
    }

    /// Why the last batch was not accepted; `None` after one that was.
    #[must_use]
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// The request's headers, with the token as the file holds it now. The token is in no error text.
    fn headers(&self) -> Result<HeaderMap, String> {
        let token = std::fs::read_to_string(&self.token_file)
            .map_err(|e| format!("the token file: {e}"))?;
        let mut bearer = HeaderValue::from_str(&format!("Bearer {}", token.trim()))
            .map_err(|_| "the token file holds no token".to_owned())?;
        bearer.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, bearer);
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        Ok(headers)
    }

    fn send(&self, batch: &IngestBatch) -> Result<(), PostError> {
        let body = serde_json::to_vec(batch)
            .map_err(|e| PostError::Refused(format!("the batch does not serialize: {e}")))?;
        let request = Request {
            method: Method::POST,
            url: self.url.clone(),
            headers: self.headers().map_err(PostError::Unavailable)?,
            body: Bytes::from(body),
        };
        let status = self
            .handle
            .block_on(self.client.send_for_status(&request))
            .map_err(|e| PostError::Unavailable(e.to_string()))?;
        verdict(status)
    }
}

impl Post for HttpPost {
    fn post(&mut self, batch: &IngestBatch) -> Result<(), PostError> {
        let result = self.send(batch);
        self.last_error = result.as_ref().err().map(ToString::to_string);
        result
    }
}

/// What ingest's status means for the batch.
fn verdict(status: StatusCode) -> Result<(), PostError> {
    let said = || format!("ingest answered {}", status.as_u16());
    match status {
        StatusCode::OK => Ok(()),
        StatusCode::BAD_REQUEST | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => {
            Err(PostError::Refused(said()))
        }
        _ => Err(PostError::Unavailable(said())),
    }
}

/// The trust anchors of the PEM file `path`.
fn ca_roots(path: &Path) -> Result<RootCertStore, HttpError> {
    let bad = |reason: String| HttpError::Ca {
        path: path.to_owned(),
        reason,
    };
    let pem = std::fs::read(path).map_err(|e: io::Error| bad(e.to_string()))?;
    let mut roots = RootCertStore::empty();
    for cert in CertificateDer::pem_slice_iter(&pem) {
        roots
            .add(cert.map_err(|e| bad(e.to_string()))?)
            .map_err(|e| bad(e.to_string()))?;
    }
    if roots.is_empty() {
        return Err(bad("no certificate".to_owned()));
    }
    Ok(roots)
}
