// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A catalog that speaks the Iceberg REST protocol, read only: a test of the connection, the names of its namespaces,
//! tables and views, and what one table has. Only `GET`s are sent, besides the one `POST` that gets a token. Nothing
//! here asks for credentials of a storage, and what a server sends of them is not read.
//!
//! - A namespace `a.b` is one schema with its levels joined by `.`. A level that holds a `.` itself is left out, with
//!   all below it, and the listing says so.
//! - The protocol has no call that tells the columns of more than one table, so a listing has names only.
//! - Each request is a connection of its own, over `https`, to an address that the same rules judged as a database's.
//!   No redirect is followed, and the `uri` that a server's configuration may name is not used: the token goes only
//!   where the connection says.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt::{self, Write as _};
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use hyper::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue};
use hyper::{Method, StatusCode};
use krishiv_platform_external_postgres::listing::{Column, MAX_BYTES, Schema, Table, TableKind};
use krishiv_platform_external_postgres::{Egress, Reason, Roots, Zeroizing};
use krishiv_platform_outbound::client::tls_config_with_tls12;
use krishiv_platform_outbound::{
    Client, Dial, DialFuture, Limits, OutboundError, Request, Resolve, ResolveFuture,
    Rules as Outbound, SystemResolver, TcpDial,
};
use serde::Deserialize;
use serde_json::Value;
use tokio::task::JoinSet;
use tokio::time::{Instant, timeout, timeout_at};
use url::{Host, Url};

use super::platformd::{CatalogTarget, TableName};
use super::probe::{CA_UNUSABLE, Found, LOGIN, REACH, Rules, TLS};

/// The checks, in the order in which they are made and told.
pub(super) const NAMES: &[&str] = &[REACH, TLS, LOGIN, CATALOG];
const CATALOG: &str = "catalog";

/// The bound on resolving a name.
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(5);

/// The bound on connecting to an address.
const DIAL_TIMEOUT: Duration = Duration::from_secs(8);

/// The bound on one request with all of the above, so a request that ends by it had its connection.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// The most bytes of one answer with names, and of the configuration and a token.
const NAMES_BODY: usize = 8 * 1024 * 1024;

/// The most bytes of one answer about a table: it has the table's whole metadata.
const TABLE_BODY: usize = 32 * 1024 * 1024;

/// The requests of one listing that run at once.
const AT_ONCE: usize = 8;

/// The most namespaces of one listing.
const MAX_NAMESPACES: usize = 1_000;

/// The most tables and views that a listing has of one namespace.
const MAX_TABLES: usize = 10_000;

/// The most pages that are read of one answer.
const MAX_PAGES: usize = 1_000;

/// The names that a page is asked to have, when an answer in one piece is too large.
const PAGE: usize = 1_000;

/// What is kept of the time to hand over what was read.
const TO_HAND_OVER: Duration = Duration::from_millis(500);

/// `program_limit_exceeded`, for an answer that is too large, as for a database.
const TOO_LARGE: &str = "54000";

/// What a listing read. It has names of a customer, so it has no `Debug`.
pub(super) struct Names {
    /// The namespaces in the order of their names.
    pub(super) namespaces: Vec<Namespace>,
    /// Whether whole namespaces were left out.
    pub(super) truncated: bool,
}

/// One namespace.
pub(super) struct Namespace {
    /// Its levels, joined by `.`.
    pub(super) name: String,
    /// Whether some of its tables were left out, or could not be read.
    pub(super) truncated: bool,
    pub(super) tables: Vec<Entry>,
}

/// A table or a view.
pub(super) struct Entry {
    pub(super) name: String,
    pub(super) view: bool,
}

/// How a name becomes an address and a connection. Tests give their own.
#[derive(Clone, Debug)]
pub(super) struct Net {
    resolver: Arc<dyn Resolve>,
    dial: Arc<dyn Dial>,
    /// Only in tests: their servers have no TLS.
    allow_http: bool,
}

impl Net {
    pub(super) fn system() -> Self {
        Self {
            resolver: Arc::new(SystemResolver),
            dial: Arc::new(TcpDial),
            allow_http: false,
        }
    }
}

/// The rules for a database's address, held against each address of a name and again right before the connection: a
/// `uri` with an address in it is not resolved.
#[derive(Debug)]
struct Gate {
    egress: Egress,
    net: Net,
}

/// What [`Gate`] tells [`trouble`] in the text of its errors.
const REFUSED: &str = "egress_refused";
const LATE: &str = "tcp_timeout";

impl Resolve for Gate {
    fn resolve<'a>(&'a self, host: &'a str, port: u16) -> ResolveFuture<'a> {
        Box::pin(async move {
            let addresses = timeout(RESOLVE_TIMEOUT, self.net.resolver.resolve(host, port))
                .await
                .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??;
            if addresses.iter().all(|a| self.egress.allowed(a.ip())) {
                Ok(addresses)
            } else {
                Err(io::Error::other(REFUSED))
            }
        })
    }
}

impl Dial for Gate {
    fn dial(&self, addr: SocketAddr) -> DialFuture<'_> {
        Box::pin(async move {
            if !self.egress.allowed(addr.ip()) {
                return Err(io::Error::other(REFUSED));
            }
            match timeout(DIAL_TIMEOUT, self.net.dial.dial(addr)).await {
                Ok(Err(e)) if e.kind() == io::ErrorKind::TimedOut => Err(io::Error::other(LATE)),
                Ok(dialed) => dialed,
                Err(_) => Err(io::Error::other(LATE)),
            }
        })
    }
}

/// Why a request gave nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Trouble {
    /// There was no connection: the check that failed, and our word.
    Connection(&'static str, &'static str),
    /// There was one, and no answer in time.
    Late,
    /// There was one, and it broke off.
    Broken,
    /// The answer has too many bytes.
    TooLarge,
    /// The server answered with this status, and whether with an error as the protocol writes one.
    Status(StatusCode, bool),
    /// The answer is none of the protocol.
    Foreign,
}

fn trouble(error: &OutboundError) -> Trouble {
    match error {
        // `platformd` takes none that is no address.
        OutboundError::BadUrl(_) => Trouble::Connection(REACH, Reason::DnsFailed.word()),
        OutboundError::Unresolved { reason, .. } if reason != REFUSED => {
            Trouble::Connection(REACH, Reason::DnsFailed.word())
        }
        OutboundError::Unresolved { .. } | OutboundError::Refused { .. } => {
            Trouble::Connection(REACH, Reason::EgressRefused.word())
        }
        OutboundError::Connect(text) => {
            let reason = if text.ends_with(REFUSED) {
                Reason::EgressRefused
            } else if text.ends_with(LATE) {
                Reason::TcpTimeout
            } else {
                Reason::TcpRefused
            };
            Trouble::Connection(REACH, reason.word())
        }
        OutboundError::Tls(text) => {
            // The client tells it as text only. Another wording makes this the more general word.
            let name = text.contains("not valid for name") || text.contains("NotValidForName");
            let reason = if name {
                Reason::TlsNameMismatch
            } else {
                Reason::TlsFailed
            };
            Trouble::Connection(TLS, reason.word())
        }
        OutboundError::Http(_) => Trouble::Broken,
        OutboundError::Deadline(_) => Trouble::Late,
        OutboundError::TooLarge(_) => Trouble::TooLarge,
    }
}

/// What a request was for, which decides what a refusal of it means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Token,
    Catalog,
    Table,
}

/// Writes into `found` what a failed request means.
fn fail(found: &mut Found, step: Step, trouble: Trouble) {
    let check = if step == Step::Token { LOGIN } else { CATALOG };
    let word = match trouble {
        Trouble::Connection(check, word) => return found.fail_as(check, word),
        Trouble::TooLarge => return found.fail(check, &Reason::ServerError(TOO_LARGE.to_owned())),
        // The first check without an answer, for it did not get it in time.
        Trouble::Late => return found.out_of_time(),
        Trouble::Broken => "catalog_error",
        Trouble::Status(status, _)
            if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS =>
        {
            "catalog_error"
        }
        // Whatever else a token server says, it gave no token.
        _ if step == Step::Token => "token_refused",
        Trouble::Status(StatusCode::UNAUTHORIZED, _) => {
            return found.fail_as(LOGIN, "token_refused");
        }
        Trouble::Status(StatusCode::FORBIDDEN, _) => "catalog_forbidden",
        Trouble::Status(StatusCode::NOT_FOUND, _) if step == Step::Table => "table_missing",
        // A catalog says `400` to a request without the warehouse that it needs.
        Trouble::Status(StatusCode::NOT_FOUND | StatusCode::BAD_REQUEST, true)
            if step == Step::Catalog =>
        {
            "warehouse_missing"
        }
        Trouble::Status(..) | Trouble::Foreign => "not_a_catalog",
    };
    found.fail_as(check, word);
}

#[derive(Deserialize)]
struct Token {
    #[serde(deserialize_with = "super::platformd::zeroized")]
    access_token: Zeroizing<String>,
    #[serde(default)]
    token_type: Option<String>,
}

/// The configuration. A catalog always sends both maps, so an answer without them is of something else.
#[derive(Deserialize)]
struct Config {
    defaults: HashMap<String, Value>,
    overrides: HashMap<String, Value>,
    /// The routes the server has. Left out by one that does not tell.
    #[serde(default)]
    endpoints: Option<Vec<String>>,
}

/// An error as the protocol writes one. What it says is not kept.
#[derive(Deserialize)]
struct Refusal {
    #[serde(rename = "error")]
    _error: RefusalBody,
}

#[derive(Deserialize)]
struct RefusalBody {
    #[serde(rename = "type")]
    _type: String,
}

#[derive(Deserialize)]
struct Identifier {
    name: String,
}

/// One page of namespaces, of tables or of views.
#[derive(Deserialize, Default)]
struct Page {
    #[serde(default)]
    namespaces: Option<Vec<Vec<String>>>,
    #[serde(default)]
    identifiers: Option<Vec<Identifier>>,
    #[serde(default, rename = "next-page-token")]
    next: Option<String>,
}

/// A signed-in client of one catalog.
struct Session {
    client: Client,
    /// The address before `/v1`, without a `/` at its end.
    base: String,
    token: HeaderValue,
    /// `v1`, with the prefix that the catalog asks for.
    root: String,
    /// Whether the catalog may have views.
    views: bool,
}

/// `text` as a part of a path or a value of a query: every byte but the unreserved ones is escaped.
fn escaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            // Writing to a `String` does not fail.
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// A name as one part of a path. `None` for the two that mean another folder there, escaped or not.
fn part(name: &str) -> Option<String> {
    (!matches!(name, "" | "." | "..")).then(|| escaped(name))
}

/// The levels of a namespace as one part of a path.
fn levels_part(levels: &[String]) -> String {
    escaped(&levels.join("\u{1f}"))
}

/// The start of every path after the configuration.
fn root_of(config: &Config) -> Option<String> {
    let prefix = [&config.overrides, &config.defaults]
        .into_iter()
        .find_map(|map| map.get("prefix"))
        .and_then(Value::as_str)
        .map(|prefix| prefix.trim_matches('/'))
        .filter(|prefix| !prefix.is_empty());
    let Some(prefix) = prefix else {
        return Some("v1".to_owned());
    };
    // It is a path already, so it is taken as it is, if it can only be one below `v1`.
    let plain = prefix
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-._~%/:@+=,".contains(&b));
    let climbs = prefix.split('/').any(|part| {
        let part = part.to_ascii_lowercase().replace("%2e", ".");
        matches!(part.as_str(), "" | "." | "..")
    });
    (plain && !climbs).then(|| format!("v1/{prefix}"))
}

fn has_views(config: &Config) -> bool {
    config.endpoints.as_ref().is_none_or(|all| {
        all.iter()
            .any(|e| e.starts_with("GET ") && e.ends_with("/namespaces/{namespace}/views"))
    })
}

fn bearer(token: &str) -> Option<HeaderValue> {
    let text = Zeroizing::new(format!("Bearer {token}"));
    let mut value = HeaderValue::from_str(&text).ok()?;
    value.set_sensitive(true);
    (!token.is_empty()).then_some(value)
}

/// The host as the client compares it: an IPv6 address without brackets, a name without its last dot.
fn host_of(uri: &str) -> Option<String> {
    let url = Url::parse(uri).ok()?;
    Some(match url.host()? {
        Host::Domain(name) => name.trim_end_matches('.').to_owned(),
        Host::Ipv4(address) => address.to_string(),
        Host::Ipv6(address) => address.to_string(),
    })
}

/// A client for the addresses of `target` and no other private one.
fn client_for(
    target: &CatalogTarget,
    rules: &Rules,
    net: &Net,
    max_body: usize,
    found: &mut Found,
) -> Option<Client> {
    let roots = target
        .tls_ca
        .as_ref()
        .map_or(Roots::Public, |pem| Roots::Pem(pem.as_bytes()));
    let tls = roots
        .trusted()
        .ok()
        .and_then(|roots| tls_config_with_tls12(roots).ok());
    let Some(tls) = tls else {
        found.fail_as(TLS, CA_UNUSABLE);
        return None;
    };
    let egress = rules.egress_or_refuse(&target.refuse, found)?;
    let hosts = [Some(target.uri.as_str()), target.token_uri.as_deref()];
    let outbound = Outbound {
        egress: krishiv_platform_outbound::Egress {
            cell_ranges: egress.deny.clone(),
            // A customer's catalog may be at a private address, as a database may.
            allow_private_hosts: hosts.into_iter().flatten().filter_map(host_of).collect(),
        },
        allow_http: net.allow_http,
    };
    let limits = Limits {
        deadline: REQUEST_TIMEOUT,
        max_body,
    };
    let gate = Arc::new(Gate {
        egress,
        net: net.clone(),
    });
    Some(Client::with_parts(
        outbound,
        limits,
        Arc::<Gate>::clone(&gate),
        gate,
        tls,
    ))
}

/// Sends `request`, and answers the body of a `200`.
async fn sent(client: &Client, request: &Request) -> Result<axum::body::Bytes, Trouble> {
    let answer = client.send(request).await.map_err(|e| trouble(&e))?;
    if answer.status == StatusCode::OK {
        return Ok(answer.body);
    }
    let told = serde_json::from_slice::<Refusal>(&answer.body).is_ok();
    Err(Trouble::Status(answer.status, told))
}

/// Gets a token for the client's secret. A catalog's own token route takes the secret in the form, and so does every
/// token server that this release knows of.
async fn token(client: &Client, target: &CatalogTarget) -> Result<HeaderValue, Trouble> {
    let mut form = Zeroizing::new(String::from("grant_type=client_credentials"));
    let secret = Zeroizing::new(escaped(&target.credential));
    // The scope that the protocol names for a catalog's own route. Another server has scopes of its own.
    let scope = match (&target.scope, &target.token_uri) {
        (Some(scope), _) => Some(scope.as_str()),
        (None, None) => Some("catalog"),
        (None, Some(_)) => None,
    };
    for (name, value) in [
        ("client_id", target.client_id.as_deref().map(escaped)),
        ("scope", scope.map(escaped)),
    ] {
        if let Some(value) = value {
            form.push('&');
            form.push_str(name);
            form.push('=');
            form.push_str(&value);
        }
    }
    form.push_str("&client_secret=");
    form.push_str(&secret);
    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/x-www-form-urlencoded"),
    );
    let url = match &target.token_uri {
        Some(uri) => uri.clone(),
        None => format!("{}/v1/oauth/tokens", target.uri),
    };
    let request = Request {
        method: Method::POST,
        url,
        headers,
        body: axum::body::Bytes::copy_from_slice(form.as_bytes()),
    };
    let body = sent(client, &request).await?;
    let token: Token = serde_json::from_slice(&body).map_err(|_| Trouble::Foreign)?;
    let is_bearer = token
        .token_type
        .as_ref()
        .is_none_or(|kind| kind.eq_ignore_ascii_case("bearer"));
    bearer(&token.access_token)
        .filter(|_| is_bearer)
        .ok_or(Trouble::Foreign)
}

fn get(url: String, token: Option<&HeaderValue>) -> Request {
    let mut request = Request::get(url);
    request
        .headers
        .insert(ACCEPT, HeaderValue::from_static("application/json"));
    if let Some(token) = token {
        request.headers.insert(AUTHORIZATION, token.clone());
    }
    request
}

/// Whether the server was reached, over TLS, although the request may have failed.
fn note_reached(found: &mut Found, trouble: Option<Trouble>) {
    match trouble {
        Some(Trouble::Connection(check, _)) if check == REACH => {}
        // Nothing tells whether the handshake was over.
        Some(Trouble::Connection(..) | Trouble::Late) => found.pass(REACH),
        _ => {
            found.pass(REACH);
            found.pass(TLS);
        }
    }
}

/// Signs in and reads the configuration. `None`: a check failed, and `found` has it.
async fn open(
    target: &CatalogTarget,
    rules: &Rules,
    net: &Net,
    max_body: usize,
    found: &mut Found,
) -> Option<Session> {
    let client = client_for(target, rules, net, max_body, found)?;
    let mut config_url = format!("{}/v1/config", target.uri);
    if let Some(warehouse) = &target.warehouse {
        config_url.push_str("?warehouse=");
        config_url.push_str(&escaped(warehouse));
    }
    let token = if target.auth == "bearer" {
        bearer(&target.credential).ok_or(Trouble::Foreign)
    } else {
        if target.token_uri.is_some() {
            // So that the first two checks are of the catalog, and not of the token server.
            let asked = sent(&client, &get(config_url.clone(), None)).await.err();
            note_reached(found, asked);
            if let Some(trouble @ (Trouble::Connection(..) | Trouble::Late)) = asked {
                fail(found, Step::Catalog, trouble);
                return None;
            }
        }
        token(&client, target).await
    };
    let token = match token {
        Ok(token) => token,
        Err(trouble) => {
            match (trouble, &target.token_uri) {
                // The token server's connection, which is no part of the catalog's.
                (Trouble::Connection(_, word), Some(_)) => found.fail_as(LOGIN, word),
                _ => {
                    if target.auth != "bearer" {
                        note_reached(found, Some(trouble));
                    }
                    fail(found, Step::Token, trouble);
                }
            }
            return None;
        }
    };
    let answer = sent(&client, &get(config_url, Some(&token))).await;
    note_reached(found, answer.as_ref().err().copied());
    let config = answer.and_then(|body| {
        let config: Config = serde_json::from_slice(&body).map_err(|_| Trouble::Foreign)?;
        let root = root_of(&config).ok_or(Trouble::Foreign)?;
        Ok((config, root))
    });
    match config {
        Ok((config, root)) => {
            found.pass(LOGIN);
            Some(Session {
                client,
                base: target.uri.clone(),
                token,
                root,
                views: has_views(&config),
            })
        }
        Err(trouble) => {
            if matches!(trouble, Trouble::Status(StatusCode::FORBIDDEN, _)) {
                found.pass(LOGIN);
            }
            fail(found, Step::Catalog, trouble);
            None
        }
    }
}

impl Session {
    async fn get(&self, path: &str, query: &str) -> Result<axum::body::Bytes, Trouble> {
        let mark = if query.is_empty() { "" } else { "?" };
        let url = format!("{}/{}/{path}{mark}{query}", self.base, self.root);
        sent(&self.client, &get(url, Some(&self.token))).await
    }

    /// All pages of `path`, and whether some were left out. The first is asked for without a size, which every server
    /// understands; only when that answer is too large is a size asked for. What was read before a page failed is kept.
    async fn pages(&self, path: &str, query: &str, most: usize) -> Result<(Page, bool), Trouble> {
        let mut all = Page::default();
        let mut count = 0;
        let mut asked = query.to_owned();
        let mut sized = "";
        let first = format!("&pageSize={PAGE}");
        let mut last = None;
        for _ in 0..MAX_PAGES {
            let page = self.get(path, &asked).await.and_then(|body| {
                serde_json::from_slice::<Page>(&body).map_err(|_| Trouble::Foreign)
            });
            let page = match page {
                Ok(page) if page.namespaces.is_none() && page.identifiers.is_none() => {
                    Err(Trouble::Foreign)
                }
                other => other,
            };
            let page = match page {
                Ok(page) => page,
                Err(Trouble::TooLarge) if last.is_none() && sized.is_empty() => {
                    sized = &first;
                    asked = paged(query, "", sized);
                    continue;
                }
                Err(trouble) if last.is_none() => return Err(trouble),
                Err(_) => return Ok((all, true)),
            };
            count += page.namespaces.as_ref().map_or(0, Vec::len);
            count += page.identifiers.as_ref().map_or(0, Vec::len);
            all.namespaces
                .get_or_insert_default()
                .extend(page.namespaces.unwrap_or_default());
            all.identifiers
                .get_or_insert_default()
                .extend(page.identifiers.unwrap_or_default());
            let Some(next) = page.next.filter(|next| !next.is_empty()) else {
                return Ok((all, false));
            };
            if count >= most || last.as_ref() == Some(&next) {
                return Ok((all, true));
            }
            asked = paged(query, &next, sized);
            last = Some(next);
        }
        Ok((all, true))
    }

    /// The namespaces right below `parent`, or the first ones.
    async fn namespaces(&self, parent: &[String]) -> Result<(Vec<Vec<String>>, bool), Trouble> {
        let query = if parent.is_empty() {
            String::new()
        } else {
            format!("parent={}", levels_part(parent))
        };
        let (page, truncated) = self.pages("namespaces", &query, MAX_NAMESPACES).await?;
        let mut all = page.namespaces.unwrap_or_default();
        // A server that does not know `parent` sends the first ones again.
        all.retain(|levels| levels.len() == parent.len() + 1 && levels.starts_with(parent));
        Ok((all, truncated))
    }

    /// The tables and views of a namespace, and whether some were left out. `None`: there is no such namespace.
    async fn entries(&self, levels: &[String]) -> Result<Option<(Vec<Entry>, bool)>, Trouble> {
        let namespace = format!("namespaces/{}", levels_part(levels));
        let tables = self
            .pages(&format!("{namespace}/tables"), "", MAX_TABLES)
            .await;
        let (page, mut truncated) = match tables {
            Ok(read) => read,
            Err(Trouble::Status(StatusCode::NOT_FOUND, _)) => return Ok(None),
            Err(trouble) => return Err(trouble),
        };
        let mut entries = entries_of(page, false);
        if self.views && !truncated {
            match self
                .pages(&format!("{namespace}/views"), "", MAX_TABLES)
                .await
            {
                Ok((page, more)) => {
                    truncated |= more;
                    entries.extend(entries_of(page, true));
                }
                // A catalog without views has no such route.
                Err(trouble) if is_no_route(trouble) => {}
                Err(_) => truncated = true,
            }
        }
        if entries.len() > MAX_TABLES {
            entries.truncate(MAX_TABLES);
            truncated = true;
        }
        Ok(Some((entries, truncated)))
    }
}

/// The query of the next page.
fn paged(query: &str, token: &str, sized: &str) -> String {
    let and = if query.is_empty() { "" } else { "&" };
    format!("{query}{and}pageToken={}{sized}", escaped(token))
}

fn entries_of(page: Page, view: bool) -> Vec<Entry> {
    let all = page.identifiers.unwrap_or_default().into_iter();
    all.filter(|i| !i.name.is_empty())
        .map(|i| Entry { name: i.name, view })
        .collect()
}

/// Whether a server that refuses so does not have the route.
fn is_no_route(trouble: Trouble) -> bool {
    matches!(trouble, Trouble::Status(status, _) if matches!(status.as_u16(), 400 | 404 | 405 | 406 | 501))
}

/// Tests the connection, and writes each answer into `found` as soon as it is known.
pub(super) async fn test(target: &CatalogTarget, rules: &Rules, net: &Net, found: &mut Found) {
    let Some(session) = open(target, rules, net, NAMES_BODY, found).await else {
        return;
    };
    match session.namespaces(&[]).await {
        Ok(_) => found.pass(CATALOG),
        Err(trouble) => fail(found, Step::Catalog, trouble),
    }
}

/// One read that a listing waits for.
enum Job {
    Below(Vec<String>),
    Entries(Vec<String>),
}

enum Done {
    Below(Result<(Vec<Vec<String>>, bool), Trouble>),
    Entries(String, Result<Option<(Vec<Entry>, bool)>, Trouble>),
}

async fn job(session: Arc<Session>, job: Job) -> Done {
    match job {
        Job::Below(parent) => Done::Below(session.namespaces(&parent).await),
        Job::Entries(levels) => {
            let entries = session.entries(&levels).await;
            Done::Entries(levels.join("."), entries)
        }
    }
}

/// A listing on its way.
#[derive(Default)]
struct Walk {
    /// A namespace that is not read yet counts as one of which tables were left out.
    read: BTreeMap<String, Namespace>,
    waiting: VecDeque<Job>,
    truncated: bool,
    bytes: usize,
}

impl Walk {
    /// Takes the namespace to be read, and those below it when `below`.
    fn add(&mut self, levels: Vec<String>, below: bool) {
        let told = levels.iter().all(|l| !l.is_empty() && !l.contains('.'));
        let name = levels.join(".");
        if !told || self.read.len() >= MAX_NAMESPACES {
            self.truncated = true;
            return;
        }
        if self.read.contains_key(&name) {
            return;
        }
        self.bytes += name.len();
        self.read.insert(
            name.clone(),
            Namespace {
                name,
                truncated: true,
                tables: Vec::new(),
            },
        );
        if below {
            self.waiting.push_back(Job::Below(levels.clone()));
        }
        self.waiting.push_back(Job::Entries(levels));
    }

    /// Takes what one read gave. `false`: there is no room for more.
    fn take(&mut self, done: Done, first: &mut Option<Trouble>) -> bool {
        match done {
            Done::Below(Ok((all, more))) => {
                self.truncated |= more;
                for levels in all {
                    self.add(levels, true);
                }
            }
            // A catalog without namespaces in namespaces may say so in this way.
            Done::Below(Err(trouble)) => self.truncated |= !is_no_route(trouble),
            Done::Entries(name, Ok(None)) => {
                self.read.remove(&name);
            }
            Done::Entries(name, Ok(Some((tables, truncated)))) => {
                self.bytes += tables.iter().map(|t| t.name.len() + 64).sum::<usize>();
                if self.bytes > MAX_BYTES {
                    self.truncated = true;
                    return false;
                }
                if let Some(namespace) = self.read.get_mut(&name) {
                    namespace.tables = tables;
                    namespace.truncated = truncated;
                }
            }
            // It stays as one of which tables were left out.
            Done::Entries(_, Err(trouble)) => {
                first.get_or_insert(trouble);
            }
        }
        true
    }
}

/// Lists the namespaces, tables and views until `until`. What the time did not suffice for is told as left out. `None`:
/// `found` has the reason.
pub(super) async fn list(
    target: &CatalogTarget,
    rules: &Rules,
    net: &Net,
    until: Instant,
    found: &mut Found,
) -> Option<Names> {
    let until = until.checked_sub(TO_HAND_OVER).unwrap_or(until);
    let session = open(target, rules, net, NAMES_BODY, found).await?;
    let session = Arc::new(session);
    let mut walk = Walk::default();
    if let Some(only) = &target.schemas {
        for schema in only {
            walk.add(schema.split('.').map(str::to_owned).collect(), false);
        }
    } else {
        match session.namespaces(&[]).await {
            Ok((all, more)) => {
                walk.truncated |= more;
                for levels in all {
                    walk.add(levels, true);
                }
            }
            Err(trouble) => {
                fail(found, Step::Catalog, trouble);
                return None;
            }
        }
    }
    let mut first = None;
    let mut worked = target.schemas.is_none() || walk.read.is_empty();
    let mut running = JoinSet::new();
    loop {
        while running.len() < AT_ONCE
            && let Some(next) = walk.waiting.pop_front()
        {
            running.spawn(job(Arc::clone(&session), next));
        }
        match timeout_at(until, running.join_next()).await {
            Ok(None) => break,
            Ok(Some(Ok(done))) => {
                worked |= matches!(done, Done::Entries(_, Ok(_)));
                if !walk.take(done, &mut first) {
                    break;
                }
            }
            // A read that panicked, or the end of the time.
            Ok(Some(Err(_))) => walk.truncated = true,
            Err(_) => {
                walk.truncated = true;
                break;
            }
        }
    }
    // Of the namespaces that were named, not one could be read: that is no listing.
    if !worked {
        fail(found, Step::Catalog, first.unwrap_or(Trouble::Late));
        return None;
    }
    found.pass(CATALOG);
    Some(Names {
        namespaces: walk.read.into_values().collect(),
        truncated: walk.truncated,
    })
}

#[derive(Deserialize)]
struct Loaded {
    metadata: Metadata,
}

/// The parts of a table's or a view's metadata that are shown.
#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Metadata {
    #[serde(default)]
    schemas: Option<Vec<Fields>>,
    /// The one schema of a table of format version 1 that has no `schemas`.
    #[serde(default)]
    schema: Option<Fields>,
    #[serde(default)]
    current_schema_id: Option<i64>,
    #[serde(default)]
    versions: Option<Vec<Version>>,
    #[serde(default)]
    current_version_id: Option<i64>,
    #[serde(default)]
    properties: Option<HashMap<String, Value>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Version {
    version_id: i64,
    schema_id: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Fields {
    #[serde(default)]
    schema_id: Option<i64>,
    fields: Vec<Field>,
    #[serde(default)]
    identifier_field_ids: Option<Vec<i64>>,
}

#[derive(Deserialize)]
struct Field {
    id: i64,
    name: String,
    required: bool,
    #[serde(rename = "type")]
    of: Value,
    #[serde(default)]
    doc: Option<String>,
}

impl Metadata {
    /// The schema that holds now.
    fn current(&mut self, view: bool) -> Option<Fields> {
        let id = if view {
            let current = self.current_version_id?;
            let versions = self.versions.as_ref()?;
            Some(versions.iter().find(|v| v.version_id == current)?.schema_id)
        } else {
            self.current_schema_id
        };
        let at = self.schemas.as_ref().and_then(|all| {
            all.iter()
                .position(|s| s.schema_id.is_some() && s.schema_id == id)
        });
        match (at, &mut self.schemas) {
            (Some(at), Some(all)) => Some(all.swap_remove(at)),
            _ => self.schema.take(),
        }
    }
}

/// The type as the platform writes it: the name that Spark has for the Iceberg type. What has none is written as the
/// server sent it.
fn type_name(of: &Value) -> String {
    match of {
        Value::String(name) => match name.as_str() {
            "long" => "bigint".to_owned(),
            "timestamp" => "timestamp_ntz".to_owned(),
            "timestamptz" => "timestamp".to_owned(),
            "uuid" => "string".to_owned(),
            fixed if fixed.starts_with("fixed[") => "binary".to_owned(),
            decimal if decimal.starts_with("decimal(") => decimal.replace(' ', ""),
            other => other.to_owned(),
        },
        Value::Object(nested) => {
            let inner = |name: &str| nested.get(name).map(type_name);
            let known = match nested.get("type").and_then(Value::as_str) {
                Some("list") => inner("element").map(|element| format!("array<{element}>")),
                Some("map") => inner("key")
                    .zip(inner("value"))
                    .map(|(key, value)| format!("map<{key},{value}>")),
                Some("struct") => nested
                    .get("fields")
                    .and_then(Value::as_array)
                    .and_then(|all| {
                        let fields: Option<Vec<String>> = all
                            .iter()
                            .map(|f| {
                                let name = f.get("name")?.as_str()?;
                                Some(format!("{name}:{}", type_name(f.get("type")?)))
                            })
                            .collect();
                        Some(format!("struct<{}>", fields?.join(",")))
                    }),
                _ => None,
            };
            known.unwrap_or_else(|| of.to_string())
        }
        other => other.to_string(),
    }
}

/// The table as the metadata tells it. `None`: it is none of a table.
fn table_of(mut metadata: Metadata, at: &TableName) -> Option<Table> {
    let fields = metadata.current(at.view)?;
    let name_of = |id: &i64| {
        let field = fields.fields.iter().find(|f| f.id == *id)?;
        Some(field.name.clone())
    };
    // A key with a field inside a struct is not one that can be shown, so none of it is.
    let primary_key = fields
        .identifier_field_ids
        .iter()
        .flatten()
        .map(name_of)
        .collect::<Option<Vec<_>>>()
        .unwrap_or_default();
    let comment = metadata
        .properties
        .as_ref()
        .and_then(|all| all.get("comment"))
        .and_then(Value::as_str)
        .filter(|comment| !comment.is_empty())
        .map(str::to_owned);
    Some(Table {
        name: at.name.clone(),
        kind: if at.view {
            TableKind::View
        } else {
            TableKind::Table
        },
        comment,
        estimated_rows: None,
        primary_key,
        columns: fields
            .fields
            .into_iter()
            .map(|field| Column {
                data_type: type_name(&field.of),
                name: field.name,
                nullable: !field.required,
                comment: field.doc.filter(|doc| !doc.is_empty()),
            })
            .collect(),
    })
}

/// Reads what the one table `at` has, as a schema with that table alone. `None`: `found` has the reason.
pub(super) async fn table(
    target: &CatalogTarget,
    at: &TableName,
    rules: &Rules,
    net: &Net,
    found: &mut Found,
) -> Option<Schema> {
    let session = open(target, rules, net, TABLE_BODY, found).await?;
    let levels: Vec<String> = at.schema.split('.').map(str::to_owned).collect();
    let Some(name) = part(&at.name) else {
        found.fail_as(CATALOG, "table_missing");
        return None;
    };
    // Only the snapshots that a branch or a tag names: a table may have thousands, and none is shown.
    let (kind, query) = if at.view {
        ("views", "")
    } else {
        ("tables", "snapshots=refs")
    };
    let path = format!("namespaces/{}/{kind}/{name}", levels_part(&levels));
    let read = session.get(&path, query).await.and_then(|body| {
        let loaded: Loaded = serde_json::from_slice(&body).map_err(|_| Trouble::Foreign)?;
        table_of(loaded.metadata, at).ok_or(Trouble::Foreign)
    });
    match read {
        Ok(table) => {
            found.pass(CATALOG);
            Some(Schema {
                name: at.schema.clone(),
                comment: None,
                truncated: false,
                tables: vec![table],
            })
        }
        Err(trouble) => {
            fail(found, Step::Table, trouble);
            None
        }
    }
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests;
