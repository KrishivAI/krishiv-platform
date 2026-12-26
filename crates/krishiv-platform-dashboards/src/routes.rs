// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The saved query and dashboard routes: list, create, read, change and delete, the kept versions, the difference
//! of two of them and a restore. Both kinds run the same handlers.
//!
//! **Who sees and changes an object.** Its creator holds every verb on it; anyone else needs the verb on the kind in
//! the workspace, which [`HoldsCheck`] answers (until objects are shared one by one, a workspace admin's). Hidden
//! means absent: an object the caller may not read is `404`, in the list as by id; one they may read but not change
//! is `403`. One thing tells that a hidden object exists: its name is taken (`409`), because names are unique in the
//! workspace.
//!
//! **No question while a transaction is open.** [`HoldsCheck`] reads the store on a connection of its own. A request that
//! asked it while it holds one would wait for a second, and enough of them at once would wait for each other. So each
//! handler asks first and then begins its transaction. An object's creator never changes, so the answer holds.
//!
//! **A document this release cannot read** (written by a later one, before a rollback) fails what needs the document.
//! The list, the versions and the delete do not.
//!
//! **A dashboard may start to read only a saved query its author may read.** Otherwise a save would tell whether a
//! hidden name exists. Names the document already had are not asked about again, so a person who may change a shared
//! dashboard can save it.
//!
//! **A restore is a save of an old document.** It passes the same checks, takes `If-Match`, and always makes a
//! version of its own.
//!
//! **Records.** A create, a change, a delete and a restore each leave one audit record in the transaction of the change,
//! and one that is refused in its attempt (a taken name, a stale `If-Match`) leaves its own; a body that does not read
//! is refused before there is an attempt. The check of every route writes the records of the refusals, so a `404` for an
//! object that is there but hidden is marked ([`ApiError::hidden`]); its answer is that of an object that is not there.

use std::fmt::Display;
use std::sync::Arc;

use axum::Extension;
use axum::body::Bytes;
use axum::extract::{Path, RawQuery};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::access::HoldsCheck;
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::idempotency::{self, IdempotentRequest, Reservation, StoredAnswer};
use krishiv_platform_api::openapi::{Answer, Doc, page_of, request_schema, schema};
use krishiv_platform_api::page::{decode, encode, filters_of};
use krishiv_platform_api::statement_start::StatementStarts;
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Audit, Caller, Credential, ETag, HttpError, IfMatch, Method,
    MountError, QueryParam, RouteEntry, VersionField, store_error, time_text,
};
use krishiv_platform_store::records::audit::{Object, RecordTable};
use krishiv_platform_store::{Store, TenantTx};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{
    ApiError, DashboardId, ErrorCode, FieldProblem, Page, PageSize, PageToken, PersonId,
    PlatformId, SavedQueryId, ServicePrincipalId, WorkspaceId,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::api::{
    ObjectAuthor, ObjectDiff, ObjectExport, ObjectPrivilege, ObjectSummary, ObjectVersion,
    RestoreVersion,
};
use crate::diff::diff;
use crate::document::Dashboard;
use crate::kinds::fields_of;
use crate::run::RUN_DASHBOARD;
use crate::saved_query::SavedQuery;
use crate::store::{
    self, Author, Document, Head, ListFilter, ListRow, StoreError, Stored, VersionRow,
};

/// No saved query of that id that the caller may read.
pub const KRISHIV_SAVED_QUERY_NOT_FOUND: &str = "KRISHIV_SAVED_QUERY_NOT_FOUND";
/// No dashboard of that id that the caller may read.
pub const KRISHIV_DASHBOARD_NOT_FOUND: &str = "KRISHIV_DASHBOARD_NOT_FOUND";
/// The object has no kept version of that number.
pub const KRISHIV_OBJECT_VERSION_NOT_FOUND: &str = "KRISHIV_OBJECT_VERSION_NOT_FOUND";
/// The document fails its check; `details` say why.
pub const KRISHIV_OBJECT_DOCUMENT_INVALID: &str = "KRISHIV_OBJECT_DOCUMENT_INVALID";
/// A live object of the kind already has the name.
pub const KRISHIV_OBJECT_NAME_TAKEN: &str = "KRISHIV_OBJECT_NAME_TAKEN";
/// A project declares the object: only a deploy of the project changes or deletes it.
pub const KRISHIV_OBJECT_MANAGED_BY_PROJECT: &str = "KRISHIV_OBJECT_MANAGED_BY_PROJECT";
/// The document reads a saved query that the workspace does not have, or that the caller may not read.
pub const KRISHIV_SAVED_QUERY_REFERENCE_NOT_FOUND: &str = "KRISHIV_SAVED_QUERY_REFERENCE_NOT_FOUND";

/// What the routes on one object need: use of the workspace. Which objects a caller sees is this module's rule.
pub(crate) const WORKSPACE_USE: Credential = Credential::Needs {
    verb: "use",
    resource_kind: "workspace",
};

/// A kind of object as the routes serve it.
pub trait Resource: Document + Clone + PartialEq + Send + Sync + 'static {
    /// Its id type.
    type Id: PlatformId + Display;
    /// The body of a create.
    type Create: DeserializeOwned + Into<(String, Self, Option<String>)> + Send;
    /// The body of a change.
    type Update: DeserializeOwned + Into<(Self, Option<String>)> + Send;
    /// The object as the API answers it.
    type Object: Serialize + From<Parts<Self>> + Send;
    /// A kept version with its document.
    type Version: Serialize + From<(ObjectVersion, Self)> + Send;
    /// The kind in a sentence.
    const LABEL: &'static str;
    /// The path segment of the collection.
    const COLLECTION: &'static str;
    /// The class of a `404`.
    const NOT_FOUND: &'static str;
}

/// What an answer about one object is made of.
#[derive(Debug, Clone)]
pub struct Parts<D> {
    id: String,
    stored: Stored<D>,
    created_by: ObjectAuthor,
    created_at: String,
    updated_at: String,
    privileges: Vec<ObjectPrivilege>,
}

macro_rules! resource {
    (
        $document:ident, id $id:ident, label $label:literal, word $word:literal, plural $plural:literal,
        collection $collection:literal, param $param:literal, not_found $not_found:ident,
        bodies $create:ident $update:ident $object:ident $version:ident,
        entries $module:ident $entries:ident
    ) => {
        #[doc = concat!("`POST /", $collection, "`.")]
        #[derive(Debug, Clone, PartialEq, Deserialize, utoipa::ToSchema)]
        #[serde(deny_unknown_fields)]
        pub struct $create {
            /// `[a-z][a-z0-9_]*`, at most 64 characters, unique among the workspace's objects of the kind. It does
            /// not change: other documents and `krishiv.yaml` name the object by it.
            pub name: String,
            /// The document of version 1.
            pub document: $document,
            /// A note for the version, at most 500 characters.
            #[serde(default)]
            pub note: Option<String>,
        }

        #[doc = concat!("`PATCH /", $collection, "/{", $param, "}`.")]
        #[derive(Debug, Clone, PartialEq, Deserialize, utoipa::ToSchema)]
        #[serde(deny_unknown_fields)]
        pub struct $update {
            /// The new document, whole.
            pub document: $document,
            /// A note for the version, at most 500 characters.
            #[serde(default)]
            pub note: Option<String>,
        }

        #[doc = concat!("A ", $label, " with its current document.")]
        #[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
        pub struct $object {
            /// The id.
            pub id: String,
            /// The name.
            pub name: String,
            /// The current document, in the form a create takes. A later release may hold kinds this one does not
            /// know.
            #[schema(value_type = std::collections::HashMap<String, serde_json::Value>)]
            pub document: $document,
            /// Who made it.
            pub created_by: ObjectAuthor,
            /// When it was created (RFC 3339).
            pub created_at: String,
            /// When it last changed.
            pub updated_at: String,
            /// The version, also the `ETag`; a change, a delete and a restore take it in `If-Match`.
            pub version: u64,
            /// What the caller may do with it.
            pub privileges: Vec<ObjectPrivilege>,
        }

        #[doc = concat!("A kept version of a ", $label, " with its document.")]
        #[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
        pub struct $version {
            /// The number as text.
            pub id: String,
            /// From 1, without gaps.
            pub number: u64,
            /// Who saved it.
            pub author: ObjectAuthor,
            /// When (RFC 3339).
            pub saved_at: String,
            /// The note given with the save.
            pub note: Option<String>,
            /// The document of this version.
            #[schema(value_type = std::collections::HashMap<String, serde_json::Value>)]
            pub document: $document,
        }

        impl From<$create> for (String, $document, Option<String>) {
            fn from(body: $create) -> Self {
                (body.name, body.document, body.note)
            }
        }

        impl From<$update> for ($document, Option<String>) {
            fn from(body: $update) -> Self {
                (body.document, body.note)
            }
        }

        impl From<Parts<$document>> for $object {
            fn from(parts: Parts<$document>) -> Self {
                Self {
                    id: parts.id,
                    name: parts.stored.name,
                    document: parts.stored.document,
                    created_by: parts.created_by,
                    created_at: parts.created_at,
                    updated_at: parts.updated_at,
                    version: parts.stored.version,
                    privileges: parts.privileges,
                }
            }
        }

        impl From<(ObjectVersion, $document)> for $version {
            fn from((version, document): (ObjectVersion, $document)) -> Self {
                Self {
                    id: version.id,
                    number: version.number,
                    author: version.author,
                    saved_at: version.saved_at,
                    note: version.note,
                    document,
                }
            }
        }

        impl Resource for $document {
            type Id = $id;
            type Create = $create;
            type Update = $update;
            type Object = $object;
            type Version = $version;
            const LABEL: &'static str = $label;
            const COLLECTION: &'static str = $collection;
            const NOT_FOUND: &'static str = $not_found;
        }

        #[doc = concat!("The route entries of `/", $collection, "`.")]
        pub mod $module {
            use super::*;

            /// The list.
            pub static LIST: RouteEntry = RouteEntry::new(
                Method::Get,
                concat!("/api/v1/w/{ws}/", $collection),
                WORKSPACE_USE,
                Audit::ReadNotRecorded,
            )
            .phase(2)
            .lists(&["name", "id"])
            .query(&[
                QueryParam::one_of("created_by", "`me`: only the caller's own.", &["me"]),
                QueryParam::optional("name", "Only the one of this name."),
            ])
            .doc(Doc {
                operation_id: concat!("list_", $plural),
                summary: concat!("The workspace's ", $label, " objects the caller may read, by name, without their documents."),
                request: None,
                answers: &[Answer::json(200, "One page.", page_of::<ObjectSummary>)],
            });

            /// The create.
            pub static CREATE: RouteEntry = RouteEntry::new(
                Method::Post,
                concat!("/api/v1/w/{ws}/", $collection),
                Credential::Needs {
                    verb: "create",
                    resource_kind: $word,
                },
                Audit::Action(concat!($word, ".create")),
            )
            .phase(2)
            .versioned(VersionField::Version)
            .doc(Doc {
                operation_id: concat!("create_", $word),
                summary: concat!("Creates a ", $label, " and its version 1. A name in use is `409`."),
                request: Some(request_schema::<$create>),
                answers: &[Answer::json(201, concat!("The ", $label, "."), schema::<$object>)],
            });

            /// The read.
            pub static GET: RouteEntry = RouteEntry::new(
                Method::Get,
                concat!("/api/v1/w/{ws}/", $collection, "/{", $param, "}"),
                WORKSPACE_USE,
                Audit::ReadNotRecorded,
            )
            .phase(2)
            .versioned(VersionField::Version)
            .doc(Doc {
                operation_id: concat!("get_", $word),
                summary: concat!("One ", $label, " with its current document. `ETag` is the `version`."),
                request: None,
                answers: &[Answer::json(200, concat!("The ", $label, "."), schema::<$object>)],
            });

            /// The object as a `krishiv.yaml` project writes it.
            pub static EXPORT: RouteEntry = RouteEntry::new(
                Method::Get,
                concat!("/api/v1/w/{ws}/", $collection, "/{", $param, "}/export"),
                WORKSPACE_USE,
                Audit::ReadNotRecorded,
            )
            .phase(2)
            .doc(Doc {
                operation_id: concat!("export_", $word),
                summary: concat!(
                    "One ",
                    $label,
                    " as a `krishiv.yaml` project writes it: its address and its spec."
                ),
                request: None,
                answers: &[Answer::json(
                    200,
                    "The address and the spec.",
                    schema::<ObjectExport>,
                )],
            });

            /// The change.
            pub static UPDATE: RouteEntry = RouteEntry::new(
                Method::Patch,
                concat!("/api/v1/w/{ws}/", $collection, "/{", $param, "}"),
                WORKSPACE_USE,
                Audit::Action(concat!($word, ".update")),
            )
            .phase(2)
            .versioned(VersionField::Version)
            .doc(Doc {
                operation_id: concat!("update_", $word),
                summary: "Saves a new document, whole, and keeps a version of it: in place of the newest kept \
                          version when the same person made that one and it was first written less than a minute \
                          ago, else as a new one. `If-Match` takes the `version` (stale: `412`). An object that a \
                          project declares is `409`.",
                request: Some(request_schema::<$update>),
                answers: &[Answer::json(200, concat!("The ", $label, "."), schema::<$object>)],
            });

            /// The delete.
            pub static DELETE: RouteEntry = RouteEntry::new(
                Method::Delete,
                concat!("/api/v1/w/{ws}/", $collection, "/{", $param, "}"),
                WORKSPACE_USE,
                Audit::Action(concat!($word, ".delete")),
            )
            .phase(2)
            .versioned(VersionField::Version)
            .doc(Doc {
                operation_id: concat!("delete_", $word),
                summary: concat!("Deletes a ", $label, "; its name is free at once. `If-Match` takes the `version`. One that a project declares is `409`."),
                request: None,
                answers: &[Answer::empty(204, "Deleted.")],
            });

            /// The kept versions.
            pub static VERSIONS: RouteEntry = RouteEntry::new(
                Method::Get,
                concat!("/api/v1/w/{ws}/", $collection, "/{", $param, "}/versions"),
                WORKSPACE_USE,
                Audit::ReadNotRecorded,
            )
            .phase(2)
            .lists(&["number, newest first", "id"])
            .doc(Doc {
                operation_id: concat!("list_", $word, "_versions"),
                summary: "The kept versions, newest first, without their documents.",
                request: None,
                answers: &[Answer::json(200, "One page of versions.", page_of::<ObjectVersion>)],
            });

            /// One kept version.
            pub static VERSION: RouteEntry = RouteEntry::new(
                Method::Get,
                concat!("/api/v1/w/{ws}/", $collection, "/{", $param, "}/versions/{number}"),
                WORKSPACE_USE,
                Audit::ReadNotRecorded,
            )
            .phase(2)
            .doc(Doc {
                operation_id: concat!("get_", $word, "_version"),
                summary: "One kept version with its document.",
                request: None,
                answers: &[Answer::json(200, "The version.", schema::<$version>)],
            });

            /// The difference of two kept versions.
            pub static DIFF: RouteEntry = RouteEntry::new(
                Method::Get,
                concat!("/api/v1/w/{ws}/", $collection, "/{", $param, "}/diff"),
                WORKSPACE_USE,
                Audit::ReadNotRecorded,
            )
            .phase(2)
            .query(&[
                QueryParam::required("from", "The number of the version to start from."),
                QueryParam::optional("to", "The number of the version to compare with; the newest when absent."),
            ])
            .doc(Doc {
                operation_id: concat!("diff_", $word, "_versions"),
                summary: "What changed from one kept version to another, by path; a text of several lines also line by \
                          line.",
                request: None,
                answers: &[Answer::json(200, "The changes.", schema::<ObjectDiff>)],
            });

            /// The restore.
            pub static RESTORE: RouteEntry = RouteEntry::new(
                Method::Post,
                concat!("/api/v1/w/{ws}/", $collection, "/{", $param, "}:restore"),
                WORKSPACE_USE,
                Audit::Action(concat!($word, ".restore")),
            )
            .phase(2)
            .versioned(VersionField::Version)
            .doc(Doc {
                operation_id: concat!("restore_", $word),
                summary: "Saves a kept version's document as the current one. It always adds a version, so every kept \
                          version stays. `If-Match` takes the `version` (stale: `412`).",
                request: Some(request_schema::<RestoreVersion>),
                answers: &[Answer::json(200, concat!("The ", $label, "."), schema::<$object>)],
            });

            /// Every entry of the kind.
            pub(super) static $entries: Entries = Entries {
                list: &LIST,
                create: &CREATE,
                get: &GET,
                export: &EXPORT,
                update: &UPDATE,
                delete: &DELETE,
                versions: &VERSIONS,
                version: &VERSION,
                diff: &DIFF,
                restore: &RESTORE,
            };
        }
    };
}

resource! {
    SavedQuery, id SavedQueryId, label "saved query", word "saved_query", plural "saved_queries",
    collection "saved-queries", param "saved_query", not_found KRISHIV_SAVED_QUERY_NOT_FOUND,
    bodies CreateSavedQuery UpdateSavedQuery SavedQueryObject SavedQueryVersion,
    entries saved_queries SAVED_QUERIES
}

resource! {
    Dashboard, id DashboardId, label "dashboard", word "dashboard", plural "dashboards",
    collection "dashboards", param "dashboard", not_found KRISHIV_DASHBOARD_NOT_FOUND,
    bodies CreateDashboard UpdateDashboard DashboardObject DashboardVersion,
    entries dashboards DASHBOARDS
}

/// One kind's entries.
struct Entries {
    list: &'static RouteEntry,
    create: &'static RouteEntry,
    get: &'static RouteEntry,
    export: &'static RouteEntry,
    update: &'static RouteEntry,
    delete: &'static RouteEntry,
    versions: &'static RouteEntry,
    version: &'static RouteEntry,
    diff: &'static RouteEntry,
    restore: &'static RouteEntry,
}

impl Entries {
    fn all(&self) -> [&'static RouteEntry; 10] {
        [
            self.list,
            self.create,
            self.get,
            self.export,
            self.update,
            self.delete,
            self.versions,
            self.version,
            self.diff,
            self.restore,
        ]
    }
}

/// The entries [`mount`] serves.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    let mut entries = saved_queries::SAVED_QUERIES.all().to_vec();
    entries.extend(dashboards::DASHBOARDS.all());
    entries.push(&RUN_DASHBOARD);
    entries
}

/// The routes over a store, with the access module's answer to what a caller holds and the start of statements.
#[derive(Clone)]
pub struct Dashboards {
    store: Store,
    holds: Arc<dyn HoldsCheck>,
    pub(crate) starts: Arc<dyn StatementStarts>,
}

impl std::fmt::Debug for Dashboards {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Dashboards").finish_non_exhaustive()
    }
}

/// The list's query.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListQuery {
    pub(crate) page_size: Option<u32>,
    pub(crate) page_token: Option<PageToken>,
    created_by: Option<String>,
    pub(crate) name: Option<String>,
}

impl ListQuery {
    /// Whether the caller asks for their own objects only.
    pub(crate) fn mine(&self) -> Result<bool, ApiError> {
        match self.created_by.as_deref() {
            None => Ok(false),
            Some("me") => Ok(true),
            Some(_) => Err(bad_field("created_by", "is `me`")),
        }
    }
}

/// The versions list's query.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PageQuery {
    pub(crate) page_size: Option<u32>,
    pub(crate) page_token: Option<PageToken>,
}

/// The diff's query.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DiffQuery {
    from: u64,
    to: Option<u64>,
}

pub(crate) fn internal(cause: impl Into<Cause>) -> ApiError {
    ApiError::new(
        ErrorCode::Internal,
        "This did not finish. Try again. If it keeps happening, send the support id to your admin.",
    )
    .with_cause(cause)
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

fn not_found<D: Resource>(id: &str) -> ApiError {
    absent::<D>(ApiError::not_found(), id)
}

/// [`not_found`] for an object that is there and that the caller may not read: the same answer, marked for the record.
fn hidden<D: Resource>(id: &str) -> ApiError {
    absent::<D>(ApiError::hidden(), id)
}

fn absent<D: Resource>(error: ApiError, id: &str) -> ApiError {
    error
        .with_class(D::NOT_FOUND, None)
        .with_cause(Cause::new("object ").length_of(id))
}

fn no_version() -> ApiError {
    ApiError::not_found().with_class(KRISHIV_OBJECT_VERSION_NOT_FOUND, None)
}

/// The object as a project writes it.
pub(crate) fn exported<D: Serialize>(
    kind: &str,
    name: &str,
    document: &D,
) -> Result<ObjectExport, ApiError> {
    Ok(ObjectExport {
        address: format!("{kind}/{name}"),
        spec: fields_of(document).map_err(|error| refused(error.into()))?,
    })
}

/// A store call's refusal as the API answers it.
pub(crate) fn refused(error: StoreError) -> ApiError {
    match error {
        StoreError::Invalid(problem) => {
            let text = problem.to_string();
            ApiError::invalid_fields(
                "The document cannot be saved.",
                vec![FieldProblem {
                    field: "document".to_owned(),
                    problem: text,
                }],
            )
            .with_class(KRISHIV_OBJECT_DOCUMENT_INVALID, None)
        }
        StoreError::Name(_) => bad_field(
            "name",
            "is lower-case letters, digits and `_`, starts with a letter and has at most 64 characters",
        ),
        StoreError::NameTaken(name) => ApiError::new(
            ErrorCode::Conflict,
            format!("The name `{name}` is taken in this workspace."),
        )
        .with_class(KRISHIV_OBJECT_NAME_TAKEN, None),
        StoreError::Stale => ApiError::stale_version(),
        StoreError::Managed(address) => ApiError::new(
            ErrorCode::Conflict,
            format!("A project manages this object as `{address}`. Change it there and deploy."),
        )
        .with_class(KRISHIV_OBJECT_MANAGED_BY_PROJECT, None),
        StoreError::NoSavedQuery(name) => ApiError::invalid_fields(
            format!("There is no saved query `{name}` in this workspace."),
            vec![FieldProblem {
                field: "document".to_owned(),
                problem: format!("reads the saved query `{name}`, which does not exist"),
            }],
        )
        .with_class(KRISHIV_SAVED_QUERY_REFERENCE_NOT_FOUND, None),
        StoreError::Note => bad_field("note", "has at most 500 characters, none of them U+0000"),
        StoreError::Json(_) => internal("a stored document does not read"),
        StoreError::Db(error) => store_error(krishiv_platform_store::StoreError::from(error)),
    }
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
        .ok_or_else(|| ApiError::new(ErrorCode::Unauthenticated, "Sign in to continue."))
}

/// A JSON object body as `T` (serde reads a struct from an array by position too, so that is refused first).
pub(crate) fn object_body<T: DeserializeOwned>(body: &[u8]) -> Result<T, ApiError> {
    if body.trim_ascii_start().first() != Some(&b'{') {
        return Err(ApiError::new(
            ErrorCode::InvalidRequest,
            "The body must be a JSON object.",
        ));
    }
    serde_json::from_slice(body).map_err(|e| {
        ApiError::new(
            ErrorCode::InvalidRequest,
            format!(
                "The body does not read at line {}, column {}.",
                e.line(),
                e.column()
            ),
        )
    })
}

/// A principal's API form; one with no row reads as a person whose name is the id.
pub(crate) fn author(id: Uuid, kind: Option<&str>, name: Option<&str>) -> ObjectAuthor {
    let text = match kind {
        Some("service") => ServicePrincipalId::from_uuid(id).to_string(),
        _ => PersonId::from_uuid(id).to_string(),
    };
    ObjectAuthor {
        kind: kind.unwrap_or("person").to_owned(),
        name: name.unwrap_or(&text).to_owned(),
        id: text,
    }
}

/// The creator of an object.
pub(crate) fn creator(head: &Head) -> ObjectAuthor {
    author(
        head.created_by,
        head.created_by_kind.as_deref(),
        head.created_by_name.as_deref(),
    )
}

fn object_of<D: Resource>(
    stored: Stored<D>,
    head: &Head,
    privileges: Vec<ObjectPrivilege>,
) -> Result<D::Object, ApiError> {
    Ok(D::Object::from(Parts {
        id: D::Id::from_uuid(stored.id).to_string(),
        stored,
        created_by: creator(head),
        created_at: time_text(head.created_micros)?,
        updated_at: time_text(head.updated_micros)?,
        privileges,
    }))
}

fn summary_of<D: Resource>(
    row: &ListRow,
    privileges: Vec<ObjectPrivilege>,
) -> Result<ObjectSummary, ApiError> {
    Ok(ObjectSummary {
        id: D::Id::from_uuid(row.id).to_string(),
        name: row.name.clone(),
        title: row.title.clone(),
        created_by: creator(&row.head),
        created_at: time_text(row.head.created_micros)?,
        updated_at: time_text(row.head.updated_micros)?,
        version: row.version,
        privileges,
    })
}

fn version_of(row: &VersionRow) -> Result<ObjectVersion, ApiError> {
    Ok(ObjectVersion {
        id: row.n.to_string(),
        number: row.n,
        author: author(
            row.author,
            row.author_kind.as_deref(),
            row.author_name.as_deref(),
        ),
        saved_at: time_text(row.at_micros)?,
        note: row.note.clone(),
    })
}

/// What the caller may do with one object of a list: all of it with its own.
pub(crate) fn on_row(
    caller: &Caller,
    head: &Head,
    on_others: &[ObjectPrivilege],
) -> Vec<ObjectPrivilege> {
    if head.created_by == caller.principal_id {
        return ObjectPrivilege::ALL.to_vec();
    }
    on_others.to_vec()
}

/// Cuts `rows` to a page of `size`; whether there are more.
pub(crate) fn cut<T>(rows: &mut Vec<T>, size: u32) -> bool {
    let room = usize::try_from(size).unwrap_or(usize::MAX);
    let more = rows.len() > room;
    rows.truncate(room);
    more
}

pub(crate) fn page<T>(items: Vec<T>, next: Option<PageToken>) -> Page<T> {
    match next {
        Some(token) => Page::with_next(items, token),
        None => Page::last(items),
    }
}

/// An object the caller may read, as decided before the handler's transaction.
pub(crate) struct Readable {
    pub(crate) id: Uuid,
    pub(crate) name: String,
    /// The caller made it.
    pub(crate) own: bool,
}

/// A call that changes or runs an object: who makes it, in which workspace, and what records it.
pub(crate) struct Act<'a> {
    pub(crate) caller: &'a Caller,
    pub(crate) ws: Uuid,
    pub(crate) recorder: &'a Recorder,
    pub(crate) entry: &'static RouteEntry,
}

impl Act<'_> {
    /// Records the change of `object` in its transaction.
    pub(crate) async fn allowed(
        &self,
        tx: &mut TenantTx,
        object: &Changed<'_>,
    ) -> Result<(), ApiError> {
        self.recorder
            .record(tx, self.entry, object)
            .await
            .map_err(|e| e.0)
    }

    /// Ends `attempt` with what the change on `object` made: commits it, or takes it back and records the failure.
    pub(crate) async fn end<T>(
        &self,
        attempt: Attempt,
        object: &Changed<'_>,
        made: Result<T, ApiError>,
    ) -> Result<T, ApiError> {
        attempt
            .end(self.recorder, self.entry, object, made.map_err(HttpError))
            .await
            .map_err(|e| e.0)
    }
}

/// [`recorded_as`] for a kind of document.
pub(crate) fn recorded<'a, D: Resource>(id: Option<&'a str>, name: &'a str) -> Changed<'a> {
    recorded_as(D::KIND.word(), id, name)
}

/// The object a record names. A create that failed made none, so it has no id, and its name is the caller's own text:
/// the record has it only when it is a valid name.
pub(crate) fn recorded_as<'a>(
    kind: &'static str,
    id: Option<&'a str>,
    name: &'a str,
) -> Changed<'a> {
    Changed {
        table: RecordTable::Workspace,
        object: Object {
            kind,
            id,
            name: crate::document::check_name(name).is_ok().then_some(name),
        },
        changes: &[],
        details: &[],
        compute_id: None,
    }
}

/// An object the caller may read, with its document.
pub(crate) struct Found<D> {
    pub(crate) stored: Stored<D>,
    head: Head,
}

impl Dashboards {
    /// Over `store`; `holds` answers whether a caller holds a verb on a kind in a workspace, and `starts` starts the
    /// statements of a run.
    #[must_use]
    pub fn new(store: Store, holds: Arc<dyn HoldsCheck>, starts: Arc<dyn StatementStarts>) -> Self {
        Self {
            store,
            holds,
            starts,
        }
    }

    pub(crate) async fn holds(
        &self,
        caller: &Caller,
        verb: &'static str,
        kind: store::Kind,
        ws: Uuid,
    ) -> Result<bool, ApiError> {
        self.holds_on(caller, verb, kind.word(), ws).await
    }

    /// [`Self::holds`] for a kind by its word.
    pub(crate) async fn holds_on(
        &self,
        caller: &Caller,
        verb: &'static str,
        kind: &'static str,
        ws: Uuid,
    ) -> Result<bool, ApiError> {
        let params = [("ws".to_owned(), WorkspaceId::from_uuid(ws).to_string())];
        self.holds.holds(caller, verb, kind, &params).await
    }

    /// What a caller that reads an object of the kind may do with it; `own` when the caller made it. Asks
    /// [`HoldsCheck`]: not for a caller that holds a transaction.
    pub(crate) async fn privileges(
        &self,
        caller: &Caller,
        kind: &'static str,
        ws: Uuid,
        own: bool,
    ) -> Result<Vec<ObjectPrivilege>, ApiError> {
        if own {
            return Ok(ObjectPrivilege::ALL.to_vec());
        }
        let mut held = vec![ObjectPrivilege::Read];
        for (verb, privilege) in [
            ("write", ObjectPrivilege::Write),
            ("manage", ObjectPrivilege::Manage),
        ] {
            if self.holds_on(caller, verb, kind, ws).await? {
                held.push(privilege);
            }
        }
        Ok(held)
    }

    pub(crate) async fn begin(&self, caller: &Caller, ws: Uuid) -> Result<TenantTx, ApiError> {
        self.store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)
    }

    /// A transaction to make a change in. A failure takes back the change and keeps its record.
    pub(crate) async fn attempt(&self, act: &Act<'_>) -> Result<Attempt, ApiError> {
        Attempt::begin(self.begin(act.caller, act.ws).await?)
            .await
            .map_err(|e| e.0)
    }

    /// The object `{id}`, if the caller may read it. It opens and ends a transaction, and then asks [`HoldsCheck`]: not
    /// for a caller that holds one.
    pub(crate) async fn readable<D: Resource>(
        &self,
        caller: &Caller,
        ws: Uuid,
        text: &str,
    ) -> Result<Readable, ApiError> {
        let missing = || not_found::<D>(text);
        let id = text.parse::<D::Id>().map_err(|_| missing())?.as_uuid();
        let mut tx = self.begin(caller, ws).await?;
        let (name, head) = store::head(&mut tx, D::KIND, (caller.org_id, ws), id)
            .await
            .map_err(refused)?
            .ok_or_else(missing)?;
        tx.rollback().await.map_err(store_error)?;
        let own = head.created_by == caller.principal_id;
        if !own && !self.holds(caller, "read", D::KIND, ws).await? {
            return Err(hidden::<D>(text));
        }
        Ok(Readable { id, name, own })
    }

    /// The object `{id}`, if the caller may read it and holds `verb` on it; asks as [`Self::readable`] does.
    async fn changeable<D: Resource>(
        &self,
        caller: &Caller,
        verb: &'static str,
        ws: Uuid,
        text: &str,
    ) -> Result<Readable, ApiError> {
        let object = self.readable::<D>(caller, ws, text).await?;
        if object.own || self.holds(caller, verb, D::KIND, ws).await? {
            return Ok(object);
        }
        Err(ApiError::new(
            ErrorCode::PermissionDenied,
            format!(
                "Changing this {} needs {} on it.",
                D::LABEL,
                verb.to_uppercase()
            ),
        ))
    }

    /// The document of an object found readable; absent when it was deleted since.
    pub(crate) async fn found<D: Resource>(
        tx: &mut TenantTx,
        at: (Uuid, Uuid),
        object: &Readable,
        text: &str,
    ) -> Result<Found<D>, ApiError> {
        let (stored, head) = store::read::<D>(tx, at, object.id)
            .await
            .map_err(refused)?
            .ok_or_else(|| not_found::<D>(text))?;
        Ok(Found { stored, head })
    }

    /// The caller as the author of a document, and whether they may read every saved query of the workspace; asked
    /// before the transaction. It says nothing of dashboards: only an alert's document names one.
    pub(crate) async fn author(&self, caller: &Caller, ws: Uuid) -> Result<Author, ApiError> {
        let reads_all_queries = self
            .holds(caller, "read", store::Kind::SavedQuery, ws)
            .await?;
        Ok(Author {
            id: caller.principal_id,
            reads_all_queries,
            reads_all_dashboards: false,
        })
    }

    /// As [`Self::author`], asking only for a document that reads a saved query.
    async fn author_of<D: Resource>(
        &self,
        caller: &Caller,
        ws: Uuid,
        document: &D,
    ) -> Result<Author, ApiError> {
        if document.saved_query_names().is_empty() {
            return Ok(caller.principal_id.into());
        }
        self.author(caller, ws).await
    }

    async fn list<D: Resource>(
        &self,
        caller: &Caller,
        ws: Uuid,
        query: &ListQuery,
        raw: Option<&str>,
    ) -> Result<Page<ObjectSummary>, ApiError> {
        let size = PageSize::new(query.page_size)?.get();
        let mine = query.mine()?;
        let filters = filters_of(raw);
        let now = jiff::Timestamp::now();
        let after = match &query.page_token {
            None => None,
            Some(token) => match decode(token, &filters, now)?.as_slice() {
                [Value::String(name)] => Some(name.clone()),
                _ => return Err(bad_field("page_token", "is not valid")),
            },
        };
        let all = !mine && self.holds(caller, "read", D::KIND, ws).await?;
        if query.name.as_deref().is_some_and(|n| n.contains('\0')) {
            return Err(bad_field("name", "cannot hold the character U+0000"));
        }
        // Without `all` the page holds the caller's own only.
        let on_others = self.privileges(caller, D::KIND.word(), ws, !all).await?;
        let filter = ListFilter {
            created_by: (!all).then_some(caller.principal_id),
            name: query.name.as_deref(),
            after: after.as_deref(),
        };
        let mut tx = self.begin(caller, ws).await?;
        let mut rows = store::list(&mut tx, D::KIND, (caller.org_id, ws), filter, size + 1)
            .await
            .map_err(refused)?;
        tx.rollback().await.map_err(store_error)?;
        let more = cut(&mut rows, size);
        let next = rows
            .last()
            .filter(|_| more)
            .map(|last| encode(vec![json!(last.name)], &filters, now));
        let items = rows
            .iter()
            .map(|row| summary_of::<D>(row, on_row(caller, &row.head, &on_others)))
            .collect::<Result<_, _>>()?;
        Ok(page(items, next))
    }

    async fn create<D: Resource>(
        &self,
        act: &Act<'_>,
        body: &[u8],
        reservation: Option<&Reservation>,
    ) -> Result<Response, ApiError> {
        let (caller, ws) = (act.caller, act.ws);
        let (name, document, note): (String, D, Option<String>) =
            object_body::<D::Create>(body)?.into();
        let author = self.author_of(caller, ws, &document).await?;
        let at = (caller.org_id, ws);
        let mut attempt = self.attempt(act).await?;
        let tx = attempt.tx();
        let made = async {
            store::check_create(&name, note.as_deref(), &document).map_err(refused)?;
            let stored = store::create(tx, at, &name, &document, author, note.as_deref())
                .await
                .map_err(refused)?;
            let id = D::Id::from_uuid(stored.id).to_string();
            act.allowed(tx, &recorded::<D>(Some(&id), &name)).await?;
            let location = format!(
                "/api/v1/w/{}/{}/{id}",
                WorkspaceId::from_uuid(ws),
                D::COLLECTION,
            );
            let all = ObjectPrivilege::ALL.to_vec();
            let answer = Self::answer(tx, at, stored, StatusCode::CREATED, all)
                .await?
                .location(location);
            idempotency::store_answer(tx, reservation, &answer).await?;
            Ok(answer)
        }
        .await;
        let answer = act.end(attempt, &recorded::<D>(None, &name), made).await?;
        Ok(answer.into_response())
    }

    /// The object just written, as the answer its transaction keeps for a repeated request.
    async fn answer<D: Resource>(
        tx: &mut TenantTx,
        at: (Uuid, Uuid),
        stored: Stored<D>,
        status: StatusCode,
        privileges: Vec<ObjectPrivilege>,
    ) -> Result<StoredAnswer, ApiError> {
        let (_, head) = store::head(tx, D::KIND, at, stored.id)
            .await
            .map_err(refused)?
            .ok_or_else(|| internal("the object just written is not found"))?;
        let tag = ETag(stored.version).text();
        let object = serde_json::to_value(object_of(stored, &head, privileges)?)
            .map_err(|_| internal("an object does not serialize"))?;
        Ok(StoredAnswer::new(status, object).etag(tag))
    }

    async fn get<D: Resource>(
        &self,
        caller: &Caller,
        ws: Uuid,
        id: &str,
    ) -> Result<Response, ApiError> {
        let object = self.readable::<D>(caller, ws, id).await?;
        let privileges = self
            .privileges(caller, D::KIND.word(), ws, object.own)
            .await?;
        let mut tx = self.begin(caller, ws).await?;
        let found = Self::found::<D>(&mut tx, (caller.org_id, ws), &object, id).await?;
        tx.rollback().await.map_err(store_error)?;
        let tag = ETag(found.stored.version);
        Ok((
            tag,
            ApiJson(object_of(found.stored, &found.head, privileges)?),
        )
            .into_response())
    }

    async fn export<D: Resource>(
        &self,
        caller: &Caller,
        ws: Uuid,
        id: &str,
    ) -> Result<ObjectExport, ApiError> {
        let object = self.readable::<D>(caller, ws, id).await?;
        let mut tx = self.begin(caller, ws).await?;
        let found = Self::found::<D>(&mut tx, (caller.org_id, ws), &object, id).await?;
        tx.rollback().await.map_err(store_error)?;
        let Stored { name, document, .. } = found.stored;
        exported(D::KIND.word(), &name, &document)
    }

    async fn update<D: Resource>(
        &self,
        act: &Act<'_>,
        id: &str,
        if_match: &IfMatch,
        body: &[u8],
    ) -> Result<Response, ApiError> {
        let (caller, ws) = (act.caller, act.ws);
        let (document, note): (D, Option<String>) = object_body::<D::Update>(body)?.into();
        let object = self.changeable::<D>(caller, "write", ws, id).await?;
        let privileges = self
            .privileges(caller, D::KIND.word(), ws, object.own)
            .await?;
        let author = self.author_of(caller, ws, &document).await?;
        let at = (caller.org_id, ws);
        let object_id = D::Id::from_uuid(object.id).to_string();
        let on = recorded::<D>(Some(&object_id), &object.name);
        let mut attempt = self.attempt(act).await?;
        let tx = attempt.tx();
        let made = async {
            store::check_save(note.as_deref(), &document).map_err(refused)?;
            let stored = store::save(
                tx,
                at,
                object.id,
                if_match,
                &document,
                author,
                note.as_deref(),
            )
            .await
            .map_err(refused)?
            .ok_or_else(|| not_found::<D>(id))?;
            act.allowed(tx, &on).await?;
            Self::answer(tx, at, stored, StatusCode::OK, privileges).await
        }
        .await;
        Ok(act.end(attempt, &on, made).await?.into_response())
    }

    async fn delete<D: Resource>(
        &self,
        act: &Act<'_>,
        id: &str,
        if_match: &IfMatch,
    ) -> Result<Response, ApiError> {
        let (caller, ws) = (act.caller, act.ws);
        let object = self.changeable::<D>(caller, "manage", ws, id).await?;
        let object_id = D::Id::from_uuid(object.id).to_string();
        let on = recorded::<D>(Some(&object_id), &object.name);
        let mut attempt = self.attempt(act).await?;
        let tx = attempt.tx();
        let made = async {
            let deleted = store::delete(tx, D::KIND, (caller.org_id, ws), object.id, if_match)
                .await
                .map_err(refused)?;
            if !deleted {
                return Err(not_found::<D>(id));
            }
            act.allowed(tx, &on).await
        }
        .await;
        act.end(attempt, &on, made).await?;
        Ok(StatusCode::NO_CONTENT.into_response())
    }

    async fn versions<D: Resource>(
        &self,
        caller: &Caller,
        ws: Uuid,
        id: &str,
        query: &PageQuery,
        raw: Option<&str>,
    ) -> Result<Page<ObjectVersion>, ApiError> {
        let size = PageSize::new(query.page_size)?.get();
        let filters = filters_of(raw);
        let now = jiff::Timestamp::now();
        let before = match &query.page_token {
            None => None,
            Some(token) => match decode(token, &filters, now)?.as_slice() {
                [Value::Number(n)] => n.as_u64(),
                _ => return Err(bad_field("page_token", "is not valid")),
            },
        };
        let object = self.readable::<D>(caller, ws, id).await?;
        let mut tx = self.begin(caller, ws).await?;
        let mut rows = store::versions(&mut tx, (caller.org_id, ws), object.id, before, size + 1)
            .await
            .map_err(refused)?;
        tx.rollback().await.map_err(store_error)?;
        let more = cut(&mut rows, size);
        let next = rows
            .last()
            .filter(|_| more)
            .map(|last| encode(vec![json!(last.n)], &filters, now));
        let items = rows.iter().map(version_of).collect::<Result<_, _>>()?;
        Ok(page(items, next))
    }

    /// Version `n` of an object the caller may read, with its document as stored.
    async fn kept(
        tx: &mut TenantTx,
        at: (Uuid, Uuid),
        id: Uuid,
        n: u64,
    ) -> Result<(VersionRow, Value), ApiError> {
        store::version(tx, at, id, n)
            .await
            .map_err(refused)?
            .ok_or_else(no_version)
    }

    async fn version<D: Resource>(
        &self,
        caller: &Caller,
        ws: Uuid,
        id: &str,
        number: &str,
    ) -> Result<D::Version, ApiError> {
        let object = self.readable::<D>(caller, ws, id).await?;
        let mut tx = self.begin(caller, ws).await?;
        let n = number.parse().map_err(|_| no_version())?;
        let (row, document) = Self::kept(&mut tx, (caller.org_id, ws), object.id, n).await?;
        tx.rollback().await.map_err(store_error)?;
        let document = serde_json::from_value(document)
            .map_err(|_| internal("a kept document does not read"))?;
        Ok(D::Version::from((version_of(&row)?, document)))
    }

    async fn diff<D: Resource>(
        &self,
        caller: &Caller,
        ws: Uuid,
        id: &str,
        query: &DiffQuery,
    ) -> Result<ObjectDiff, ApiError> {
        let at = (caller.org_id, ws);
        let object = self.readable::<D>(caller, ws, id).await?;
        let mut tx = self.begin(caller, ws).await?;
        let (before, (to, after)) =
            store::version_pair(&mut tx, at, object.id, query.from, query.to)
                .await
                .map_err(refused)?
                .ok_or_else(no_version)?;
        tx.rollback().await.map_err(store_error)?;
        // Two long statements are compared line by line: off the async threads.
        let changes = tokio::task::spawn_blocking(move || diff(&before, &after))
            .await
            .map_err(|_| internal("a diff did not end"))?;
        Ok(ObjectDiff {
            from: query.from,
            to,
            changes,
        })
    }

    async fn restore<D: Resource>(
        &self,
        act: &Act<'_>,
        id: &str,
        if_match: &IfMatch,
        body: &[u8],
        reservation: Option<&Reservation>,
    ) -> Result<Response, ApiError> {
        let (caller, ws) = (act.caller, act.ws);
        let body: RestoreVersion = object_body(body)?;
        let at = (caller.org_id, ws);
        let object = self.changeable::<D>(caller, "write", ws, id).await?;
        let privileges = self
            .privileges(caller, D::KIND.word(), ws, object.own)
            .await?;
        // Asked always: the old document is read in the transaction.
        let author = self.author(caller, ws).await?;
        let object_id = D::Id::from_uuid(object.id).to_string();
        let on = recorded::<D>(Some(&object_id), &object.name);
        let mut attempt = self.attempt(act).await?;
        let tx = attempt.tx();
        let made = async {
            // Locked first: a save within the minute replaces its version's document.
            store::lock_live(tx, D::KIND, at, object.id)
                .await
                .map_err(refused)?
                .ok_or_else(|| not_found::<D>(id))?;
            let (_, document) = Self::kept(tx, at, object.id, body.number).await?;
            let document: D = serde_json::from_value(document)
                .map_err(|_| internal("a kept document does not read"))?;
            let stored = store::restore(
                tx,
                at,
                object.id,
                if_match,
                &document,
                author,
                body.note.as_deref(),
            )
            .await
            .map_err(refused)?
            .ok_or_else(|| not_found::<D>(id))?;
            act.allowed(tx, &on).await?;
            let answer = Self::answer(tx, at, stored, StatusCode::OK, privileges).await?;
            idempotency::store_answer(tx, reservation, &answer).await?;
            Ok(answer)
        }
        .await;
        Ok(act.end(attempt, &on, made).await?.into_response())
    }
}

/// Mounts the saved query and dashboard routes.
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount<S>(router: ApiRouter<S>, api: &Dashboards) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let router = mount_kind::<SavedQuery, S>(router, api, &saved_queries::SAVED_QUERIES)?;
    let router = mount_kind::<Dashboard, S>(router, api, &dashboards::DASHBOARDS)?;
    let api = api.clone();
    router.mount(
        &RUN_DASHBOARD,
        move |caller: Option<Extension<Caller>>,
              recorder: Recorder,
              Path((ws, id)): Path<(String, String)>,
              IdempotentRequest(reservation): IdempotentRequest,
              body: Bytes| async move {
            let caller = signed_in(caller).map_err(HttpError)?;
            let ws = workspace_of(&ws).map_err(HttpError)?;
            api.run(caller, recorder, ws, id, &body, reservation)
                .await
                .map_err(HttpError)
        },
    )
}

fn mount_kind<D, S>(
    router: ApiRouter<S>,
    api: &Dashboards,
    entries: &Entries,
) -> Result<ApiRouter<S>, MountError>
where
    D: Resource,
    S: Clone + Send + Sync + 'static,
{
    type SignedIn = Option<Extension<Caller>>;
    let at = |caller: SignedIn, ws: &str| -> Result<(Caller, Uuid), HttpError> {
        Ok((
            signed_in(caller).map_err(HttpError)?,
            workspace_of(ws).map_err(HttpError)?,
        ))
    };
    let (list, create, get, export, update, delete, versions, version, diff, restore) = (
        api.clone(),
        api.clone(),
        api.clone(),
        api.clone(),
        api.clone(),
        api.clone(),
        api.clone(),
        api.clone(),
        api.clone(),
        api.clone(),
    );
    let (create_entry, update_entry, delete_entry, restore_entry) = (
        entries.create,
        entries.update,
        entries.delete,
        entries.restore,
    );
    router
        .mount(
            entries.list,
            move |caller: SignedIn,
                  Path(ws): Path<String>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(query): ApiQuery<ListQuery>| async move {
                let (caller, ws) = at(caller, &ws)?;
                list.list::<D>(&caller, ws, &query, raw.as_deref())
                    .await
                    .map(ApiJson)
                    .map_err(HttpError)
            },
        )?
        .mount(
            entries.create,
            move |caller: SignedIn,
                  recorder: Recorder,
                  Path(ws): Path<String>,
                  IdempotentRequest(reservation): IdempotentRequest,
                  body: Bytes| async move {
                let (caller, ws) = at(caller, &ws)?;
                let act = Act {
                    caller: &caller,
                    ws,
                    recorder: &recorder,
                    entry: create_entry,
                };
                create
                    .create::<D>(&act, &body, reservation.as_ref())
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            entries.get,
            move |caller: SignedIn, Path((ws, id)): Path<(String, String)>| async move {
                let (caller, ws) = at(caller, &ws)?;
                get.get::<D>(&caller, ws, &id).await.map_err(HttpError)
            },
        )?
        .mount(
            entries.export,
            move |caller: SignedIn, Path((ws, id)): Path<(String, String)>| async move {
                let (caller, ws) = at(caller, &ws)?;
                export
                    .export::<D>(&caller, ws, &id)
                    .await
                    .map(ApiJson)
                    .map_err(HttpError)
            },
        )?
        .mount(
            entries.update,
            move |caller: SignedIn,
                  recorder: Recorder,
                  Path((ws, id)): Path<(String, String)>,
                  if_match: IfMatch,
                  body: Bytes| async move {
                let (caller, ws) = at(caller, &ws)?;
                let act = Act {
                    caller: &caller,
                    ws,
                    recorder: &recorder,
                    entry: update_entry,
                };
                update
                    .update::<D>(&act, &id, &if_match, &body)
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            entries.delete,
            move |caller: SignedIn,
                  recorder: Recorder,
                  Path((ws, id)): Path<(String, String)>,
                  if_match: IfMatch| async move {
                let (caller, ws) = at(caller, &ws)?;
                let act = Act {
                    caller: &caller,
                    ws,
                    recorder: &recorder,
                    entry: delete_entry,
                };
                delete
                    .delete::<D>(&act, &id, &if_match)
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            entries.versions,
            move |caller: SignedIn,
                  Path((ws, id)): Path<(String, String)>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(query): ApiQuery<PageQuery>| async move {
                let (caller, ws) = at(caller, &ws)?;
                versions
                    .versions::<D>(&caller, ws, &id, &query, raw.as_deref())
                    .await
                    .map(ApiJson)
                    .map_err(HttpError)
            },
        )?
        .mount(
            entries.version,
            move |caller: SignedIn,
                  Path((ws, id, number)): Path<(String, String, String)>| async move {
                let (caller, ws) = at(caller, &ws)?;
                version
                    .version::<D>(&caller, ws, &id, &number)
                    .await
                    .map(ApiJson)
                    .map_err(HttpError)
            },
        )?
        .mount(
            entries.diff,
            move |caller: SignedIn,
                  Path((ws, id)): Path<(String, String)>,
                  ApiQuery(query): ApiQuery<DiffQuery>| async move {
                let (caller, ws) = at(caller, &ws)?;
                diff.diff::<D>(&caller, ws, &id, &query)
                    .await
                    .map(ApiJson)
                    .map_err(HttpError)
            },
        )?
        .mount(
            entries.restore,
            move |caller: SignedIn,
                  recorder: Recorder,
                  Path((ws, id)): Path<(String, String)>,
                  IdempotentRequest(reservation): IdempotentRequest,
                  if_match: IfMatch,
                  body: Bytes| async move {
                let (caller, ws) = at(caller, &ws)?;
                let act = Act {
                    caller: &caller,
                    ws,
                    recorder: &recorder,
                    entry: restore_entry,
                };
                restore
                    .restore::<D>(&act, &id, &if_match, &body, reservation.as_ref())
                    .await
                    .map_err(HttpError)
            },
        )
}
