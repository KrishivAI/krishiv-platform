// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The log format of our programs: JSON lines with a fixed message per call site, and ids, enums and numbers as
//! fields. [`LOG_FIELDS`] is the closed list of field names and the documentation of the format: a call site that
//! needs another field adds its line here. A value that may hold content is passed in [`Content`], which writes
//! the value's kind and length and never the value.
//!
//! The log writer sees every value, so it is the guard ([`field_text`]): a text is written only when it has the form
//! of an id or an enum, is [`Content`]'s form, or is a [`Cause`] in the field `cause`. Any other text, such as an
//! error's message passed with `%` or `?`, is written as its length.

use std::borrow::Cow;
use std::fmt::{self, Write as _};
use std::io;
use std::time::Duration;

/// The longest text the writer takes as an id or an enum.
pub const MAX_PLAIN_BYTES: usize = 128;

/// The first character of a [`Cause`] passed to a log call: how the writer tells a cause from any other text. A
/// convention, no proof: a text that begins with U+001F passed as `cause = %text` is written whole, so a log call
/// passes only a [`Cause`] there.
const CAUSE_MARK: char = '\u{1f}';

/// What failed inside, built only from pieces that hold no value of a row, a parameter or a header: fixed text,
/// numbers, a duration, an i/o kind, a SQLSTATE and identifiers, the last two checked. [`Cause::plain`] is the one
/// piece the type cannot vouch for: it checks a text's form, not that the text is an id, so `plain` takes only an id
/// or an enum the caller knows to be one (a value with an id's form, `customer-demo`, would be written whole); a
/// text from outside goes in as [`Cause::length_of`]. A text made at run time does not become one:
///
/// ```
/// let cause = krishiv_platform_types::log::Cause::from("a stored time is out of range");
/// assert_eq!(cause.as_str(), "a stored time is out of range");
/// ```
///
/// ```compile_fail
/// let error = std::io::Error::other("key (name)=(hunter2) exists");
/// let cause = krishiv_platform_types::log::Cause::from(error.to_string());
/// ```
///
/// [`Display`](fmt::Display) is the form a log call passes (`cause = %cause`); [`Cause::as_str`] is the text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cause(String);

impl Cause {
    /// A cause that starts with this fixed text.
    #[must_use]
    pub fn new(text: &'static str) -> Self {
        Self(text.to_owned())
    }

    /// Adds fixed text.
    #[must_use]
    pub fn words(mut self, text: &'static str) -> Self {
        self.0.push_str(text);
        self
    }

    /// Adds a number: a position, a count.
    #[must_use]
    pub fn number(mut self, number: usize) -> Self {
        self.0.push_str(&number.to_string());
        self
    }

    /// Adds a duration.
    #[must_use]
    pub fn duration(mut self, duration: Duration) -> Self {
        // Writing to a `String` does not fail.
        let _ = write!(self.0, "{duration:?}");
        self
    }

    /// Adds the kind of an i/o error, never its message.
    #[must_use]
    pub fn io_kind(mut self, kind: io::ErrorKind) -> Self {
        let _ = write!(self.0, "{kind}");
        self
    }

    /// Adds a SQLSTATE, five of `0-9A-Z`; anything else is `unknown`.
    #[must_use]
    pub fn sqlstate(self, code: Option<&str>) -> Self {
        let checked = code.filter(|c| {
            c.len() == 5
                && c.bytes()
                    .all(|b| b.is_ascii_digit() || b.is_ascii_uppercase())
        });
        self.checked(checked.unwrap_or("unknown"))
    }

    /// Adds the name of a constraint or a table, at most 63 of `A-Za-z0-9_`; anything else is `unnamed`.
    #[must_use]
    pub fn identifier(self, name: &str) -> Self {
        let fits = (1..=63).contains(&name.len())
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
        self.checked(if fits { name } else { "unnamed" })
    }

    /// Adds a text of the form of an id or an enum (at most [`MAX_PLAIN_BYTES`] of `A-Za-z0-9._:-`, as the log
    /// writer keeps one); any other text adds only its length, as the writer would write it. Not for a text that can
    /// be a secret: a short token has the id form and is written whole.
    #[must_use]
    pub fn plain(mut self, text: &str) -> Self {
        if is_plain(text) {
            self.0.push_str(text);
        } else {
            let _ = write!(self.0, "<text, {} bytes>", text.len());
        }
        self
    }

    /// Adds only a text's length, as `<text, N bytes>`: for a text this program did not make (a path segment, a
    /// provider's or an object store's message), which can have an id's form and still name a value.
    #[must_use]
    pub fn length_of(mut self, text: &str) -> Self {
        let _ = write!(self.0, "<text, {} bytes>", text.len());
        self
    }

    /// Adds another cause's text: a cause holds no value, so the two together hold none.
    #[must_use]
    pub fn cause(mut self, other: &Self) -> Self {
        self.0.push_str(&other.0);
        self
    }

    fn checked(mut self, part: &str) -> Self {
        self.0.push_str(part);
        self
    }

    /// The text, for the code that reads it; a log call passes the cause itself.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl serde::Serialize for Cause {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl From<&'static str> for Cause {
    fn from(text: &'static str) -> Self {
        Self::new(text)
    }
}

impl fmt::Display for Cause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_char(CAUSE_MARK)?;
        f.write_str(&self.0)
    }
}

/// Whether a text has the form of an id or an enum.
fn is_plain(text: &str) -> bool {
    text.len() <= MAX_PLAIN_BYTES
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
}

/// Whether a text has the form of a route template (`/v1/workspaces/{id}`, `/v1/jobs/{id}:cancel`): what the
/// frame writes in `route`, which it takes from the route table and never from the request's path.
fn is_route(text: &str) -> bool {
    text.len() <= MAX_ROUTE_BYTES
        && text.starts_with('/')
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._:-{}".contains(&b))
}

/// The longest route template the log writes.
const MAX_ROUTE_BYTES: usize = 256;

/// Whether a text is what [`Content`] writes.
fn is_content(text: &str) -> bool {
    let Some((kind, length)) = text
        .strip_prefix('<')
        .and_then(|t| t.strip_suffix(" bytes>"))
        .and_then(|t| t.split_once(", "))
    else {
        return false;
    };
    ContentKind::ALL.iter().any(|k| k.as_str() == kind)
        && !length.is_empty()
        && length.bytes().all(|b| b.is_ascii_digit())
}

/// What the log writer writes for a text value of the listed field `name`: the value when it can hold no content
/// (the form of an id or an enum, [`Content`]'s form, a [`Cause`] in `cause`, a route template in `route`), else
/// its length only.
#[must_use]
pub fn field_text<'a>(name: &str, value: &'a str) -> Cow<'a, str> {
    if name == "cause"
        && let Some(cause) = value.strip_prefix(CAUSE_MARK)
    {
        return Cow::Borrowed(cause);
    }
    if name == "route" && is_route(value) {
        return Cow::Borrowed(value);
    }
    if is_plain(value) || is_content(value) {
        return Cow::Borrowed(value);
    }
    Cow::Owned(format!("<text, {} bytes>", value.len()))
}

/// Who puts a field on a log line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldSource {
    /// The log writer, on every line.
    Line,
    /// The span a call runs in: the call site does not name it.
    Context,
    /// The call site, or its span, where it applies.
    Event,
}

/// One field of a log line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogField {
    /// The field's name, as in the JSON line.
    pub name: &'static str,
    /// What it holds.
    pub description: &'static str,
    /// Who writes it.
    pub source: FieldSource,
}

const fn field(name: &'static str, source: FieldSource, description: &'static str) -> LogField {
    LogField {
        name,
        description,
        source,
    }
}

/// Every field a log line may have, in the order a line writes them. Fields are only added.
pub const LOG_FIELDS: &[LogField] = &[
    field(
        "ts",
        FieldSource::Line,
        "When the line was written, RFC 3339 in UTC.",
    ),
    field(
        "level",
        FieldSource::Line,
        "`error`, `warn`, `info`, `debug` or `trace`.",
    ),
    field("target", FieldSource::Line, "The module that logged."),
    field(
        "msg",
        FieldSource::Line,
        "A fixed text per call site, for people; it may change between releases.",
    ),
    field("org_id", FieldSource::Context, "The organization's id."),
    field("workspace_id", FieldSource::Context, "The workspace's id."),
    field("compute_id", FieldSource::Context, "The compute's id."),
    field(
        "trace_id",
        FieldSource::Context,
        "The support id of the request, 32 hex digits: its trace id.",
    ),
    field(
        "span_id",
        FieldSource::Context,
        "The span's id, 16 hex digits.",
    ),
    field(
        "client_trace_id",
        FieldSource::Context,
        "The trace id a caller sent; never used as ours.",
    ),
    field(
        "client_span_id",
        FieldSource::Context,
        "The span id a caller sent; never used as ours.",
    ),
    field(
        "client_request_id",
        FieldSource::Context,
        "The request id a caller sent; never used as ours.",
    ),
    field(
        "krishiv.kept",
        FieldSource::Context,
        "A span attribute of the `request` span for the trace sampler, not a field of any log line (it is recorded \
         after the frame's line): `error_body` when the answer to an authenticated request carries an error body \
         and its trace is kept (at most 100 a minute per organization). Listed because the log writer takes only \
         listed names.",
    ),
    field("status", FieldSource::Event, "The HTTP status answered."),
    field(
        "method",
        FieldSource::Event,
        "The request's HTTP method; `other` for one the route table does not know.",
    ),
    field(
        "route",
        FieldSource::Event,
        "The route template the request reached, never the path with its ids.",
    ),
    field("code", FieldSource::Event, "The API's error code."),
    field("sandbox_id", FieldSource::Event, "The sandbox's id."),
    field("catalog_id", FieldSource::Event, "The catalog's id."),
    field(
        "endpoint",
        FieldSource::Event,
        "The name of the cell's endpoint a sandbox's connection was forwarded to: a fixed word of ours.",
    ),
    field(
        "port",
        FieldSource::Event,
        "The port a sandbox asked the egress proxy for; 0 when it named none.",
    ),
    field(
        "backend",
        FieldSource::Event,
        "The kind of sandbox backend: a fixed word of ours.",
    ),
    field("class", FieldSource::Event, "The engine's error class."),
    field("task", FieldSource::Event, "The queue task's name."),
    field(
        "cause",
        FieldSource::Event,
        "What failed inside, in words that hold no value: a kind of failure, a SQLSTATE, names.",
    ),
];

/// The listed field of this name, if there is one.
#[must_use]
pub fn log_field(name: &str) -> Option<&'static LogField> {
    LOG_FIELDS.iter().find(|field| field.name == name)
}

/// What a value that never goes into a log line holds. Secrets have no kind: not even their length is logged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentKind {
    /// A query's or statement's text.
    QueryText,
    /// The value of a parameter.
    ParameterValue,
    /// A value of a row.
    RowValue,
    /// An error message that can hold a value.
    ErrorText,
    /// The value of a header.
    HeaderValue,
}

impl ContentKind {
    /// Every kind.
    pub const ALL: [Self; 5] = [
        Self::QueryText,
        Self::ParameterValue,
        Self::RowValue,
        Self::ErrorText,
        Self::HeaderValue,
    ];

    /// The name a log line writes.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::QueryText => "query_text",
            Self::ParameterValue => "parameter_value",
            Self::RowValue => "row_value",
            Self::ErrorText => "error_text",
            Self::HeaderValue => "header_value",
        }
    }
}

/// A value that may hold content. [`Display`](fmt::Display) and [`Debug`](fmt::Debug) write its kind and its length
/// in bytes only, so a log call, or a `{:?}` of a type that holds one, cannot leak it. It is not serializable.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Content<T> {
    kind: ContentKind,
    value: T,
}

impl<T: AsRef<[u8]>> Content<T> {
    /// Wraps a value of this kind.
    #[must_use]
    pub const fn new(kind: ContentKind, value: T) -> Self {
        Self { kind, value }
    }

    /// The value itself, for the code that does the work with it; never for a log line or an error message.
    #[must_use]
    pub const fn reveal(&self) -> &T {
        &self.value
    }
}

impl<T: AsRef<[u8]>> fmt::Display for Content<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let length = self.value.as_ref().len();
        write!(f, "<{}, {length} bytes>", self.kind.as_str())
    }
}

impl<T: AsRef<[u8]>> fmt::Debug for Content<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_has_the_spec_line_fields_and_no_name_twice() {
        for name in [
            "ts",
            "level",
            "target",
            "msg",
            "org_id",
            "workspace_id",
            "compute_id",
            "trace_id",
            "span_id",
            "code",
            "class",
        ] {
            assert!(log_field(name).is_some());
        }
        for (i, field) in LOG_FIELDS.iter().enumerate() {
            // A `.` only for a trace attribute the spec names (`krishiv.kept`).
            assert!(
                field
                    .name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b == b'_' || b == b'.'),
                "{}",
                field.name
            );
            assert!(!field.description.is_empty(), "{}", field.name);
            assert!(
                LOG_FIELDS
                    .iter()
                    .skip(i + 1)
                    .all(|other| other.name != field.name),
                "{} twice",
                field.name
            );
        }
        assert_eq!(log_field("query"), None);
    }

    #[test]
    fn content_writes_its_kind_and_length_only() {
        let text = Content::new(ContentKind::QueryText, String::from("select 'hunter2'"));
        assert_eq!(text.to_string(), "<query_text, 16 bytes>");
        assert_eq!(format!("{text:?}"), "<query_text, 16 bytes>");
        assert_eq!(format!("{text:#?}"), "<query_text, 16 bytes>");
        assert_eq!(text.reveal(), "select 'hunter2'");

        let header = Content::new(ContentKind::HeaderValue, b"Bearer x".as_slice());
        assert_eq!(header.to_string(), "<header_value, 8 bytes>");
    }

    #[test]
    fn a_field_text_is_an_id_an_enum_a_content_or_a_length() {
        let longest = "a".repeat(MAX_PLAIN_BYTES);
        for kept in [
            "",
            "org_01hx",
            "not_found",
            "INSERT_COLUMN_ARITY_MISMATCH.NOT_ENOUGH_DATA_COLUMNS",
            "00-4bf9:ab",
            "<query_text, 16 bytes>",
            longest.as_str(),
        ] {
            assert_eq!(field_text("code", kept), kept);
        }
        let long = "a".repeat(MAX_PLAIN_BYTES + 1);
        for dropped in [
            "key (name)=(hunter2)",
            "\"hunter2\"",
            "Some(\"x\")",
            "hunter2\n",
            "é",
            "<query_text, hunter2 bytes>",
            "<query_text,  bytes>",
            "<password, 7 bytes>",
            "<query_text, 1 bytes> hunter2",
            long.as_str(),
        ] {
            let written = format!("<text, {} bytes>", dropped.len());
            assert_eq!(field_text("code", dropped), written, "{dropped:?}");
            assert_eq!(field_text("cause", dropped), written, "{dropped:?}");
        }
    }

    #[test]
    fn only_a_cause_in_the_field_cause_keeps_its_words() {
        let cause = Cause::new("database: i/o: ").io_kind(io::ErrorKind::ConnectionReset);
        assert_eq!(cause.as_str(), "database: i/o: connection reset");
        let passed = cause.to_string();
        assert_eq!(field_text("cause", &passed), cause.as_str());
        assert!(field_text("code", &passed).starts_with("<text, "));
        // The debug form is not the form a call passes.
        assert!(field_text("cause", &format!("{cause:?}")).starts_with("<text, "));
        assert!(field_text("cause", cause.as_str()).starts_with("<text, "));
    }

    #[test]
    fn only_the_field_route_keeps_a_route_template() {
        let template = "/v1/workspaces/{workspace}/jobs/{job}:cancel";
        assert_eq!(field_text("route", template), template);
        assert!(field_text("code", template).starts_with("<text, "));
        for dropped in [
            "v1/no-leading-slash",
            "/v1/a b",
            "/v1/x?q=1",
            "/v1/\"name\"",
        ] {
            assert!(
                field_text("route", dropped).starts_with("<text, "),
                "{dropped:?}"
            );
        }
    }

    #[test]
    fn a_causes_checked_parts_take_no_value() {
        let cause = Cause::new("SQLSTATE ")
            .sqlstate(Some("23505"))
            .words(", constraint ")
            .identifier("catalogs_name_key")
            .words(", line ")
            .number(7)
            .words(" after ")
            .duration(Duration::from_secs(30));
        assert_eq!(
            cause.as_str(),
            "SQLSTATE 23505, constraint catalogs_name_key, line 7 after 30s"
        );
        for code in [None, Some("hunter2"), Some("2350a"), Some("")] {
            assert_eq!(
                Cause::new("").sqlstate(code).as_str(),
                "unknown",
                "{code:?}"
            );
        }
        let long = "a".repeat(64);
        for name in ["", "(name)=(hunter2)", "a b", long.as_str()] {
            assert_eq!(
                Cause::new("").identifier(name).as_str(),
                "unnamed",
                "{name:?}"
            );
        }
    }

    #[test]
    fn every_content_kind_has_its_own_name() {
        let names = ContentKind::ALL.map(ContentKind::as_str);
        assert_eq!(
            names,
            [
                "query_text",
                "parameter_value",
                "row_value",
                "error_text",
                "header_value"
            ]
        );
    }
}
