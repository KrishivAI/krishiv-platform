// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Table names: how they are read, which table one means, and how it is written in a copy.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use super::wire::fields;
use super::{Refusal, Target, check_setting, entry_key};

/// A table's full name: catalog, schema and table.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct TableName {
    /// Its catalog.
    pub catalog: String,
    /// Its schema.
    pub schema: String,
    /// Its own name.
    pub table: String,
}

impl TableName {
    /// The name `catalog.schema.table`.
    #[must_use]
    pub fn new(catalog: &str, schema: &str, table: &str) -> Self {
        Self {
            catalog: catalog.to_owned(),
            schema: schema.to_owned(),
            table: table.to_owned(),
        }
    }

    /// The name with each part in backticks: it means the same table whatever the defaults are.
    #[must_use]
    pub fn quoted(&self) -> String {
        [&self.catalog, &self.schema, &self.table]
            .map(|part| quote(part))
            .join(".")
    }

    /// A name written in full, as Spark reads it; `None` for any other text.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        let [catalog, schema, table]: [String; 3] = parts(name).ok()?.try_into().ok()?;
        Some(Self {
            catalog,
            schema,
            table,
        })
    }

    /// The full name that `name` means where `catalog` and `schema` are the defaults; `None` for text that is no
    /// table's name.
    pub(crate) fn within(name: &str, catalog: &str, schema: &str) -> Option<Self> {
        let mut found = parts(name).ok()?;
        let table = found.pop()?;
        let schema = found.pop().unwrap_or_else(|| schema.to_owned());
        let catalog = found.pop().unwrap_or_else(|| catalog.to_owned());
        found.is_empty().then_some(Self {
            catalog,
            schema,
            table,
        })
    }

    pub(super) fn parts(&self) -> [String; 3] {
        [
            self.catalog.clone(),
            self.schema.clone(),
            self.table.clone(),
        ]
    }

    /// The name as Spark compares it, without regard to case.
    pub(crate) fn key(&self) -> Self {
        Self {
            catalog: self.catalog.to_lowercase(),
            schema: self.schema.to_lowercase(),
            table: self.table.to_lowercase(),
        }
    }
}

/// The name as people write it: a part is in backticks only where it needs them.
impl fmt::Display for TableName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, part) in [&self.catalog, &self.schema, &self.table]
            .iter()
            .enumerate()
        {
            if index > 0 {
                f.write_str(".")?;
            }
            let plain =
                !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            if plain {
                f.write_str(part)?;
            } else {
                f.write_str(&quote(part))?;
            }
        }
        Ok(())
    }
}

/// `part` in backticks.
pub(super) fn quote(part: &str) -> String {
    format!("`{}`", part.replace('`', "``"))
}

/// The parts of a name as Spark's `parseMultipartIdentifier` reads it. What Spark would read in another way than this
/// function is refused.
pub(super) fn parts(name: &str) -> Result<Vec<String>, Refusal> {
    let unreadable = || Refusal::new("a name in it cannot be read");
    let mut found = Vec::new();
    let mut chars = name.trim().chars().peekable();
    loop {
        let mut part = String::new();
        if chars.next_if_eq(&'`').is_some() {
            loop {
                match chars.next() {
                    Some('`') if chars.next_if_eq(&'`').is_some() => part.push('`'),
                    Some('`') => break,
                    Some(other) => part.push(other),
                    None => return Err(unreadable()),
                }
            }
        } else {
            while let Some(next) = chars.next_if(|c| c.is_alphanumeric() || *c == '_') {
                part.push(next);
            }
        }
        if part.is_empty() {
            return Err(unreadable());
        }
        found.push(part);
        match chars.next() {
            None => return Ok(found),
            Some('.') => {}
            Some(_) => return Err(unreadable()),
        }
    }
}

/// What a name in a flow means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Meaning {
    /// A temporary view of the pipeline, by its name in lower case.
    View(String),
    /// A dataset that the copy builds, by the copy's name.
    Copy(TableName),
    /// Any other table: production's.
    Production(TableName),
}

/// The names of a graph.
#[derive(Debug)]
pub(super) struct Names {
    pub(super) catalog: String,
    pub(super) schema: String,
    /// The datasets the copy builds, by key.
    pub(super) copies: BTreeMap<TableName, TableName>,
    /// The temporary views, in lower case.
    pub(super) views: BTreeSet<String>,
    /// Every table the pipeline defines, by key.
    pub(super) defined: BTreeSet<TableName>,
}

impl Names {
    /// Takes the defaults of a `CreateDataflowGraph`, where it gives them.
    pub(super) fn defaults(&mut self, create: &[u8]) -> Result<(), Refusal> {
        for field in fields(create)? {
            match field.number {
                1 => field.text()?.clone_into(&mut self.catalog),
                2 => field.text()?.clone_into(&mut self.schema),
                5 => check_setting(&entry_key(&field)?)?,
                _ => {
                    return Err(Refusal::new(
                        "the definition has parts that copies do not know",
                    ));
                }
            }
        }
        Ok(())
    }

    /// Adds a table of the definition.
    pub(super) fn define(&mut self, parts: &[String]) -> Result<(), Refusal> {
        let key = self.full(parts)?.key();
        self.defined.insert(key);
        Ok(())
    }

    /// Adds a temporary view of the definition.
    pub(super) fn define_view(&mut self, parts: &[String]) -> Result<(), Refusal> {
        let [name] = parts else {
            return Err(Refusal::new(format!(
                "the temporary view {} has a name of more than one part",
                parts.join(".")
            )));
        };
        self.views.insert(name.to_lowercase());
        Ok(())
    }

    /// Takes the datasets of the copy, whose tables must be new ones.
    pub(super) fn copy(&mut self, datasets: &[(TableName, TableName)]) -> Result<(), Refusal> {
        let mut taken = BTreeSet::new();
        for (production, copy) in datasets {
            let refuse = |reason: &str| {
                Err(Refusal {
                    dataset: Some(production.clone()),
                    reason: reason.to_owned(),
                })
            };
            if copy.parts().iter().any(String::is_empty) {
                return refuse("the name of its copy is not complete");
            }
            if !self.defined.contains(&production.key()) {
                return refuse("the definition has no such dataset");
            }
            if copy.table.to_lowercase() != production.table.to_lowercase() {
                return refuse("its copy has another table name");
            }
            if self.defined.contains(&copy.key()) || !taken.insert(copy.key()) {
                return refuse("the name of its copy is taken by another dataset");
            }
            if self.copies.insert(production.key(), copy.clone()).is_some() {
                return refuse("it is named twice");
            }
        }
        Ok(())
    }

    /// What `parts` means where a flow writes to it.
    pub(super) fn target(&self, parts: &[String]) -> Result<Target, Refusal> {
        if let [name] = parts {
            let name = name.to_lowercase();
            if self.views.contains(&name) {
                return Ok(Target::View(name));
            }
        }
        Ok(Target::Table(self.full(parts)?.key()))
    }

    /// The full name of `parts`, with the graph's defaults for what is missing.
    pub(super) fn full(&self, parts: &[String]) -> Result<TableName, Refusal> {
        match parts {
            [table] => Ok(TableName::new(&self.catalog, &self.schema, table)),
            [schema, table] => Ok(TableName::new(&self.catalog, schema, table)),
            [catalog, schema, table] => Ok(TableName::new(catalog, schema, table)),
            _ => Err(Refusal::new("a name in it has more than three parts")),
        }
    }

    /// What `parts` means where a flow reads it.
    pub(super) fn meaning(&self, parts: &[String]) -> Result<Meaning, Refusal> {
        if let [name] = parts {
            let name = name.to_lowercase();
            if self.views.contains(&name) {
                return Ok(Meaning::View(name));
            }
        }
        let full = self.full(parts)?;
        // parquet.`/a/path` names files, not a table.
        if full.table.contains(['/', ':']) {
            // The path itself may hold a key, so the reason names the format only.
            let format = parts.first().map_or("", String::as_str);
            return Err(Refusal::new(format!(
                "it reads {format} files by their path"
            )));
        }
        // t.snapshots is a table's metadata where t is a table; its name alone would lead to production's.
        if let [before @ .., _] = parts
            && !before.is_empty()
            && self.defined.contains(&self.full(before)?.key())
        {
            return Err(Refusal::new(format!(
                "it reads {}, which may be the metadata of a dataset of this pipeline",
                parts.join(".")
            )));
        }
        Ok(match self.copies.get(&full.key()) {
            Some(copy) => Meaning::Copy(copy.clone()),
            None => Meaning::Production(full),
        })
    }
}
