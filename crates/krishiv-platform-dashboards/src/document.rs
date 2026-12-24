// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The dashboard document: the shape a dashboard is saved, versioned and written to `krishiv.yaml` in.
//!
//! A dashboard is a grid of panels. Each panel is one query and one visualisation (Grafana's
//! interaction model). Dashboard variables and the time range bind to the panels' query parameters by name; a
//! value never reaches SQL as text (the run binds typed parameters). [`Dashboard::validate`] is the one check the
//! API's save, a version restore and a `krishiv.yaml` import all run, so a document that saves is one that runs.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::values::{TIME_FROM, TIME_TO, TimeRange};

/// The document version this crate writes. From version 2 on, a reader also takes the version before it (N reads N-1).
pub const DOCUMENT_VERSION: u32 = 1;

/// Columns of the dashboard grid.
pub const GRID_COLUMNS: u32 = 12;

/// Most panels on one dashboard (room for charts and for text panels).
pub const MAX_PANELS: usize = 48;

/// Most variables on one dashboard.
pub const MAX_VARIABLES: usize = 16;

/// Grid rows a dashboard may use: no panel reaches past this row.
pub const GRID_ROWS: u32 = 1_000;

/// A dashboard definition.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Dashboard {
    /// The document version ([`DOCUMENT_VERSION`] when written by this crate).
    pub version: u32,
    /// The title shown at the top.
    pub title: String,
    /// The compute the panels run on, by name; `None` means the workspace's default compute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compute: Option<String>,
    /// The time range a viewer sees first, e.g. `last_24h`; `None` means the dashboard has no time range. A statement
    /// reads it as `:time_from` and `:time_to`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_range: Option<String>,
    /// How often an open dashboard re-runs its panels.
    #[serde(default)]
    pub refresh: Refresh,
    /// The dashboard variables, in the order the filter bar shows them.
    #[serde(default)]
    pub variables: Vec<Variable>,
    /// The panels.
    #[serde(default)]
    pub panels: Vec<Panel>,
}

/// How often an open dashboard re-runs its panels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Refresh {
    /// Only on open and on a filter change.
    #[default]
    Off,
    /// Every minute.
    OneMinute,
    /// Every five minutes.
    FiveMinutes,
    /// Every fifteen minutes.
    FifteenMinutes,
    /// Every hour.
    OneHour,
}

/// A dashboard variable: a named value the panels' queries take as a parameter.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Variable {
    /// The parameter name, `[a-z][a-z0-9_]*`; a query reads it as `:name`.
    pub name: String,
    /// The label in the filter bar.
    pub label: String,
    /// What values it takes.
    pub kind: VariableKind,
    /// The value a viewer sees first, as text; `None` means "all" for a list and empty otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
}

/// The values a variable takes. A variant without fields has braces here and in the enums below: serde ignores
/// unknown fields of a unit variant, and a typo must be refused.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum VariableKind {
    /// Free text.
    Text {},
    /// One of a fixed list.
    List {
        /// The values, in order.
        values: Vec<String>,
    },
    /// One of the values of the first column a saved query returns (run as the viewer).
    Query {
        /// The saved query, by name.
        saved_query: String,
    },
}

/// One panel: one query and one visualisation, at a place on the grid.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Panel {
    /// Unique in the dashboard, `[a-z][a-z0-9_]*`; history diffs and alerts name a panel by it.
    pub id: String,
    /// The panel title.
    pub title: String,
    /// The place and size on the grid.
    pub grid: GridPos,
    /// Where the rows come from.
    pub source: PanelSource,
    /// How the rows are drawn.
    pub viz: Viz,
}

/// A panel's place on the grid, in grid columns and rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct GridPos {
    /// Left column, from 0.
    pub x: u32,
    /// Top row, from 0.
    pub y: u32,
    /// Width in columns, at least 1.
    #[schema(minimum = 1)]
    pub w: u32,
    /// Height in rows, at least 1.
    #[schema(minimum = 1)]
    pub h: u32,
}

/// Where a panel's rows come from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum PanelSource {
    /// A saved query, by name (it has its own versions).
    SavedQuery {
        /// The saved query's name.
        name: String,
    },
    /// SQL kept in the dashboard itself.
    Sql {
        /// The statement; parameters are `:name`.
        sql: String,
    },
    /// No rows: a text panel.
    None {},
}

/// How a panel draws its rows.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Viz {
    /// One number, with its change against the previous period when the query returns two rows.
    Number {
        /// The column with the value.
        value: String,
    },
    /// A time series.
    Line {
        /// The time column.
        x: String,
        /// The value columns.
        y: Vec<String>,
    },
    /// Bars, one per category.
    Bar {
        /// The category column.
        x: String,
        /// The value columns.
        y: Vec<String>,
    },
    /// The rows as a table.
    Table {},
    /// Text in Markdown (for a panel whose source is `none`).
    Text {
        /// The Markdown.
        markdown: String,
    },
}

/// Why a dashboard or saved query document is refused.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DocumentError {
    /// The version is not one this crate reads.
    #[error("the dashboard document version {0} is not supported")]
    Version(u32),
    /// A text holds U+0000, which Postgres cannot store.
    #[error("a text holds the character U+0000, which cannot be stored")]
    Nul,
    /// The title is empty.
    #[error("the dashboard needs a title")]
    NoTitle,
    /// Too many panels, variables or parameters.
    #[error(
        "a dashboard holds at most {MAX_PANELS} panels and {MAX_VARIABLES} variables, a saved query {} parameters",
        crate::saved_query::MAX_PARAMETERS
    )]
    TooMany,
    /// A panel or variable name is not `[a-z][a-z0-9_]*` (at most 64 characters).
    #[error(
        "'{0}' is not a valid name: use lowercase letters, digits and _, starting with a letter"
    )]
    Name(String),
    /// Two panels or two variables share a name.
    #[error("'{0}' is used twice")]
    Duplicate(String),
    /// A panel lies outside the grid or has no size.
    #[error("panel '{0}' does not fit the grid of {GRID_COLUMNS} columns and {GRID_ROWS} rows")]
    Grid(String),
    /// Two panels overlap.
    #[error("panels '{0}' and '{1}' overlap")]
    Overlap(String, String),
    /// A text panel has a query, or a chart has none.
    #[error("panel '{0}': a text panel takes no query and a chart needs one")]
    SourceViz(String),
    /// A chart names an empty column, or a line or bar chart has no value column.
    #[error(
        "panel '{0}': a chart needs its columns named, and a line or bar chart at least one value column"
    )]
    Columns(String),
    /// A list variable has no values, or its default is not one of them.
    #[error("variable '{0}': a list needs values, and its default must be one of them")]
    ListValues(String),
    /// A saved query's statement is empty or longer than 1 MiB.
    #[error("a saved query needs a statement of at most 1 MiB")]
    Sql,
    /// A panel's inline statement is empty or longer than 1 MiB.
    #[error("panel '{0}': the statement must not be empty or longer than 1 MiB")]
    PanelSql(String),
    /// A parameter's default is not a literal of its type.
    #[error("parameter '{0}': the default is not a value of its type")]
    Default(String),
    /// The time range does not read.
    #[error(
        "the time range is `last_24h` (`m`, `h`, `d` or `w`, up to ten years), or two RFC 3339 instants with a `/` \
         between them"
    )]
    TimeRange,
    /// A variable has the name of a time range parameter.
    #[error("'{0}' is the time range's: give the variable another name")]
    Reserved(String),
    /// An alert's condition, times or destinations break a rule.
    #[error("the alert: {0}")]
    Alert(&'static str),
}

impl Dashboard {
    /// Checks the document: version, names, the grid, and that each panel's source fits its visualisation.
    ///
    /// # Errors
    /// The first [`DocumentError`] found, in document order.
    pub fn validate(&self) -> Result<(), DocumentError> {
        if self.version != DOCUMENT_VERSION {
            return Err(DocumentError::Version(self.version));
        }
        if self.title.trim().is_empty() {
            return Err(DocumentError::NoTitle);
        }
        if self.panels.len() > MAX_PANELS || self.variables.len() > MAX_VARIABLES {
            return Err(DocumentError::TooMany);
        }
        if let Some(range) = &self.time_range
            && TimeRange::parse(range).is_none()
        {
            return Err(DocumentError::TimeRange);
        }
        let mut names = HashSet::new();
        for v in &self.variables {
            check_name(&v.name)?;
            if [TIME_FROM, TIME_TO].contains(&v.name.as_str()) {
                return Err(DocumentError::Reserved(v.name.clone()));
            }
            if !names.insert(v.name.as_str()) {
                return Err(DocumentError::Duplicate(v.name.clone()));
            }
            match &v.kind {
                VariableKind::List { values } => {
                    let default_ok = v.default.as_ref().is_none_or(|d| values.contains(d));
                    if values.is_empty() || !default_ok {
                        return Err(DocumentError::ListValues(v.name.clone()));
                    }
                }
                // The shape of the reference only; whether the saved query exists is checked on save.
                VariableKind::Query { saved_query } => check_name(saved_query)?,
                VariableKind::Text {} => {}
            }
        }
        let mut ids = HashSet::new();
        for (i, p) in self.panels.iter().enumerate() {
            check_name(&p.id)?;
            if !ids.insert(p.id.as_str()) {
                return Err(DocumentError::Duplicate(p.id.clone()));
            }
            let g = p.grid;
            if g.w == 0
                || g.h == 0
                || g.x.checked_add(g.w).is_none_or(|r| r > GRID_COLUMNS)
                || g.y.checked_add(g.h).is_none_or(|b| b > GRID_ROWS)
            {
                return Err(DocumentError::Grid(p.id.clone()));
            }
            let text = matches!(p.viz, Viz::Text { .. });
            let no_rows = matches!(p.source, PanelSource::None {});
            if text != no_rows {
                return Err(DocumentError::SourceViz(p.id.clone()));
            }
            match &p.source {
                PanelSource::SavedQuery { name } => check_name(name)?,
                PanelSource::Sql { sql }
                    if sql.trim().is_empty() || sql.len() > crate::saved_query::MAX_SQL_BYTES =>
                {
                    return Err(DocumentError::PanelSql(p.id.clone()));
                }
                PanelSource::Sql { .. } | PanelSource::None {} => {}
            }
            if !columns_named(&p.viz) {
                return Err(DocumentError::Columns(p.id.clone()));
            }
            if let Some(q) = self.panels[..i].iter().find(|q| overlaps(q.grid, g)) {
                return Err(DocumentError::Overlap(q.id.clone(), p.id.clone()));
            }
        }
        Ok(())
    }
}

impl Dashboard {
    /// The names of the saved queries the panels and variables read. The store refuses a write that names one that
    /// does not exist.
    #[must_use]
    pub fn saved_query_names(&self) -> Vec<&str> {
        let panels = self.panels.iter().filter_map(|p| match &p.source {
            PanelSource::SavedQuery { name } => Some(name.as_str()),
            PanelSource::Sql { .. } | PanelSource::None {} => None,
        });
        let variables = self.variables.iter().filter_map(|v| match &v.kind {
            VariableKind::Query { saved_query } => Some(saved_query.as_str()),
            VariableKind::Text {} | VariableKind::List { .. } => None,
        });
        panels.chain(variables).collect()
    }
}

/// Checks a panel, variable or parameter name: `[a-z][a-z0-9_]*`, at most 64 characters.
pub(crate) fn check_name(name: &str) -> Result<(), DocumentError> {
    let mut chars = name.chars();
    let ok = name.len() <= 64
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if ok {
        Ok(())
    } else {
        Err(DocumentError::Name(name.to_owned()))
    }
}

/// Whether every column a chart names is non-empty, and a line or bar chart has a value column.
fn columns_named(viz: &Viz) -> bool {
    match viz {
        Viz::Number { value } => !value.trim().is_empty(),
        Viz::Line { x, y } | Viz::Bar { x, y } => {
            !x.trim().is_empty() && !y.is_empty() && y.iter().all(|c| !c.trim().is_empty())
        }
        Viz::Table {} | Viz::Text { .. } => true,
    }
}

fn overlaps(a: GridPos, b: GridPos) -> bool {
    a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
}
