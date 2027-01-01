// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a job route checks before it saves: the body, the name, the definition and a run's parameters.

use std::collections::BTreeMap;

use krishiv_platform_types::{ApiError, ErrorCode, FieldProblem, has_id_form, names};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{
    KRISHIV_JOB_CYCLE, KRISHIV_JOB_DEFINITION_INVALID, KRISHIV_JOB_LIMIT_EXCEEDED,
    MAX_DEFINITION_BYTES, MAX_NAME_CHARS, MAX_PARAMETERS_BYTES, RESERVED_NAME,
};
use crate::definition::{JobDefinition, Problem};
use crate::errors::{bad_field, internal};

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
fn body_problem(e: &serde_json::Error) -> String {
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
    // A router reads these as path steps, so a job of that name could not be reached by it.
    if name == "." || name == ".." {
        return Err(bad_field("name", "is reserved: choose another"));
    }
    let key = names::name_key(name);
    // `/jobs/fires` is a route of its own, so a job of that name could not be reached by it.
    if key == RESERVED_NAME {
        return Err(bad_field("name", "is reserved: choose another"));
    }
    // A path takes a job's id or its name, and reads the id first.
    if has_id_form(name) {
        return Err(bad_field("name", "has the form of an id: choose another"));
    }
    Ok(key)
}

/// The key to look a path's name up by. `None`, which matches no row, for text with U+0000: the database refuses
/// it and no job's name holds it.
pub(crate) fn path_key(name: &str) -> Option<String> {
    (!name.contains('\0')).then(|| names::name_key(name))
}

/// Refuses parameters over [`MAX_PARAMETERS_BYTES`].
pub(crate) fn parameters_fit(parameters: &BTreeMap<String, String>) -> Result<(), ApiError> {
    if parameters
        .iter()
        .any(|(name, value)| name.contains('\0') || value.contains('\0'))
    {
        return Err(bad_field("parameters", "must not hold a NUL character"));
    }
    let bytes =
        serde_json::to_vec(parameters).map_err(|_| internal("run parameters do not serialize"))?;
    if bytes.len() > MAX_PARAMETERS_BYTES {
        return Err(ApiError::new(
            ErrorCode::QuotaExceeded,
            "A run's parameters are at most 64 KiB, the job's defaults included.",
        )
        .with_class(KRISHIV_JOB_LIMIT_EXCEEDED, None));
    }
    Ok(())
}

/// Whether a key or a string of `value` holds U+0000, which `jsonb` refuses.
fn holds_nul(value: &Value) -> bool {
    match value {
        Value::String(s) => s.contains('\0'),
        Value::Array(items) => items.iter().any(holds_nul),
        Value::Object(map) => map.iter().any(|(k, v)| k.contains('\0') || holds_nul(v)),
        _ => false,
    }
}

/// Why `definition` cannot be saved, by field of the body that carries it.
pub(crate) fn definition_problems(definition: &JobDefinition) -> Vec<FieldProblem> {
    fields_of(&definition.check())
}

/// `problems` as the fields of an error.
fn fields_of(problems: &[Problem]) -> Vec<FieldProblem> {
    problems
        .iter()
        .map(|p| FieldProblem {
            field: format!("/definition{}", p.pointer),
            problem: p.message.clone(),
        })
        .collect()
}

/// The definition as stored JSON with its hash, or why it cannot be saved.
pub(crate) fn checked_definition(definition: &JobDefinition) -> Result<(Value, Vec<u8>), ApiError> {
    let problems = definition.check();
    if !problems.is_empty() {
        let class = if problems.iter().any(|p| p.cycle) {
            KRISHIV_JOB_CYCLE
        } else {
            KRISHIV_JOB_DEFINITION_INVALID
        };
        let fields = fields_of(&problems);
        return Err(
            ApiError::invalid_fields("The job's definition cannot be saved.", fields)
                .with_class(class, None),
        );
    }
    // Every run starts from the defaults, a scheduled one too.
    parameters_fit(&definition.parameters)?;
    definition_json(definition)
}

/// The definition as stored JSON with its hash, without the checks of one that a user writes.
pub(crate) fn definition_json(definition: &JobDefinition) -> Result<(Value, Vec<u8>), ApiError> {
    let bytes = serde_json::to_vec(definition)
        .map_err(|_| internal("a job definition does not serialize"))?;
    if bytes.len() > MAX_DEFINITION_BYTES {
        return Err(ApiError::new(
            ErrorCode::QuotaExceeded,
            "A job's definition is at most 1 MiB.",
        )
        .with_class(KRISHIV_JOB_LIMIT_EXCEEDED, None));
    }
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|_| internal("a job definition does not parse back"))?;
    if holds_nul(&value) {
        return Err(bad_field("definition", "must not hold a NUL character"));
    }
    Ok((value, Sha256::digest(&bytes).to_vec()))
}
