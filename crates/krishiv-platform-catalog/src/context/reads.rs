// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the MCP tools read: one table with its meaning, the verified queries and the terms.
//!
//! Every tool answers only published items whose tables the caller can all see, a workspace admin included: an agent
//! gets what is settled, never a draft. What is left out is not mentioned. Every item names its id, its version and
//! its source; tables are given by name, as SQL writes them.

use krishiv_platform_agent::api::{ColumnsOf, ContextDocument};
use krishiv_platform_api::Caller;
use krishiv_platform_types::{ApiError, ContextItemId, ErrorCode, PageToken, PlatformId};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::paging::Paging;
use super::store::{Filter, ItemRow};
use super::{ContextItems, Shown, Tables, catalog_failed, collect, db_failed, field, store_failed};
use crate::iceberg::address::CatalogRef;
use crate::iceberg::commit::route::stored;
use crate::iceberg::commit::swap::Committer;
use crate::iceberg::gate::{Object, Verb, View};
use crate::iceberg::store::{
    PlacedTable, TableRow, find_schema, find_table, object_comment, resolve_catalog,
};
use crate::names::fold;

/// The most relationships and the most terms one table is answered with.
const MAX_ITEMS: usize = 100;
/// The most columns one table is answered with.
const MAX_COLUMNS: usize = 500;
/// The longest column type or comment, in characters.
const MAX_COLUMN_TEXT: usize = 2_000;
/// The most words of a search.
const MAX_WORDS: usize = 16;

impl ContextItems {
    /// `get_table_context`: the table's columns and the published relationships and terms about it.
    ///
    /// # Errors
    /// `400` for a name that is not `catalog.schema.table`; `404` for a table that is not there or that the caller
    /// may not read, in the same words.
    pub async fn table_context(
        &self,
        caller: &Caller,
        workspace_id: Uuid,
        table: &str,
    ) -> Result<Value, ApiError> {
        let view = self.view(caller, workspace_id).await?;
        let mut tx = self.begin(caller, workspace_id).await?;
        let placed = readable(&mut tx, &*view, table).await?;
        let description = object_comment(&mut tx, placed.table.id)
            .await
            .map_err(db_failed)?;
        let of_kind = |kind| Filter {
            kind: Some(kind),
            table: Some(placed.table.id),
            published: true,
            after: None,
        };
        let relationships = collect(
            &mut tx,
            of_kind("relationship"),
            Some(&*view),
            MAX_ITEMS,
            &|_| true,
        )
        .await?;
        let terms = collect(&mut tx, of_kind("term"), Some(&*view), MAX_ITEMS, &|_| true).await?;
        tx.rollback().await.map_err(store_failed)?;

        let columns = self.columns(caller, &placed.table).await?;
        Ok(json!({
            "table": name_of(&placed),
            "description": description,
            "columns": columns.shown,
            "relationships": answers(&relationships),
            "terms": answers(&terms),
            "truncated": columns.cut || relationships.next.is_some() || terms.next.is_some(),
        }))
    }

    /// `list_verified_queries`: the published verified queries, those of one table or that hold every word of
    /// `query` when given.
    ///
    /// # Errors
    /// `400` for a malformed argument; `404` for a table the caller may not read.
    pub async fn verified_queries(
        &self,
        caller: &Caller,
        workspace_id: Uuid,
        asked: Asked<'_>,
    ) -> Result<Value, ApiError> {
        let filters = json!(["list_verified_queries", asked.query, asked.table]).to_string();
        self.items(caller, workspace_id, "verified_query", filters, asked)
            .await
    }

    /// `search_terms`: the published terms that hold every word of `query` in their name, definition or synonyms.
    ///
    /// # Errors
    /// `400` for a malformed argument.
    pub async fn search_terms(
        &self,
        caller: &Caller,
        workspace_id: Uuid,
        asked: Asked<'_>,
    ) -> Result<Value, ApiError> {
        let filters = json!(["search_terms", asked.query, asked.table]).to_string();
        self.items(caller, workspace_id, "term", filters, asked)
            .await
    }

    async fn items(
        &self,
        caller: &Caller,
        workspace_id: Uuid,
        kind: &'static str,
        filters: String,
        asked: Asked<'_>,
    ) -> Result<Value, ApiError> {
        let paging = Paging::new(filters, asked.limit, asked.page_token)?;
        let words = words(asked.query.unwrap_or_default())?;
        let view = self.view(caller, workspace_id).await?;
        let mut tx = self.begin(caller, workspace_id).await?;
        let table = match asked.table {
            Some(table) => Some(readable(&mut tx, &*view, table).await?.table.id),
            None => None,
        };
        let filter = Filter {
            kind: Some(kind),
            table,
            published: true,
            after: paging.after.clone(),
        };
        let found = collect(&mut tx, filter, Some(&*view), paging.size, &|row| {
            holds_all(row, &words)
        })
        .await?;
        tx.rollback().await.map_err(store_failed)?;
        let list = if kind == "term" {
            "terms"
        } else {
            "verified_queries"
        };
        let next = found.next.as_ref().map(|next| paging.token(next));
        Ok(json!({ list: answers(&found), "next_page_token": next }))
    }

    /// The columns of the table's current schema. A table with no metadata file yet has none.
    async fn columns(&self, caller: &Caller, table: &TableRow) -> Result<Columns, ApiError> {
        let Some(location) = &table.metadata_location else {
            return Ok(Columns::default());
        };
        let by = Committer::caller(caller, None);
        let files = self.catalog.commits.files(caller.org_id, &by, table);
        let metadata = stored(&*files, location).await.map_err(catalog_failed)?;
        Ok(columns_of(metadata.as_map()))
    }
}

/// What a listing tool asks for.
#[derive(Debug, Clone, Copy, Default)]
pub struct Asked<'a> {
    /// Words that must all occur.
    pub query: Option<&'a str>,
    /// Only items about this table, `catalog.schema.table`.
    pub table: Option<&'a str>,
    /// The size of the page.
    pub limit: Option<u32>,
    /// Where the page starts.
    pub page_token: Option<&'a PageToken>,
}

/// The table of this name, when the caller sees and may read it. Every other case is one answer: a caller learns no
/// name this way.
async fn readable(
    tx: &mut krishiv_platform_store::TenantTx,
    view: &dyn View,
    name: &str,
) -> Result<PlacedTable, ApiError> {
    let [catalog, schema, table] = parts(name).ok_or_else(|| {
        field(
            "table",
            "a full table name is expected: catalog.schema.table, a part with other characters in backticks",
        )
    })?;
    let hidden = || {
        ApiError::new(
            ErrorCode::NotFound,
            "There is no such table, or you may not read it.",
        )
    };
    let catalog = resolve_catalog(tx, &CatalogRef::Named(catalog))
        .await
        .map_err(db_failed)?
        .ok_or_else(hidden)?;
    let schema = find_schema(tx, catalog.id, &schema)
        .await
        .map_err(db_failed)?
        .ok_or_else(hidden)?;
    let table = find_table(tx, schema.id, &table)
        .await
        .map_err(db_failed)?
        .ok_or_else(hidden)?;
    let on = Object::Table {
        catalog: &catalog,
        schema: &schema,
        table: &table,
    };
    if !view.sees(on) || !view.may(Verb::Read, on) {
        return Err(hidden());
    }
    Ok(PlacedTable {
        catalog,
        schema,
        table,
    })
}

/// The three parts of `catalog.schema.table`. A part in backticks may hold any character, a backtick doubled.
pub(crate) fn parts(name: &str) -> Option<[String; 3]> {
    let mut found = Vec::with_capacity(3);
    let mut chars = name.trim().chars().peekable();
    loop {
        let mut part = String::new();
        if chars.next_if_eq(&'`').is_some() {
            loop {
                match chars.next()? {
                    '`' if chars.next_if_eq(&'`').is_some() => part.push('`'),
                    '`' => break,
                    c => part.push(c),
                }
            }
        } else {
            while let Some(c) = chars.next_if(|c| *c != '.' && *c != '`') {
                part.push(c);
            }
        }
        if part.is_empty() {
            return None;
        }
        found.push(part);
        match chars.next() {
            None => return found.try_into().ok(),
            Some('.') if found.len() < 3 => {}
            Some(_) => return None,
        }
    }
}

/// A table's name as SQL writes it, and as [`parts`] reads it back.
fn name_of(placed: &PlacedTable) -> String {
    [
        &placed.catalog.name,
        &placed.schema.name,
        &placed.table.name,
    ]
    .map(|part| quoted(part))
    .join(".")
}

/// One part of a name, in backticks when SQL needs them.
pub(crate) fn quoted(part: &str) -> String {
    let plain = part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && part.chars().next().is_some_and(|c| !c.is_ascii_digit());
    if plain {
        part.to_owned()
    } else {
        format!("`{}`", part.replace('`', "``"))
    }
}

/// The words of a search, folded as names are.
fn words(query: &str) -> Result<Vec<String>, ApiError> {
    let words: Vec<String> = query.split_whitespace().map(fold).collect();
    if words.len() > MAX_WORDS {
        return Err(field("query", &format!("at most {MAX_WORDS} words")));
    }
    Ok(words)
}

/// Whether every word occurs somewhere in what the item says about itself.
fn holds_all(row: &ItemRow, words: &[String]) -> bool {
    if words.is_empty() {
        return true;
    }
    let mut text = vec![row.name.as_str()];
    match &row.document {
        ContextDocument::Term {
            definition,
            synonyms,
        } => {
            text.push(definition);
            text.extend(synonyms.iter().map(String::as_str));
        }
        ContextDocument::Relationship { role, .. } => text.push(role),
        ContextDocument::VerifiedQuery { question, .. } => text.push(question),
    }
    let text = fold(&text.join("\n"));
    words.iter().all(|word| text.contains(word.as_str()))
}

fn answers(found: &Shown) -> Vec<Value> {
    found
        .rows
        .iter()
        .map(|row| answer(row, &found.tables))
        .collect()
}

/// One item as the tools answer it, with where it comes from.
fn answer(row: &ItemRow, tables: &Tables) -> Value {
    // Every table of a shown item is there: the filter leaves out an item with a table that is not.
    let name = |id: &Uuid| tables.get(id).and_then(Option::as_ref).map(name_of);
    let side =
        |of: &ColumnsOf| json!({ "table": name(&of.table.as_uuid()), "columns": of.columns });
    let own = match &row.document {
        ContextDocument::Term {
            definition,
            synonyms,
        } => json!({ "name": row.name, "definition": definition, "synonyms": synonyms }),
        ContextDocument::Relationship { from, to, role } => {
            json!({ "name": row.name, "from": side(from), "to": side(to), "role": role })
        }
        ContextDocument::VerifiedQuery { question, sql } => {
            let tables: Vec<_> = row.tables.iter().filter_map(name).collect();
            json!({ "question": question, "sql": sql, "tables": tables })
        }
    };
    let mut item = Map::new();
    item.insert("id".into(), json!(ContextItemId::from_uuid(row.id)));
    item.insert("version".into(), json!(row.version));
    item.insert("source".into(), json!(row.source));
    if let Value::Object(own) = own {
        item.extend(own);
    }
    Value::Object(item)
}

#[derive(Debug, Default)]
struct Columns {
    shown: Vec<Value>,
    cut: bool,
}

fn columns_of(metadata: &Map<String, Value>) -> Columns {
    let current = metadata.get("current-schema-id");
    let schema = metadata
        .get("schemas")
        .and_then(Value::as_array)
        .and_then(|schemas| {
            schemas
                .iter()
                .find(|schema| current.is_some() && schema.get("schema-id") == current)
        })
        .or_else(|| metadata.get("schema"));
    let fields = schema
        .and_then(|schema| schema.get("fields"))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut columns = Columns {
        shown: Vec::new(),
        cut: fields.len() > MAX_COLUMNS,
    };
    for column in fields.iter().take(MAX_COLUMNS) {
        let doc = column.get("doc").and_then(Value::as_str);
        let doc = doc.map(|doc| shortened(doc, &mut columns.cut));
        let kind = sql_type(column.get("type").unwrap_or(&Value::Null));
        let kind = shortened(&kind, &mut columns.cut);
        columns.shown.push(json!({
            "name": column.get("name").and_then(Value::as_str).unwrap_or_default(),
            "type": kind,
            "description": doc,
        }));
    }
    columns
}

fn shortened(text: &str, cut: &mut bool) -> String {
    match text.char_indices().nth(MAX_COLUMN_TEXT) {
        Some((end, _)) => {
            *cut = true;
            format!("{}…", text.get(..end).unwrap_or_default())
        }
        None => text.to_owned(),
    }
}

/// An Iceberg type in the words of SQL. A type this version does not know keeps its own name.
fn sql_type(of: &Value) -> String {
    let inner = |key: &str| sql_type(of.get(key).unwrap_or(&Value::Null));
    match of {
        Value::String(name) => match name.as_str() {
            "long" => "bigint".to_owned(),
            "timestamp" => "timestamp_ntz".to_owned(),
            "timestamptz" => "timestamp".to_owned(),
            "uuid" => "string".to_owned(),
            name if name.starts_with("fixed") => "binary".to_owned(),
            name => name.replace(", ", ","),
        },
        Value::Object(nested) => match nested.get("type").and_then(Value::as_str) {
            Some("list") => format!("array<{}>", inner("element")),
            Some("map") => format!("map<{},{}>", inner("key"), inner("value")),
            Some("struct") => {
                let fields = nested.get("fields").and_then(Value::as_array);
                let fields: Vec<String> = fields
                    .into_iter()
                    .flatten()
                    .map(|field| {
                        let name = field.get("name").and_then(Value::as_str);
                        let of = sql_type(field.get("type").unwrap_or(&Value::Null));
                        format!("{}:{of}", quoted(name.unwrap_or_default()))
                    })
                    .collect();
                format!("struct<{}>", fields.join(","))
            }
            _ => "unknown".to_owned(),
        },
        _ => "unknown".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn three(a: &str, b: &str, c: &str) -> Option<[String; 3]> {
        Some([a.to_owned(), b.to_owned(), c.to_owned()])
    }

    #[test]
    fn a_table_name_has_three_parts() {
        assert_eq!(parts("sales.web.orders"), three("sales", "web", "orders"));
        assert_eq!(parts(" a.`b.c`.`d``e` "), three("a", "b.c", "d`e"));
        for bad in [
            "",
            "orders",
            "web.orders",
            "a.b.c.d",
            "a..c",
            "a.b.",
            ".b.c",
            "a.b.`c",
            "a.b.``",
            "a.b.`c`d",
            "a.b`c.d",
        ] {
            assert_eq!(parts(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_quoted_part_reads_back() {
        for part in ["orders", "Order Lines", "a.b", "a`b", "2024", "größe"] {
            let name = format!("a.b.{}", quoted(part));
            assert_eq!(parts(&name), three("a", "b", part), "{name}");
        }
        assert_eq!(quoted("order_lines2"), "order_lines2");
    }

    #[test]
    fn words_match_in_any_case_and_anywhere() {
        let row = ItemRow {
            id: Uuid::nil(),
            name: "Net revenue".into(),
            name_key: "net revenue".into(),
            document: ContextDocument::Term {
                definition: "Gross less refunds.".into(),
                synonyms: vec!["Umsatz".into()],
            },
            source: "Finance handbook".into(),
            tables: Vec::new(),
            published: true,
            version: 1,
        };
        for (query, found) in [
            ("", true),
            ("REVENUE refund", true),
            ("umsatz net", true),
            ("revenue margin", false),
            ("handbook", false),
        ] {
            let words = words(query).unwrap_or_default();
            assert_eq!(holds_all(&row, &words), found, "{query}");
        }
        assert!(words(&"a ".repeat(MAX_WORDS + 1)).is_err());
    }

    #[test]
    fn the_current_schema_is_answered_in_sql_types() {
        let metadata = json!({
            "current-schema-id": 1,
            "schemas": [
                { "schema-id": 0, "fields": [{ "name": "old", "type": "int" }] },
                { "schema-id": 1, "fields": [
                    { "name": "id", "type": "long", "doc": "The order." },
                    { "name": "at", "type": "timestamptz" },
                    { "name": "price", "type": "decimal(10, 2)" },
                    { "name": "lines", "type": { "type": "list", "element": {
                        "type": "struct", "fields": [
                            { "name": "sku", "type": "string" },
                            { "name": "unit price", "type": { "type": "map", "key": "string", "value": "timestamp" } }
                        ] } } }
                ] }
            ]
        });
        let columns = metadata.as_object().map(columns_of).unwrap_or_default();
        assert!(!columns.cut);
        assert_eq!(
            Value::Array(columns.shown),
            json!([
                { "name": "id", "type": "bigint", "description": "The order." },
                { "name": "at", "type": "timestamp", "description": null },
                { "name": "price", "type": "decimal(10,2)", "description": null },
                { "name": "lines", "type": "array<struct<sku:string,`unit price`:map<string,timestamp_ntz>>>",
                  "description": null },
            ])
        );
    }

    #[test]
    fn a_wide_table_is_cut_and_says_so() {
        let fields: Vec<Value> = (0..=MAX_COLUMNS)
            .map(|i| json!({ "name": format!("c{i}"), "type": "int" }))
            .collect();
        let metadata =
            json!({ "current-schema-id": 0, "schemas": [{ "schema-id": 0, "fields": fields }] });
        let columns = metadata.as_object().map(columns_of).unwrap_or_default();
        assert!(columns.cut);
        assert_eq!(columns.shown.len(), MAX_COLUMNS);
        let mut cut = false;
        assert_eq!(
            shortened(&"ä".repeat(MAX_COLUMN_TEXT), &mut cut)
                .chars()
                .count(),
            MAX_COLUMN_TEXT
        );
        assert!(!cut);
        shortened(&"ä".repeat(MAX_COLUMN_TEXT + 1), &mut cut);
        assert!(cut);
    }
}
