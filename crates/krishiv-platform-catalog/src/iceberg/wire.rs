// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The Iceberg REST bodies of `catalog.md` (phase 1, without keys): the shapes and field names of
//! apache/iceberg `open-api/rest-catalog-open-api.yaml` (`CatalogConfig`, `ListNamespacesResponse`,
//! `CreateNamespaceRequest`, `GetNamespaceResponse`, `UpdateNamespacePropertiesRequest` and its response,
//! `ListTablesResponse`, `TableIdentifier`, `ErrorModel`). Field names are kebab-case where the specification's
//! are. The error body adds `krishiv_error_class` and `support_id`.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::iceberg::commit::requirements::Requirement;

/// A namespace as the specification writes it: its levels. Ours have one level.
pub type Namespace = Vec<String>;

/// `GET /v1/config`'s answer (`CatalogConfig`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogConfig {
    /// Properties a client may override.
    pub defaults: BTreeMap<String, String>,
    /// Properties that override the client's: `prefix` here.
    pub overrides: BTreeMap<String, String>,
    /// The operations this server serves, as `"<METHOD> /v1/{prefix}/..."`, so clients do not probe.
    pub endpoints: Vec<String>,
}

/// `GET /v1/{prefix}/namespaces`'s answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListNamespacesResponse {
    /// The token of the next page; absent on the last page.
    #[serde(
        rename = "next-page-token",
        skip_serializing_if = "Option::is_none",
        default
    )]
    pub next_page_token: Option<String>,
    /// The namespaces of this page.
    pub namespaces: Vec<Namespace>,
}

/// `POST /v1/{prefix}/namespaces`'s body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateNamespaceRequest {
    /// The namespace to create.
    pub namespace: Namespace,
    /// Its properties.
    #[serde(default)]
    pub properties: BTreeMap<String, String>,
}

/// The answer of a create and of a load of a namespace (`CreateNamespaceResponse`, `GetNamespaceResponse`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamespaceResponse {
    /// The namespace.
    pub namespace: Namespace,
    /// Its properties.
    pub properties: BTreeMap<String, String>,
}

/// `POST /v1/{prefix}/namespaces/{namespace}/properties`'s body.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UpdateNamespacePropertiesRequest {
    /// Keys to remove.
    #[serde(default)]
    pub removals: Vec<String>,
    /// Keys to set.
    #[serde(default)]
    pub updates: BTreeMap<String, String>,
}

/// The answer of a properties update.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UpdateNamespacePropertiesResponse {
    /// Keys set.
    pub updated: Vec<String>,
    /// Keys removed.
    pub removed: Vec<String>,
    /// Keys asked for removal that were not there.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub missing: Option<Vec<String>>,
}

/// A table's name in a namespace (`TableIdentifier`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableIdentifier {
    /// The namespace.
    pub namespace: Namespace,
    /// The table's name.
    pub name: String,
}

/// `GET /v1/{prefix}/namespaces/{namespace}/tables`'s answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListTablesResponse {
    /// The token of the next page; absent on the last page.
    #[serde(
        rename = "next-page-token",
        skip_serializing_if = "Option::is_none",
        default
    )]
    pub next_page_token: Option<String>,
    /// The tables of this page.
    pub identifiers: Vec<TableIdentifier>,
}

/// `POST /v1/{prefix}/tables/rename`'s body (`RenameTableRequest`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenameTableRequest {
    /// The table now.
    pub source: TableIdentifier,
    /// Its new namespace and name.
    pub destination: TableIdentifier,
}

/// `POST /v1/{prefix}/namespaces/{namespace}/tables`'s body (`CreateTableRequest`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CreateTableRequest {
    /// The table's name.
    pub name: String,
    /// The location; a managed table's must be its folder.
    #[serde(default)]
    pub location: Option<String>,
    /// The schema (Iceberg JSON).
    pub schema: serde_json::Map<String, serde_json::Value>,
    /// The partition spec; absent is unpartitioned.
    #[serde(rename = "partition-spec", default)]
    pub partition_spec: Option<serde_json::Map<String, serde_json::Value>>,
    /// The sort order; absent is unsorted.
    #[serde(rename = "write-order", default)]
    pub write_order: Option<serde_json::Map<String, serde_json::Value>>,
    /// Stage the table: its rows wait for a first commit, and the answer carries no metadata file.
    #[serde(rename = "stage-create", default)]
    pub stage_create: bool,
    /// The table properties.
    #[serde(default)]
    pub properties: BTreeMap<String, String>,
}

/// `POST /v1/{prefix}/namespaces/{namespace}/register`'s body (`RegisterTableRequest`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RegisterTableRequest {
    /// The table's name.
    pub name: String,
    /// The metadata file the table starts from.
    #[serde(rename = "metadata-location")]
    pub metadata_location: String,
    /// Replace a table of the name (Iceberg 1.10.0).
    #[serde(default)]
    pub overwrite: bool,
}

/// `POST /v1/{prefix}/namespaces/{namespace}/tables/{table}`'s body (`CommitTableRequest`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CommitTableRequest {
    /// The table again; when given it is the path's.
    #[serde(default)]
    pub identifier: Option<TableIdentifier>,
    /// What must hold of the stored metadata.
    pub requirements: Vec<Requirement>,
    /// The updates, each read by [`Update::from_value`](crate::iceberg::commit::updates::Update::from_value).
    pub updates: Vec<serde_json::Value>,
}

/// `POST /v1/{prefix}/transactions/commit`'s body (`CommitTransactionRequest`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CommitTransactionRequest {
    /// One commit for each table, each with its `identifier`.
    #[serde(rename = "table-changes")]
    pub table_changes: Vec<CommitTableRequest>,
}

/// The answer to a [`CommitTableRequest`] (`CommitTableResponse`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommitTableResponse {
    /// The table's metadata file now.
    #[serde(rename = "metadata-location")]
    pub metadata_location: String,
    /// What it holds.
    pub metadata: serde_json::Value,
}

/// A table's load answer (`LoadTableResult`).
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct LoadTableResponse {
    /// The table's metadata file; absent for a staged create's answer.
    #[serde(rename = "metadata-location", skip_serializing_if = "Option::is_none")]
    pub metadata_location: Option<String>,
    /// What it holds.
    pub metadata: serde_json::Value,
    /// Settings for the client's file reader: a temporary key and where the store is, or empty.
    pub config: serde_json::Map<String, serde_json::Value>,
}

impl fmt::Debug for LoadTableResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoadTableResponse")
            .field("metadata_location", &self.metadata_location)
            .field("metadata", &self.metadata)
            .field("config", &self.config.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// The answer of `loadCredentials` (`LoadCredentialsResponse`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct LoadCredentialsResponse {
    /// The keys; empty where the store gives none.
    #[serde(rename = "storage-credentials")]
    pub storage_credentials: Vec<StorageCredential>,
}

/// One key and the addresses it is for (`StorageCredential`).
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct StorageCredential {
    /// The key reaches the files whose addresses start with this.
    pub prefix: String,
    /// The settings of the client's file reader, the key in them.
    pub config: serde_json::Map<String, serde_json::Value>,
}

impl fmt::Debug for StorageCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StorageCredential")
            .field("prefix", &self.prefix)
            .field("config", &self.config.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// The specification's error body (`ErrorModel` inside `IcebergErrorResponse`) with our two fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorResponse {
    /// The error.
    pub error: ErrorModel,
}

/// One error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorModel {
    /// A readable message.
    pub message: String,
    /// The exception's name clients map (`NoSuchNamespaceException`, ...).
    #[serde(rename = "type")]
    pub kind: String,
    /// The HTTP status, repeated.
    pub code: u16,
    /// Our error class (`KRISHIV_*` or a Spark class), when the error has one.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub krishiv_error_class: Option<String>,
    /// Facts the caller acts on (a renamed warehouse's new string); left out when empty.
    #[serde(skip_serializing_if = "BTreeMap::is_empty", default)]
    pub details: BTreeMap<String, String>,
    /// The id support finds the request's logs by.
    pub support_id: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_tokens_and_missing_keys_are_left_out_when_absent() -> Result<(), serde_json::Error> {
        let page = ListNamespacesResponse {
            next_page_token: None,
            namespaces: vec![vec!["a".into()]],
        };
        assert_eq!(serde_json::to_string(&page)?, r#"{"namespaces":[["a"]]}"#);
        let page = ListTablesResponse {
            next_page_token: Some("t".into()),
            identifiers: vec![TableIdentifier {
                namespace: vec!["a".into()],
                name: "b".into(),
            }],
        };
        assert_eq!(
            serde_json::to_string(&page)?,
            r#"{"next-page-token":"t","identifiers":[{"namespace":["a"],"name":"b"}]}"#
        );
        let update = UpdateNamespacePropertiesResponse::default();
        assert_eq!(
            serde_json::to_string(&update)?,
            r#"{"updated":[],"removed":[]}"#
        );
        Ok(())
    }

    #[test]
    fn a_request_may_leave_its_maps_out() -> Result<(), serde_json::Error> {
        let create: CreateNamespaceRequest = serde_json::from_str(r#"{"namespace":["a"]}"#)?;
        assert!(create.properties.is_empty());
        let update: UpdateNamespacePropertiesRequest = serde_json::from_str("{}")?;
        assert_eq!(update, UpdateNamespacePropertiesRequest::default());
        Ok(())
    }

    #[test]
    fn the_error_body_has_the_specification_s_shape_and_our_two_fields()
    -> Result<(), serde_json::Error> {
        let body = ErrorResponse {
            error: ErrorModel {
                message: "m".into(),
                kind: "BadRequestException".into(),
                code: 400,
                krishiv_error_class: Some("KRISHIV_NAME_RESERVED".into()),
                details: BTreeMap::new(),
                support_id: "s".into(),
            },
        };
        assert_eq!(
            serde_json::to_string(&body)?,
            r#"{"error":{"message":"m","type":"BadRequestException","code":400,"krishiv_error_class":"KRISHIV_NAME_RESERVED","support_id":"s"}}"#
        );
        Ok(())
    }
}
