// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The organization's declared cost tag keys: `GET /api/v1/org/cost-tags` for anyone of the organization,
//! `PUT /api/v1/org/cost-tags` for an organization admin (the route table asks `manage` on the organization).
//!
//! A `PUT` replaces the whole list, with `If-Match` against its version (without one the last write wins). The
//! rules of a key are [`krishiv_platform_store::cost_tags`]'s; every entry that breaks one is named in the `400`.
//! The list as it is already writes nothing and answers as it is. A change writes the record `cost_tag.declare`
//! with the keys before and after. A key that is taken off the list stays on the objects that have it and stops
//! counting.

use axum::Extension;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::{
    ApiJson, ApiRouter, Audit, Caller, Credential, ETag, HttpError, IfMatch, Method, MountError,
    RouteEntry, VersionField,
};
use krishiv_platform_store::cost_tags::{
    self, Declared, DeclaredKey, MAX_DESCRIPTION_CHARS, MAX_KEY_CHARS, MAX_KEYS, Problem, QUERY_TAG,
};
use krishiv_platform_store::records::audit::{Change, Object, RecordTable};
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::{ApiError, FieldProblem, OrgId, PlatformId};
use serde::{Deserialize, Serialize};

use crate::record::{failed, signed_in};

/// The registry action of a `PUT`.
const DECLARE: &str = "cost_tag.declare";

/// One declared cost tag key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CostTagKey {
    /// The key: a lower case letter, then lower case letters, digits and `_`, at most 32 characters.
    #[schema(pattern = "^[a-z][a-z0-9_]{0,31}$")]
    pub key: String,
    /// What the key is for, at most 200 characters; may be empty.
    #[serde(default)]
    #[schema(max_length = 200)]
    pub description: String,
}

/// The whole list of declared keys, as a `PUT` sends it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CostTagKeys {
    /// The keys, at most 10, each once. Keys that are not in it are no longer declared.
    #[schema(max_items = 10)]
    pub keys: Vec<CostTagKey>,
}

/// The organization's cost tag keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct CostTags {
    /// The declared keys, in the order they were sent.
    pub keys: Vec<CostTagKey>,
    /// The keys that always count, declared or not. They cannot be in `keys`.
    pub built_in: Vec<String>,
    /// Raised by every change; the `ETag`. `0` while nothing was ever declared.
    pub version: i64,
}

/// `GET /api/v1/org/cost-tags`.
pub static COST_TAGS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/org/cost-tags",
    Credential::Needs {
        verb: "use",
        resource_kind: "organization",
    },
    Audit::ReadNotRecorded,
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "get_cost_tags",
    summary: "The cost tag keys the organization declares.",
    request: None,
    answers: &[Answer::json(200, "The keys.", schema::<CostTags>)],
});

/// `PUT /api/v1/org/cost-tags`.
pub static COST_TAGS_PUT: RouteEntry = RouteEntry::new(
    Method::Put,
    "/api/v1/org/cost-tags",
    Credential::Needs {
        verb: "manage",
        resource_kind: "organization",
    },
    Audit::Action(DECLARE),
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "declare_cost_tags",
    summary: "Replaces the list of cost tag keys the organization declares.",
    request: Some(schema::<CostTagKeys>),
    answers: &[Answer::json(200, "The keys.", schema::<CostTags>)],
});

/// The entries of the declared keys.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![&COST_TAGS, &COST_TAGS_PUT]
}

/// Mounts [`entries`] on `router`, answered from `store`.
///
/// # Errors
/// [`MountError`] when an entry is not in the router's table or is mounted already.
pub fn mount<S>(router: ApiRouter<S>, store: &Store) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let (read, write) = (store.clone(), store.clone());
    router
        .mount(
            &COST_TAGS,
            move |who: Option<Extension<Caller>>| async move { get(&read, who).await },
        )?
        .mount(
            &COST_TAGS_PUT,
            move |who: Option<Extension<Caller>>,
                  recorder: Recorder,
                  if_match: IfMatch,
                  ApiJson(body): ApiJson<CostTagKeys>| async move {
                put(&write, who, &recorder, if_match, body).await
            },
        )
}

fn answer(declared: Declared) -> Response {
    let body = CostTags {
        keys: declared
            .keys
            .into_iter()
            .map(|k| CostTagKey {
                key: k.key,
                description: k.description,
            })
            .collect(),
        built_in: vec![QUERY_TAG.to_owned()],
        version: declared.version,
    };
    (ETag(body.version.unsigned_abs()), ApiJson(body)).into_response()
}

/// The `400` that names every entry of the list that breaks a rule.
fn refused(problems: &[Problem]) -> HttpError {
    let problem = |field: String, problem: String| FieldProblem { field, problem };
    let fields = problems
        .iter()
        .map(|p| match p {
            Problem::TooManyKeys => problem("keys".to_owned(), format!("at most {MAX_KEYS} keys")),
            Problem::KeyForm(at) => problem(
                format!("keys[{at}].key"),
                format!(
                    "a lower case letter, then lower case letters, digits and _, at most {MAX_KEY_CHARS} characters"
                ),
            ),
            Problem::KeyReserved(at) => problem(
                format!("keys[{at}].key"),
                "a reserved key, which cannot be declared".to_owned(),
            ),
            Problem::KeyTwice(at) => problem(
                format!("keys[{at}].key"),
                "in the list more than once".to_owned(),
            ),
            Problem::Description(at) => problem(
                format!("keys[{at}].description"),
                format!("at most {MAX_DESCRIPTION_CHARS} characters, no control or text direction characters"),
            ),
            Problem::NotDeclared(key) | Problem::Value(key) => {
                problem(key.clone(), "not a cost tag".to_owned())
            }
        })
        .collect();
    HttpError(ApiError::invalid_fields(
        "The list of cost tag keys is not valid.",
        fields,
    ))
}

/// `GET /api/v1/org/cost-tags`.
async fn get(store: &Store, who: Option<Extension<Caller>>) -> Result<Response, HttpError> {
    let caller = signed_in(who)?;
    let mut tx = store.organization(caller.org_id).await.map_err(failed)?;
    let declared = cost_tags::declared(&mut tx, caller.org_id)
        .await
        .map_err(failed)?;
    tx.rollback().await.map_err(failed)?;
    Ok(answer(declared))
}

/// `PUT /api/v1/org/cost-tags`.
async fn put(
    store: &Store,
    who: Option<Extension<Caller>>,
    recorder: &Recorder,
    if_match: IfMatch,
    body: CostTagKeys,
) -> Result<Response, HttpError> {
    let caller = signed_in(who)?;
    let keys: Vec<DeclaredKey> = body
        .keys
        .into_iter()
        .map(|k| DeclaredKey {
            key: k.key,
            description: k.description,
        })
        .collect();
    cost_tags::check_keys(&keys).map_err(|p| refused(&p))?;
    let tx = store.organization(caller.org_id).await.map_err(failed)?;
    let org = OrgId::from_uuid(caller.org_id).to_string();
    let mut attempt = Attempt::begin(tx).await?;
    let made = put_in(attempt.tx(), recorder, caller, &if_match, keys).await;
    attempt
        .end(recorder, &COST_TAGS_PUT, &on(&org, &[]), made)
        .await
}

/// The new list, in its transaction. The list as it is already writes nothing.
async fn put_in(
    tx: &mut TenantTx,
    recorder: &Recorder,
    caller: Caller,
    if_match: &IfMatch,
    keys: Vec<DeclaredKey>,
) -> Result<Response, HttpError> {
    let before = cost_tags::declared_for_change(tx, caller.org_id)
        .await
        .map_err(failed)?;
    if_match.check(before.version.unsigned_abs())?;
    if before.keys == keys {
        return Ok(answer(before));
    }
    let version = cost_tags::declare(tx, caller.org_id, &keys, caller.principal_id)
        .await
        .map_err(failed)?;
    let after = Declared { keys, version };
    record(tx, recorder, caller, &before, &after).await?;
    Ok(answer(after))
}

/// What a record says it is about: the organization, with what changed.
const fn on<'a>(org: &'a str, changes: &'a [Change<'a>]) -> Changed<'a> {
    Changed {
        table: RecordTable::Organization,
        object: Object {
            kind: "organization",
            id: Some(org),
            name: None,
        },
        changes,
        details: &[],
        compute_id: None,
    }
}

/// Writes the change's record, in its transaction.
async fn record(
    tx: &mut TenantTx,
    recorder: &Recorder,
    caller: Caller,
    before: &Declared,
    after: &Declared,
) -> Result<(), HttpError> {
    let org = OrgId::from_uuid(caller.org_id).to_string();
    let text = |declared: &Declared| {
        serde_json::to_string(&declared.keys)
            .map_err(|e| StoreError::from(sqlx::Error::Encode(Box::new(e))))
    };
    let (old, new) = (text(before).map_err(failed)?, text(after).map_err(failed)?);
    let changes = [Change {
        field: "keys",
        before: Some(&old),
        after: Some(&new),
        secret: false,
    }];
    recorder
        .record(tx, &COST_TAGS_PUT, &on(&org, &changes))
        .await
}
