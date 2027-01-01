// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The kinds of connection that this release has, and the manifest of each: what a form asks for, and what a request
//! to make a connection may say. Both come from [`super::check`], so a client that follows a manifest is not told
//! something else by the check of its request.

use krishiv_platform_api::openapi::{Answer, Doc, page_of, schema};
use krishiv_platform_api::{Audit, Caller, Method, RouteEntry};
use krishiv_platform_types::{ApiError, Page};
use serde::Serialize;
use serde_json::Value;
use utoipa::ToSchema;
use uuid::Uuid;

use super::check::{Manifest, OptionField, OptionKind, Unset, manifests};
use super::routes::WS_USER;
use super::{Connections, store_failed};

const LIST_PATH: &str = "/api/v1/w/{ws}/connectors";
const MANIFEST_PATH: &str = "/api/v1/w/{ws}/connectors/{kind}/manifest";

/// A kind of connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct Connector {
    /// The kind, as a connection names it.
    pub kind: String,
    /// The version of its manifest.
    pub manifest_version: u32,
    /// The ways to load a table that the kind supports.
    pub modes: Vec<String>,
}

/// What a connection of one kind takes.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct ConnectorManifest {
    /// The kind, as a connection names it.
    pub kind: String,
    /// The version of this manifest. It goes up when a client that knows the older one would send something wrong.
    pub manifest_version: u32,
    /// The options, in the order in which a form asks for them.
    pub fields: Vec<ConnectorField>,
    /// The secrets, by slot. A connection names a stored secret for a slot, and never a value.
    pub secrets: Vec<ConnectorSecret>,
    /// The ways to load a table that the kind supports: `full`, `append`, `merge` and `cdc`. Whether one table can be
    /// loaded so also depends on the table and on the engine.
    pub modes: Vec<String>,
    /// The checks that a test of a connection makes, in their order.
    pub checks: Vec<String>,
}

/// One option of a kind.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct ConnectorField {
    /// Its name in `options`.
    pub name: String,
    /// What it holds.
    #[serde(rename = "type")]
    pub field_type: ConnectorFieldType,
    /// Whether a new connection must have it.
    pub required: bool,
    /// What an option that is not given means; `null` when it then means nothing or the option is required.
    #[schema(value_type = Option<Value>)]
    pub default: Option<Value>,
    /// The smallest number.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minimum: Option<i64>,
    /// The largest number.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub maximum: Option<i64>,
    /// The most characters of a text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_length: Option<usize>,
    /// The words of a choice.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub choices: Option<Vec<String>>,
    /// Whether the option always has its default: a request may repeat it, and may not say otherwise.
    pub fixed: bool,
    /// Whether the secrets go somewhere else when this changes. Such a change needs `READ` on every stored secret
    /// that the request does not replace.
    pub moves_secrets: bool,
}

/// What an option holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorFieldType {
    /// The name or the IP address of a server, with no scheme, user or port.
    Host,
    /// One line of text.
    Text,
    /// A whole number.
    Integer,
    /// One of the words in `choices`.
    Choice,
    /// `true` or `false`.
    Boolean,
    /// A list of `host:port` servers, with commas between them.
    Servers,
    /// One or more certificates as PEM text, and nothing else. They are public: an answer shows them.
    Certificates,
    /// The `https` address of a service, with no user, password, query or fragment.
    Url,
}

/// A place for one secret of a kind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ConnectorSecret {
    /// Its name in `secret_refs`.
    pub name: String,
    /// Whether a connection must have a secret here.
    pub required: bool,
}

/// Lists the kinds of connection.
pub static LIST_CONNECTORS: RouteEntry =
    RouteEntry::new(Method::Get, LIST_PATH, WS_USER, Audit::ReadNotRecorded)
        .phase(2)
        .doc(Doc {
            operation_id: "list_connectors",
            summary: "Lists the kinds of connection that this release has, all on one page, in the order of their \
                      names.",
            request: None,
            answers: &[Answer::json(200, "The kinds.", page_of::<Connector>)],
        });

/// Shows the manifest of a kind.
pub static GET_CONNECTOR_MANIFEST: RouteEntry =
    RouteEntry::new(Method::Get, MANIFEST_PATH, WS_USER, Audit::ReadNotRecorded)
        .phase(2)
        .doc(Doc {
            operation_id: "get_connector_manifest",
            summary: "Shows what a connection of one kind takes: its options with their limits and defaults, its \
                      secrets, and what it can do. The check of a new connection follows the same manifest.",
            request: None,
            answers: &[Answer::json(
                200,
                "The manifest.",
                schema::<ConnectorManifest>,
            )],
        });

fn words(of: &[&str]) -> Vec<String> {
    of.iter().map(|&word| word.to_owned()).collect()
}

impl From<&Manifest> for Connector {
    fn from(manifest: &Manifest) -> Self {
        Self {
            kind: manifest.kind.to_owned(),
            manifest_version: manifest.version,
            modes: words(manifest.modes),
        }
    }
}

impl From<&Manifest> for ConnectorManifest {
    fn from(manifest: &Manifest) -> Self {
        Self {
            kind: manifest.kind.to_owned(),
            manifest_version: manifest.version,
            fields: manifest.options.iter().map(ConnectorField::from).collect(),
            secrets: manifest
                .secrets
                .iter()
                .map(|slot| ConnectorSecret {
                    name: slot.name.to_owned(),
                    required: slot.required,
                })
                .collect(),
            modes: words(manifest.modes),
            checks: words(manifest.checks),
        }
    }
}

impl From<&OptionField> for ConnectorField {
    fn from(option: &OptionField) -> Self {
        let mut field = Self {
            name: option.name.to_owned(),
            field_type: ConnectorFieldType::Boolean,
            required: option.unset == Unset::Required,
            default: match option.unset {
                Unset::Required | Unset::Absent => None,
                Unset::Number(number) => Some(number.into()),
                Unset::Word(word) => Some(word.into()),
                Unset::Flag(flag) => Some(flag.into()),
            },
            minimum: None,
            maximum: None,
            max_length: None,
            choices: None,
            fixed: false,
            moves_secrets: option.moves_secret,
        };
        match option.kind {
            OptionKind::Host => {
                field.field_type = ConnectorFieldType::Host;
                field.max_length = Some(super::check::MAX_HOST);
            }
            OptionKind::Text(most) => {
                field.field_type = ConnectorFieldType::Text;
                field.max_length = Some(most);
            }
            OptionKind::Number(least, most) => {
                field.field_type = ConnectorFieldType::Integer;
                field.minimum = Some(least);
                field.maximum = Some(most);
            }
            OptionKind::Choice(choices) => {
                field.field_type = ConnectorFieldType::Choice;
                field.choices = Some(words(choices));
            }
            OptionKind::Flag => {}
            OptionKind::AlwaysOn => field.fixed = true,
            OptionKind::Servers => field.field_type = ConnectorFieldType::Servers,
            OptionKind::Certificates => {
                field.field_type = ConnectorFieldType::Certificates;
                field.max_length = Some(super::check::MAX_CERTIFICATES);
            }
            OptionKind::Url => {
                field.field_type = ConnectorFieldType::Url;
                field.max_length = Some(super::check::MAX_URL);
            }
        }
        field
    }
}

impl Connections {
    /// The kinds of connection, for whoever may see the workspace.
    ///
    /// # Errors
    /// `not_found` for a workspace that is not of the caller's organization, or a store failure.
    pub async fn connectors(
        &self,
        caller: &Caller,
        workspace_id: Uuid,
    ) -> Result<Page<Connector>, ApiError> {
        self.sees(caller, workspace_id).await?;
        let kinds = manifests().iter().map(|&m| Connector::from(m)).collect();
        Ok(Page::last(kinds))
    }

    /// The manifest of a kind, for whoever may see the workspace.
    ///
    /// # Errors
    /// `not_found` for a kind that this release does not have or a workspace that is not of the caller's
    /// organization, or a store failure.
    pub async fn connector_manifest(
        &self,
        caller: &Caller,
        workspace_id: Uuid,
        kind: &str,
    ) -> Result<ConnectorManifest, ApiError> {
        self.sees(caller, workspace_id).await?;
        Manifest::of(kind)
            .map(ConnectorManifest::from)
            .ok_or_else(ApiError::not_found)
    }

    async fn sees(&self, caller: &Caller, workspace_id: Uuid) -> Result<(), ApiError> {
        let tx = self.begin(caller, workspace_id).await?;
        tx.rollback().await.map_err(store_failed)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::check::POSTGRES;
    use super::*;

    fn shown() -> Value {
        serde_json::to_value(ConnectorManifest::from(&POSTGRES)).unwrap_or_default()
    }

    fn field(name: &str) -> Value {
        let fields = shown()["fields"].as_array().cloned().unwrap_or_default();
        fields
            .into_iter()
            .find(|f| f["name"] == name)
            .unwrap_or_default()
    }

    #[test]
    fn a_manifest_says_what_the_check_goes_by() {
        assert_eq!(
            field("port"),
            json!({"name": "port", "type": "integer", "required": false, "default": 5432, "minimum": 1,
                   "maximum": 65535, "fixed": false, "moves_secrets": true})
        );
        assert_eq!(
            field("tls"),
            json!({"name": "tls", "type": "choice", "required": false, "default": "verify-full",
                   "choices": ["verify-full", "verify-ca"], "fixed": false, "moves_secrets": true})
        );
        assert_eq!(
            field("host"),
            json!({"name": "host", "type": "host", "required": true, "default": null, "max_length": 253,
                   "fixed": false, "moves_secrets": true})
        );
        assert_eq!(
            field("tls_ca"),
            json!({"name": "tls_ca", "type": "certificates", "required": false, "default": null,
                   "max_length": 65536, "fixed": false, "moves_secrets": true})
        );
        assert_eq!(field("read.read_only")["fixed"], json!(true));
        assert_eq!(field("read.read_only")["default"], json!(true));
        assert_eq!(field("read.replica_host")["required"], json!(false));
        assert_eq!(field("read.replica_host")["default"], Value::Null);
    }

    #[test]
    fn a_manifest_names_its_secrets_and_what_the_kind_can_do() {
        let shown = shown();
        assert_eq!(shown["kind"], "postgres");
        assert_eq!(shown["manifest_version"], 1);
        assert_eq!(
            shown["secrets"],
            json!([{"name": "password", "required": true},
                   {"name": "replication_password", "required": false}])
        );
        assert_eq!(shown["modes"], json!(["full", "append", "merge", "cdc"]));
        assert_eq!(shown["checks"][0], "reach");
    }

    #[test]
    fn the_kinds_are_in_the_order_of_their_names() {
        let kinds: Vec<_> = manifests().iter().map(|m| m.kind).collect();
        assert!(kinds.is_sorted(), "{kinds:?}");
    }
}
