// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A foreign catalog's own settings: the database, if its server has some, the schemas it shows and the `read.*` values
//! it makes stricter than its connection's. The names of what lies in the database are never stored here.

use std::collections::BTreeMap;

use krishiv_platform_types::FieldProblem;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// The longest name of a database, a schema or a table, in characters.
pub const MAX_NAME: usize = 255;

/// The most schemas a catalog names.
pub const MAX_SCHEMAS: usize = 500;

/// The longest value of a setting, in characters.
const MAX_VALUE: usize = 32;

/// What a foreign catalog shows and how it reads, as `POST /catalogs` takes it, the catalog's row stores it and the
/// answers show it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ForeignOptions {
    /// The database, on the connection's server. It cannot change later. A connection of kind `iceberg_rest` has none:
    /// it is the connection's `warehouse` there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database: Option<String>,
    /// The schemas it shows, by their names in the database; left out or `null`, all of them. A namespace with
    /// levels is one schema, named with a `.` between them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schemas: Option<Vec<String>>,
    /// The connection's `read.*` options that this catalog makes stricter, as text.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub settings: BTreeMap<String, String>,
}

/// Whether the platform never shows a schema of this name: PostgreSQL's own, and the one the platform keeps its
/// replication state in. PostgreSQL lets nobody else make a schema whose name starts with `pg_`.
#[must_use]
pub fn hidden_schema(name: &str) -> bool {
    name.starts_with("pg_") || matches!(name, "information_schema" | "_krishiv_sync")
}

/// Whether `name` may be the name of a database, a schema or a table: one line of 1 to [`MAX_NAME`] characters.
#[must_use]
pub fn is_name(name: &str) -> bool {
    !name.trim().is_empty()
        && name.chars().count() <= MAX_NAME
        && !name.chars().any(char::is_control)
}

impl ForeignOptions {
    /// Whether the catalog shows the schema `name`.
    #[must_use]
    pub fn shows(&self, name: &str) -> bool {
        !self.hides(name)
            && self
                .schemas
                .as_ref()
                .is_none_or(|only| only.iter().any(|s| s == name))
    }

    /// Whether the schema is one that this catalog never shows. Only a database has such schemas.
    #[must_use]
    pub fn hides(&self, name: &str) -> bool {
        self.database.is_some() && hidden_schema(name)
    }

    /// What is wrong with the options on a connection whose server has `databases` or has none, each problem on its
    /// field. `strict` says why a setting (its name and value) is refused.
    pub fn problems(
        &self,
        databases: bool,
        strict: impl Fn(&str, &str) -> Result<(), String>,
    ) -> Vec<FieldProblem> {
        let mut found = Vec::new();
        let mut add = |field: &str, problem: String| {
            found.push(FieldProblem {
                field: format!("options.{field}"),
                problem,
            });
        };
        let one_line = format!("must be one line of 1 to {MAX_NAME} characters");
        match &self.database {
            Some(name) if databases && is_name(name) => {}
            None if !databases => {}
            _ if databases => add("database", one_line.clone()),
            _ => add(
                "database",
                "is not there on a connection of this kind: leave it out".to_owned(),
            ),
        }
        if let Some(schemas) = &self.schemas {
            if schemas.is_empty() || schemas.len() > MAX_SCHEMAS {
                add(
                    "schemas",
                    format!("names 1 to {MAX_SCHEMAS} schemas; leave it out for all of them"),
                );
            } else if schemas.iter().any(|s| !is_name(s)) {
                add(
                    "schemas",
                    format!("has a name that cannot be used: each {one_line}"),
                );
            } else if let Some(hidden) = schemas.iter().find(|s| self.hides(s)) {
                add("schemas", format!("names `{hidden}`, which is never shown"));
            } else {
                let mut sorted: Vec<&String> = schemas.iter().collect();
                sorted.sort();
                if sorted.windows(2).any(|two| two[0] == two[1]) {
                    add("schemas", "names a schema twice".to_owned());
                }
            }
        }
        for (name, value) in &self.settings {
            // Neither is repeated in the answer when it is no short word.
            if name.len() > 64 || !name.bytes().all(|b| b.is_ascii_graphic()) {
                add("settings", "has a name that is not a setting".to_owned());
            } else if value.chars().count() > MAX_VALUE || value.chars().any(char::is_control) {
                add(
                    &format!("settings.{name}"),
                    "has a value the setting does not take".to_owned(),
                );
            } else if let Err(problem) = strict(name, value) {
                add(&format!("settings.{name}"), problem);
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A database named on a server that has none.
    const NONE: &str = "none";

    fn fields(options: &ForeignOptions) -> Vec<String> {
        let strict = |name: &str, _: &str| {
            if name == "read.max_estimated_rows" {
                Ok(())
            } else {
                Err("is not a setting".to_owned())
            }
        };
        options
            .problems(options.database.as_deref() != Some(NONE), strict)
            .into_iter()
            .map(|p| p.field)
            .collect()
    }

    fn of(database: &str, schemas: Option<&[&str]>, settings: &[(&str, &str)]) -> ForeignOptions {
        ForeignOptions {
            database: Some(database.to_owned()),
            schemas: schemas.map(|all| all.iter().map(|s| (*s).to_owned()).collect()),
            settings: settings
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
        }
    }

    #[test]
    fn a_problem_is_named_on_its_field() {
        assert_eq!(
            fields(&of(
                "orders",
                Some(&["public", "a/b", "a%b", "Ünïcode"]),
                &[("read.max_estimated_rows", "5")]
            )),
            Vec::<String>::new()
        );
        let long = "a".repeat(MAX_NAME + 1);
        for name in ["", "  ", "a\nb", long.as_str()] {
            assert_eq!(fields(&of(name, None, &[])), ["options.database"]);
            assert_eq!(fields(&of("db", Some(&[name]), &[])), ["options.schemas"]);
        }
        for schemas in [
            &[][..],
            &["a", "b", "a"],
            &["pg_catalog"],
            &["_krishiv_sync"],
        ] {
            assert_eq!(fields(&of("db", Some(schemas), &[])), ["options.schemas"]);
        }
        assert_eq!(
            fields(&of("db", None, &[("read.other", "1")])),
            ["options.settings.read.other"]
        );
        assert_eq!(
            fields(&of("db", None, &[("read.max_estimated_rows", &long)])),
            ["options.settings.read.max_estimated_rows"]
        );
        assert_eq!(
            fields(&of("db", None, &[(&long, "1")])),
            ["options.settings"]
        );
    }

    #[test]
    fn a_server_without_databases_has_no_name_for_one_and_hides_nothing() {
        let bare = ForeignOptions {
            schemas: Some(vec!["information_schema".to_owned(), "a.b".to_owned()]),
            ..ForeignOptions::default()
        };
        let strict = |_: &str, _: &str| Ok(());
        assert_eq!(bare.problems(false, strict), []);
        assert!(bare.shows("information_schema") && bare.shows("a.b") && !bare.shows("a"));
        assert_eq!(bare.problems(true, strict)[0].field, "options.database");
        assert_eq!(fields(&of(NONE, None, &[])), ["options.database"]);
        assert_eq!(
            serde_json::to_string(&ForeignOptions::default())
                .ok()
                .as_deref(),
            Some("{}")
        );
    }

    #[test]
    fn a_catalog_shows_its_schemas_by_their_exact_names_and_never_a_hidden_one() {
        let all = of("db", None, &[]);
        assert!(all.shows("a_b") && all.shows("PG_x") && all.shows("pgx"));
        for hidden in [
            "pg_catalog",
            "pg_toast_temp_3",
            "information_schema",
            "_krishiv_sync",
        ] {
            assert!(!all.shows(hidden), "{hidden}");
        }
        let one = of("db", Some(&["a_b"]), &[]);
        assert!(one.shows("a_b"));
        assert!(!one.shows("axb") && !one.shows("A_B"));
    }
}
