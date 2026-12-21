// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The alert document: a saved query, the condition its rows are checked against, and how often.
//!
//! An alert is on the workspace's data, so evaluating it runs a statement on a compute as the alert's run-as
//! principal. The workspace's alert rules (a long query, a stopped compute) are another resource: they read the
//! platform's own records and never start a compute.
//!
//! Three things are not in the document, because restoring an old version or importing `krishiv.yaml` must not
//! change them: who the alert runs as, whether it is enabled, and the copy of the statement it runs.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::document::{DOCUMENT_VERSION, DocumentError, check_name};
use crate::saved_query::MAX_PARAMETERS;

/// Longest time between two evaluations, in minutes (a day).
pub const MAX_EVERY_MINUTES: u32 = 1_440;

/// Longest time a condition must hold before the alert triggers, in seconds (a day).
pub const MAX_FOR_SECONDS: u32 = 86_400;

/// Most destinations of one alert.
pub const MAX_DESTINATIONS: usize = 10;

/// An alert definition.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Alert {
    /// The document version, `1`.
    pub version: u32,
    /// The title the list and a notification show.
    pub title: String,
    /// The saved query, by name.
    pub saved_query: String,
    /// Values of the query's parameters by name, as text; one left out takes its default.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub parameters: BTreeMap<String, String>,
    /// When the alert triggers.
    pub condition: Condition,
    /// Minutes between two evaluations, 1 to 1440.
    pub every_minutes: u32,
    /// How long the condition must hold before the alert triggers, in seconds, 0 to 86400.
    #[serde(default)]
    pub for_seconds: u32,
    /// The state when the query returns no row, or no number to compare.
    #[serde(default)]
    pub on_no_data: OnNoData,
    /// The dashboard panel the alert belongs to, if any: the panel shows its state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel: Option<PanelRef>,
    /// The notification destinations, by name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub destinations: Vec<String>,
}

/// When an alert triggers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Condition {
    /// The query returned at least one row.
    AnyRows {},
    /// One number made of a column compares so with a threshold.
    Threshold {
        /// The column.
        column: String,
        /// How the column's values become one number.
        reduce: Reduce,
        /// The comparison.
        operator: Operator,
        /// The threshold.
        threshold: f64,
    },
}

/// How a column's values become the one number a threshold compares.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Reduce {
    /// The first row's value.
    First,
    /// The smallest.
    Min,
    /// The largest.
    Max,
    /// The sum.
    Sum,
    /// The mean.
    Avg,
}

/// A comparison with the threshold on the right.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Operator {
    /// Greater than.
    Gt,
    /// Greater than or equal to.
    Gte,
    /// Less than.
    Lt,
    /// Less than or equal to.
    Lte,
    /// Equal to.
    Eq,
    /// Not equal to.
    Ne,
}

/// The state of an evaluation that had nothing to compare.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OnNoData {
    /// `no_data`, a state of its own.
    #[default]
    NoData,
    /// `ok`.
    Ok,
    /// `triggered`.
    Triggered,
}

/// A panel of a dashboard.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PanelRef {
    /// The dashboard, by name.
    pub dashboard: String,
    /// The panel's `id` in it.
    pub panel: String,
}

impl Alert {
    /// Checks the document: version, title, names, the condition and the times. Whether the saved query, the panel
    /// and the destinations exist is checked on save.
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
        check_name(&self.saved_query)?;
        if self.parameters.len() > MAX_PARAMETERS {
            return Err(DocumentError::TooMany);
        }
        for name in self.parameters.keys() {
            check_name(name)?;
        }
        if let Condition::Threshold {
            column, threshold, ..
        } = &self.condition
            && (column.trim().is_empty() || !threshold.is_finite())
        {
            return Err(DocumentError::Alert(
                "a threshold needs a column and a finite number",
            ));
        }
        if !(1..=MAX_EVERY_MINUTES).contains(&self.every_minutes) {
            return Err(DocumentError::Alert("`every_minutes` is 1 to 1440"));
        }
        if self.for_seconds > MAX_FOR_SECONDS {
            return Err(DocumentError::Alert("`for_seconds` is 0 to 86400"));
        }
        if let Some(panel) = &self.panel {
            check_name(&panel.dashboard)?;
            check_name(&panel.panel)?;
        }
        if self.destinations.len() > MAX_DESTINATIONS {
            return Err(DocumentError::Alert("an alert has at most 10 destinations"));
        }
        for (i, name) in self.destinations.iter().enumerate() {
            if name.trim().is_empty() {
                return Err(DocumentError::Alert("a destination needs a name"));
            }
            if self.destinations[..i].contains(name) {
                return Err(DocumentError::Duplicate(name.clone()));
            }
        }
        Ok(())
    }
}
