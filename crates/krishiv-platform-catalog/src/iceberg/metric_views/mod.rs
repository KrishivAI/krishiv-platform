// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! The internal routes a compute uses for metric views: create or replace,
//! load, and drop, each by catalog, schema and name. A metric view is not an
//! Iceberg view, so these are not part of the Iceberg REST routes; they share
//! its error body and its authorization. The catalog never parses the YAML:
//! `fields` and `schema_json` are the compute's claim about it.

pub(crate) mod store;

use std::collections::{BTreeMap, BTreeSet};

use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{Path, State};
use axum::response::Response;
use axum::routing::{get, put};
use axum::{Json, Router};
use krishiv_platform_api::Caller;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use self::store::Holder;
use super::address::CatalogRef;
use super::error::IcebergError;
use super::gate::{Kind, Object, Verb};
use super::routes::{
    Asked, Call, Caught, IcebergState, Params, Scope, Want, body, caller, json as answer,
    no_content, open_named_for, params, path,
};
use super::store::{SchemaRow, find_schema, find_table, no_nul, resolve_catalog};
use super::trace::{self, Act, Subject};
use super::views::{admitted, store::find_view};
use crate::api::browse::MAX_COMMENT;
use crate::{Name, NameLevel};

/// Most sources one metric view may name.
const MAX_SOURCES: usize = 100;
/// Most dimensions and measures together.
const MAX_FIELDS: usize = 500;

/// The metric view routes, below the workspace's id.
pub fn routes(state: IcebergState) -> Router {
    Router::new()
        .route("/{ws}/metric-views", put(write).delete(remove))
        .route("/{ws}/metric-views:load", get(load))
        .with_state(state)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Source {
    catalog: String,
    schema: String,
    name: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteRequest {
    yaml: String,
    spec_version: String,
    source_type: String,
    source_text: String,
    #[serde(default)]
    sources: Vec<Source>,
    resolved_in: Value,
    #[serde(default)]
    parse_options: Option<Value>,
    fields: Value,
    schema_json: Value,
    #[serde(default)]
    properties: Option<Value>,
    #[serde(default)]
    comment: Option<String>,
    #[serde(default)]
    or_replace: bool,
    #[serde(default)]
    if_not_exists: bool,
    #[serde(default)]
    if_version: Option<i64>,
    statement_id: Uuid,
}

/// What a create or replace stores.
pub(crate) struct Definition {
    pub(crate) yaml: String,
    pub(crate) spec_version: String,
    pub(crate) source_type: String,
    pub(crate) source_text: String,
    pub(crate) source_ids: Vec<Uuid>,
    pub(crate) resolved_in: Value,
    pub(crate) parse_options: Value,
    pub(crate) fields: Value,
    pub(crate) schema_json: Value,
    pub(crate) properties: Value,
    pub(crate) comment: Option<String>,
    pub(crate) statement_id: Uuid,
}

/// How many dimensions and measures `fields` holds, once its shape, the names
/// and `schema_json`'s column count have been checked.
fn counts(fields: &Value, schema_json: &Value) -> Result<(usize, usize), IcebergError> {
    let bad = |why: &str| IcebergError::BadRequest(why.to_owned());
    let mut names = BTreeSet::new();
    let mut count = |list: &str| {
        let entries = fields
            .get(list)
            .and_then(Value::as_array)
            .ok_or_else(|| bad("`fields` needs `dimensions` and `measures` lists"))?;
        for entry in entries {
            let (Some(name), Some(_)) = (
                entry.get("name").and_then(Value::as_str),
                entry.get("expr").and_then(Value::as_str),
            ) else {
                return Err(bad("each of `fields` needs a `name` and an `expr`"));
            };
            if !names.insert(name.to_lowercase()) {
                return Err(bad("a name appears twice in `fields`"));
            }
        }
        Ok(entries.len())
    };
    let dimensions = count("dimensions")?;
    let measures = count("measures")?;
    if dimensions + measures > MAX_FIELDS {
        return Err(IcebergError::MetricViewTooLarge("dimensions and measures"));
    }
    let columns = schema_json.get("fields").and_then(Value::as_array);
    if columns.map(Vec::len) != Some(dimensions + measures) {
        return Err(bad(
            "`schema_json` needs one column for each dimension and measure",
        ));
    }
    Ok((dimensions, measures))
}

fn sizes(request: &WriteRequest) -> Result<(), IcebergError> {
    let json = |value: &Value| value.to_string().len();
    let option = |value: &Option<Value>| value.as_ref().map_or(0, json);
    for (limit, size, most) in [
        ("yaml", request.yaml.len(), 262_144),
        ("source_text", request.source_text.len(), 65_536),
        ("sources", request.sources.len(), MAX_SOURCES),
        ("fields", json(&request.fields), 262_144),
        ("schema_json", json(&request.schema_json), 262_144),
        ("resolved_in", json(&request.resolved_in), 16_384),
        ("parse_options", option(&request.parse_options), 16_384),
        ("properties", option(&request.properties), 65_536),
    ] {
        if size > most {
            return Err(IcebergError::MetricViewTooLarge(limit));
        }
    }
    Ok(())
}

/// Whether any key or string of `value` holds U+0000, which Postgres refuses.
fn holds_nul(value: &Value) -> bool {
    match value {
        Value::String(text) => text.contains('\0'),
        Value::Array(entries) => entries.iter().any(holds_nul),
        Value::Object(entries) => entries
            .iter()
            .any(|(key, entry)| key.contains('\0') || holds_nul(entry)),
        _ => false,
    }
}

/// Refuses text the catalog cannot store.
fn texts(request: &WriteRequest) -> Result<(), IcebergError> {
    no_nul(
        "a metric view's texts",
        [&request.yaml, &request.source_text]
            .into_iter()
            .chain(&request.comment),
    )?;
    let values = [
        Some(&request.resolved_in),
        request.parse_options.as_ref(),
        Some(&request.fields),
        Some(&request.schema_json),
        request.properties.as_ref(),
    ];
    if values.into_iter().flatten().any(holds_nul) {
        return Err(IcebergError::BadRequest(
            "a metric view's texts hold no U+0000".to_owned(),
        ));
    }
    if (request.comment.as_ref()).is_some_and(|c| c.chars().count() > MAX_COMMENT) {
        return Err(IcebergError::BadRequest(format!(
            "a comment holds at most {MAX_COMMENT} characters"
        )));
    }
    Ok(())
}

/// The catalog, schema and name of the query string.
fn address(mut params: BTreeMap<String, String>) -> Result<[String; 3], IcebergError> {
    let mut take = |key: &str| {
        params
            .remove(key)
            .ok_or_else(|| IcebergError::BadRequest(format!("`{key}` is required")))
    };
    Ok([take("catalog")?, take("schema")?, take("name")?])
}

/// The caller, scope and schema the address names.
async fn open_schema(
    want: &Want<'_>,
    caught: Caught,
    segment: Result<Path<Uuid>, PathRejection>,
    query: Result<Params, QueryRejection>,
) -> Result<(Caller, Scope, SchemaRow, String), IcebergError> {
    let (caller, cap) = caller(caught)?;
    let workspace = path(segment)?;
    let [catalog, schema, name] = address(params(query)?)?;
    let scope = open_named_for(want, caller, &cap, workspace, &catalog).await?;
    let (scope, schema) = scope.schema_for(want, &schema).await?;
    Ok((caller, scope, schema, name))
}

/// Whether the caller can see the relation that holds a name.
async fn sees(scope: &mut Scope, schema: &SchemaRow, held: &Holder) -> Result<bool, IcebergError> {
    let catalog = &scope.catalog;
    Ok(match held.kind.as_str() {
        "metric_view" => scope.view.sees(metric_view(catalog, schema, held)),
        "table" => find_table(&mut scope.tx, schema.id, &held.name)
            .await?
            .is_some_and(|table| {
                scope.view.sees(Object::Table {
                    catalog,
                    schema,
                    table: &table,
                })
            }),
        "view" => find_view(&mut scope.tx, schema.id, &held.name)
            .await?
            .is_some_and(|view| {
                scope.view.sees(Object::View {
                    catalog,
                    schema,
                    view: &view,
                })
            }),
        _ => false,
    })
}

fn metric_view<'a>(
    catalog: &'a super::store::CatalogRow,
    schema: &'a SchemaRow,
    held: &Holder,
) -> Object<'a> {
    Object::MetricView {
        catalog,
        schema,
        id: held.id,
        owner_id: held.owner_id,
    }
}

/// The ids of the sources. One the caller cannot see answers as a missing one. No source row is locked: a commit
/// locks its tables in id order, and a lock here in the request's order would deadlock with it.
async fn source_ids(scope: &mut Scope, sources: &[Source]) -> Result<Vec<Uuid>, IcebergError> {
    let mut ids = Vec::with_capacity(sources.len());
    for source in sources {
        let absent = || {
            IcebergError::NoSuchTable(format!(
                "{}.{}.{}",
                source.catalog, source.schema, source.name
            ))
        };
        let named = CatalogRef::Named(source.catalog.clone());
        let catalog = resolve_catalog(&mut scope.tx, &named)
            .await?
            .ok_or_else(absent)?;
        if !scope.view.sees(Object::Catalog(&catalog)) {
            return Err(absent());
        }
        let schema = find_schema(&mut scope.tx, catalog.id, &source.schema)
            .await?
            .ok_or_else(absent)?;
        if !scope.view.sees(Object::Schema {
            catalog: &catalog,
            schema: &schema,
        }) {
            return Err(absent());
        }
        let held = store::find(&mut scope.tx, scope.writer, schema.id, &source.name)
            .await?
            .ok_or_else(absent)?;
        // `sees` reads the scope's catalog; a source may be in another.
        let own = std::mem::replace(&mut scope.catalog, catalog);
        let seen = sees(scope, &schema, &held).await;
        scope.catalog = own;
        if !seen? {
            return Err(absent());
        }
        if !matches!(held.kind.as_str(), "table" | "view") {
            return Err(IcebergError::BadRequest(
                "a metric view's sources are tables and views".to_owned(),
            ));
        }
        ids.push(held.id);
    }
    Ok(ids)
}

async fn write(
    State(state): State<IcebergState>,
    Call(support_id): Call,
    caught: Caught,
    segment: Result<Path<Uuid>, PathRejection>,
    query: Result<Params, QueryRejection>,
    request: Result<Json<WriteRequest>, JsonRejection>,
) -> Response {
    let support_id = support_id.to_string();
    let result = async {
        let request: WriteRequest = body(request)?;
        let want = Want {
            state: &state,
            support_id: &support_id,
            act: if request.or_replace {
                Act::ReplaceView
            } else {
                Act::CreateView
            },
            verb: Verb::Create(Kind::View),
        };
        let (caller, mut scope, schema, name) = open_schema(&want, caught, segment, query).await?;
        let (held, visible, replaces) = loop {
            let held = store::find(&mut scope.tx, scope.writer, schema.id, &name).await?;
            let visible = match &held {
                Some(held) => sees(&mut scope, &schema, held).await?,
                None => false,
            };
            // Replacing needs `MANAGE` on the view; anything else needs `CREATE` in the schema, before the name's
            // holder is told.
            let replaced = held.as_ref().filter(|held| {
                !request.if_not_exists
                    && request.or_replace
                    && held.kind == "metric_view"
                    && visible
            });
            let (verb, object, subject) = match replaced {
                Some(held) => (
                    Verb::Manage,
                    metric_view(&scope.catalog, &schema, held),
                    Subject::metric_view(&scope.catalog, &schema, held.id, &held.name),
                ),
                None => (
                    want.verb,
                    Object::Schema {
                        catalog: &scope.catalog,
                        schema: &schema,
                    },
                    Subject::schema(&scope.catalog, &schema),
                ),
            };
            if let Err(no) = scope.require(verb, object, "writing this metric view") {
                let asked = Asked {
                    act: want.act,
                    verb,
                    subject,
                };
                return Err(scope.refused(&state, &support_id, &asked, no).await);
            }
            // Locked until the transaction ends, so two replaces take turns; one that changed meanwhile is read and
            // checked again.
            let replaces = match replaced {
                Some(held) if !store::lock(&mut scope.tx, scope.writer, held).await? => continue,
                replaced => replaced.is_some(),
            };
            break (held, visible, replaces);
        };
        // A retry writes nothing, and answers only a caller who may do the write it repeats.
        if let Some(held) = &held
            && held.kind == "metric_view"
            && visible
            && store::wrote(&mut scope.tx, scope.writer, held.id, request.statement_id).await?
        {
            return Ok(answer(json!({"id": held.id, "version": held.version})));
        }
        // A taken name writes nothing, and is only told once the request has passed every check a write of it would.
        let taken = held.is_some() && !replaces;
        Name::new(NameLevel::Object, &name)?;
        if scope.catalog.read_only() {
            return Err(IcebergError::ReadOnlyCatalog);
        }
        if scope.catalog.kind != "managed" {
            return Err(IcebergError::NotOffered(
                "writing a metric view in a catalog that is not managed",
            ));
        }
        admitted(&state, &caller, &mut scope, &schema).await?;
        // What the caller does not see has no version for them.
        if !visible && request.if_version.is_some() {
            return Err(IcebergError::VersionMoved(format!(
                "{}.{name}",
                schema.name
            )));
        }
        texts(&request)?;
        let (dimensions, measures) = counts(&request.fields, &request.schema_json)?;
        sizes(&request)?;
        if request.spec_version != "0.1"
            || !matches!(request.source_type.as_str(), "asset" | "sql")
            || !request.resolved_in.is_object()
            || request
                .parse_options
                .as_ref()
                .is_some_and(|v| !v.is_object())
            || request.properties.as_ref().is_some_and(|v| !v.is_object())
        {
            return Err(IcebergError::BadRequest(
                "the metric view's definition is not one this catalog stores".to_owned(),
            ));
        }
        let source_ids = source_ids(&mut scope, &request.sources).await?;
        let definition = Definition {
            yaml: request.yaml,
            spec_version: request.spec_version,
            source_type: request.source_type,
            source_text: request.source_text,
            source_ids,
            resolved_in: request.resolved_in,
            parse_options: request.parse_options.unwrap_or_else(|| json!({})),
            fields: request.fields,
            schema_json: request.schema_json,
            properties: request.properties.unwrap_or_else(|| json!({})),
            comment: request.comment,
            statement_id: request.statement_id,
        };
        if let Some(held) = &held
            && taken
        {
            store::fits(&mut scope.tx, &definition).await?;
            if request.if_not_exists {
                return Ok(answer(json!({"created": false})));
            }
            let existing_kind = visible.then_some(match held.kind.as_str() {
                "table" => "table",
                "view" => "view",
                _ => "metric_view",
            });
            return Err(IcebergError::NameTaken {
                name: format!("{}.{name}", schema.name),
                existing_kind,
            });
        }
        let mut facts = vec![
            ("dimensions", Value::from(dimensions)),
            ("measures", Value::from(measures)),
        ];
        let (act, id, name, version) = if let Some(held) = held {
            if request.if_version.is_some_and(|v| v != held.version) {
                return Err(IcebergError::VersionMoved(format!(
                    "{}.{}",
                    schema.name, held.name
                )));
            }
            let version = store::replace(&mut scope.tx, scope.writer, held.id, &definition).await?;
            facts.push(("changed", json!(["definition"])));
            (Act::ReplaceView, held.id, held.name, version)
        } else {
            let writer = scope.writer;
            let (id, name) =
                store::insert(&mut scope.tx, writer, &schema, &name, &definition).await?;
            (Act::CreateView, id, name, 1)
        };
        let by = scope.by(&support_id);
        let subject = Subject::metric_view(&scope.catalog, &schema, id, &name);
        trace::done(&mut scope.tx, by, act, &subject, version, &facts).await?;
        scope.tx.commit().await?;
        Ok(answer(json!({"id": id, "version": version})))
    }
    .await;
    state.answer_as(&support_id, result)
}

/// The metric view the address names, when the caller may `verb` it. A hidden
/// one answers as a missing one; its refusal is recorded, as that on a visible
/// one is. One to change is locked, once the caller is known to have the right.
async fn existing(
    want: &Want<'_>,
    caught: Caught,
    segment: Result<Path<Uuid>, PathRejection>,
    query: Result<Params, QueryRejection>,
    what: &str,
) -> Result<(Scope, SchemaRow, Holder), IcebergError> {
    let (_, mut scope, schema, name) = open_schema(want, caught, segment, query).await?;
    let absent = || IcebergError::NoSuchView(format!("{}.{name}", schema.name));
    loop {
        let held = store::find(&mut scope.tx, scope.writer, schema.id, &name).await?;
        let Some(held) = held.filter(|held| held.kind == "metric_view") else {
            return Err(scope.missing(want, None, absent()).await);
        };
        let subject = Subject::metric_view(&scope.catalog, &schema, held.id, &held.name);
        if !sees(&mut scope, &schema, &held).await? {
            return Err(scope.missing(want, Some(subject), absent()).await);
        }
        let object = metric_view(&scope.catalog, &schema, &held);
        if let Err(no) = scope.require(want.verb, object, what) {
            let asked = Asked {
                act: want.act,
                verb: want.verb,
                subject,
            };
            return Err(scope.refused(want.state, want.support_id, &asked, no).await);
        }
        // One that changed meanwhile is read and checked again.
        if want.verb == Verb::Read || store::lock(&mut scope.tx, scope.writer, &held).await? {
            return Ok((scope, schema, held));
        }
    }
}

async fn load(
    State(state): State<IcebergState>,
    Call(support_id): Call,
    caught: Caught,
    segment: Result<Path<Uuid>, PathRejection>,
    query: Result<Params, QueryRejection>,
) -> Response {
    let support_id = support_id.to_string();
    let result = async {
        let want = Want {
            state: &state,
            support_id: &support_id,
            act: Act::LoadView,
            verb: Verb::Read,
        };
        let what = "reading this metric view";
        let (mut scope, schema, held) = existing(&want, caught, segment, query, what).await?;
        store::load(&mut scope.tx, scope.writer, held.id)
            .await?
            .map(answer)
            .ok_or_else(|| IcebergError::NoSuchView(format!("{}.{}", schema.name, held.name)))
    }
    .await;
    state.answer_as(&support_id, result)
}

async fn remove(
    State(state): State<IcebergState>,
    Call(support_id): Call,
    caught: Caught,
    segment: Result<Path<Uuid>, PathRejection>,
    query: Result<Params, QueryRejection>,
) -> Response {
    let support_id = support_id.to_string();
    let result = async {
        let want = Want {
            state: &state,
            support_id: &support_id,
            act: Act::DropView,
            verb: Verb::Manage,
        };
        let what = "dropping this metric view";
        let (mut scope, schema, held) = existing(&want, caught, segment, query, what).await?;
        if scope.catalog.read_only() {
            return Err(IcebergError::ReadOnlyCatalog);
        }
        let writer = scope.writer;
        let version = store::trash(&mut scope.tx, writer, held.id, state.trash_micros).await?;
        let by = scope.by(&support_id);
        let subject = Subject::metric_view(&scope.catalog, &schema, held.id, &held.name);
        trace::done(
            &mut scope.tx,
            by,
            Act::DropView,
            &subject,
            version,
            &[("in_trash", true.into())],
        )
        .await?;
        scope.tx.commit().await?;
        Ok(no_content())
    }
    .await;
    state.answer_as(&support_id, result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str) -> Value {
        json!({"name": name, "expr": "1"})
    }

    #[test]
    fn counts_need_unique_names_and_one_column_each() {
        let fields = json!({"dimensions": [entry("a")], "measures": [entry("n")]});
        let columns = json!({"fields": [{}, {}]});
        assert_eq!(counts(&fields, &columns).ok(), Some((1, 1)));
        assert!(counts(&fields, &json!({"fields": [{}]})).is_err());
        let twice = json!({"dimensions": [entry("a")], "measures": [entry("A")]});
        assert!(counts(&twice, &columns).is_err());
        let many: Vec<Value> = (0..=MAX_FIELDS).map(|i| entry(&i.to_string())).collect();
        let large = json!({"dimensions": many, "measures": []});
        assert!(matches!(
            counts(&large, &columns),
            Err(IcebergError::MetricViewTooLarge(_))
        ));
    }
}
