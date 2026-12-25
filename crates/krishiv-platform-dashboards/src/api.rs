// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The bodies the saved query and dashboard routes share. Each kind's own bodies are in [`crate::routes`].

use std::collections::BTreeMap;

use krishiv_platform_api::openapi::Schemas;
use serde::{Deserialize, Serialize};
use utoipa::openapi::schema::AdditionalProperties;
use utoipa::openapi::{Ref, RefOr, Schema};

use crate::diff::Change;

/// The schema of a request's body `T`, with the forms of a tagged enum closed (`additionalProperties: false`), as
/// serde reads them: a derived schema leaves them open.
///
/// A document is typed in requests only. An answer describes it as an object, because a later release may add a
/// kind of panel or condition, and a client must not fail on one it does not know.
pub(crate) fn request<T: utoipa::ToSchema>(schemas: &mut Schemas) -> RefOr<Schema> {
    let mut all = Vec::new();
    T::schemas(&mut all);
    all.push((T::name().into_owned(), T::schema()));
    for (name, mut schema) in all {
        if let RefOr::T(Schema::OneOf(forms)) = &mut schema {
            for form in &mut forms.items {
                if let RefOr::T(Schema::Object(object)) = form {
                    object.additional_properties =
                        Some(Box::new(AdditionalProperties::FreeForm(false)));
                }
            }
        }
        schemas.add(name, schema);
    }
    RefOr::Ref(Ref::from_schema_name(T::name()))
}

/// Who made an object or saved a version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct ObjectAuthor {
    /// `person`, `service` or `agent`.
    pub kind: String,
    /// `usr_…`, or `sp_…` for a service principal.
    pub id: String,
    /// The display name; the id again when the principal is gone.
    pub name: String,
}

/// What the caller may do with an object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "UPPERCASE")]
pub enum ObjectPrivilege {
    /// Reads it and its versions.
    Read,
    /// Changes and restores it.
    Write,
    /// Deletes it.
    Manage,
}

impl ObjectPrivilege {
    /// What the one who made an object may do with it.
    pub(crate) const ALL: [Self; 3] = [Self::Read, Self::Write, Self::Manage];
}

/// One object in a list, without its document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct ObjectSummary {
    /// The object's id.
    pub id: String,
    /// The name, unique among the workspace's objects of the kind.
    pub name: String,
    /// The document's title.
    pub title: String,
    /// Who made it.
    pub created_by: ObjectAuthor,
    /// When it was created (RFC 3339).
    pub created_at: String,
    /// When it last changed.
    pub updated_at: String,
    /// The current version, also the object's `ETag`.
    pub version: u64,
    /// What the caller may do with it.
    pub privileges: Vec<ObjectPrivilege>,
}

/// One kept version. A save takes the place of the newest version when the same person made that one and it was
/// first written less than a minute ago; any other save, and every restore, adds one. So `number` counts the kept versions, not the saves, and is not the object's `version`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct ObjectVersion {
    /// The number as text: a version is named by it within its object.
    pub id: String,
    /// From 1, without gaps.
    pub number: u64,
    /// Who saved it.
    pub author: ObjectAuthor,
    /// When (RFC 3339).
    pub saved_at: String,
    /// The note given with the save.
    pub note: Option<String>,
}

/// What changed between two kept versions.
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
pub struct ObjectDiff {
    /// The number of the version compared from.
    pub from: u64,
    /// The number of the version compared to; it may be the older one.
    pub to: u64,
    /// The changes; empty when the documents are equal.
    pub changes: Vec<Change>,
}

/// `POST …:restore`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RestoreVersion {
    /// The number of the kept version to go back to.
    pub number: u64,
    /// A note for the new version, at most 500 characters.
    #[serde(default)]
    pub note: Option<String>,
}

/// An object as a `krishiv.yaml` project writes it. Deploying it unchanged changes nothing.
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
pub struct ObjectExport {
    /// `<kind>/<name>`, as the project's deployment names the object.
    pub address: String,
    /// The fields of the object's document.
    #[schema(value_type = std::collections::HashMap<String, serde_json::Value>)]
    pub spec: BTreeMap<String, serde_json::Value>,
}
