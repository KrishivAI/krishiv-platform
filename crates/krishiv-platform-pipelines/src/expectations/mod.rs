// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The data checks of a pipeline: the YAML files under `checks/`, which open Spark ignores.
//!
//! ```yaml
//! dataset: orders
//! checks:
//!   - {name: amount_positive, expr: "amount > 0", action: warn}
//! ```
//!
//! They are read at deploy and become part of the version: a run is measured with the checks of the version it runs.

mod expr;

use std::collections::BTreeSet;

use krishiv_platform_types::{ApiError, FieldProblem};
use serde::{Deserialize, Serialize};

use crate::project::{DEFINITION_INVALID, Files};
use crate::seams::Member;

/// The most checks of one dataset.
pub(crate) const MAX_PER_DATASET: usize = 50;
/// The most characters of a check's name.
const MAX_NAME: usize = 64;
/// The one action that can be carried out: the rows are written, and the failing ones are counted.
pub(crate) const WARN: &str = "warn";
/// The actions that exist and cannot be carried out yet. None of them is ever read as `warn`.
const LATER: [&str; 3] = ["drop", "fail", "quarantine"];

/// One check of a dataset, as a version keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    /// Its name, unique within the dataset.
    pub name: String,
    /// Its expression, printed from what was read: the only text that goes into a query.
    pub expr: String,
    /// What a failing row does.
    pub action: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileShape {
    dataset: String,
    checks: Vec<CheckShape>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckShape {
    name: String,
    expr: String,
    action: String,
}

fn invalid(file: &str, problem: impl Into<String>) -> ApiError {
    let problem = problem.into();
    ApiError::invalid_fields(
        format!("The checks in `{file}` cannot be used."),
        vec![FieldProblem {
            field: file.to_owned(),
            problem,
        }],
    )
    .with_class(DEFINITION_INVALID, None)
}

fn unsupported(file: &str, check: &str, action: &str) -> ApiError {
    ApiError::invalid_fields(
        "A data check has an action that cannot be carried out yet.".to_owned(),
        vec![FieldProblem {
            field: file.to_owned(),
            problem: format!(
                "Check `{check}` has the action `{action}`; only `{WARN}` can be carried out."
            ),
        }],
    )
    .with_class(crate::CHECK_ACTION_UNSUPPORTED, None)
}

/// Whether `path` is a file of checks.
fn is_checks(path: &str) -> bool {
    path.strip_prefix("checks/")
        .and_then(|rest| rest.rsplit_once('.'))
        .is_some_and(|(_, kind)| matches!(kind, "yml" | "yaml"))
}

/// The member that a file's `dataset` means: its full name, or the last part of exactly one.
fn member_of<'a>(members: &'a mut [Member], dataset: &str) -> Option<&'a mut Member> {
    if let Some(at) = members.iter().position(|m| m.name == dataset) {
        return members.get_mut(at);
    }
    let mut named = members
        .iter_mut()
        .filter(|m| m.name.rsplit('.').next() == Some(dataset));
    let found = named.next();
    if named.next().is_some() { None } else { found }
}

/// Reads the checks of `files` into the datasets of `members`.
///
/// # Errors
/// `KRISHIV_PIPELINE_DEFINITION_INVALID` for a file that cannot be read, a dataset the graph does not have or that
/// keeps no rows, a check whose expression is not one of the allowed forms or reads a column the dataset does not have;
/// `KRISHIV_PIPELINE_CHECK_ACTION_UNSUPPORTED` for `drop`, `fail` and `quarantine`.
pub(crate) fn attach(files: &Files, members: &mut [Member]) -> Result<(), ApiError> {
    for member in members.iter_mut() {
        member.checks.clear();
    }
    let options = serde_saphyr::options! { with_snippet: false };
    for (path, text) in files.iter().filter(|(path, _)| is_checks(path)) {
        let file: FileShape = serde_saphyr::from_str_with_options(text, options.clone())
            .map_err(|e| invalid(path, format!("Not a file of checks: {e}")))?;
        let member = member_of(members, &file.dataset).ok_or_else(|| {
            invalid(
                path,
                format!(
                    "The graph has no dataset `{}`, or more than one of that name.",
                    file.dataset
                ),
            )
        })?;
        if !member.has_table() {
            return Err(invalid(
                path,
                format!(
                    "`{}` keeps no rows of its own, so it cannot be checked.",
                    file.dataset
                ),
            ));
        }
        let columns: BTreeSet<String> = member
            .columns
            .iter()
            .map(|c| c.name.to_lowercase())
            .collect();
        let mut names: BTreeSet<String> = member.checks.iter().map(|c| c.name.clone()).collect();
        for check in file.checks {
            let name = check.name;
            if name.is_empty()
                || name.len() > MAX_NAME
                || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                return Err(invalid(
                    path,
                    format!("A check's name has 1 to {MAX_NAME} letters, digits and underscores."),
                ));
            }
            if !names.insert(name.clone()) {
                return Err(invalid(
                    path,
                    format!("The dataset has more than one check `{name}`."),
                ));
            }
            if LATER.contains(&check.action.as_str()) {
                return Err(unsupported(path, &name, &check.action));
            }
            if check.action != WARN {
                return Err(invalid(
                    path,
                    format!("Check `{name}` needs `action: {WARN}`."),
                ));
            }
            let read = expr::parse(&check.expr)
                .map_err(|why| invalid(path, format!("The expression of `{name}` {why}.")))?;
            if let Some(unknown) = read.columns.iter().find(|c| !columns.contains(*c)) {
                return Err(invalid(
                    path,
                    format!("Check `{name}` reads `{unknown}`, which the dataset does not have."),
                ));
            }
            member.checks.push(Check {
                name,
                expr: read.sql,
                action: check.action,
            });
        }
        if member.checks.len() > MAX_PER_DATASET {
            return Err(invalid(
                path,
                format!("A dataset has at most {MAX_PER_DATASET} checks."),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
