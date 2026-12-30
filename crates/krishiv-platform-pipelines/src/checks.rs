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

#[cfg(test)]
mod tests {
    #![expect(
        clippy::unwrap_used,
        reason = "tests: a failed unwrap is the test failing"
    )]

    use serde_json::json;

    use super::*;

    #[derive(Debug, serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Body {
        #[serde(rename = "size")]
        _size: u8,
    }

    fn refused(body: &[u8]) -> String {
        format!("{:?}", object_body::<Body>(body, "a pipeline").unwrap_err())
    }

    #[test]
    fn a_body_that_does_not_read_is_never_quoted() {
        for body in [
            r#"{"size":"hunter2"}"#,
            r#"{"size":{"key":"hunter2"}}"#,
            r#"{"size":1,"size":"hunter2"}"#,
            // Cut off inside the string; written whole, as the store's `call_sites` test counts the braces of this file.
            r#"{"size":"hunter2"}"#.rsplit_once('"').unwrap().0,
        ] {
            let said = refused(body.as_bytes());
            assert!(said.contains("not a pipeline"), "{said}");
            assert!(!said.contains("hunter2"), "{said}");
        }
        assert!(refused(br#"{"size":"x"}"#).contains("line 1 column"));
    }

    #[test]
    fn a_wrong_field_of_a_body_is_named() {
        assert!(refused(b"{}").contains("missing field `size`"));
        assert!(refused(br#"{"size":1,"width":2}"#).contains("unknown field `width`"));
        assert!(refused(br#"{"size":1,"size":2}"#).contains("duplicate field `size`"));
    }

    #[test]
    fn a_body_is_an_object_and_not_an_array_in_its_order() {
        for body in ["", " ", "[1]", "1", "null", "\"size\""] {
            assert!(refused(body.as_bytes()).contains("a JSON object is needed"));
        }
        assert!(object_body::<Body>(b" \n{\"size\":1}", "a pipeline").is_ok());
    }

    #[test]
    fn a_name_has_a_length_and_never_reads_as_a_path_or_an_id() {
        let id = PersonId::from_uuid(Uuid::from_u128(7)).to_string();
        let long = "é".repeat(MAX_NAME_CHARS + 1);
        for name in ["", "  ", "a\nb", "a\0", ".", "..", &id, &long] {
            assert!(name_key(name).is_err(), "{name:?}");
        }
        for name in ["...", "a.b", "usr_orders", &"é".repeat(MAX_NAME_CHARS)] {
            assert!(name_key(name).is_ok(), "{name:?}");
        }
        assert_eq!(name_key("Orders").unwrap(), name_key("oRDERS").unwrap());
    }

    #[test]
    fn a_path_finds_what_a_save_kept_and_nothing_for_a_nul() {
        assert_eq!(path_key("ORDERS"), Some(name_key("orders").unwrap()));
        assert_eq!(path_key("orders\0"), None);
    }

    #[test]
    fn a_page_token_with_another_key_is_no_place_in_the_list() {
        let id = Uuid::from_u128(7);
        assert_eq!(after_of(&[json!(5), json!(id.to_string())]), Some((5, id)));
        for key in [
            vec![],
            vec![json!(5)],
            vec![json!(5), json!("orders")],
            vec![json!(-1), json!(id.to_string())],
            vec![json!(1.5), json!(id.to_string())],
            vec![json!(i64::MAX), json!(id.to_string())],
            vec![json!(u64::MAX), json!(id.to_string())],
            vec![json!("5"), json!(id.to_string())],
            vec![json!(5), json!(id.to_string()), json!(1)],
        ] {
            assert_eq!(after_of(&key), None, "{key:?}");
        }
    }

    #[test]
    fn a_principal_is_a_person_or_a_service_principal() {
        let id = Uuid::from_u128(7);
        let person = principal(id, None, Some(String::new()));
        assert_eq!((person.kind.as_str(), &person.name), ("person", &None));
        let service = principal(id, Some("service"), Some("etl".to_owned()));
        assert_eq!(service.name.as_deref(), Some("etl"));
        assert_ne!(person.id, service.id);
        for text in [person.id, service.id] {
            assert_eq!(principal_uuid(&text), Some(id), "{text}");
        }
        let workspace = WorkspaceId::from_uuid(id).to_string();
        for text in ["", "orders", &workspace] {
            assert_eq!(principal_uuid(text), None, "{text}");
        }
    }
}
