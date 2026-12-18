// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The caller's organization (`tenancy.md` section 7): `GET /api/v1/org` for anyone of it, `PATCH /api/v1/org` (a
//! rename) for an organization admin only.
//!
//! **The name.** An organization's name is a display name, not an identifier: 1 to 100 characters after the
//! surrounding white space is dropped, no control characters (category Cc) and no format characters (Cf: the
//! bidi controls, zero-width characters, soft hyphen and the like, which hide text or reorder what follows in
//! the console), stored as sent (trimmed). `name_key` is its plain lower case (`str::to_lowercase`), **not** the
//! shared fold of `tenancy.md` section 3 rule 3: nothing reads an organization's key yet, and it takes that fold
//! when a reader needs one. No uniqueness: no index asks for it and the host label, not the name, is what a URL
//! carries. A rename to the name the organization has already writes nothing and answers the row as it is.

use axum::Extension;
use axum::extract::{FromRef, State};
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::{ApiJson, ApiRouter, Caller, ETag, HttpError, IfMatch, MountError};
use krishiv_platform_identity::field_schema::MAX_ORG_NAME_CHARS;
use krishiv_platform_identity::tenancy::{ORG, ORG_UPDATE, OrgNamed, Organization};
use krishiv_platform_store::outbox::{self, NewEvent};
use krishiv_platform_store::records::audit::{Change, Object, RecordTable};
use krishiv_platform_store::{Store, TenantTx};
use krishiv_platform_types::{ApiError, FieldProblem, OrgId, PlatformId};
use serde_json::json;
use uuid::Uuid;

use crate::common::{
    caller, denied, is_org_admin, not_found, out_of_range, region, sql_error, store_error,
    time_text,
};

/// The longest organization name, in characters.
pub const MAX_NAME_CHARS: usize = MAX_ORG_NAME_CHARS;

/// Mounts `GET` and `PATCH /api/v1/org` on `router`.
///
/// # Errors
/// [`MountError`] when an entry is not in the router's table or is mounted already.
pub fn mount<S>(router: ApiRouter<S>) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
    Store: FromRef<S>,
{
    router
        .mount(&ORG, get)
        .and_then(|r| r.mount(&ORG_UPDATE, rename))
}

/// Whether `c` is a format character (Unicode category Cf, as of Unicode 16).
fn is_format(c: char) -> bool {
    matches!(
        c,
        '\u{AD}'
            | '\u{600}'..='\u{605}'
            | '\u{61C}'
            | '\u{6DD}'
            | '\u{70F}'
            | '\u{890}'..='\u{891}'
            | '\u{8E2}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{1343F}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0001}'
            | '\u{E0020}'..='\u{E007F}'
    )
}

/// Checks an organization name (module doc) and answers it trimmed with its `name_key`.
///
/// # Errors
/// `400 invalid_request` with the field `name`.
pub fn org_name(name: &str) -> Result<(String, String), ApiError> {
    let trimmed = name.trim();
    let chars = trimmed.chars().count();
    if !(1..=MAX_NAME_CHARS).contains(&chars)
        || trimmed.chars().any(|c| c.is_control() || is_format(c))
    {
        return Err(ApiError::invalid_fields(
            "The organization name is not valid.",
            vec![FieldProblem {
                field: "name".to_owned(),
                problem: format!(
                    "1 to {MAX_NAME_CHARS} characters, no control or format characters"
                ),
            }],
        ));
    }
    Ok((trimmed.to_owned(), trimmed.to_lowercase()))
}

/// An `organizations` row as the API reads it.
struct Row {
    name: String,
    version: i64,
    created_at: i64,
}

async fn read(tx: &mut TenantTx, org_id: Uuid) -> Result<Row, HttpError> {
    sqlx::query_as!(
        Row,
        "SELECT name, version, (extract(epoch FROM created_at) * 1000000)::bigint AS \"created_at!\" \
         FROM organizations WHERE id = $1 AND deleted_at IS NULL",
        org_id,
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(sql_error)?
    .ok_or_else(not_found)
}

async fn answer(tx: &mut TenantTx, org_id: Uuid, row: &Row) -> Result<Response, HttpError> {
    let body = Organization {
        id: OrgId::from_uuid(org_id),
        name: row.name.clone(),
        region: region(tx, org_id).await?,
        version: row.version,
        created_at: time_text(row.created_at)?,
    };
    let version = u64::try_from(row.version).map_err(out_of_range)?;
    Ok((ETag(version), ApiJson(body)).into_response())
}

/// `GET /api/v1/org`.
async fn get(
    State(store): State<Store>,
    who: Option<Extension<Caller>>,
) -> Result<Response, HttpError> {
    let caller = caller(who)?;
    let mut tx = store
        .organization(caller.org_id)
        .await
        .map_err(store_error)?;
    let row = read(&mut tx, caller.org_id).await?;
    let response = answer(&mut tx, caller.org_id, &row).await?;
    tx.rollback().await.map_err(store_error)?;
    Ok(response)
}

/// `PATCH /api/v1/org`: a rename; `organization.renamed` is written with the new version.
async fn rename(
    State(store): State<Store>,
    who: Option<Extension<Caller>>,
    recorder: Recorder,
    if_match: IfMatch,
    ApiJson(body): ApiJson<OrgNamed>,
) -> Result<Response, HttpError> {
    let caller = caller(who)?;
    let (name, key) = org_name(&body.name)?;
    let tx = store
        .organization(caller.org_id)
        .await
        .map_err(store_error)?;
    let org = OrgId::from_uuid(caller.org_id).to_string();
    let mut attempt = Attempt::begin(tx).await?;
    let made = rename_in(attempt.tx(), caller, &if_match, (&name, &key), &recorder).await;
    let on = Changed {
        table: RecordTable::Organization,
        object: Object {
            kind: "organization",
            id: Some(&org),
            name: None,
        },
        changes: &[],
        details: &[],
        compute_id: None,
    };
    attempt.end(&recorder, &ORG_UPDATE, &on, made).await
}

/// The rename, in its transaction. The name it has already changes nothing and leaves no record.
async fn rename_in(
    tx: &mut TenantTx,
    caller: Caller,
    if_match: &IfMatch,
    (name, key): (&str, &str),
    recorder: &Recorder,
) -> Result<Response, HttpError> {
    if !is_org_admin(tx, caller.principal_id).await? {
        return Err(denied("rename the organization"));
    }
    let current = read(tx, caller.org_id).await?;
    let expected = current.version;
    if_match.check(u64::try_from(expected).map_err(out_of_range)?)?;
    if current.name == name {
        return answer(tx, caller.org_id, &current).await;
    }
    let row = sqlx::query_as!(
        Row,
        "UPDATE organizations SET name = $2, name_key = $3, version = version + 1 \
         WHERE id = $1 AND version = $4 \
         RETURNING name, version, (extract(epoch FROM created_at) * 1000000)::bigint AS \"created_at!\"",
        caller.org_id,
        name,
        key,
        expected,
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(sql_error)?
    .ok_or_else(|| HttpError(ApiError::stale_version()))?;
    outbox::append(
        tx,
        &NewEvent {
            id: Uuid::now_v7(),
            kind: "organization.renamed".to_owned(),
            workspace_id: None,
            subject_type: "organization".to_owned(),
            subject_id: caller.org_id,
            seq: row.version,
            actor: json!({ "principal": caller.principal_id.to_string() }).to_string(),
            data: json!({ "name": row.name }).to_string(),
            schema: 1,
        },
    )
    .await
    .map_err(store_error)?;
    let org = OrgId::from_uuid(caller.org_id).to_string();
    recorder
        .record(
            tx,
            &ORG_UPDATE,
            &Changed {
                table: RecordTable::Organization,
                object: Object {
                    kind: "organization",
                    id: Some(&org),
                    name: Some(&row.name),
                },
                changes: &[Change {
                    field: "name",
                    before: Some(&current.name),
                    after: Some(&row.name),
                    secret: false,
                }],
                details: &[],
                compute_id: None,
            },
        )
        .await?;
    answer(tx, caller.org_id, &row).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_trimmed_bounded_and_free_of_control_characters() {
        assert_eq!(
            org_name("  Acme Data  ").ok(),
            Some(("Acme Data".to_owned(), "acme data".to_owned()))
        );
        assert!(org_name(&"é".repeat(MAX_NAME_CHARS)).is_ok());
        assert!(org_name(&"é".repeat(MAX_NAME_CHARS + 1)).is_err());
        assert!(org_name("   ").is_err());
        assert!(org_name("a\u{7}b").is_err());
        for hidden in [
            "\u{200B}",
            "a\u{202E}b",
            "a\u{2066}b",
            "\u{FEFF}x",
            "a\u{AD}b",
        ] {
            assert!(org_name(hidden).is_err(), "{hidden:?}");
        }
        assert!(org_name("Société Générale").is_ok());
    }

    /// What the published schema admits (`field_schema::org_name`) the check takes: every edge character alone and
    /// every inside character between two edge ones.
    #[test]
    fn the_schemas_characters_pass_the_check() {
        use krishiv_platform_identity::field_schema::{ORG_NAME_EDGE, ORG_NAME_INSIDE};
        let all = |set: &'static [(char, char)]| set.iter().flat_map(|&(a, b)| a..=b);
        for c in all(ORG_NAME_EDGE) {
            assert!(org_name(&c.to_string()).is_ok(), "{:04X}", u32::from(c));
        }
        for c in all(ORG_NAME_INSIDE) {
            assert!(org_name(&format!("a{c}a")).is_ok(), "{:04X}", u32::from(c));
        }
    }
}
