// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `POST /api/v1/w/{ws}/job-definitions/check`: what a job definition itself gets wrong, without saving it. What only a save can tell (a followed job or a volume
//! that the caller cannot read) is not checked.

use axum::Extension;
use axum::body::Bytes;
use axum::extract::Path;
use axum::response::IntoResponse;
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::{
    ApiJson, ApiRouter, Audit, Caller, HttpError, Method, MountError, RouteEntry,
};
use krishiv_platform_types::{ApiError, FieldProblem};
use serde::{Deserialize, Serialize};

use crate::definition::JobDefinition;
use crate::jobs::{
    WORKSPACE_USE, checked_definition, definition_problems, object_body, signed_in, workspace_of,
};

/// `POST /api/v1/w/{ws}/job-definitions/check`. It changes nothing, so it leaves no audit record.
pub static CHECK_JOB_DEFINITION: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/job-definitions/check",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "check_job_definition",
    summary: "Checks a job definition as a save does, and saves nothing. The jobs and volumes it names are not looked \
              up. A body that is not a definition, and one over a size limit, are refused as a save refuses them.",
    request: Some(schema::<CheckDefinition>),
    answers: &[Answer::json(
        200,
        "The definition's problems; none when it can be saved.",
        schema::<DefinitionProblems>,
    )],
});

/// `POST /job-definitions/check`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckDefinition {
    /// The definition to check.
    #[schema(value_type = Object)]
    pub definition: JobDefinition,
}

/// The answer of [`CHECK_JOB_DEFINITION`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct DefinitionProblems {
    /// Every problem, each with its field's JSON pointer in the body (`/definition/tasks/0/key`). Empty when the
    /// definition can be saved.
    pub problems: Vec<FieldProblem>,
}

/// Every route of this file.
#[must_use]
pub fn check_entries() -> Vec<&'static RouteEntry> {
    vec![&CHECK_JOB_DEFINITION]
}

/// The problems of the definition in `body`.
fn check(body: &[u8]) -> Result<DefinitionProblems, ApiError> {
    let body: CheckDefinition = object_body(body, "a job definition to check")?;
    let problems = definition_problems(&body.definition);
    if problems.is_empty() {
        checked_definition(&body.definition)?;
    }
    Ok(DefinitionProblems { problems })
}

/// Mounts [`check_entries`].
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount_check<S>(router: ApiRouter<S>) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    router.mount(
        &CHECK_JOB_DEFINITION,
        |caller: Option<Extension<Caller>>, Path(ws): Path<String>, body: Bytes| async move {
            signed_in(caller).map_err(HttpError)?;
            workspace_of(&ws).map_err(HttpError)?;
            check(&body)
                .map(|found| ApiJson(found).into_response())
                .map_err(HttpError)
        },
    )
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test fails by panicking")]
mod tests {
    #![expect(clippy::expect_used, reason = "tests")]

    use super::*;

    #[test]
    fn a_definition_without_tasks_is_a_problem_not_an_error() {
        let found = check(br#"{"definition":{"tasks":[]}}"#).expect("the body reads");
        assert!(!found.problems.is_empty());
        assert!(
            found
                .problems
                .iter()
                .all(|p| p.field.starts_with("/definition"))
        );
    }

    #[test]
    fn a_body_that_is_no_definition_is_refused() {
        assert_eq!(check(b"[]").expect_err("an array").status(), 400);
        assert_eq!(
            check(br#"{"definition":{"tasks":[]},"name":"x"}"#)
                .expect_err("an unknown field")
                .status(),
            400
        );
    }
}
