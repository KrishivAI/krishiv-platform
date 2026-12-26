// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! The names an agent's catalog tools read: catalogs, tables and views, and a table's columns, as the caller
//! sees them in the browse routes. Hidden means absent here too.
//!
//! A search reads on until it has its answer or the end of the matches, as `/search` does: a read that gave up
//! after a number of rows would tell that hidden names match.

use krishiv_platform_api::{Caller, HttpError};
use krishiv_platform_types::ApiError;
use uuid::Uuid;

use super::{
    BrowseRoutes, ListRequest, Need, Of, ROUND_ROWS, ROUNDS, Row, SecurableKind, Stop, name_key,
    named, parts, round, unrecorded,
};

/// The most names one answer holds.
pub const MAX_NAMES: usize = 1_000;

/// The schema a table name without one is in.
const DEFAULT_SCHEMA: &str = "default";

/// A table or view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentTable {
    /// `catalog.schema`, quoted where SQL needs it.
    pub namespace: String,
    /// Its name as created.
    pub name: String,
}

/// Catalogs, by name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentCatalogs {
    /// At most [`MAX_NAMES`] of them.
    pub names: Vec<String>,
    /// Whether these are all.
    pub complete: bool,
}

/// Tables and views, by name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentTables {
    /// At most [`MAX_NAMES`] of them.
    pub tables: Vec<AgentTable>,
    /// Whether these are all.
    pub complete: bool,
}

/// A column of a table or view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentColumn {
    /// Its name.
    pub name: String,
    /// Its type as Spark SQL writes it.
    pub data_type: String,
    /// The comment, if any.
    pub comment: Option<String>,
}

/// The statement of one round of a search: tables and views whose name key is `LIKE $1`, after `($2, $3)`.
const SEARCH_TABLES: &str = objects!(list "AND o.kind IN ('table', 'view') AND o.name_key LIKE $1 \
     AND ($2::text IS NULL OR (o.name_key COLLATE \"C\", o.id) > ($2, $3::uuid)) \
     ORDER BY o.name_key COLLATE \"C\", o.id LIMIT $4");

/// The `LIKE` pattern of `pattern`, where `*` is the one wildcard.
fn like_of(pattern: &str) -> String {
    let mut like = String::new();
    for c in name_key(pattern).chars() {
        match c {
            '*' => like.push('%'),
            '%' | '_' | '\\' => like.extend(['\\', c]),
            c => like.push(c),
        }
    }
    like
}

/// The parts of a schema's name: one part is a schema of the workspace's default catalog.
fn schema_parts(name: &str) -> Option<Vec<String>> {
    let mut parts = parts(name)?;
    match parts.len() {
        1 if name_key(&parts[0]) != "me" => parts.insert(0, "workspace".to_owned()),
        1 | 2 => {}
        _ => return None,
    }
    Some(parts)
}

/// The parts of a table's name, completed to the schema it is in.
fn table_parts(name: &str) -> Option<Vec<String>> {
    let mut parts = parts(name)?;
    match parts.len() {
        1 => {
            parts.splice(0..0, ["workspace".to_owned(), DEFAULT_SCHEMA.to_owned()]);
        }
        2 if name_key(&parts[0]) != "me" => parts.insert(0, "workspace".to_owned()),
        2 | 3 => {}
        _ => return None,
    }
    Some(parts)
}

fn is_table(row: &Row) -> Result<bool, ApiError> {
    Ok(matches!(
        row.kind()?,
        SecurableKind::Table | SecurableKind::View
    ))
}

impl AgentTables {
    /// Adds a visible row; `false` when the answer is already full.
    fn add(&mut self, row: &Row) -> bool {
        if self.tables.len() == MAX_NAMES {
            return false;
        }
        if let (Some(schema), Some(name)) = (&row.s_name, &row.o_name) {
            self.tables.push(AgentTable {
                namespace: super::dotted(&[row.c_name.clone(), schema.clone()]),
                name: name.clone(),
            });
        }
        true
    }
}

impl BrowseRoutes {
    /// The names of the catalogs the caller sees.
    ///
    /// # Errors
    /// `404 not_found` for a workspace the caller is not in.
    pub async fn agent_catalogs(
        &self,
        caller: &Caller,
        workspace: Uuid,
    ) -> Result<AgentCatalogs, HttpError> {
        let request = ListRequest {
            of: Of::Catalogs,
            kind: None,
            size: MAX_NAMES,
            after: None,
            filters: String::new(),
        };
        let (rows, next) = self
            .list(caller, workspace, request)
            .await
            .map_err(unrecorded)?;
        Ok(AgentCatalogs {
            names: rows.into_iter().map(|row| row.c_name).collect(),
            complete: next.is_none(),
        })
    }

    /// The tables and views of a schema the caller sees: `schema` or `catalog.schema`. Without a name, those of
    /// the default schema, and none when there is no such schema for the caller.
    ///
    /// # Errors
    /// `404 not_found` for a named schema that is absent or hidden.
    pub async fn agent_tables(
        &self,
        caller: &Caller,
        workspace: Uuid,
        schema: Option<&str>,
    ) -> Result<AgentTables, HttpError> {
        self.tables_of(caller, workspace, schema)
            .await
            .map_err(unrecorded)
    }

    async fn tables_of(
        &self,
        caller: &Caller,
        workspace: Uuid,
        schema: Option<&str>,
    ) -> Result<AgentTables, Stop> {
        let (mut tx, rights) = self.open(caller, workspace).await?;
        let mut answer = AgentTables::default();
        let wanted =
            schema_parts(schema.unwrap_or(DEFAULT_SCHEMA)).ok_or_else(ApiError::not_found)?;
        let found = named(&mut tx, caller, &wanted).await?.pop();
        let visible = match &found {
            // A name of two parts may be an object (`me.t`), which is no schema.
            Some(row) => {
                row.kind()? == SecurableKind::Schema && row.may(rights.as_ref(), Need::See)?
            }
            None => false,
        };
        let Some(parent) = found.filter(|_| visible) else {
            if schema.is_some() {
                return Err(ApiError::not_found().into());
            }
            answer.complete = true;
            return Ok(answer);
        };
        let request = ListRequest {
            of: Of::Objects(parent.id),
            kind: None,
            size: MAX_NAMES,
            after: None,
            filters: String::new(),
        };
        let reads = rights.children(
            &parent.path()?,
            parent.c_kind == "foreign",
            &request.kinds(),
        );
        let mut after = None;
        'rounds: for _ in 0..ROUNDS {
            let mut rows = round(&mut tx, &request, &reads, after.as_ref()).await?;
            let ended = rows.len() <= ROUND_ROWS;
            rows.truncate(ROUND_ROWS);
            for row in rows {
                after = Some((row.name_key.clone(), row.id));
                if is_table(&row)? && row.may(rights.as_ref(), Need::See)? && !answer.add(&row) {
                    break 'rounds;
                }
            }
            if ended {
                answer.complete = true;
                break;
            }
        }
        tx.commit().await?;
        Ok(answer)
    }

    /// The tables and views of the workspace the caller sees whose name matches `pattern`, where `*` matches any
    /// text. Case does not count.
    ///
    /// # Errors
    /// `404 not_found` for a workspace the caller is not in.
    pub async fn agent_search(
        &self,
        caller: &Caller,
        workspace: Uuid,
        pattern: &str,
    ) -> Result<AgentTables, HttpError> {
        self.matching(caller, workspace, pattern)
            .await
            .map_err(unrecorded)
    }

    async fn matching(
        &self,
        caller: &Caller,
        workspace: Uuid,
        pattern: &str,
    ) -> Result<AgentTables, Stop> {
        let (mut tx, rights) = self.open(caller, workspace).await?;
        let like = like_of(pattern);
        let mut answer = AgentTables::default();
        let mut after: Option<(String, Uuid)> = None;
        // Unbounded: see the module's note.
        'rounds: loop {
            let mut rows: Vec<Row> = sqlx::query_as(SEARCH_TABLES)
                .bind(&like)
                .bind(after.as_ref().map(|a| &a.0))
                .bind(after.as_ref().map(|a| a.1))
                .bind(super::limit(ROUND_ROWS))
                .fetch_all(&mut *tx)
                .await?;
            let ended = rows.len() <= ROUND_ROWS;
            rows.truncate(ROUND_ROWS);
            for row in rows {
                after = Some((row.name_key.clone(), row.id));
                if row.may(rights.as_ref(), Need::See)? && !answer.add(&row) {
                    break 'rounds;
                }
            }
            if ended {
                answer.complete = true;
                break;
            }
        }
        tx.commit().await?;
        Ok(answer)
    }

    /// The columns of a table or view (`table`, `schema.table` or `catalog.schema.table`); `None` when the caller
    /// sees it but may not read it, or its metadata cannot be read now.
    ///
    /// # Errors
    /// `404 not_found` for a table that is absent or hidden.
    pub async fn agent_describe(
        &self,
        caller: &Caller,
        workspace: Uuid,
        table: &str,
    ) -> Result<Option<Vec<AgentColumn>>, HttpError> {
        let id = self
            .table_id(caller, workspace, table)
            .await
            .map_err(unrecorded)?;
        let item = self
            .object(caller, workspace, id)
            .await
            .map_err(unrecorded)?;
        Ok(item.columns.map(|columns| {
            columns
                .into_iter()
                .map(|c| AgentColumn {
                    name: c.name,
                    data_type: c.data_type,
                    comment: c.comment,
                })
                .collect()
        }))
    }

    async fn table_id(&self, caller: &Caller, workspace: Uuid, table: &str) -> Result<Uuid, Stop> {
        let wanted = table_parts(table).ok_or_else(ApiError::not_found)?;
        let (mut tx, rights) = self.open(caller, workspace).await?;
        let rows = named(&mut tx, caller, &wanted).await?;
        tx.commit().await?;
        for row in rows {
            if is_table(&row)? && row.may(rights.as_ref(), Need::See)? {
                return Ok(row.id);
            }
        }
        Err(ApiError::not_found().into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_star_is_the_only_wildcard() {
        assert_eq!(like_of("*Or_d%*"), "%or\\_d\\%%");
    }

    #[test]
    fn short_names_are_completed() {
        let of = |name: &str| table_parts(name).map(|p| p.join("."));
        assert_eq!(of("t").as_deref(), Some("workspace.default.t"));
        assert_eq!(of("s.t").as_deref(), Some("workspace.s.t"));
        assert_eq!(of("me.t").as_deref(), Some("me.t"));
        assert_eq!(of("c.s.t").as_deref(), Some("c.s.t"));
        assert_eq!(of("a.b.c.d"), None);
        assert_eq!(
            schema_parts("s"),
            Some(vec!["workspace".into(), "s".into()])
        );
        assert_eq!(schema_parts("me"), Some(vec!["me".into()]));
    }
}
