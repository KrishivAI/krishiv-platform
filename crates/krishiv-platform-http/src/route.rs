// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The route table: one entry a route, as data (`api.md` section 2). The entry is what the router mounts, what
//! `/api/v1/version` lists, and what the conventions, authorization and audit tests and both OpenAPI documents
//! are generated from. [`RouteTable::new`] refuses a table that breaks a rule, so a broken entry never reaches
//! the router.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use axum::extract::Query;
use axum::http::Uri;

use crate::internal::{CallerKind, Object};
use crate::openapi::{Doc, SchemaFn};
use crate::respond::ProtocolErrors;

/// The one `GET` that changes state: the OIDC callback, because a provider redirects with `GET` (`api.md`
/// section 1 rule 2). A list of one; an addition is an ADR change.
pub const STATE_CHANGING_GETS: &[&str] = &["/api/v1/auth/oidc/{provider}/callback"];

/// The literals that name a file, so they have its extension: what a client saves is what it asked for. The trust
/// roots' PEM bundle (`computes.md` section 10) is the only one.
pub const FILE_LITERALS: &[&str] = &["trust-roots.pem"];

/// The default number of SQL statements an operation may run (`api.md` section 8).
pub const DEFAULT_SQL_STATEMENTS: u32 = 10;

/// The request points of a read (PL3).
pub const READ_POINTS: u32 = 1;

/// The request points of a change (PL3).
pub const CHANGE_POINTS: u32 = 5;

/// An HTTP method a route may have (`api.md` section 1 rule 2; no `HEAD` or `OPTIONS` entries).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Method {
    /// Reads.
    Get,
    /// Creates, or runs an action.
    Post,
    /// A JSON merge patch (RFC 7396).
    Patch,
    /// Replaces a whole state.
    Put,
    /// Deletes (`204`).
    Delete,
}

impl Method {
    /// The method's name on the wire.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Patch => "PATCH",
            Self::Put => "PUT",
            Self::Delete => "DELETE",
        }
    }

    /// Whether a request with this method changes state (the `Origin` check and `If-Match` apply to these).
    #[must_use]
    pub const fn is_write(self) -> bool {
        !matches!(self, Self::Get)
    }
}

impl fmt::Display for Method {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The listener a route answers on. Internal routes are never in the public document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Listener {
    /// The public API under `/api/v1/`.
    Public,
    /// Program-internal, under `/internal/v1/`.
    ProgramInternal,
    /// Compute-internal, under `/internal/compute/v1/`.
    ComputeInternal,
    /// Health and metrics; not an API.
    Ops,
}

/// The sign-in stage a session must have reached for a route.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Stage {
    /// A full session only: a restricted session (inside the enrolment window, section 6a rule 1) is answered
    /// `403` with class [`SECOND_FACTOR_REQUIRED`].
    #[default]
    Full,
    /// A restricted session too: the routes it needs to enrol a second step. Only a [`Credential::Needs`] entry
    /// on the public listener carries it (a public route sees a restricted session as none).
    Enrol,
}

/// The class of the `403` a restricted session gets on a [`Stage::Full`] route.
pub const SECOND_FACTOR_REQUIRED: &str = "KRISHIV_SECOND_FACTOR_REQUIRED";

/// The class of the `403` a token gets for what only a console session does.
pub const SESSION_REQUIRED: &str = "KRISHIV_SESSION_REQUIRED";

/// What a caller must hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Credential {
    /// No credential.
    Public,
    /// The verb on a resource kind, checked by the access checker.
    Needs {
        /// The verb, as `read` or `manage`.
        verb: &'static str,
        /// The resource kind, as `workspace` or `job`.
        resource_kind: &'static str,
    },
    /// An internal caller of one of the entry's [`RouteEntry::callers`] kinds; internal listeners only.
    Caller,
}

/// What the audit log keeps of a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Audit {
    /// A record with this action name.
    Action(&'static str),
    /// A read that leaves no record.
    ReadNotRecorded,
    /// A read that leaves a record with this action name (downloads, exports).
    AuditedRead(&'static str),
}

/// A query parameter that makes a call of an unrecorded read an audited one ([`RouteEntry::audited_with`]): one
/// route answers a page, which is not recorded, and the same data whole as a file, which is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuditedQuery {
    /// The parameter's name, one of [`RouteEntry::query`]'s.
    pub name: &'static str,
    /// The values that ask for the audited read. Any other value is the handler's to refuse, unrecorded.
    pub values: &'static [&'static str],
    /// The action of the record.
    pub action: &'static str,
}

/// Whether the route is held to the compatibility rules of version 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stability {
    /// Held to version 1.
    Stable,
    /// May change; marked in the document.
    Preview,
}

/// The name of a changeable resource's version field, which the `ETag` carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VersionField {
    /// `version`, every resource but one.
    Version,
    /// `generation`, the computes resource only (the operator reads it).
    Generation,
}

impl VersionField {
    /// The field's JSON name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Version => "version",
            Self::Generation => "generation",
        }
    }
}

/// The error body of a route that follows another specification than the API's: the OAuth token route's is RFC 6749
/// section 5.2's.
#[derive(Debug, Clone, Copy)]
pub struct OwnErrors {
    /// Writes an error.
    pub write: ProtocolErrors,
    /// The body's schema.
    pub schema: SchemaFn,
}

/// One route (`api.md` section 2). Build it with [`RouteEntry::new`] and the `const` setters, as a `static`.
///
/// See [`AuditedQuery`] for a read that is recorded only when its query asks for something more.
///
/// An internal route ([`RouteEntry::internal`]) also declares its callers' kinds and the object they may
/// name; [`RouteTable::new`] refuses an internal entry without them and any other entry with them.
#[derive(Debug, Clone, Copy)]
pub struct RouteEntry {
    /// The method.
    pub method: Method,
    /// The path as the document shows it: `{name}` parameters, an action as a `:verb` suffix of the last segment.
    pub path: &'static str,
    /// The listener.
    pub listener: Listener,
    /// What a caller must hold.
    pub credential: Credential,
    /// What the audit log keeps.
    pub audit: Audit,
    /// The query parameter that makes a call of this read an audited one ([`RouteEntry::audited_with`]).
    pub audited_query: Option<AuditedQuery>,
    /// Whether a repeat of the request is harmless without a key (every method but `POST`).
    pub idempotent: bool,
    /// Request points one call costs (PL3): what the limiter of `krishiv-platform-api` takes from the caller's budget
    /// before the handler runs, when the install limits requests.
    pub request_points: u32,
    /// The SQL statements one call may run (`api.md` section 8).
    pub sql_statements: u32,
    /// The phase the route entered in.
    pub phase: u8,
    /// Stable or preview.
    pub stability: Stability,
    /// The version field of a changeable resource, for its `GET`, `PATCH`, `PUT` and `DELETE`.
    pub version_field: Option<VersionField>,
    /// Whether a change without `If-Match` is refused. The handler refuses it; this is what the document says.
    pub version_required: bool,
    /// The release that deprecated the route.
    pub deprecated_since: Option<&'static str>,
    /// The day the deprecation was released (RFC 3339 date), the `Deprecation` header of every answer.
    pub deprecated_on: Option<&'static str>,
    /// The date after which the route answers `410` (RFC 3339 date).
    pub sunset_at: Option<&'static str>,
    /// What the documents say of it; required of every entry on a documented listener ([`crate::openapi`]).
    pub doc: Option<Doc>,
    /// For a list (a `GET` that pages): its total order, the item fields it sorts by, ending in `id`. The
    /// conventions test pages every entry that has one in this order.
    pub list_order: Option<&'static [&'static str]>,
    /// The largest request body, in bytes ([`crate::BODY_LIMIT`] unless the route says otherwise). Both
    /// the extractors and the idempotency middleware's buffering read it.
    pub body_limit: usize,
    /// The request body carries a secret, so the frame never keys the route ([`RouteEntry::secret_request`]).
    pub secret_request: bool,
    /// The query parameters the handler reads besides a list's paging ones, written into the documents (a query a
    /// handler reads and the document lacks is unreachable from every generated client).
    pub query: &'static [QueryParam],
    /// The text query parameters the handler reads (a list's filters), written into the documents as
    /// [`RouteEntry::query`]'s are.
    pub text_query: &'static [TextParam],
    /// The caller kinds of an internal route; empty on every other listener.
    pub callers: &'static [CallerKind],
    /// The object an internal route's caller may name; `None` on every other listener.
    pub object: Option<Object>,
    /// The sign-in stage a session needs ([`Stage::Full`] unless [`RouteEntry::enrol`]).
    pub stage: Stage,
    /// Only a console session is served ([`RouteEntry::console_session`]).
    pub session_only: bool,
    /// The request body may be left out (no content and no `Content-Type`); the documents mark it not required.
    /// The handler gives the absent body its meaning ([`RouteEntry::optional_body`]).
    pub body_optional: bool,
    /// The handler records its own refusals ([`RouteEntry::records_own_denials`]).
    pub records_own_denials: bool,
    /// The media type of a request body that is bytes and not JSON ([`RouteEntry::bytes_body`]).
    pub bytes_body: Option<&'static str>,
    /// The request body is a form (`application/x-www-form-urlencoded`) instead of JSON: the OAuth token request of
    /// RFC 6749 section 4.1.3. Its schema is [`Doc::request`]'s.
    pub form_body: bool,
    /// How the frame writes this route's errors, for a route whose specification has its own error body; `None`:
    /// the API's envelope.
    pub errors: Option<OwnErrors>,
    /// The route's request deadline, in place of the frame's ([`crate::respond::FrameConfig::deadline`]), when set.
    pub deadline: Option<Duration>,
}

impl RouteEntry {
    /// A stable phase-0 route on the public listener with the defaults: [`READ_POINTS`] for a `GET` and
    /// [`CHANGE_POINTS`] for the rest, [`DEFAULT_SQL_STATEMENTS`], idempotent unless `POST`, no version field, not
    /// deprecated.
    #[must_use]
    pub const fn new(
        method: Method,
        path: &'static str,
        credential: Credential,
        audit: Audit,
    ) -> Self {
        Self {
            method,
            path,
            listener: Listener::Public,
            credential,
            audit,
            audited_query: None,
            idempotent: !matches!(method, Method::Post),
            request_points: if method.is_write() {
                CHANGE_POINTS
            } else {
                READ_POINTS
            },
            sql_statements: DEFAULT_SQL_STATEMENTS,
            phase: 0,
            stability: Stability::Stable,
            version_field: None,
            version_required: false,
            deprecated_since: None,
            deprecated_on: None,
            sunset_at: None,
            doc: None,
            list_order: None,
            body_limit: crate::respond::BODY_LIMIT,
            secret_request: false,
            query: &[],
            text_query: &[],
            callers: &[],
            object: None,
            stage: Stage::Full,
            session_only: false,
            body_optional: false,
            records_own_denials: false,
            bytes_body: None,
            form_body: false,
            errors: None,
            deadline: None,
        }
    }

    /// Says that the request body is bytes of `media_type`, as a file, for the documents. The handler reads them as
    /// they are; [`RouteEntry::body_limit`] holds.
    #[must_use]
    pub const fn bytes_body(mut self, media_type: &'static str) -> Self {
        self.bytes_body = Some(media_type);
        self
    }

    /// The request body is a form instead of JSON ([`RouteEntry::form_body`]).
    #[must_use]
    pub const fn form_body(mut self) -> Self {
        self.form_body = true;
        self
    }

    /// Every error of the route, the frame's own too, is written in `errors`' body ([`RouteEntry::errors`]). As under
    /// a protocol root, the frame drops a request's cookies: the caller is a program that another specification
    /// describes.
    #[must_use]
    pub const fn errors(mut self, errors: OwnErrors) -> Self {
        self.errors = Some(errors);
        self
    }

    /// Says that the handler writes the audit record of its own `403`s (a decision on an object only the handler can
    /// name), so the access check does not write a second one. A refusal before the handler is still recorded.
    #[must_use]
    pub const fn records_own_denials(mut self) -> Self {
        self.records_own_denials = true;
        self
    }

    /// Makes a call of this unrecorded read an audited read of `action` when its query gives `name` one of `values`:
    /// a result's page is not recorded, the whole result as a file is.
    #[must_use]
    pub const fn audited_with(
        mut self,
        name: &'static str,
        values: &'static [&'static str],
        action: &'static str,
    ) -> Self {
        self.audited_query = Some(AuditedQuery {
            name,
            values,
            action,
        });
        self
    }

    /// What a call of the entry can leave in the audit log: its own [`RouteEntry::audit`], or the audited read of
    /// its [`AuditedQuery`].
    #[must_use]
    pub const fn makes(&self) -> Audit {
        match self.audited_query {
            Some(query) => Audit::AuditedRead(query.action),
            None => self.audit,
        }
    }

    /// What the call with this `uri` leaves in the audit log. The query is read decoded, as the handler reads it, so
    /// no spelling of the parameter reaches the handler's audited case and is unrecorded here.
    #[must_use]
    pub fn audit_of(&self, uri: &Uri) -> Audit {
        let Some(audited) = self.audited_query else {
            return self.audit;
        };
        let asks = Query::<Vec<(String, String)>>::try_from_uri(uri).is_ok_and(|Query(pairs)| {
            pairs.iter().any(|(name, value)| {
                name == audited.name && audited.values.contains(&value.as_str())
            })
        });
        if asks {
            Audit::AuditedRead(audited.action)
        } else {
            self.audit
        }
    }

    /// Marks the request body optional: a request without one is valid, and the documents say so. The handler
    /// reads the absent body as its default; a body that is sent is checked as usual.
    #[must_use]
    pub const fn optional_body(mut self) -> Self {
        self.body_optional = true;
        self
    }

    /// Sets the query parameters the handler reads (besides paging).
    #[must_use]
    pub const fn query(mut self, query: &'static [QueryParam]) -> Self {
        self.query = query;
        self
    }

    /// Sets the text query parameters the handler reads (a list's filters).
    #[must_use]
    pub const fn text_query(mut self, query: &'static [TextParam]) -> Self {
        self.text_query = query;
        self
    }

    /// A stable phase-1 route on an internal listener, for `callers` naming `object`, with the defaults of
    /// [`RouteEntry::new`].
    #[must_use]
    pub const fn internal(
        method: Method,
        path: &'static str,
        listener: Listener,
        callers: &'static [CallerKind],
        object: Object,
        audit: Audit,
    ) -> Self {
        let mut entry = Self::new(method, path, Credential::Caller, audit);
        entry.listener = listener;
        entry.callers = callers;
        entry.object = Some(object);
        entry.phase = 1;
        entry
    }

    /// Sets the route's own request deadline, in place of the frame's.
    #[must_use]
    pub const fn deadline(mut self, deadline: Duration) -> Self {
        self.deadline = Some(deadline);
        self
    }

    /// Sets the largest request body, in bytes.
    #[must_use]
    pub const fn body_limit(mut self, bytes: usize) -> Self {
        self.body_limit = bytes;
        self
    }

    /// Marks a `POST` whose request body carries a secret (a password, a secret's value, a one-time code). The frame
    /// ignores its `Idempotency-Key`: a key keeps a plain SHA-256 of the body for 24 hours, from which a short secret
    /// is guessed. The documents offer no key on it.
    #[must_use]
    pub const fn secret_request(mut self) -> Self {
        self.secret_request = true;
        self
    }

    /// Marks the route a list with its total order: the item fields it sorts by, ending in `id`; one
    /// it sorts from the newest is written `<field> descending`.
    #[must_use]
    pub const fn lists(mut self, order: &'static [&'static str]) -> Self {
        self.list_order = Some(order);
        self
    }

    /// Sets what the documents say of the route.
    #[must_use]
    pub const fn doc(mut self, doc: Doc) -> Self {
        self.doc = Some(doc);
        self
    }

    /// Sets the listener.
    #[must_use]
    pub const fn on(mut self, listener: Listener) -> Self {
        self.listener = listener;
        self
    }

    /// Sets the version field.
    #[must_use]
    pub const fn versioned(mut self, field: VersionField) -> Self {
        self.version_field = Some(field);
        self
    }

    /// Says that a change needs `If-Match`: the handler refuses one without it.
    #[must_use]
    pub const fn needs_version(mut self) -> Self {
        self.version_required = true;
        self
    }

    /// Sets the phase.
    #[must_use]
    pub const fn phase(mut self, phase: u8) -> Self {
        self.phase = phase;
        self
    }

    /// Sets the request points and the SQL statements.
    #[must_use]
    pub const fn cost(mut self, request_points: u32, sql_statements: u32) -> Self {
        self.request_points = request_points;
        self.sql_statements = sql_statements;
        self
    }

    /// Lets a restricted session reach the route ([`Stage::Enrol`]).
    #[must_use]
    pub const fn enrol(mut self) -> Self {
        self.stage = Stage::Enrol;
        self
    }

    /// Serves only a console session: a token is `403` with class [`SESSION_REQUIRED`], before a stored answer is
    /// looked up under its `Idempotency-Key`, so it gets no answer that a session of the same person got.
    #[must_use]
    pub const fn console_session(mut self) -> Self {
        self.session_only = true;
        self
    }

    /// Marks the route preview.
    #[must_use]
    pub const fn preview(mut self) -> Self {
        self.stability = Stability::Preview;
        self
    }

    /// Marks the route deprecated in the release `since`, released on the day `on`, with its sunset date if one
    /// is set.
    #[must_use]
    pub const fn deprecated(
        mut self,
        since: &'static str,
        on: &'static str,
        sunset_at: Option<&'static str>,
    ) -> Self {
        self.deprecated_since = Some(since);
        self.deprecated_on = Some(on);
        self.sunset_at = sunset_at;
        self
    }

    /// The path's shape: where an action's verb is, if any.
    #[must_use]
    pub fn shape(&self) -> PathShape {
        PathShape::of(self.path)
    }
}

/// A query parameter a route takes besides `page_size` and `page_token` (a list's, written for every
/// [`RouteEntry::lists`] entry). The documents show it; the handler parses it (`ApiQuery`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueryParam {
    /// The name, `snake_case` (`wait_seconds`).
    pub name: &'static str,
    /// What it selects, one sentence.
    pub description: &'static str,
    /// Whether a request without it is refused.
    pub required: bool,
    /// The values it takes.
    pub kind: QueryKind,
}

/// The values a [`QueryParam`] takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryKind {
    /// A string: one of `values`, or any string when `values` is empty.
    Text {
        /// The values it takes; empty for any string.
        values: &'static [&'static str],
    },
    /// An integer from `minimum` to `maximum`, `default` when absent.
    Integer {
        /// The smallest value.
        minimum: u32,
        /// The largest value.
        maximum: u32,
        /// The value when it is absent.
        default: u32,
    },
    /// `true` or `false`, `false` when absent unless the description says otherwise.
    Boolean,
}

impl QueryParam {
    /// An optional `true` or `false`.
    #[must_use]
    pub const fn boolean(name: &'static str, description: &'static str) -> Self {
        Self {
            name,
            description,
            required: false,
            kind: QueryKind::Boolean,
        }
    }

    /// A parameter a request may leave out, any string.
    #[must_use]
    pub const fn optional(name: &'static str, description: &'static str) -> Self {
        Self {
            name,
            description,
            required: false,
            kind: QueryKind::Text { values: &[] },
        }
    }

    /// A parameter a request must give, any string.
    #[must_use]
    pub const fn required(name: &'static str, description: &'static str) -> Self {
        Self {
            name,
            description,
            required: true,
            kind: QueryKind::Text { values: &[] },
        }
    }

    /// A parameter a request must give, one of `values`.
    #[must_use]
    pub const fn required_one_of(
        name: &'static str,
        description: &'static str,
        values: &'static [&'static str],
    ) -> Self {
        Self {
            name,
            description,
            required: true,
            kind: QueryKind::Text { values },
        }
    }

    /// An optional parameter, one of `values` when given.
    #[must_use]
    pub const fn optional_one_of(
        name: &'static str,
        description: &'static str,
        values: &'static [&'static str],
    ) -> Self {
        Self {
            name,
            description,
            required: false,
            kind: QueryKind::Text { values },
        }
    }

    /// An optional integer parameter from `minimum` to `maximum`, `default` when absent.
    #[must_use]
    pub const fn integer(
        name: &'static str,
        description: &'static str,
        minimum: u32,
        maximum: u32,
        default: u32,
    ) -> Self {
        Self {
            name,
            description,
            required: false,
            kind: QueryKind::Integer {
                minimum,
                maximum,
                default,
            },
        }
    }

    /// A parameter a request may leave out, one of `values`. A constructor, not a builder on another parameter, so
    /// an integer parameter cannot be turned into a string one by mistake.
    #[must_use]
    pub const fn one_of(
        name: &'static str,
        description: &'static str,
        values: &'static [&'static str],
    ) -> Self {
        Self {
            name,
            description,
            required: false,
            kind: QueryKind::Text { values },
        }
    }
}

/// A text query parameter of a route, optional, as the documents write it: free text, or one of `values` (an
/// open enum: the documents mark it open, so a later value is no break).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextParam {
    /// Its name (`status`).
    pub name: &'static str,
    /// One sentence.
    pub description: &'static str,
    /// The values it takes today; empty for free text.
    pub values: &'static [&'static str],
    /// The format the documents name (`date-time`), if any.
    pub format: Option<&'static str>,
}

/// Where a path's action is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathShape {
    /// No action.
    Plain,
    /// `/{resource}/{id}:{verb}`: the router sees `base`, the action helper takes the verb.
    ObjectAction {
        /// The path without `:verb`.
        base: &'static str,
        /// The verb.
        verb: &'static str,
    },
    /// `/{resource}:{verb}` or `/api/v1/org:{verb}`: a literal route.
    LiteralAction {
        /// The verb.
        verb: &'static str,
    },
}

impl PathShape {
    fn of(path: &'static str) -> Self {
        let last_start = path.rfind('/').map_or(0, |i| i + 1);
        let last = &path[last_start..];
        match last.rfind(':') {
            None => Self::Plain,
            Some(colon) => {
                let verb = &last[colon + 1..];
                if last[..colon].ends_with('}') {
                    Self::ObjectAction {
                        base: &path[..last_start + colon],
                        verb,
                    }
                } else {
                    Self::LiteralAction { verb }
                }
            }
        }
    }
}

/// A rule of that an entry breaks.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{method} {path}: {rule}")]
pub struct RouteProblem {
    /// The entry's method.
    pub method: Method,
    /// The entry's path.
    pub path: &'static str,
    /// The rule, in one sentence.
    pub rule: String,
}

/// A checked list of entries.
#[derive(Debug, Clone)]
pub struct RouteTable {
    entries: Vec<&'static RouteEntry>,
}

impl RouteTable {
    /// Checks every entry and the table as a whole; refuses with every problem found.
    ///
    /// # Errors
    /// Every [`RouteProblem`]: a path outside its listener's roots, a malformed segment, an action that is not
    /// `POST` or not in the last segment, a `GET` with an audit action other than the OIDC callback, a
    /// `generation` field outside computes, a sunset without a deprecation, an internal entry without its
    /// caller kinds and object (or a kind of the other listener), caller kinds on any other entry, or two entries
    /// for one method and route.
    pub fn new(entries: Vec<&'static RouteEntry>) -> Result<Self, Vec<RouteProblem>> {
        let mut problems = Vec::new();
        let mut seen: BTreeMap<(Listener, Method, String), &'static str> = BTreeMap::new();
        let mut names: BTreeMap<(Listener, String), &'static str> = BTreeMap::new();
        for entry in &entries {
            let mut problem = |rule: String| {
                problems.push(RouteProblem {
                    method: entry.method,
                    path: entry.path,
                    rule,
                });
            };
            for rule in check_entry(entry) {
                problem(rule);
            }
            // Two paths that differ only in a parameter's name are one route to the router.
            let routed = match entry.shape() {
                PathShape::ObjectAction { base, verb } => format!("{base}:{verb}"),
                PathShape::Plain | PathShape::LiteralAction { .. } => entry.path.to_owned(),
            };
            let anonymous = anonymise(&routed);
            if let Some(other) = seen.insert(
                (entry.listener, entry.method, anonymous.clone()),
                entry.path,
            ) {
                problem(format!(
                    "a second entry for this method and route (first `{other}`)"
                ));
            }
            let router_path = match entry.shape() {
                PathShape::ObjectAction { base, .. } => base,
                PathShape::Plain | PathShape::LiteralAction { .. } => entry.path,
            };
            let key = (entry.listener, anonymise(router_path));
            match names.get(&key) {
                Some(named) if *named != router_path => problem(format!(
                    "the route `{named}` names its parameters differently"
                )),
                Some(_) => {}
                None => {
                    names.insert(key, router_path);
                }
            }
        }
        // A collection action `/x:{verb}` and a sub-resource `/x/{id}/{verb}` would share the inner form
        // `/x/-/{verb}`.
        for entry in &entries {
            let PathShape::LiteralAction { verb } = entry.shape() else {
                continue;
            };
            let collection = &entry.path[..entry.path.len() - verb.len() - 1];
            for other in &entries {
                if other.listener != entry.listener {
                    continue;
                }
                let routed = match other.shape() {
                    PathShape::ObjectAction { base, .. } => base,
                    PathShape::Plain | PathShape::LiteralAction { .. } => other.path,
                };
                let Some(rest) = routed
                    .strip_prefix(collection)
                    .and_then(|r| r.strip_prefix("/{"))
                else {
                    continue;
                };
                let after = rest.split_once("}/").map(|(_, a)| a);
                let word = after.map(|a| a.split(['/', ':']).next().unwrap_or_default());
                if word == Some(verb) {
                    problems.push(RouteProblem {
                        method: entry.method,
                        path: entry.path,
                        rule: format!(
                            "the collection action `{verb}` is also a sub-resource word of `{}`",
                            other.path
                        ),
                    });
                }
            }
        }
        if problems.is_empty() {
            Ok(Self { entries })
        } else {
            Err(problems)
        }
    }

    /// The entries, in the order given.
    #[must_use]
    pub fn entries(&self) -> &[&'static RouteEntry] {
        &self.entries
    }

    /// The entries on one listener.
    pub fn on(&self, listener: Listener) -> impl Iterator<Item = &'static RouteEntry> + '_ {
        self.entries
            .iter()
            .copied()
            .filter(move |e| e.listener == listener)
    }

    /// Whether `entry` is one of the table's (the same entry, not an equal one).
    #[must_use]
    pub fn contains(&self, entry: &'static RouteEntry) -> bool {
        self.entries.iter().any(|e| std::ptr::eq(*e, entry))
    }
}

/// The path with every parameter's name removed.
fn anonymise(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    let mut in_param = false;
    for c in path.chars() {
        match c {
            '{' => {
                in_param = true;
                out.push('{');
            }
            '}' => {
                in_param = false;
                out.push('}');
            }
            _ if in_param => {}
            _ => out.push(c),
        }
    }
    out
}

/// The rules one entry breaks.
fn check_entry(entry: &RouteEntry) -> Vec<String> {
    let mut rules = Vec::new();
    let path = entry.path;
    match entry.listener {
        Listener::Public => {
            if !under_public_root(path) {
                rules.push(
                    "a public path is under `/api/v1/w/{ws}/`, `/api/v1/org`, `/api/v1/me` or \
                     `/api/v1/auth/`, or is `/api/v1/version`, `/api/v1/limits` or \
                     `/api/v1/audit/actions`"
                        .to_owned(),
                );
            }
        }
        Listener::ProgramInternal | Listener::ComputeInternal => {
            if entry.credential != Credential::Caller {
                rules.push("an internal entry's credential is its caller kinds".to_owned());
            }
        }
        Listener::Ops => {
            if path.starts_with("/api/") || path.starts_with("/internal/") {
                rules.push("an ops path is outside `/api/` and `/internal/`".to_owned());
            }
            if entry.credential != Credential::Public {
                rules.push("an ops route takes no credential".to_owned());
            }
        }
    }
    if entry.credential == Credential::Caller
        && !matches!(
            entry.listener,
            Listener::ProgramInternal | Listener::ComputeInternal
        )
    {
        rules.push("only an internal entry is called by caller kind".to_owned());
    }
    if entry.stage == Stage::Enrol
        && !(entry.listener == Listener::Public
            && matches!(entry.credential, Credential::Needs { .. }))
    {
        rules.push("only a public entry with a `Needs` credential has the enrol stage".to_owned());
    }
    if entry.session_only
        && !(entry.listener == Listener::Public
            && matches!(entry.credential, Credential::Needs { .. }))
    {
        rules.push("only a public entry with a `Needs` credential asks for a session".to_owned());
    }
    rules.extend(crate::internal::entry_problems(entry));
    let Some(rest) = path.strip_prefix('/') else {
        rules.push("a path starts with `/`".to_owned());
        return rules;
    };
    let segments: Vec<&str> = rest.split('/').collect();
    let last_index = segments.len() - 1;
    for (i, segment) in segments.iter().enumerate() {
        let (body, verb) = match segment.rfind(':') {
            Some(colon) => (&segment[..colon], Some(&segment[colon + 1..])),
            None => (*segment, None),
        };
        if verb.is_some() && i != last_index {
            rules.push(format!(
                "`{segment}`: an action is the last segment's suffix"
            ));
        }
        if let Some(verb) = verb
            && !is_word(verb)
        {
            rules.push(format!(
                "`{segment}`: a verb is lower case letters, digits and hyphens"
            ));
        }
        let param = body.strip_prefix('{').and_then(|b| b.strip_suffix('}'));
        match param {
            Some(name) => {
                if !is_param_name(name) {
                    rules.push(format!(
                        "`{segment}`: a parameter is `{{snake_case}}`, alone in its segment"
                    ));
                }
            }
            None => {
                let file = verb.is_none() && i == last_index && FILE_LITERALS.contains(&body);
                if !file && !is_word(body) {
                    rules.push(format!(
                        "`{segment}`: a literal is lower case letters, digits and hyphens"
                    ));
                }
            }
        }
    }
    let is_action = !matches!(entry.shape(), PathShape::Plain);
    if is_action && entry.method != Method::Post {
        rules.push("an action is `POST` only".to_owned());
    }
    if let PathShape::LiteralAction { .. } = entry.shape()
        && segments.len() < 3
    {
        rules.push("an action sits on an object, a collection or the organization root".to_owned());
    }
    if entry.method == Method::Get
        && matches!(entry.audit, Audit::Action(_))
        && !STATE_CHANGING_GETS.contains(&path)
    {
        rules.push(
            "a `GET` changes no state: only the OIDC callback has an audit action".to_owned(),
        );
    }
    if let Some(audited) = entry.audited_query {
        if entry.method != Method::Get || entry.audit != Audit::ReadNotRecorded {
            rules.push(
                "an audited query belongs to a `GET` that is not recorded without it".to_owned(),
            );
        }
        if !entry.query.iter().any(|q| q.name == audited.name) {
            rules.push(format!(
                "the audited query `{}` is not one of the entry's parameters",
                audited.name
            ));
        }
    }
    // The resource is the literal before the last parameter: `.../computes/{compute}`, not a path that only
    // passes through `computes` on its way to another resource.
    let resource = segments
        .iter()
        .rposition(|s| s.starts_with('{'))
        .and_then(|at| at.checked_sub(1))
        .and_then(|at| segments.get(at));
    if entry.version_field == Some(VersionField::Generation) && resource != Some(&"computes") {
        rules.push("`generation` is the computes resource's version field only".to_owned());
    }
    if let Some(order) = entry.list_order {
        if entry.method != Method::Get || !matches!(entry.shape(), PathShape::Plain) {
            rules.push("a list is a `GET` of a path without an action".to_owned());
        }
        if order.last() != Some(&"id") {
            rules.push("a list's total order ends in `id`".to_owned());
        }
        if order
            .iter()
            .enumerate()
            .any(|(i, f)| order[..i].contains(f) || f.is_empty())
        {
            rules.push("a list's order names each field once".to_owned());
        }
    }
    if entry.sunset_at.is_some() && entry.deprecated_since.is_none() {
        rules.push("a sunset needs a deprecation".to_owned());
    }
    if entry.deprecated_since.is_some() != entry.deprecated_on.is_some() {
        rules.push("a deprecation names its release and its day".to_owned());
    }
    for day in [entry.deprecated_on, entry.sunset_at].into_iter().flatten() {
        if day.parse::<jiff::civil::Date>().is_err() {
            rules.push(format!("`{day}` is not a date"));
        }
    }
    if entry.idempotent == (entry.method == Method::Post) {
        rules.push("every method but `POST` is idempotent, and `POST` is not".to_owned());
    }
    rules
}

fn under_public_root(path: &str) -> bool {
    path == "/api/v1/version"
        || path == "/api/v1/limits"
        || path == "/api/v1/audit/actions"
        || path == "/api/v1/org"
        || path == "/api/v1/me"
        || [
            "/api/v1/w/{ws}/",
            "/api/v1/org/",
            "/api/v1/org:",
            "/api/v1/me/",
            "/api/v1/auth/",
        ]
        .iter()
        .any(|root| path.starts_with(root) && path.len() > root.len())
}

fn is_word(text: &str) -> bool {
    !text.is_empty()
        && !text.starts_with('-')
        && !text.ends_with('-')
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn is_param_name(text: &str) -> bool {
    text.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;

    const READ: Credential = Credential::Needs {
        verb: "read",
        resource_kind: "job",
    };

    fn problems(entry: &'static RouteEntry) -> Vec<String> {
        RouteTable::new(vec![entry])
            .err()
            .unwrap_or_default()
            .into_iter()
            .map(|p| p.rule)
            .collect()
    }

    #[test]
    fn shapes() {
        assert_eq!(PathShape::of("/api/v1/w/{ws}/jobs"), PathShape::Plain);
        assert_eq!(
            PathShape::of("/api/v1/w/{ws}/jobs/{job}:cancel"),
            PathShape::ObjectAction {
                base: "/api/v1/w/{ws}/jobs/{job}",
                verb: "cancel"
            }
        );
        assert_eq!(
            PathShape::of("/api/v1/me/sessions:revoke-all"),
            PathShape::LiteralAction { verb: "revoke-all" }
        );
        assert_eq!(
            PathShape::of("/api/v1/org:export"),
            PathShape::LiteralAction { verb: "export" }
        );
    }

    #[test]
    fn good_entries_pass() {
        static ENTRIES: [RouteEntry; 7] = [
            RouteEntry::new(Method::Get, "/api/v1/org", READ, Audit::ReadNotRecorded),
            RouteEntry::new(Method::Get, "/api/v1/me", READ, Audit::ReadNotRecorded),
            RouteEntry::new(
                Method::Get,
                "/api/v1/w/{ws}/jobs/{job}",
                READ,
                Audit::ReadNotRecorded,
            )
            .versioned(VersionField::Version),
            RouteEntry::new(
                Method::Post,
                "/api/v1/w/{ws}/jobs/{job}:cancel",
                READ,
                Audit::Action("job.cancel"),
            ),
            RouteEntry::new(
                Method::Post,
                "/api/v1/org:export",
                READ,
                Audit::Action("org.export"),
            ),
            RouteEntry::new(
                Method::Get,
                "/api/v1/auth/oidc/{provider}/callback",
                Credential::Public,
                Audit::Action("session.sign_in"),
            ),
            RouteEntry::new(
                Method::Get,
                "/api/v1/version",
                Credential::Public,
                Audit::ReadNotRecorded,
            ),
        ];
        assert!(RouteTable::new(ENTRIES.iter().collect()).is_ok());
    }

    /// The spelling of the query does not decide whether a download is recorded.
    #[test]
    fn a_read_is_audited_for_the_values_it_declares() {
        let entry = RouteEntry::new(Method::Get, "/api/v1/me", READ, Audit::ReadNotRecorded)
            .audited_with("download", &["csv"], "result.download");
        let recorded = Audit::AuditedRead("result.download");
        for query in [
            "/api/v1/me?download=csv",
            "/api/v1/me?a=1&download=csv",
            "/api/v1/me?%64ownload=c%73v",
            "/api/v1/me?download=x&download=csv",
        ] {
            assert_eq!(
                entry.audit_of(&Uri::from_static(query)),
                recorded,
                "{query}"
            );
        }
        for query in [
            "/api/v1/me",
            "/api/v1/me?download=",
            "/api/v1/me?download=xml",
            "/api/v1/me?other=csv",
        ] {
            assert_eq!(
                entry.audit_of(&Uri::from_static(query)),
                Audit::ReadNotRecorded,
                "{query}"
            );
        }
        assert_eq!(entry.makes(), recorded);
    }

    #[test]
    fn a_collection_action_may_not_share_a_sub_resource_word() {
        static SWEEP: RouteEntry = RouteEntry::new(
            Method::Post,
            "/api/v1/w/{ws}/schemas:tables",
            READ,
            Audit::Action("schema.sweep"),
        );
        static TABLES: RouteEntry = RouteEntry::new(
            Method::Get,
            "/api/v1/w/{ws}/schemas/{schema}/tables",
            READ,
            Audit::ReadNotRecorded,
        );
        static OTHER: RouteEntry = RouteEntry::new(
            Method::Get,
            "/api/v1/w/{ws}/schemas/{schema}/views",
            READ,
            Audit::ReadNotRecorded,
        );
        let refused = RouteTable::new(vec![&SWEEP, &TABLES])
            .err()
            .unwrap_or_default();
        assert_eq!(refused.len(), 1, "{refused:?}");
        assert!(refused[0].rule.contains("sub-resource word"), "{refused:?}");
        assert!(RouteTable::new(vec![&SWEEP, &OTHER]).is_ok());
    }

    #[test]
    fn an_action_is_post_only() {
        static E: RouteEntry = RouteEntry::new(
            Method::Get,
            "/api/v1/w/{ws}/jobs/{job}:cancel",
            READ,
            Audit::ReadNotRecorded,
        );
        assert_eq!(problems(&E), ["an action is `POST` only"]);
    }

    #[test]
    fn roots_are_four() {
        static E: RouteEntry = RouteEntry::new(
            Method::Get,
            "/api/v1/workspaces/{ws}",
            READ,
            Audit::ReadNotRecorded,
        );
        static ORG: RouteEntry = RouteEntry::new(
            Method::Get,
            "/api/v1/orgs/{org}",
            READ,
            Audit::ReadNotRecorded,
        );
        assert_eq!(problems(&E).len(), 1);
        assert_eq!(problems(&ORG).len(), 1);
    }

    #[test]
    fn a_get_with_an_audit_action_is_refused() {
        static E: RouteEntry =
            RouteEntry::new(Method::Get, "/api/v1/me/x", READ, Audit::Action("x"));
        assert_eq!(problems(&E).len(), 1);
    }

    #[test]
    fn malformed_segments_are_refused() {
        static UPPER: RouteEntry = RouteEntry::new(
            Method::Get,
            "/api/v1/me/Sessions",
            READ,
            Audit::ReadNotRecorded,
        );
        static MID: RouteEntry =
            RouteEntry::new(Method::Post, "/api/v1/me/a:b/c", READ, Audit::Action("x"));
        static PARAM: RouteEntry = RouteEntry::new(
            Method::Get,
            "/api/v1/me/x{id}",
            READ,
            Audit::ReadNotRecorded,
        );
        assert_eq!(problems(&UPPER).len(), 1);
        assert!(!problems(&MID).is_empty());
        assert_eq!(problems(&PARAM).len(), 1);
    }

    #[test]
    fn generation_only_on_computes() {
        static E: RouteEntry = RouteEntry::new(
            Method::Patch,
            "/api/v1/w/{ws}/jobs/{job}",
            READ,
            Audit::Action("job.update"),
        )
        .versioned(VersionField::Generation);
        static C: RouteEntry = RouteEntry::new(
            Method::Patch,
            "/api/v1/w/{ws}/computes/{compute}",
            READ,
            Audit::Action("compute.update"),
        )
        .versioned(VersionField::Generation);
        // A path that only passes through `computes` on its way to another resource.
        static T: RouteEntry = RouteEntry::new(
            Method::Patch,
            "/api/v1/w/{ws}/computes/{compute}/tags/{tag}",
            READ,
            Audit::Action("compute.tag"),
        )
        .versioned(VersionField::Generation);
        assert_eq!(problems(&E).len(), 1);
        assert!(problems(&C).is_empty());
        assert_eq!(problems(&T).len(), 1);
    }

    #[test]
    fn a_file_literal_is_the_whole_last_segment_of_a_known_name() {
        const fn get(path: &'static str) -> RouteEntry {
            RouteEntry::new(Method::Get, path, READ, Audit::ReadNotRecorded)
        }
        static ROOTS: RouteEntry = get("/api/v1/w/{ws}/trust-roots.pem");
        static OTHER: RouteEntry = get("/api/v1/w/{ws}/other-roots.pem");
        static INSIDE: RouteEntry = get("/api/v1/w/{ws}/trust-roots.pem/jobs");
        assert!(problems(&ROOTS).is_empty());
        assert_eq!(
            problems(&OTHER),
            ["`other-roots.pem`: a literal is lower case letters, digits and hyphens"]
        );
        assert_eq!(
            problems(&INSIDE),
            ["`trust-roots.pem`: a literal is lower case letters, digits and hyphens"]
        );
    }

    #[test]
    fn a_list_is_a_get_whose_order_ends_in_the_id() {
        static GOOD: RouteEntry = RouteEntry::new(
            Method::Get,
            "/api/v1/w/{ws}/jobs",
            READ,
            Audit::ReadNotRecorded,
        )
        .lists(&["created_at", "id"]);
        static NO_ID: RouteEntry = RouteEntry::new(
            Method::Get,
            "/api/v1/w/{ws}/jobs",
            READ,
            Audit::ReadNotRecorded,
        )
        .lists(&["created_at"]);
        static TWICE: RouteEntry = RouteEntry::new(
            Method::Get,
            "/api/v1/w/{ws}/jobs",
            READ,
            Audit::ReadNotRecorded,
        )
        .lists(&["id", "id"]);
        static POST: RouteEntry = RouteEntry::new(
            Method::Post,
            "/api/v1/w/{ws}/jobs",
            READ,
            Audit::Action("job.create"),
        )
        .lists(&["id"]);
        assert!(problems(&GOOD).is_empty());
        assert_eq!(problems(&NO_ID), ["a list's total order ends in `id`"]);
        assert_eq!(problems(&TWICE), ["a list's order names each field once"]);
        assert_eq!(
            problems(&POST),
            ["a list is a `GET` of a path without an action"]
        );
    }

    #[test]
    fn duplicates_and_renamed_parameters_are_refused() {
        static A: RouteEntry = RouteEntry::new(
            Method::Get,
            "/api/v1/w/{ws}/jobs/{job}",
            READ,
            Audit::ReadNotRecorded,
        );
        static B: RouteEntry = RouteEntry::new(
            Method::Get,
            "/api/v1/w/{ws}/jobs/{id}",
            READ,
            Audit::ReadNotRecorded,
        );
        static C: RouteEntry = RouteEntry::new(
            Method::Delete,
            "/api/v1/w/{ws}/jobs/{id}",
            READ,
            Audit::Action("job.delete"),
        );
        let found = RouteTable::new(vec![&A, &B, &C]).err().unwrap_or_default();
        assert_eq!(found.len(), 3, "{found:?}");
    }

    #[test]
    fn a_deprecation_names_its_release_and_day_as_dates() {
        static NO_DAY: RouteEntry = RouteEntry {
            deprecated_since: Some("0.1.0"),
            ..RouteEntry::new(
                Method::Get,
                "/api/v1/w/{ws}/jobs",
                Credential::Public,
                Audit::ReadNotRecorded,
            )
        };
        static BAD: RouteEntry = RouteEntry::new(
            Method::Get,
            "/api/v1/w/{ws}/runs",
            Credential::Public,
            Audit::ReadNotRecorded,
        )
        .deprecated("0.1.0", "2027-13-01", Some("soon"));
        assert_eq!(
            problems(&NO_DAY),
            ["a deprecation names its release and its day"]
        );
        assert_eq!(
            problems(&BAD),
            ["`2027-13-01` is not a date", "`soon` is not a date"]
        );
    }

    #[test]
    fn sunset_needs_deprecation() {
        static S: RouteEntry = RouteEntry {
            sunset_at: Some("2027-06-01"),
            ..RouteEntry::new(Method::Get, "/api/v1/me/x", READ, Audit::ReadNotRecorded)
        };
        assert_eq!(problems(&S), ["a sunset needs a deprecation"]);
    }

    const COMPUTE: CallerKind = CallerKind::Compute { workload: None };
    const MCP: CallerKind = CallerKind::Program {
        program: crate::internal::Program::Platformd,
        role: Some("platform-mcp"),
    };

    #[test]
    fn an_internal_entry_declares_its_callers_and_object() {
        static GOOD: RouteEntry = RouteEntry::internal(
            Method::Post,
            "/internal/compute/v1/members/{member}:heartbeat",
            Listener::ComputeInternal,
            &[COMPUTE, CallerKind::Collector],
            Object::OwnMember { param: "member" },
            Audit::ReadNotRecorded,
        );
        static PROGRAM: RouteEntry = RouteEntry::internal(
            Method::Post,
            "/internal/v1/mcp/conversations",
            Listener::ProgramInternal,
            &[MCP],
            Object::CheckedByHandler("the principal has an unexpired mcp row"),
            Audit::Action("conversation.create"),
        );
        assert_eq!(problems(&GOOD), Vec::<String>::new());
        assert_eq!(problems(&PROGRAM), Vec::<String>::new());
        assert_eq!(GOOD.phase, 1);
        assert_eq!(GOOD.credential, Credential::Caller);
    }

    #[test]
    fn a_broken_internal_entry_is_refused() {
        // The old form: a person's credential on an internal listener, no kinds, no object.
        static BARE: RouteEntry =
            RouteEntry::new(Method::Get, "/internal/v1/x", READ, Audit::ReadNotRecorded)
                .on(Listener::ProgramInternal);
        assert_eq!(
            problems(&BARE),
            [
                "an internal entry's credential is its caller kinds",
                "an internal entry declares its caller kinds (TA4.20)",
                "an internal entry declares the object its caller may name",
            ]
        );
        // A compute kind on the program listener, outside its root, a parameter not in the path.
        static WRONG: RouteEntry = RouteEntry::internal(
            Method::Get,
            "/internal/compute/v1/members/{member}",
            Listener::ProgramInternal,
            &[COMPUTE, COMPUTE],
            Object::OwnWorkspace { param: "ws" },
            Audit::ReadNotRecorded,
        );
        assert_eq!(
            problems(&WRONG),
            [
                "a path of this listener is under `/internal/v1/`",
                "the caller kind `compute` does not call this listener",
                "the caller kind `compute` does not call this listener",
                "the caller kind `compute` is listed twice",
                "the object's parameter `{ws}` is not in the path",
            ]
        );
        // Workloads only where a holder carries them; objects that fit the callers.
        static WORKLOADS: RouteEntry = RouteEntry::internal(
            Method::Get,
            "/internal/compute/v1/sandboxes/{sandbox}",
            Listener::ComputeInternal,
            &[
                CallerKind::Compute {
                    workload: Some(crate::internal::Workload::SarathiWorker),
                },
                CallerKind::Sandbox {
                    profile: crate::internal::Profile::Session,
                    workload: Some(crate::internal::Workload::OauthRefresher),
                },
            ],
            Object::OwnSandbox { param: "sandbox" },
            Audit::ReadNotRecorded,
        );
        assert_eq!(
            problems(&WORKLOADS),
            [
                "a compute's token never carries the workload `sarathi-worker`",
                "a `session` sandbox's token never carries the workload `oauth-refresher`",
                "a member is no sandbox: `OwnSandbox` admits sandboxes",
            ]
        );
        static HANDLER: RouteEntry = RouteEntry::internal(
            Method::Get,
            "/internal/compute/v1/members/{member}",
            Listener::ComputeInternal,
            &[CallerKind::Sandbox {
                profile: crate::internal::Profile::Exec,
                workload: None,
            }],
            Object::OwnMember { param: "member" },
            Audit::ReadNotRecorded,
        );
        assert_eq!(
            problems(&HANDLER),
            ["a sandbox has no member: `OwnMember` admits computes and collectors"]
        );
        static TRUSTED: RouteEntry = RouteEntry::internal(
            Method::Get,
            "/internal/compute/v1/things/{ws}",
            Listener::ComputeInternal,
            &[COMPUTE],
            Object::CheckedByHandler(" "),
            Audit::ReadNotRecorded,
        );
        assert_eq!(
            problems(&TRUSTED),
            [
                "a token caller names its own object: `CheckedByHandler` is for program callers",
                "`CheckedByHandler` says what the handler checks",
            ]
        );
        static OWN_PROGRAM: RouteEntry = RouteEntry::internal(
            Method::Get,
            "/internal/v1/w/{ws}/things",
            Listener::ProgramInternal,
            &[MCP],
            Object::OwnWorkspace { param: "ws" },
            Audit::ReadNotRecorded,
        );
        assert_eq!(
            problems(&OWN_PROGRAM),
            ["a program has no own workspace, member or sandbox: name what the handler checks"]
        );
        static ROLE: RouteEntry = RouteEntry::internal(
            Method::Get,
            "/internal/v1/x",
            Listener::ProgramInternal,
            &[CallerKind::Program {
                program: crate::internal::Program::Router,
                role: Some("Bad Role"),
            }],
            Object::CheckedByHandler("x"),
            Audit::ReadNotRecorded,
        );
        assert_eq!(
            problems(&ROLE),
            ["the role `Bad Role` is lower case letters, digits and hyphens"]
        );
        // `Itself` on a path that names something.
        static ITSELF: RouteEntry = RouteEntry::internal(
            Method::Post,
            "/internal/compute/v1/members/{member}:drain",
            Listener::ComputeInternal,
            &[COMPUTE],
            Object::Itself,
            Audit::Action("member.drain"),
        );
        assert_eq!(
            problems(&ITSELF),
            [
                "a route with a path parameter declares which object it names: `Itself` is for a path without one"
            ]
        );
    }

    #[test]
    fn only_internal_entries_have_callers_and_ops_takes_no_credential() {
        static PUBLIC: RouteEntry = RouteEntry {
            callers: &[COMPUTE],
            ..RouteEntry::new(Method::Get, "/api/v1/me/x", READ, Audit::ReadNotRecorded)
        };
        static CALLER: RouteEntry = RouteEntry::new(
            Method::Get,
            "/api/v1/me/y",
            Credential::Caller,
            Audit::ReadNotRecorded,
        );
        static OPS: RouteEntry =
            RouteEntry::new(Method::Get, "/livez", READ, Audit::ReadNotRecorded).on(Listener::Ops);
        assert_eq!(
            problems(&PUBLIC),
            ["only an internal entry declares caller kinds and an object"]
        );
        assert_eq!(
            problems(&CALLER),
            ["only an internal entry is called by caller kind"]
        );
        assert_eq!(problems(&OPS), ["an ops route takes no credential"]);
    }

    #[test]
    fn only_a_public_needs_entry_asks_for_a_session() {
        static GOOD: RouteEntry =
            RouteEntry::new(Method::Post, "/api/v1/me/x", READ, Audit::Action("me.x"))
                .console_session();
        static OPEN: RouteEntry = RouteEntry::new(
            Method::Post,
            "/api/v1/auth/x",
            Credential::Public,
            Audit::Action("session.x"),
        )
        .console_session();
        assert!(problems(&GOOD).is_empty(), "{:?}", problems(&GOOD));
        assert_eq!(
            problems(&OPEN),
            ["only a public entry with a `Needs` credential asks for a session"]
        );
    }

    #[test]
    fn only_a_public_needs_entry_has_the_enrol_stage() {
        static GOOD: RouteEntry =
            RouteEntry::new(Method::Get, "/api/v1/me/x", READ, Audit::ReadNotRecorded).enrol();
        static OPEN: RouteEntry = RouteEntry::new(
            Method::Post,
            "/api/v1/auth/x",
            Credential::Public,
            Audit::Action("session.x"),
        )
        .enrol();
        assert_eq!(GOOD.stage, Stage::Enrol);
        assert!(problems(&GOOD).is_empty(), "{:?}", problems(&GOOD));
        assert_eq!(
            problems(&OPEN),
            ["only a public entry with a `Needs` credential has the enrol stage"]
        );
        assert_eq!(
            RouteEntry::new(Method::Get, "/api/v1/me/y", READ, Audit::ReadNotRecorded).stage,
            Stage::Full
        );
    }
}
