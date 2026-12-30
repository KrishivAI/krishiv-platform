// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The checks of bodies, names, ids and page tokens, and the errors they give.

use axum::Extension;
use krishiv_platform_api::{Caller, store_error};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{
    ApiError, ErrorCode, FieldProblem, PersonId, PlatformId as _, ServicePrincipalId, WorkspaceId,
    has_id_form, names,
};
use serde_json::Value;
use uuid::Uuid;

use crate::api::PipelinePrincipal;

/// The most characters of a pipeline's name, as for a job's.
pub(crate) const MAX_NAME_CHARS: usize = 128;

/// The class of a pipeline that does not exist, or that the caller may not see.
pub const NOT_FOUND: &str = "KRISHIV_PIPELINE_NOT_FOUND";

/// A principal's API form: `sp_…` for a service principal, else `usr_…` (a principal with no row reads as a
/// person, without a name).
pub(crate) fn principal(id: Uuid, kind: Option<&str>, name: Option<String>) -> PipelinePrincipal {
    // A reader shows the id for an absent name, so an empty one is left out.
    let name = name.filter(|name| !name.is_empty());
    match kind {
        Some("service") => PipelinePrincipal {
            kind: "service".to_owned(),
            id: ServicePrincipalId::from_uuid(id).to_string(),
            name,
        },
        other => PipelinePrincipal {
            kind: other.unwrap_or("person").to_owned(),
            id: PersonId::from_uuid(id).to_string(),
            name,
        },
    }
}

pub(crate) fn internal(cause: impl Into<Cause>) -> ApiError {
    ApiError::new(ErrorCode::Internal, "Something went wrong on our side.").with_cause(cause)
}

pub(crate) fn sql_error(error: sqlx::Error) -> ApiError {
    store_error(krishiv_platform_store::StoreError::from(error))
}

pub(crate) fn not_found(pipeline: &str) -> ApiError {
    ApiError::not_found()
        .with_class(NOT_FOUND, None)
        .with_cause(Cause::new("pipeline ").length_of(pipeline))
}

pub(crate) fn bad_field(field: &str, problem: &str) -> ApiError {
    ApiError::invalid_fields(
        format!("`{field}` {problem}."),
        vec![FieldProblem {
            field: field.to_owned(),
            problem: problem.to_owned(),
        }],
    )
}

pub(crate) fn workspace_of(text: &str) -> Result<Uuid, ApiError> {
    text.parse::<WorkspaceId>()
        .map(|ws| ws.as_uuid())
        .map_err(|_| {
            ApiError::not_found().with_cause(Cause::new("not a workspace id: ").length_of(text))
        })
}

pub(crate) fn signed_in(caller: Option<Extension<Caller>>) -> Result<Caller, ApiError> {
    caller
        .map(|Extension(c)| c)
        .ok_or_else(|| ApiError::new(ErrorCode::Unauthenticated, "Sign in first."))
}

/// A JSON object body as `T` (serde decodes a struct from an array by position too, so that is refused first).
pub(crate) fn object_body<T: serde::de::DeserializeOwned>(
    body: &[u8],
    what: &str,
) -> Result<T, ApiError> {
    if body.trim_ascii_start().first() != Some(&b'{') {
        return Err(ApiError::new(
            ErrorCode::InvalidRequest,
            format!("The body is not {what}: a JSON object is needed."),
        ));
    }
    serde_json::from_slice(body).map_err(|e| {
        ApiError::new(
            ErrorCode::InvalidRequest,
            format!("The body is not {what}: {}.", body_problem(&e)),
        )
    })
}

/// What an answer may say of a body that does not read. A type or value error of serde quotes the submitted value,
/// which may be a credential, so only the place is given; a field's name is not a value.
pub(crate) fn body_problem(e: &serde_json::Error) -> String {
    let text = e.to_string();
    let names_a_field = ["missing field ", "unknown field ", "duplicate field "]
        .iter()
        .any(|start| text.starts_with(start));
    if e.is_data() && !names_a_field {
        format!(
            "a value does not fit at line {} column {}",
            e.line(),
            e.column()
        )
    } else {
        text
    }
}

/// A name's key, or the field's refusal.
pub(crate) fn name_key(name: &str) -> Result<String, ApiError> {
    let chars = name.chars().count();
    if name.trim().is_empty() || chars > MAX_NAME_CHARS || name.chars().any(char::is_control) {
        return Err(bad_field(
            "name",
            "is 1 to 128 characters, not only spaces, with no control character",
        ));
    }
    // A router reads these as path steps, so a pipeline of that name could not be reached by it.
    if name == "." || name == ".." {
        return Err(bad_field("name", "is reserved: choose another"));
    }
    let key = names::name_key(name);
    // A path takes a pipeline's id or its name, and reads the id first.
    if has_id_form(name) {
        return Err(bad_field("name", "has the form of an id: choose another"));
    }
    Ok(key)
}

/// The key to look a path's name up by. `None`, which matches no row, for text with U+0000: the database refuses
/// it and no pipeline's name holds it.
pub(crate) fn path_key(name: &str) -> Option<String> {
    (!name.contains('\0')).then(|| names::name_key(name))
}

/// A principal's id in its `usr_` or `sp_` form, as a uuid.
pub(crate) fn principal_uuid(text: &str) -> Option<Uuid> {
    text.parse::<PersonId>()
        .map(|p| p.as_uuid())
        .or_else(|_| text.parse::<ServicePrincipalId>().map(|p| p.as_uuid()))
        .ok()
}

/// The list token's key: the last item's creation time (micros) and id.
pub(crate) fn after_of(key: &[Value]) -> Option<(i64, Uuid)> {
    match key {
        [Value::Number(micros), Value::String(id)] => {
            // A time the database cannot read would be its error, not the token's.
            let micros = micros
                .as_i64()
                .filter(|m| *m >= 0 && jiff::Timestamp::from_microsecond(*m).is_ok())?;
            Some((micros, id.parse().ok()?))
        }
        _ => None,
    }
}
