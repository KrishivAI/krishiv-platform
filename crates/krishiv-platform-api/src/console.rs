// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The console's built files on the public listener (W3).
//!
//! [`Console::serve`] puts the console in front of a finished public router. A `GET` or `HEAD` whose path is
//! not a reserved root ([`is_reserved`]: `/api/`, the internal and protocol roots, the health paths) is the
//! console's:
//! - a built file answers with its type; under [`IMMUTABLE`] it is cached for a year, anything else is
//!   `no-cache`;
//! - a path under [`IMMUTABLE`] that is not a file is `404` with a text body, never the fallback page (review
//!   finding 12: during an upgrade a page of N+1 asks an N replica for a chunk it does not have);
//! - any other path gets the fallback page (`fallback.html`), `200`, `no-cache`.
//!
//! Every other request reaches the router, so an unknown path under `/api/` keeps the JSON error of TA4.6.
//! Every console answer carries the console's policy header and the same headers as
//! `ui/apps/console/scripts/serve.js`, the test stand-in the U6 run still starts until it runs on `platformd`;
//! a unit test keeps the two policy texts equal.
//! `connect-src` holds the page's own origin and the origins of the server's configuration
//! ([`Console::connect_to`]: the object store's public address, where upload part URLs go).
//!
//! The files come from the binary (a release build, `platformd`'s `console` feature), from a directory (in
//! development) or are absent: then every console path gets a one-line page naming the build command.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

/// The browser features the console may use: passkeys and copying a secret, on its own origin; every other
/// powerful feature is off. `ui/apps/console/scripts/serve.js` sends the same text (a unit test keeps them equal).
pub const PERMISSIONS_POLICY: &str = "publickey-credentials-get=(self), publickey-credentials-create=(self), \
     clipboard-write=(self), camera=(), microphone=(), geolocation=(), payment=(), usb=(), serial=(), hid=(), \
     bluetooth=(), display-capture=(), screen-wake-lock=(), xr-spatial-tracking=()";

/// The directory of hashed build files (SvelteKit's `_app/immutable`).
pub const IMMUTABLE: &str = "/_app/immutable/";
/// The page every console address without a file of its own gets (adapter-static's `fallback`).
pub const FALLBACK: &str = "/fallback.html";
/// The build's list of inline-script hashes (`scripts/csp-hash.js`): `{"script-src": ["'sha256-...'"]}`.
pub const HASHES_FILE: &str = "/csp-script-hashes.json";

/// The page of a binary built without the console.
pub const MISSING_PAGE: &str = "<!doctype html><title>Krishiv</title><p>This platformd has no console: run \
`pnpm --dir ui/apps/console build`, then build platformd with `--features console`, or set \
KRISHIV_CONSOLE_DIR to the build directory.</p>\n";

/// Path roots that are never the console's: the API, the internal listeners' roots, the Iceberg REST catalog, SCIM
/// (`api.md`, the fifth public root), the OAuth return of a connection, the well-known documents (MCP's
/// protected-resource metadata) and the health paths. `platformd`'s serve test checks that every `GET` of the
/// public table is reserved, so a new root is added here or fails CI. `/w/{ws}/mcp` is checked apart
/// ([`is_reserved`]), since `/w/{ws}/...` is otherwise the console's.
const RESERVED_ROOTS: &[&str] = &[
    "/api",
    "/internal",
    "/iceberg",
    "/scim",
    "/oauth",
    "/.well-known",
    "/livez",
    "/readyz",
    "/metrics",
];

/// Whether `path` belongs to a route of the platform rather than the console: a `RESERVED_ROOTS` entry or
/// anything under one, or the MCP endpoint `/w/{ws}/mcp` and anything under it.
#[must_use]
pub fn is_reserved(path: &str) -> bool {
    let under = |root: &str| {
        path.strip_prefix(root)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    if RESERVED_ROOTS.iter().any(|root| under(root)) {
        return true;
    }
    let mut segments = path.split('/').skip(1);
    segments.next() == Some("w") && segments.next().is_some() && segments.next() == Some("mcp")
}

/// Why the console cannot be served.
#[derive(Debug, thiserror::Error)]
pub enum ConsoleError {
    /// The build has no fallback page.
    #[error("the console build has no {FALLBACK}")]
    NoFallback,
    /// The hash list is missing or malformed.
    #[error("the console build's {HASHES_FILE}: {0}")]
    Hashes(String),
    /// A configured `connect-src` origin is not `http(s)://host[:port]` ([`Console::connect_to`]).
    #[error("`{0}` is not an origin the console may connect to: http(s)://host[:port] only")]
    Origin(String),
    /// A compiled-in file has a name no address can reach ([`Console::compiled`]).
    #[error(
        "the console build's file `{0}` has a name the server cannot serve (plain characters only)"
    )]
    FileName(String),
    /// The directory cannot be read.
    #[error("the console directory {path}: {error}")]
    Dir {
        /// The directory.
        path: PathBuf,
        /// The failure.
        error: std::io::Error,
    },
}

/// Where the files come from.
enum Files {
    /// Compiled in: path (with its leading `/`) to bytes.
    Table(HashMap<&'static str, &'static [u8]>),
    /// A build directory, read on each request (development).
    Dir(PathBuf),
    /// No build: the one-line page.
    Missing,
}

/// The console's files and its policy header.
pub struct Console {
    files: Files,
    /// The build's `script-src` hashes; empty for [`Console::missing`].
    script_src: Vec<String>,
    /// `connect-src` origins besides `'self'`.
    connect: Vec<String>,
    policy: HeaderValue,
}

impl fmt::Debug for Console {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let files = match &self.files {
            Files::Table(table) => format!("{} compiled-in files", table.len()),
            Files::Dir(path) => format!("the directory {}", path.display()),
            Files::Missing => "no build".to_owned(),
        };
        f.debug_struct("Console")
            .field("files", &files)
            .finish_non_exhaustive()
    }
}

impl Console {
    /// The compiled-in build: each `(path, bytes)` with the path relative to the build directory (`/` separated,
    /// no leading `/`). An empty table is a binary built without the console ([`Console::missing`]).
    ///
    /// # Errors
    /// [`ConsoleError::NoFallback`] or [`ConsoleError::Hashes`] when the table is not a whole build;
    /// [`ConsoleError::FileName`] for a file whose name no address reaches, so `serve` stops before the bind
    /// instead of answering that file's address with the fallback page.
    pub fn compiled(files: &'static [(&'static str, &'static [u8])]) -> Result<Self, ConsoleError> {
        if files.is_empty() {
            return Ok(Self::missing());
        }
        if let Some((path, _)) = files
            .iter()
            .find(|(path, _)| !is_file_path(&format!("/{}", path.trim_start_matches('/'))))
        {
            return Err(ConsoleError::FileName((*path).to_owned()));
        }
        let table: HashMap<&'static str, &'static [u8]> = files
            .iter()
            .map(|(path, bytes)| (path.trim_start_matches('/'), *bytes))
            .collect();
        let key = |path: &'static str| path.trim_start_matches('/');
        if !table.contains_key(key(FALLBACK)) {
            return Err(ConsoleError::NoFallback);
        }
        let hashes = table
            .get(key(HASHES_FILE))
            .ok_or_else(|| ConsoleError::Hashes("missing".to_owned()))?;
        let script_src = script_hashes(hashes)?;
        Ok(Self {
            policy: policy(&script_src, &[])?,
            script_src,
            connect: Vec::new(),
            files: Files::Table(table),
        })
    }

    /// A build directory (`ui/apps/console/build`), read again on each request so a rebuild shows without a
    /// restart; the hash list is read now, so a rebuild that changes the start script needs a restart.
    ///
    /// # Errors
    /// [`ConsoleError`] when the directory, its fallback page or its hash list cannot be read.
    pub fn dir(path: &Path) -> Result<Self, ConsoleError> {
        let root = path.canonicalize().map_err(|error| ConsoleError::Dir {
            path: path.to_owned(),
            error,
        })?;
        if !root.join(FALLBACK.trim_start_matches('/')).is_file() {
            return Err(ConsoleError::NoFallback);
        }
        let hashes = std::fs::read(root.join(HASHES_FILE.trim_start_matches('/')))
            .map_err(|e| ConsoleError::Hashes(e.to_string()))?;
        let script_src = script_hashes(&hashes)?;
        Ok(Self {
            policy: policy(&script_src, &[])?,
            script_src,
            connect: Vec::new(),
            files: Files::Dir(root),
        })
    }

    /// No build: every console path gets [`MISSING_PAGE`].
    #[must_use]
    pub fn missing() -> Self {
        Self {
            files: Files::Missing,
            script_src: Vec::new(),
            connect: Vec::new(),
            policy: HeaderValue::from_static(
                "default-src 'none'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'",
            ),
        }
    }

    /// The console with `origins` added to `connect-src` after `'self'`: each `http(s)://host[:port]` (a final `/`
    /// is dropped), the server's configuration (the object store's public address, where upload part URLs go).
    /// [`Console::missing`] has no page that connects anywhere, so its policy stays as it is.
    ///
    /// # Errors
    /// [`ConsoleError::Origin`] for anything else (a path, a query, user info, another scheme, a character a host
    /// does not have), so `serve` stops before the bind instead of sending a policy that names it.
    pub fn connect_to<S: AsRef<str>>(mut self, origins: &[S]) -> Result<Self, ConsoleError> {
        for origin in origins {
            let origin = origin.as_ref();
            let bare = origin.strip_suffix('/').unwrap_or(origin);
            if !is_origin(bare) {
                return Err(ConsoleError::Origin(origin.to_owned()));
            }
            if !self.connect.iter().any(|known| known == bare) {
                self.connect.push(bare.to_owned());
            }
        }
        if !matches!(self.files, Files::Missing) {
            self.policy = policy(&self.script_src, &self.connect)?;
        }
        Ok(self)
    }

    /// Whether [`Console::connect_to`] takes `origin`. A host the policy header cannot name (`krishiv_minio`, a
    /// container's name with `_`) is a working address for the server, so the caller may leave it out instead.
    #[must_use]
    pub fn can_connect_to(origin: &str) -> bool {
        is_origin(origin.strip_suffix('/').unwrap_or(origin))
    }

    /// Whether the console's files are present (not [`Console::missing`]).
    #[must_use]
    pub fn is_built(&self) -> bool {
        !matches!(self.files, Files::Missing)
    }

    /// `router` with the console in front of it (see the module documentation).
    pub fn serve(self, router: Router) -> Router {
        router.layer(axum::middleware::from_fn_with_state(
            Arc::new(self),
            console_or_next,
        ))
    }

    /// The bytes of the build file at `path` (with its leading `/`), if it is one.
    async fn file(&self, path: &str) -> Option<Bytes> {
        if !is_file_path(path) {
            return None;
        }
        let relative = path.trim_start_matches('/');
        match &self.files {
            Files::Table(table) => table.get(relative).map(|bytes| Bytes::from_static(bytes)),
            Files::Dir(root) => {
                let file = root.join(relative);
                // `is_file_path` refused `..` segments; the canonical form must still lie under the root (a
                // symbolic link in the build points nowhere else).
                let file = tokio::fs::canonicalize(&file).await.ok()?;
                if !file.starts_with(root) || !tokio::fs::metadata(&file).await.ok()?.is_file() {
                    return None;
                }
                tokio::fs::read(&file).await.ok().map(Bytes::from)
            }
            Files::Missing => None,
        }
    }

    async fn answer(&self, path: &str, head: bool) -> Response {
        let mut headers = self.headers();
        let (status, body) = if !self.is_built() {
            headers.insert(CONTENT_TYPE, HTML);
            headers.insert(CACHE_CONTROL, NO_CACHE);
            (StatusCode::OK, Bytes::from_static(MISSING_PAGE.as_bytes()))
        } else if let Some(body) = self.file(path).await {
            headers.insert(CONTENT_TYPE, content_type(path));
            headers.insert(
                CACHE_CONTROL,
                if path.starts_with(IMMUTABLE) {
                    HeaderValue::from_static("public, max-age=31536000, immutable")
                } else {
                    NO_CACHE
                },
            );
            (StatusCode::OK, body)
        } else if path.starts_with(IMMUTABLE) {
            headers.insert(CONTENT_TYPE, TEXT);
            headers.insert(CACHE_CONTROL, NO_CACHE);
            (StatusCode::NOT_FOUND, Bytes::from_static(b"not found"))
        } else if let Some(body) = self.file(FALLBACK).await {
            headers.insert(CONTENT_TYPE, HTML);
            headers.insert(CACHE_CONTROL, NO_CACHE);
            (StatusCode::OK, body)
        } else {
            // The fallback page was there at start (checked) and is gone now: a broken development directory.
            headers.insert(CONTENT_TYPE, TEXT);
            headers.insert(CACHE_CONTROL, NO_CACHE);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Bytes::from_static(b"the console build has no fallback page"),
            )
        };
        // A `HEAD` answer has the length the `GET` would have, without the bytes.
        headers.insert(CONTENT_LENGTH, HeaderValue::from(body.len()));
        let body = if head {
            Body::empty()
        } else {
            Body::from(body)
        };
        (status, headers, body).into_response()
    }

    fn headers(&self) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            HeaderName::from_static("content-security-policy"),
            self.policy.clone(),
        );
        headers.insert(
            HeaderName::from_static("cross-origin-opener-policy"),
            HeaderValue::from_static("same-origin"),
        );
        // The console loads only its own files, so no other origin may embed them and they embed nothing from
        // elsewhere (COEP needs every subresource same-origin or marked by CORP, which all of ours are).
        headers.insert(
            HeaderName::from_static("cross-origin-embedder-policy"),
            HeaderValue::from_static("require-corp"),
        );
        headers.insert(
            HeaderName::from_static("cross-origin-resource-policy"),
            HeaderValue::from_static("same-origin"),
        );
        headers.insert(
            HeaderName::from_static("permissions-policy"),
            HeaderValue::from_static(PERMISSIONS_POLICY),
        );
        headers.insert(
            HeaderName::from_static("x-content-type-options"),
            HeaderValue::from_static("nosniff"),
        );
        headers.insert(
            HeaderName::from_static("referrer-policy"),
            HeaderValue::from_static("no-referrer"),
        );
        headers
    }
}

const HTML: HeaderValue = HeaderValue::from_static("text/html; charset=utf-8");
const TEXT: HeaderValue = HeaderValue::from_static("text/plain; charset=utf-8");
const NO_CACHE: HeaderValue = HeaderValue::from_static("no-cache");

async fn console_or_next(
    State(console): State<Arc<Console>>,
    request: Request,
    next: Next,
) -> Response {
    let method = request.method();
    let path = request.uri().path();
    if (method == Method::GET || method == Method::HEAD) && !is_reserved(path) {
        let head = method == Method::HEAD;
        return console.answer(path, head).await;
    }
    next.run(request).await
}

/// Whether `path` may name a build file: plain characters only (no percent escapes, so the address and the file
/// name are the same text), no empty, `.` or `..` segment. Anything else is never a file and gets the fallback.
/// The set is `[A-Za-z0-9/._@~+-]`; `servable` in `platformd/build.rs` refuses other names at build time, so keep
/// the two sets the same.
fn is_file_path(path: &str) -> bool {
    let Some(relative) = path.strip_prefix('/') else {
        return false;
    };
    !relative.is_empty()
        && relative.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'-' | b'_' | b'@' | b'~' | b'+')
        })
        && relative
            .split('/')
            .all(|segment| !matches!(segment, "" | "." | ".."))
}

fn content_type(path: &str) -> HeaderValue {
    let extension = path.rsplit_once('.').map_or("", |(_, e)| e);
    HeaderValue::from_static(match extension {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "webmanifest" => "application/manifest+json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "wasm" => "application/wasm",
        "woff" => "font/woff",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    })
}

/// Whether `text` is `http(s)://host[:port]`: a host of letters, digits, `-` and `.` (or a bracketed IPv6
/// address), a port of 1 to 5 digits, nothing after.
fn is_origin(text: &str) -> bool {
    let Some(authority) = text
        .strip_prefix("https://")
        .or_else(|| text.strip_prefix("http://"))
    else {
        return false;
    };
    let (host_ok, port) = match authority.strip_prefix('[') {
        Some(v6) => {
            let Some((addr, after)) = v6.split_once(']') else {
                return false;
            };
            let ok = !addr.is_empty()
                && addr
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() || matches!(b, b':' | b'.'));
            (ok, after)
        }
        None => {
            let (host, after) = authority
                .find(':')
                .map_or((authority, ""), |i| authority.split_at(i));
            let ok = !host.is_empty()
                && !host.starts_with(['.', '-'])
                && host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'));
            (ok, after)
        }
    };
    let port_ok = port.is_empty()
        || port
            .strip_prefix(':')
            .is_some_and(|p| (1..=5).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit()));
    host_ok && port_ok
}

/// The build's `script-src` hashes from [`HASHES_FILE`], each `'sha256-<base64>'`.
fn script_hashes(hashes_json: &[u8]) -> Result<Vec<String>, ConsoleError> {
    #[derive(serde::Deserialize)]
    struct Hashes {
        #[serde(rename = "script-src")]
        script_src: Vec<String>,
    }
    let hashes: Hashes =
        serde_json::from_slice(hashes_json).map_err(|e| ConsoleError::Hashes(e.to_string()))?;
    if hashes.script_src.is_empty() {
        return Err(ConsoleError::Hashes("no hash".to_owned()));
    }
    for hash in &hashes.script_src {
        let well_formed = hash
            .strip_prefix("'sha256-")
            .and_then(|rest| rest.strip_suffix('\''))
            .is_some_and(|b64| {
                !b64.is_empty()
                    && b64
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
            });
        if !well_formed {
            return Err(ConsoleError::Hashes(format!(
                "`{hash}` is not 'sha256-<base64>'"
            )));
        }
    }
    Ok(hashes.script_src)
}

/// The console's policy header (TA5.2, TA5.12; the same as `scripts/serve.js`) with the build's script hashes and
/// the configured `connect-src` origins (checked by [`Console::connect_to`]).
///
/// Not yet here, as no page needs it today: `report-to` for violations (needs TA5.2's reporting endpoint; queue
/// row W3-f in `queue-opus-platform.md`).
fn policy(script_src: &[String], connect: &[String]) -> Result<HeaderValue, ConsoleError> {
    let connect_src = std::iter::once("'self'")
        .chain(connect.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(" ");
    let policy = [
        "default-src 'none'".to_owned(),
        format!("script-src 'self' {}", script_src.join(" ")),
        "style-src 'self'".to_owned(),
        "img-src 'self' blob:".to_owned(),
        "font-src 'self'".to_owned(),
        format!("connect-src {connect_src}"),
        "manifest-src 'self'".to_owned(),
        // U5 plans the graph layout in a Web Worker from our own origin.
        "worker-src 'self'".to_owned(),
        "frame-src 'none'".to_owned(),
        "frame-ancestors 'none'".to_owned(),
        "base-uri 'none'".to_owned(),
        "form-action 'self'".to_owned(),
        "object-src 'none'".to_owned(),
    ]
    .join("; ");
    HeaderValue::from_str(&policy).map_err(|e| ConsoleError::Hashes(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::get;
    use tower::ServiceExt;

    const HASHES: &[u8] = br#"{"script-src": ["'sha256-abc+/='"]}"#;
    const FILES: &[(&str, &[u8])] = &[
        ("fallback.html", b"<!doctype html><p>fallback"),
        ("csp-script-hashes.json", HASHES),
        ("_app/immutable/entry/start.abc.js", b"export {}"),
        ("_app/version.json", b"{}"),
        ("favicon.svg", b"<svg/>"),
    ];

    fn api() -> Router {
        Router::new()
            .route("/api/v1/version", get(|| async { "version" }))
            .fallback(|| async { (StatusCode::NOT_FOUND, "api 404") })
    }

    async fn call(app: &Router, method: Method, path: &str) -> (StatusCode, HeaderMap, String) {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .body(Body::empty())
            .unwrap_or_default();
        let response = app.clone().oneshot(request).await.unwrap_or_default();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap_or_default();
        (
            status,
            headers,
            String::from_utf8_lossy(&bytes).into_owned(),
        )
    }

    fn header<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
    }

    fn compiled() -> Router {
        match Console::compiled(FILES) {
            Ok(console) => console.serve(api()),
            Err(e) => unreachable!("a whole build: {e}"),
        }
    }

    #[tokio::test]
    async fn a_built_file_answers_with_its_type_and_cache() {
        let app = compiled();
        let (status, headers, body) =
            call(&app, Method::GET, "/_app/immutable/entry/start.abc.js").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "export {}");
        assert_eq!(
            header(&headers, "content-type"),
            "text/javascript; charset=utf-8"
        );
        assert_eq!(
            header(&headers, "cache-control"),
            "public, max-age=31536000, immutable"
        );
        let (_, headers, _) = call(&app, Method::GET, "/favicon.svg").await;
        assert_eq!(header(&headers, "cache-control"), "no-cache");
        assert_eq!(header(&headers, "content-type"), "image/svg+xml");
    }

    #[tokio::test]
    async fn a_page_address_gets_the_fallback_with_the_policy() {
        let app = compiled();
        for path in [
            "/",
            "/login",
            "/w/default/queries",
            "/org/people",
            "/w/x/mcpx",
        ] {
            let (status, headers, body) = call(&app, Method::GET, path).await;
            assert_eq!(status, StatusCode::OK, "{path}");
            assert_eq!(body, "<!doctype html><p>fallback", "{path}");
            assert_eq!(header(&headers, "cache-control"), "no-cache");
            assert_eq!(header(&headers, "content-type"), "text/html; charset=utf-8");
            let policy = header(&headers, "content-security-policy");
            assert!(
                policy.contains("script-src 'self' 'sha256-abc+/='"),
                "{policy}"
            );
            assert!(policy.starts_with("default-src 'none'; "), "{policy}");
            assert_eq!(header(&headers, "x-content-type-options"), "nosniff");
            assert_eq!(header(&headers, "referrer-policy"), "no-referrer");
            assert_eq!(
                header(&headers, "cross-origin-opener-policy"),
                "same-origin"
            );
            assert_eq!(
                header(&headers, "cross-origin-embedder-policy"),
                "require-corp"
            );
            assert_eq!(
                header(&headers, "cross-origin-resource-policy"),
                "same-origin"
            );
            assert_eq!(header(&headers, "permissions-policy"), PERMISSIONS_POLICY);
        }
    }

    #[tokio::test]
    async fn a_missing_chunk_is_404_never_html() {
        let app = compiled();
        for path in ["/_app/immutable/chunks/gone.js", "/_app/immutable/"] {
            let (status, headers, body) = call(&app, Method::GET, path).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
            assert_eq!(body, "not found");
            assert_eq!(
                header(&headers, "content-type"),
                "text/plain; charset=utf-8"
            );
        }
    }

    #[tokio::test]
    async fn reserved_paths_and_other_methods_reach_the_router() {
        let app = compiled();
        assert_eq!(
            call(&app, Method::GET, "/api/v1/version").await.2,
            "version"
        );
        for path in [
            "/api/v1/nothing",
            "/api",
            "/internal/v1/x",
            "/iceberg/v1/config",
            "/.well-known/oauth-protected-resource/w/a/mcp",
            "/w/default/mcp",
            "/w/default/mcp/x",
            "/readyz",
        ] {
            let (status, _, body) = call(&app, Method::GET, path).await;
            assert_eq!(
                (status, body.as_str()),
                (StatusCode::NOT_FOUND, "api 404"),
                "{path}"
            );
        }
        let (status, _, body) = call(&app, Method::POST, "/login").await;
        assert_eq!((status, body.as_str()), (StatusCode::NOT_FOUND, "api 404"));
    }

    #[tokio::test]
    async fn head_has_the_headers_and_no_body() {
        let app = compiled();
        let (status, headers, body) = call(&app, Method::HEAD, "/login").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "");
        assert_eq!(header(&headers, "cache-control"), "no-cache");
    }

    #[tokio::test]
    async fn an_odd_path_is_never_a_file() {
        let app = compiled();
        for path in [
            "/_app/../fallback.html",
            "/_app/immutable/entry/start%2Eabc.js",
            "/_app/immutable//entry/start.abc.js",
        ] {
            let (_, _, body) = call(&app, Method::GET, path).await;
            assert_ne!(body, "export {}", "{path}");
        }
        assert!(!is_file_path("/"));
        assert!(!is_file_path("/a/./b"));
        assert!(!is_file_path("relative"));
        assert!(is_file_path("/_app/immutable/x-1_2.js"));
    }

    #[tokio::test]
    async fn no_build_serves_the_one_line_page() {
        let app = match Console::compiled(&[]) {
            Ok(console) => {
                assert!(!console.is_built());
                console.serve(api())
            }
            Err(e) => unreachable!("an empty table is no build: {e}"),
        };
        let (status, _, body) = call(&app, Method::GET, "/w/default").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, MISSING_PAGE);
        assert!(body.contains("--features console"));
        assert_eq!(
            call(&app, Method::GET, "/api/v1/version").await.2,
            "version"
        );
    }

    #[test]
    fn an_incomplete_build_is_refused() {
        const NO_FALLBACK: &[(&str, &[u8])] = &[("csp-script-hashes.json", HASHES)];
        assert!(matches!(
            Console::compiled(NO_FALLBACK),
            Err(ConsoleError::NoFallback)
        ));
        const NO_HASHES: &[(&str, &[u8])] = &[("fallback.html", b"x")];
        assert!(matches!(
            Console::compiled(NO_HASHES),
            Err(ConsoleError::Hashes(_))
        ));
        for bad in [
            &br#"{"script-src": []}"#[..],
            br#"{"script-src": ["'sha256-a'; script-src *"]}"#,
            br#"{"script-src": ["'unsafe-inline'"]}"#,
            b"not json",
        ] {
            assert!(matches!(script_hashes(bad), Err(ConsoleError::Hashes(_))));
        }
    }

    #[tokio::test]
    async fn configured_origins_join_connect_src() {
        let console = match Console::compiled(FILES)
            .and_then(|c| {
                c.connect_to(&[
                    "https://store.example:9443/",
                    "http://10.0.0.5:9000",
                    "http://[::1]:9000",
                ])
            })
            .and_then(|c| c.connect_to(&["http://10.0.0.5:9000"]))
        {
            Ok(console) => console,
            Err(e) => unreachable!("{e}"),
        };
        let app = console.serve(api());
        let (_, headers, _) = call(&app, Method::GET, "/").await;
        let policy = header(&headers, "content-security-policy");
        assert!(
            policy.contains(
                "; connect-src 'self' https://store.example:9443 http://10.0.0.5:9000 http://[::1]:9000; "
            ),
            "{policy}"
        );
        assert!(
            policy.contains("script-src 'self' 'sha256-abc+/='"),
            "{policy}"
        );
    }

    #[test]
    fn an_origin_is_scheme_host_and_port_only() {
        for good in [
            "http://minio",
            "https://s3.eu-west-1.amazonaws.com",
            "http://127.0.0.1:9000",
            "https://[fe80::1]",
        ] {
            assert!(is_origin(good), "{good}");
        }
        for bad in [
            "",
            "minio:9000",
            "ftp://minio",
            "http://",
            "http://:9000",
            "http://minio:",
            "http://minio:123456",
            "http://minio/bucket",
            "http://minio?x",
            "http://u:p@minio",
            "http://minio; script-src *",
            "http://mi nio",
            "http://.minio",
            "http://[]",
            "http://[::1",
            "http://[::1]x",
            "*",
            "'self'",
        ] {
            assert!(!is_origin(bad), "{bad}");
        }
        let refused = Console::compiled(FILES).and_then(|c| c.connect_to(&["http://minio/bucket"]));
        assert!(matches!(refused, Err(ConsoleError::Origin(o)) if o == "http://minio/bucket"));
        // No page connects anywhere without a build: its policy keeps `default-src 'none'` alone.
        let missing = Console::missing().connect_to(&["http://minio"]);
        assert!(
            matches!(missing, Ok(c) if !c.connect.is_empty() && c.policy.to_str().is_ok_and(|p| !p.contains("minio")))
        );
    }

    #[test]
    fn reserved_roots() {
        for path in [
            "/api",
            "/api/",
            "/api/v1/x",
            "/w/a/mcp",
            "/w/a/mcp/",
            "/livez",
            "/metrics",
        ] {
            assert!(is_reserved(path), "{path}");
        }
        for path in [
            "/",
            "/apix",
            "/w/a",
            "/w/a/queries",
            "/w/a/mcpz",
            "/w",
            "/x/a/mcp",
            "/livezz",
        ] {
            assert!(!is_reserved(path), "{path}");
        }
    }

    #[test]
    fn a_compiled_file_no_address_reaches_is_refused() {
        const ODD: &[(&str, &[u8])] = &[
            ("fallback.html", b"x"),
            ("csp-script-hashes.json", HASHES),
            ("static/a file (1).png", b"x"),
        ];
        assert!(matches!(
            Console::compiled(ODD),
            Err(ConsoleError::FileName(name)) if name == "static/a file (1).png"
        ));
    }

    #[tokio::test]
    async fn head_has_the_length_of_get() {
        let app = compiled();
        let (_, get_headers, body) = call(&app, Method::GET, "/favicon.svg").await;
        let (_, head_headers, empty) = call(&app, Method::HEAD, "/favicon.svg").await;
        assert_eq!(empty, "");
        assert_eq!(
            header(&get_headers, "content-length"),
            body.len().to_string()
        );
        assert_eq!(
            header(&head_headers, "content-length"),
            body.len().to_string()
        );
    }

    /// `scripts/serve.js` (the U6 run's stand-in) and this module send the same policy, `script-src` apart; the
    /// stand-in's `connect-src` takes the store's public origin from the variable `platformd` reads it from.
    #[test]
    fn the_policy_is_the_stand_ins() {
        let serve_js = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../ui/apps/console/scripts/serve.js");
        let text = std::fs::read_to_string(&serve_js).unwrap_or_default();
        let block = text
            .split_once("export const policy = [")
            .and_then(|(_, rest)| rest.split_once("].join"))
            .map_or("", |(block, _)| block);
        let theirs: Vec<&str> = block
            .lines()
            .map(str::trim)
            .filter(|l| l.starts_with('"') || l.starts_with('`'))
            .map(|l| {
                l.trim_end_matches(',')
                    .trim_matches(|c| c == '"' || c == '`')
            })
            .filter(|l| !l.starts_with("script-src"))
            .map(|l| {
                if l == r#"connect-src ${connect.join(" ")}"# {
                    "connect-src 'self'"
                } else {
                    l
                }
            })
            .collect();
        assert!(
            text.contains(
                r#"const connect = ["'self'", ...storeOrigins(process.env.KRISHIV_OBJECT_STORE_PUBLIC_URL)];"#
            ),
            "the stand-in's connect-src"
        );
        assert!(
            theirs.len() > 5,
            "no policy found in {}",
            serve_js.display()
        );
        let ours = match script_hashes(HASHES).and_then(|hashes| policy(&hashes, &[])) {
            Ok(value) => value.to_str().unwrap_or_default().to_owned(),
            Err(e) => unreachable!("{e}"),
        };
        let ours: Vec<&str> = ours
            .split("; ")
            .filter(|d| !d.starts_with("script-src"))
            .collect();
        assert_eq!(ours, theirs);
        let permissions = text
            .split_once("export const permissionsPolicy =")
            .and_then(|(_, rest)| rest.split_once(';'))
            .map_or("", |(value, _)| value.trim().trim_matches('"'));
        assert_eq!(permissions, PERMISSIONS_POLICY, "{}", serve_js.display());
    }
}
