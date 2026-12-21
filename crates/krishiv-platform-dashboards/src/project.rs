// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The module's sections of `krishiv.yaml`: saved queries, dashboards and alerts by name, each in the document the
//! API saves. So a file exported from a workspace and one written by hand pass the same check.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::alert::Alert;
use crate::document::{Dashboard, DocumentError, check_name};
use crate::saved_query::SavedQuery;

/// `queries:`, `dashboards:` and `alerts:` of a project. The other sections of the file are other modules'.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectObjects {
    /// Saved queries by name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub queries: BTreeMap<String, SavedQuery>,
    /// Dashboards by name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dashboards: BTreeMap<String, Dashboard>,
    /// Alerts by name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub alerts: BTreeMap<String, Alert>,
}

/// Why a project's objects are refused: the section, the name in it and the problem.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{section}.{name}: {problem}")]
pub struct ProjectError {
    /// `queries`, `dashboards` or `alerts`.
    pub section: &'static str,
    /// The object's name.
    pub name: String,
    /// What is wrong with it.
    pub problem: DocumentError,
}

impl ProjectObjects {
    /// Checks every name and document; every problem, in the file's section order. Whether a saved query that the
    /// file does not hold exists in the workspace is checked when the project is deployed.
    #[must_use]
    pub fn problems(&self) -> Vec<ProjectError> {
        let mut problems = Vec::new();
        check(
            "queries",
            &self.queries,
            SavedQuery::validate,
            &mut problems,
        );
        check(
            "dashboards",
            &self.dashboards,
            Dashboard::validate,
            &mut problems,
        );
        check("alerts", &self.alerts, Alert::validate, &mut problems);
        problems
    }
}

fn check<D>(
    section: &'static str,
    objects: &BTreeMap<String, D>,
    validate: fn(&D) -> Result<(), DocumentError>,
    problems: &mut Vec<ProjectError>,
) {
    for (name, document) in objects {
        if let Err(problem) = check_name(name).and_then(|()| validate(document)) {
            problems.push(ProjectError {
                section,
                name: name.clone(),
                problem,
            });
        }
    }
}
