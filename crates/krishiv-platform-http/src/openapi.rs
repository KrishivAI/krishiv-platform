// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The two OpenAPI documents, generated from the route table (`api.md` sections 2 and 4): `openapi.json` of
//! the public listener and the internal document of the two internal listeners. Schemas come from the request
//! and answer types through `utoipa`'s `ToSchema`; paths, parameters, headers and the compatibility marks come
//! from the entries, in their **public** form (`/jobs/{job}:run`), never the inner form the router mounts.
//! Nothing here is written by hand, and `utoipa-axum` is not used.
//!
//! Every enumerated value in the document is open (`api.md` section 4 rule 1: every state, kind and code is open):
//! it carries `x-krishiv-open: true`, so every generator gives it an unknown case. Where an answer can carry it,
//! its schema is `anyOf` the known values and any string, so a validating client accepts a value added later; a
//! request keeps the closed `enum`, because the server that answers refuses a value its release does not know
//! (`mark_open`).

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use utoipa::openapi::RefOr;
use utoipa::openapi::schema::{AdditionalProperties, Schema};
use utoipa::{PartialSchema, ToSchema};

use crate::respond::{CSRF_HEADER, REQUEST_ID};
pub use crate::route::QueryParam;
use crate::route::{Credential, Listener, Method, QueryKind, RouteEntry, RouteTable, Stability};

/// The OpenAPI version the documents are written in (`utoipa` 6 writes 3.1 schemas).
pub const OPENAPI_VERSION: &str = "3.1.0";

/// The open-value marker.
pub const OPEN_MARK: &str = "x-krishiv-open";

/// The extension a schema carries its JSON Schema `not` in: `utoipa`'s schema model has no `not` keyword and drops
/// it, but keeps `x-` extensions, so a `schema_with` function writes `x-krishiv-not` and [`document`] renames it to
/// `not` (a workspace name: not a reserved name, not the form of an id).
pub const NOT_MARK: &str = "x-krishiv-not";

/// The component schemas a document collects, by name.
#[derive(Default)]
pub struct Schemas {
    by_name: BTreeMap<String, RefOr<Schema>>,
    /// Names added again with a different schema (two types of one name), not yet reported.
    clashes: Vec<String>,
}

impl std::fmt::Debug for Schemas {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_set().entries(self.by_name.keys()).finish()
    }
}

impl Schemas {
    /// Adds one named schema. A type is written once: the same schema again is a no-op, while a different
    /// schema under a name already taken (two types of one name) is a clash that [`document`] reports, since
    /// every `$ref` to the name would point at the first.
    pub fn add(&mut self, name: impl Into<String>, schema: RefOr<Schema>) {
        match self.by_name.entry(name.into()) {
            std::collections::btree_map::Entry::Vacant(slot) => {
                slot.insert(schema);
            }
            std::collections::btree_map::Entry::Occupied(slot) => {
                if *slot.get() != schema && !self.clashes.contains(slot.key()) {
                    self.clashes.push(slot.key().clone());
                }
            }
        }
    }

    /// The clashes since the last call.
    fn take_clashes(&mut self) -> Vec<String> {
        std::mem::take(&mut self.clashes)
    }
}

/// Writes a type's schema (and those it refers to) into the document's components and gives a reference to it.
pub type SchemaFn = fn(&mut Schemas) -> RefOr<Schema>;

/// A [`SchemaFn`] of a named type: `schema::<VersionInfo>`.
pub fn schema<T: ToSchema>(schemas: &mut Schemas) -> RefOr<Schema> {
    let mut referred = Vec::new();
    T::schemas(&mut referred);
    for (name, schema) in referred {
        schemas.add(name, schema);
    }
    schemas.add(T::name().into_owned(), T::schema());
    RefOr::Ref(utoipa::openapi::Ref::from_schema_name(T::name()))
}

/// A [`SchemaFn`] of a request's body `T`, with the forms of a tagged enum closed (`additionalProperties: false`),
/// as serde reads them under `deny_unknown_fields`: a derived schema leaves them open.
///
/// For requests only. An answer keeps [`schema`], because a later release may add a form, and a client must not fail
/// on one it does not know.
pub fn request_schema<T: ToSchema>(schemas: &mut Schemas) -> RefOr<Schema> {
    let mut all = Vec::new();
    T::schemas(&mut all);
    all.push((T::name().into_owned(), T::schema()));
    for (name, mut schema) in all {
        if let RefOr::T(Schema::OneOf(forms)) = &mut schema {
            for form in &mut forms.items {
                if let RefOr::T(Schema::Object(object)) = form {
                    object.additional_properties =
                        Some(Box::new(AdditionalProperties::FreeForm(false)));
                }
            }
        }
        schemas.add(name, schema);
    }
    RefOr::Ref(utoipa::openapi::Ref::from_schema_name(T::name()))
}

/// A [`SchemaFn`] of one page of a list, `{"items": [T], "next_page_token"}`, written inline (one generic
/// `Page` component cannot name its item type).
pub fn page_of<T: ToSchema>(schemas: &mut Schemas) -> RefOr<Schema> {
    schema::<T>(schemas);
    schemas.add(
        krishiv_platform_types::PageToken::name().into_owned(),
        krishiv_platform_types::PageToken::schema(),
    );
    krishiv_platform_types::Page::<T>::schema()
}

/// One answer of an operation, besides the error answers every operation has.
#[derive(Debug, Clone, Copy)]
pub struct Answer {
    /// The status.
    pub status: u16,
    /// What it means, one phrase.
    pub description: &'static str,
    /// The JSON body, if any.
    pub body: Option<SchemaFn>,
    /// The media type of a body of bytes, which has no schema: a file.
    pub bytes: Option<&'static str>,
}

impl Answer {
    /// An answer with a JSON body.
    #[must_use]
    pub const fn json(status: u16, description: &'static str, body: SchemaFn) -> Self {
        Self {
            status,
            description,
            body: Some(body),
            bytes: None,
        }
    }

    /// An answer whose body is bytes of `media_type`: a file. The counterpart of `RouteEntry::bytes_body`.
    #[must_use]
    pub const fn bytes(status: u16, description: &'static str, media_type: &'static str) -> Self {
        Self {
            status,
            description,
            body: None,
            bytes: Some(media_type),
        }
    }

    /// An answer without a body (`204`).
    #[must_use]
    pub const fn empty(status: u16, description: &'static str) -> Self {
        Self {
            status,
            description,
            body: None,
            bytes: None,
        }
    }
}

/// What the documents say of one route: required of every entry on a listener that has a document.
#[derive(Debug, Clone, Copy)]
pub struct Doc {
    /// The operation's id, `snake_case`, unique in its document; the generated clients name their call by it,
    /// so it changes only as a rename does (never, `api.md` section 4 rule 2).
    pub operation_id: &'static str,
    /// One sentence.
    pub summary: &'static str,
    /// The request body, if any.
    pub request: Option<SchemaFn>,
    /// The answers other than errors.
    pub answers: &'static [Answer],
}

/// Which document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    /// `openapi.json`: the public listener; published.
    Public,
    /// The internal document: the program-internal and compute-internal listeners; never published.
    Internal,
}

impl Surface {
    fn listeners(self) -> &'static [Listener] {
        match self {
            Self::Public => &[Listener::Public],
            Self::Internal => &[Listener::ProgramInternal, Listener::ComputeInternal],
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Public => "Krishiv Data Platform API",
            Self::Internal => "Krishiv Data Platform internal API (not published)",
        }
    }
}

/// Why a document could not be written.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{method} {path}: {problem}")]
pub struct DocProblem {
    /// The entry's method.
    pub method: Method,
    /// The entry's path.
    pub path: &'static str,
    /// What is wrong.
    pub problem: String,
}

/// The document of one surface, as JSON with sorted keys (so the committed file diffs line by line).
///
/// # Errors
/// Every [`DocProblem`]: an entry without a [`Doc`], an operation id that is not `snake_case` or is used twice,
/// an answer status outside 100 to 599 or given twice, two different schemas of one name, a query parameter
/// that is not `snake_case` or whose name the route already uses (a path parameter, a list's paging one, or
/// itself twice).
pub fn document(table: &RouteTable, surface: Surface) -> Result<Value, Vec<DocProblem>> {
    let mut problems = Vec::new();
    let mut schemas = Schemas::default();
    let error = schema::<krishiv_platform_types::ErrorEnvelope>(&mut schemas);
    let error = to_json(&error);
    let mut paths: BTreeMap<&'static str, Map<String, Value>> = BTreeMap::new();
    let mut ids: BTreeSet<&'static str> = BTreeSet::new();
    let entries = surface
        .listeners()
        .iter()
        .flat_map(|listener| table.on(*listener));
    for entry in entries {
        let mut problem = |problem: String| {
            problems.push(DocProblem {
                method: entry.method,
                path: entry.path,
                problem,
            });
        };
        let Some(doc) = entry.doc else {
            problem("an entry on a documented listener needs a `Doc`".to_owned());
            continue;
        };
        if !is_snake(doc.operation_id) {
            problem(format!(
                "operation id `{}` is not snake_case",
                doc.operation_id
            ));
        }
        if !ids.insert(doc.operation_id) {
            problem(format!("operation id `{}` is used twice", doc.operation_id));
        }
        let mut statuses = BTreeSet::new();
        for answer in doc.answers {
            // One status may have a JSON body and a file: two media types of one answer.
            let kind = (answer.status, answer.bytes);
            if !(100..=599).contains(&answer.status) || !statuses.insert(kind) {
                problem(format!(
                    "answer status {} is invalid or repeated",
                    answer.status
                ));
            }
        }
        if doc.answers.is_empty() {
            problem("an operation has at least one answer".to_owned());
        }
        if entry.body_optional && doc.request.is_none() {
            problem("an optional body needs a request schema".to_owned());
        }
        if entry.form_body && doc.request.is_none() {
            problem("a form body needs a request schema".to_owned());
        }
        if entry.bytes_body.is_some() && doc.request.is_some() {
            problem("a body is bytes or has a request schema, not both".to_owned());
        }
        let mut names: BTreeSet<&str> = path_parameters(entry.path).into_iter().collect();
        if entry.list_order.is_some() {
            names.extend(["page_size", "page_token"]);
        }
        for param in entry.query {
            if !is_snake(param.name) || !names.insert(param.name) {
                problem(format!(
                    "query parameter `{}` is not snake_case or its name is taken",
                    param.name
                ));
            }
        }
        let operation = operation(entry, &doc, &error, &mut schemas);
        for name in schemas.take_clashes() {
            problem(format!(
                "schema name `{name}` is taken by another type's schema"
            ));
        }
        paths
            .entry(entry.path)
            .or_default()
            .insert(entry.method.as_str().to_ascii_lowercase(), operation);
    }
    if !problems.is_empty() {
        return Err(problems);
    }
    let components: Map<String, Value> = schemas
        .by_name
        .iter()
        .map(|(name, schema)| (name.clone(), to_json(schema)))
        .collect();
    let mut document = json!({
        "openapi": OPENAPI_VERSION,
        "info": {
            "title": surface.title(),
            "version": "v1",
            "license": {"name": "Apache-2.0", "identifier": "Apache-2.0"},
        },
        "paths": paths.into_iter().map(|(p, ops)| (p.to_owned(), Value::Object(ops))).collect::<Map<_, _>>(),
        "components": {"schemas": components},
    });
    visit_schema(&mut document, &mut |map| {
        if let Some(not) = map.remove(NOT_MARK) {
            map.insert("not".to_owned(), not);
        }
    });
    mark_open(&mut document);
    Ok(document)
}

/// The document as the committed file holds it: pretty JSON with a final newline.
///
/// # Errors
/// As [`document`].
pub fn document_text(table: &RouteTable, surface: Surface) -> Result<String, Vec<DocProblem>> {
    let document = document(table, surface)?;
    // A `Value` with string keys always serializes.
    let mut text = serde_json::to_string_pretty(&document).unwrap_or_default();
    text.push('\n');
    Ok(text)
}

fn operation(entry: &RouteEntry, doc: &Doc, error: &Value, schemas: &mut Schemas) -> Value {
    let mut parameters = Vec::new();
    for name in path_parameters(entry.path) {
        let pattern = id_pattern(name);
        let description = if name == "ws" && entry.path.starts_with("/api/v1/w/") {
            "The workspace's id, not its name."
        } else if name == "ws" {
            "The workspace's id or its name."
        } else if pattern.is_some() {
            "The id, not a name."
        } else {
            "Percent-encoded as one segment (`:` as `%3A`, `/` as `%2F`)."
        };
        let mut schema = json!({"type": "string"});
        if let Some(pattern) = pattern {
            schema["pattern"] = json!(pattern);
        }
        parameters.push(json!({
            "name": name, "in": "path", "required": true, "description": description,
            "schema": schema,
        }));
    }
    if let Some(order) = entry.list_order {
        parameters.push(json!({
            "name": "page_size", "in": "query", "required": false,
            "description": "Items on the page (default 50).",
            "schema": {"type": "integer", "minimum": 1, "maximum": krishiv_platform_types::MAX_PAGE_SIZE},
        }));
        parameters.push(json!({
            "name": "page_token", "in": "query", "required": false,
            "description": format!(
                "The previous page's `next_page_token`: with the same filters, for 24 hours. Items come in the \
                 order {}.",
                order.join(", ")
            ),
            "schema": {"type": "string"},
        }));
    }
    for param in entry.query {
        let schema = match param.kind {
            QueryKind::Text { values: [] } => json!({"type": "string"}),
            QueryKind::Text { values } => json!({"type": "string", "enum": values}),
            QueryKind::Boolean => json!({"type": "boolean"}),
            QueryKind::Integer {
                minimum,
                maximum,
                default,
            } => {
                json!({"type": "integer", "minimum": minimum, "maximum": maximum, "default": default})
            }
        };
        parameters.push(json!({
            "name": param.name, "in": "query", "required": param.required,
            "description": param.description, "schema": schema,
        }));
    }
    for query in entry.text_query {
        let mut schema = json!({"type": "string"});
        if !query.values.is_empty() {
            schema["enum"] = json!(query.values);
        }
        if let Some(format) = query.format {
            schema["format"] = json!(format);
        }
        parameters.push(json!({
            "name": query.name, "in": "query", "required": false, "description": query.description,
            "schema": schema,
        }));
    }
    if entry.method == Method::Post
        && !entry.secret_request
        && matches!(entry.credential, Credential::Needs { .. })
    {
        parameters.push(json!({
            "name": "Idempotency-Key", "in": "header", "required": false,
            "description": "Makes a repeat of this request safe for 24 hours: 1 to 255 visible ASCII characters. \
                            The same key with another request is `422 idempotency_mismatch`.",
            "schema": {"type": "string", "minLength": 1, "maxLength": 255, "pattern": IDEMPOTENCY_KEY_PATTERN},
        }));
    }
    if entry.version_field.is_some() && changes_one(entry) {
        let without = if entry.version_required {
            "Without it the change is refused (`400`)."
        } else {
            "Without it the last write wins."
        };
        parameters.push(json!({
            "name": "If-Match", "in": "header", "required": entry.version_required,
            "description": format!("The `ETag` the change is based on; a stale one is `412`. {without}"),
            "schema": {"type": "string", "pattern": IF_MATCH_PATTERN},
        }));
    }
    if entry.method.is_write() && matches!(entry.credential, Credential::Needs { .. }) {
        parameters.push(json!({
            "name": header_name(CSRF_HEADER.as_str()), "in": "header", "required": false,
            "description": "`1`; required of a cookie session's state-changing request, with a console `Origin`.",
            "schema": {"type": "string"},
        }));
    }
    let request_id = json!({
        "description": "The request's support id.",
        "schema": {"type": "string", "pattern": "^[0-9a-f]{32}$"},
    });
    let mut responses = Map::new();
    for answer in doc.answers {
        let mut headers = Map::new();
        headers.insert(header_name(REQUEST_ID.as_str()), request_id.clone());
        if let Some(field) = entry.version_field
            && answer.status < 300
            // The body of a `202` is an operation, not the resource.
            && answer.status != 202
            && answer.body.is_some()
        {
            headers.insert(
                "ETag".to_owned(),
                json!({"description": format!("The resource's `{}`.", field.as_str()), "schema": {"type": "string"}}),
            );
        }
        let mut response = json!({"description": answer.description, "headers": headers});
        if let Some(body) = answer.body {
            response["content"] = json!({"application/json": {"schema": to_json(&body(schemas))}});
        }
        if let Some(media_type) = answer.bytes {
            response["content"] = bytes_content(media_type);
        }
        match responses.get_mut(&answer.status.to_string()) {
            // Another media type of a status already there: its text and its content join the first one's.
            Some(first) => join_answer(first, answer.description, &response),
            None => {
                responses.insert(answer.status.to_string(), response);
            }
        }
    }
    let (says, error) = match entry.errors {
        Some(own) => (
            "An error: `error` is what a program branches on.",
            to_json(&(own.schema)(schemas)),
        ),
        None => (
            "An error: `code` is what a program branches on.",
            error.clone(),
        ),
    };
    responses.insert(
        "default".to_owned(),
        json!({
            "description": says,
            "headers": {header_name(REQUEST_ID.as_str()): request_id},
            "content": {"application/json": {"schema": error}},
        }),
    );
    let mut operation = json!({
        "operationId": doc.operation_id,
        "summary": doc.summary,
        "responses": responses,
    });
    if !parameters.is_empty() {
        operation["parameters"] = Value::Array(parameters);
    }
    if let Some(request) = doc.request {
        let media_type = if entry.form_body {
            "application/x-www-form-urlencoded"
        } else {
            "application/json"
        };
        operation["requestBody"] = json!({
            "required": !entry.body_optional,
            "content": {media_type: {"schema": to_json(&request(schemas))}},
        });
    }
    if let Some(media_type) = entry.bytes_body {
        operation["requestBody"] = json!({"required": true, "content": bytes_content(media_type)});
    }
    if let Some(since) = entry.deprecated_since {
        operation["deprecated"] = Value::Bool(true);
        operation["x-krishiv-deprecated-since"] = Value::from(since);
        if let Some(sunset) = entry.sunset_at {
            operation["x-krishiv-sunset"] = Value::from(sunset);
        }
    }
    if entry.stability == Stability::Preview {
        operation["x-krishiv-stability"] = Value::from("preview");
    }
    if let Credential::Needs {
        verb,
        resource_kind,
    } = entry.credential
    {
        operation["x-krishiv-needs"] = json!({"verb": verb, "resource_kind": resource_kind});
    }
    if let Some(object) = entry.object {
        // An internal route's callers: the kinds it admits and the object they may name.
        operation["x-krishiv-callers"] = json!({
            "kinds": entry.callers.iter().map(|k| k.label()).collect::<Vec<_>>(),
            "object": object.label(),
        });
    }
    operation
}

/// Adds `other`, an answer of the same status in another media type, to the answer `first`.
fn join_answer(first: &mut Value, description: &str, other: &Value) {
    if let Some(text) = first.get("description").and_then(Value::as_str) {
        first["description"] = json!(format!("{text} {description}"));
    }
    if let Some(more) = other.get("content").and_then(Value::as_object) {
        for (media_type, content) in more {
            first["content"][media_type] = content.clone();
        }
    }
}

/// The `content` of a body of bytes.
fn bytes_content(media_type: &str) -> Value {
    let schema = json!({"schema": {"type": "string", "format": "binary"}});
    Value::Object(Map::from_iter([(media_type.to_owned(), schema)]))
}

/// `X-Request-Id` as it is written in headers (the constant is lower case, as `http` keeps it).
fn header_name(lower: &str) -> String {
    lower
        .split('-')
        .map(|part| {
            let mut chars = part.chars();
            chars
                .next()
                .map(|first| first.to_uppercase().chain(chars).collect::<String>())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join("-")
}

/// What the idempotency layer accepts as a key (`krishiv-platform-api` `idempotency.rs` `key_text`): 1 to 255
/// visible ASCII characters, `!` (0x21) to `~` (0x7e), so no space, tab or control character.
pub const IDEMPOTENCY_KEY_PATTERN: &str = "^[!-~]{1,255}$";

/// What `IfMatch::parse` accepts: `*`, or a comma-separated list of tags, each a quoted decimal version (at most 19
/// digits, so it fits a `u64`) or a weak tag (`W/...`, which never matches and is not read further), with spaces
/// or tabs around the commas and the whole value.
const IF_MATCH_PATTERN: &str =
    r#"^[ \t]*(\*|("[0-9]{1,19}"|W/[^,]*)([ \t]*,[ \t]*("[0-9]{1,19}"|W/[^,]*))*)[ \t]*$"#;

/// The pattern of a path parameter that is always one kind of id (`krishiv-platform-types` `id.rs`: the prefix,
/// `_`, then 26 characters of the id alphabet whose first carries at most 3 bits), so the document states what
/// the route refuses with `400`, or answers with `404` as for an id that is not there. A parameter not listed here may also be a name, or is checked by its route.
fn id_pattern(name: &str) -> Option<&'static str> {
    match name {
        "dashboard" => Some("^dash_[0-7][0-9a-hjkmnp-tv-z]{25}$"),
        "op" => Some("^op_[0-7][0-9a-hjkmnp-tv-z]{25}$"),
        "pipeline" => Some("^pl_[0-7][0-9a-hjkmnp-tv-z]{25}$"),
        "saved_query" => Some("^sqry_[0-7][0-9a-hjkmnp-tv-z]{25}$"),
        "share" => Some("^rsh_[0-7][0-9a-hjkmnp-tv-z]{25}$"),
        "update" => Some("^plu_[0-7][0-9a-hjkmnp-tv-z]{25}$"),
        _ => None,
    }
}

/// Whether the route changes an object that is already there, so it can take `If-Match`: a `POST` creates, except
/// `:restore`, which saves over the object it names, and one that needs the version.
fn changes_one(entry: &RouteEntry) -> bool {
    match entry.method {
        Method::Patch | Method::Put | Method::Delete => true,
        Method::Post => entry.version_required || entry.path.ends_with(":restore"),
        _ => false,
    }
}

fn path_parameters(path: &str) -> Vec<&str> {
    path.split(['{', '}'])
        .enumerate()
        .filter(|(i, _)| i % 2 == 1)
        .map(|(_, name)| name)
        .collect()
}

fn is_snake(text: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_lowercase())
        && !text.ends_with('_')
        && !text.contains("__")
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn to_json<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

/// Marks every schema with an `enum` open (`api.md` section 4 rule 1: every state, kind and code is open), and
/// widens it only where an answer can carry it. A JSON Schema `enum` refuses any other value, so a client that
/// validates an answer could not reach its unknown case: a schema an answer can carry (inline in `responses`, or a
/// component an answer reaches through `$ref`) becomes `anyOf` the known values and any string. The known values
/// stay in the first branch, where a generator reads them, and the description stays on the outer schema.
///
/// A request is checked by the server that answers it, which refuses a value its release does not know with
/// `400 invalid_request`. So a query parameter, a request body and a component only requests use keep the closed
/// `enum` (with the marker): a client or a scan that builds a request the document allows sends a value the server
/// takes. Where such a schema points at an enum component an answer also uses (`Role`, `Theme`, `TokenScope`), the
/// `$ref` becomes a closed copy of the component in place.
fn mark_open(document: &mut Value) {
    let answered = answered_components(document);
    let known: BTreeMap<String, Value> = document["components"]["schemas"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(name, schema)| answered.contains(*name) && schema.get("enum").is_some())
        .map(|(name, schema)| (format!("{COMPONENT_REF}{name}"), schema.clone()))
        .collect();
    if let Some(components) = document["components"]["schemas"].as_object_mut() {
        for (name, schema) in components {
            if answered.contains(name) {
                visit_schema(schema, &mut open_enum);
            } else {
                visit_schema(schema, &mut |s| close_enum(s, &known));
            }
        }
    }
    let operations = document["paths"]
        .as_object_mut()
        .into_iter()
        .flat_map(|paths| paths.values_mut())
        .filter_map(Value::as_object_mut)
        .flat_map(|ops| ops.values_mut());
    for operation in operations {
        let Some(operation) = operation.as_object_mut() else {
            continue;
        };
        for (key, part) in operation {
            match key.as_str() {
                "responses" => visit_schema(part, &mut open_enum),
                "parameters" | "requestBody" => visit_schema(part, &mut |s| close_enum(s, &known)),
                _ => {}
            }
        }
    }
}

/// The prefix of a `$ref` to a component schema.
const COMPONENT_REF: &str = "#/components/schemas/";

/// The component schemas an answer can carry: those an operation's `responses` name, and every component they reach.
fn answered_components(document: &Value) -> BTreeSet<String> {
    fn refs(value: &Value, out: &mut Vec<String>) {
        match value {
            Value::Object(map) => {
                if let Some(name) = map
                    .get("$ref")
                    .and_then(Value::as_str)
                    .and_then(|r| r.strip_prefix(COMPONENT_REF))
                {
                    out.push(name.to_owned());
                }
                map.values().for_each(|v| refs(v, out));
            }
            Value::Array(items) => items.iter().for_each(|v| refs(v, out)),
            _ => {}
        }
    }
    let mut pending = Vec::new();
    for ops in document["paths"]
        .as_object()
        .into_iter()
        .flat_map(|p| p.values())
    {
        for operation in ops.as_object().into_iter().flat_map(|o| o.values()) {
            refs(&operation["responses"], &mut pending);
        }
    }
    let mut seen = BTreeSet::new();
    while let Some(name) = pending.pop() {
        if seen.insert(name.clone()) {
            refs(
                &document["components"]["schemas"][name.as_str()],
                &mut pending,
            );
        }
    }
    seen
}

/// Calls `f` on `value` and on every schema inside it, children first. The values of a `properties` map are
/// schemas, but the map is not: a property named `enum` or `type` is a field, never a keyword.
fn visit_schema(value: &mut Value, f: &mut dyn FnMut(&mut Map<String, Value>)) {
    match value {
        Value::Object(map) => {
            for (key, child) in map.iter_mut() {
                if key == "properties" {
                    if let Some(fields) = child.as_object_mut() {
                        fields.values_mut().for_each(|field| visit_schema(field, f));
                    }
                } else {
                    visit_schema(child, f);
                }
            }
            f(map);
        }
        Value::Array(items) => items.iter_mut().for_each(|item| visit_schema(item, f)),
        _ => {}
    }
}

/// An answer's enum: `anyOf` the known values and any string, with the marker.
fn open_enum(map: &mut Map<String, Value>) {
    if let Some(values) = map.remove("enum") {
        let kind = map.remove("type").unwrap_or_else(|| Value::from("string"));
        let known = json!({"type": kind, "enum": values});
        let any = json!({"type": kind});
        map.insert("anyOf".to_owned(), json!([known, any]));
        map.insert(OPEN_MARK.to_owned(), Value::Bool(true));
    }
}

/// A request's enum: the closed `enum` with the marker; a `$ref` to an answered enum component becomes its copy.
fn close_enum(map: &mut Map<String, Value>, known: &BTreeMap<String, Value>) {
    if let Some(copy) = map
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(|r| known.get(r))
        .and_then(Value::as_object)
    {
        map.remove("$ref");
        for (key, value) in copy {
            map.entry(key.clone()).or_insert_with(|| value.clone());
        }
    }
    if map.contains_key("enum") {
        map.insert(OPEN_MARK.to_owned(), Value::Bool(true));
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{
        Credential, Method, OPEN_MARK, RouteEntry, SchemaFn, Schemas, bytes_content, changes_one,
        join_answer, mark_open, request_schema, schema,
    };
    use crate::route::Audit;

    #[test]
    fn two_answers_of_one_status_are_one_with_both_media_types() {
        let mut first =
            json!({"description": "A page.", "content": {"application/json": {"schema": {}}}});
        let file = json!({"description": "A file.", "content": bytes_content("text/csv")});
        join_answer(&mut first, "A file.", &file);
        let file = json!({"type": "string", "format": "binary"});
        assert_eq!(
            first,
            json!({"description": "A page. A file.", "content": {
                "application/json": {"schema": {}},
                "text/csv": {"schema": file},
            }})
        );
    }

    #[test]
    fn a_restore_takes_if_match_and_a_create_does_not() {
        let entry = |method, path| {
            RouteEntry::new(method, path, Credential::Public, Audit::ReadNotRecorded)
        };
        assert!(changes_one(&entry(Method::Post, "/a/{id}:restore")));
        assert!(changes_one(&entry(Method::Patch, "/a/{id}")));
        assert!(!changes_one(&entry(Method::Post, "/a")));
        assert!(!changes_one(&entry(Method::Post, "/a/{id}:run")));
        assert!(!changes_one(&entry(Method::Get, "/a/{id}")));
        // An action that needs the version takes it.
        let rotate = entry(Method::Post, "/a/{id}:rotate").needs_version();
        assert!(changes_one(&rotate));
    }

    /// A document with each place an enum can sit: an answer, a query parameter, a request body, a component only
    /// requests use, and a component both use.
    fn document() -> Value {
        json!({
            "paths": {"/things": {
                "get": {
                    "parameters": [{"name": "state", "in": "query", "schema": {"type": "string", "enum": ["a", "b"]}}],
                    "responses": {"200": {"content": {"application/json": {"schema": {"$ref": "#/components/schemas/Thing"}}}}},
                },
                "post": {
                    "requestBody": {"content": {"application/json": {"schema": {"$ref": "#/components/schemas/NewThing"}}}},
                    "responses": {"201": {"content": {"application/json": {"schema": {"$ref": "#/components/schemas/Thing"}}}}},
                },
            }},
            "components": {"schemas": {
                "Thing": {"type": "object", "properties": {
                    "kind": {"$ref": "#/components/schemas/Kind"},
                    "enum": {"type": "string"},
                    "type": {"type": "string"},
                }},
                "Kind": {"type": "string", "enum": ["x", "y"], "description": "The kind."},
                "Mode": {"type": "string", "enum": ["m"]},
                "NewThing": {"type": "object", "properties": {
                    "kind": {"$ref": "#/components/schemas/Kind", "description": "The new thing's kind."},
                    "mode": {"$ref": "#/components/schemas/Mode"},
                    "level": {"type": "string", "enum": ["low", "high"]},
                }},
            }},
        })
    }

    #[derive(utoipa::ToSchema)]
    #[serde(tag = "type", rename_all = "snake_case")]
    #[expect(dead_code, reason = "only its schema is read")]
    enum Form {
        One { a: String },
        Two {},
    }

    #[derive(utoipa::ToSchema)]
    #[expect(dead_code, reason = "only its schema is read")]
    struct Body {
        form: Form,
    }

    #[test]
    fn a_request_closes_each_form_of_a_tagged_enum_and_an_answer_does_not() {
        for (closed, write) in [
            (Some(false), request_schema::<Body> as SchemaFn),
            (None, schema::<Body>),
        ] {
            let mut schemas = Schemas::default();
            write(&mut schemas);
            let form = json!(&schemas.by_name["Form"]);
            assert_eq!(form["oneOf"].as_array().map(Vec::len), Some(2), "{form}");
            for one in [&form["oneOf"][0], &form["oneOf"][1]] {
                assert_eq!(
                    one.get("additionalProperties").and_then(Value::as_bool),
                    closed,
                    "{one}"
                );
            }
        }
    }

    #[test]
    fn an_answer_is_open_and_a_request_is_closed() {
        let mut doc = document();
        mark_open(&mut doc);
        let kind = &doc["components"]["schemas"]["Kind"];
        assert_eq!(kind["anyOf"][0]["enum"], json!(["x", "y"]), "{kind}");
        assert_eq!(kind["anyOf"][1], json!({"type": "string"}), "{kind}");
        assert_eq!(kind[OPEN_MARK], true, "{kind}");
        assert_eq!(kind["description"], "The kind.", "{kind}");

        let closed = json!({"type": "string", "enum": ["a", "b"], OPEN_MARK: true});
        assert_eq!(
            doc["paths"]["/things"]["get"]["parameters"][0]["schema"],
            closed
        );
        let mode = &doc["components"]["schemas"]["Mode"];
        assert_eq!(
            *mode,
            json!({"type": "string", "enum": ["m"], OPEN_MARK: true})
        );

        let new = &doc["components"]["schemas"]["NewThing"]["properties"];
        assert_eq!(
            new["level"],
            json!({"type": "string", "enum": ["low", "high"], OPEN_MARK: true})
        );
        // A request-only component keeps its `$ref` to a request-only enum.
        assert_eq!(new["mode"], json!({"$ref": "#/components/schemas/Mode"}));
        // Its `$ref` to an enum an answer also uses becomes a closed copy; the field's description wins.
        assert_eq!(
            new["kind"],
            json!({"type": "string", "enum": ["x", "y"], "description": "The new thing's kind.", OPEN_MARK: true})
        );
    }

    #[test]
    fn a_property_named_enum_or_type_is_a_field() {
        let mut doc = document();
        mark_open(&mut doc);
        let thing = &doc["components"]["schemas"]["Thing"]["properties"];
        assert_eq!(thing["enum"], json!({"type": "string"}), "{thing}");
        assert_eq!(thing["type"], json!({"type": "string"}), "{thing}");
        assert_eq!(thing.get("anyOf"), None, "{thing}");
        assert_eq!(thing.get(OPEN_MARK), None, "{thing}");
    }
}
