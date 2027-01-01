// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `POST /api/v1/w/{ws}/connections/{con}:cdc-script`: the SQL that the source's admin runs before a change stream.
//!
//! It opens no session to the source and records nothing: the script is made from the names in the request and the
//! connection's options.

use axum::Extension;
use axum::extract::Path;
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::operation_routes::{signed_in, workspace_of};
use krishiv_platform_api::{
    ApiJson, ApiRouter, Audit, Caller, HttpError, Method, MountError, RouteEntry,
};
use krishiv_platform_cdc_setup::{Identifier, Ownership, Service, Setup, TableName, script};
use krishiv_platform_types::ApiError;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::connections::routes::{MANAGER, allowed, connection_of};
use crate::connections::store::{self, ConnectionRow};
use crate::connections::{Connections, Need, db_failed, field, store_failed};
use crate::context::store::Tenant;

/// Who makes the publication.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PublicationOwner {
    /// The source's admin, from the script. The stream's role owns nothing on the source.
    #[default]
    Provided,
    /// The platform. The stream's role must own every table.
    Managed,
}

/// Where the source runs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SourceService {
    /// PostgreSQL that the customer runs.
    #[default]
    SelfManaged,
    /// Amazon RDS or Aurora.
    AmazonRds,
    /// Any other service, or one that is not known.
    Other,
}

/// A table of the source, with each name exactly as the source stores it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CdcTable {
    /// Its schema.
    pub schema: String,
    /// Its name.
    pub table: String,
}

/// What the script sets up.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CdcScriptRequest {
    /// The role that follows changes. It is never the role that the connection queries with.
    pub role: String,
    /// The publication's name.
    pub publication_name: String,
    /// The tables to follow: 1 to 1000.
    pub tables: Vec<CdcTable>,
    /// Who makes the publication. `provided` unless given.
    #[serde(default)]
    pub publication: PublicationOwner,
    /// Where the source runs. `self_managed` unless given.
    #[serde(default)]
    pub service: SourceService,
    /// Whether the script makes the role. `true` unless given; `false` when an earlier stream's script made it.
    pub new_role: Option<bool>,
}

/// The script.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct CdcScript {
    /// One transaction. The admin puts a password in it where it says so.
    pub script: String,
}

/// `POST /api/v1/w/{ws}/connections/{con}:cdc-script`. It changes nothing, so it leaves no audit record.
pub(crate) static CDC_SCRIPT: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/connections/{con}:cdc-script",
    MANAGER,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "cdc_setup_script",
    summary: "Writes the SQL that the source's admin runs before a change stream: the role, its grants and the \
              publication. The platform never runs it. Needs MANAGE on the connection.",
    request: Some(schema::<CdcScriptRequest>),
    answers: &[Answer::json(200, "The script.", schema::<CdcScript>)],
});

fn name(field_name: &str, value: &str) -> Result<Identifier, ApiError> {
    Identifier::new(value).map_err(|e| field(field_name, &e.to_string()))
}

/// What `request` sets up on a source with the database `database`, queried as `query_role`.
pub(super) fn setup_of(
    request: &CdcScriptRequest,
    database: &str,
    query_role: &str,
) -> Result<Setup, ApiError> {
    let role =
        Identifier::role(request.role.as_str()).map_err(|e| field("role", &e.to_string()))?;
    if role.as_str() == query_role {
        return Err(field(
            "role",
            "It is not the role that the connection queries with: a role that follows changes may drop any \
             replication slot of the server.",
        ));
    }
    let tables = request
        .tables
        .iter()
        .map(|t| TableName::new(t.schema.as_str(), t.table.as_str()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| field("tables", &e.to_string()))?;
    let publication = name("publication_name", &request.publication_name)?;
    let mut setup =
        Setup::new(role, publication, tables).map_err(|e| field("tables", &e.to_string()))?;
    setup.ownership = match request.publication {
        PublicationOwner::Provided => Ownership::Provided,
        PublicationOwner::Managed => Ownership::Managed {
            database: name("con", database)?,
        },
    };
    setup.service = match request.service {
        SourceService::SelfManaged => Service::SelfManaged,
        SourceService::AmazonRds => Service::AmazonRds,
        SourceService::Other => Service::Other,
    };
    Ok(setup)
}

/// The script for `request`.
fn written(
    request: &CdcScriptRequest,
    database: &str,
    query_role: &str,
) -> Result<CdcScript, ApiError> {
    let setup = setup_of(request, database, query_role)?;
    Ok(CdcScript {
        script: script::setup(&setup, request.new_role.unwrap_or(true)),
    })
}

fn option<'a>(row: &'a ConnectionRow, key: &str) -> &'a str {
    row.options
        .get(key)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
}

impl Connections {
    async fn cdc_script(
        &self,
        caller: &Caller,
        (workspace_id, id): (Uuid, Uuid),
        request: &CdcScriptRequest,
    ) -> Result<CdcScript, ApiError> {
        let mut tx = self.begin(caller, workspace_id).await?;
        let view = self.view(&mut tx, caller, workspace_id).await?;
        let tenant = Tenant {
            org_id: caller.org_id,
            workspace_id,
        };
        let row = store::get(&mut tx, tenant, id)
            .await
            .map_err(db_failed)?
            .ok_or_else(ApiError::not_found)?;
        allowed(view.connection(row.id, row.owner_id, Need::Manage))?;
        tx.rollback().await.map_err(store_failed)?;
        if row.kind != "postgres" {
            return Err(field(
                "con",
                "Only a connection of kind postgres has a change stream.",
            ));
        }
        written(request, option(&row, "database"), option(&row, "user"))
    }
}

/// Mounts the route.
pub(crate) fn mount<S>(
    router: ApiRouter<S>,
    connections: &Connections,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let connections = connections.clone();
    router.mount(
        &CDC_SCRIPT,
        move |caller: Option<Extension<Caller>>,
              Path((ws, con)): Path<(String, String)>,
              ApiJson(request): ApiJson<CdcScriptRequest>| async move {
            let caller = signed_in(caller).map_err(HttpError)?;
            let ws = workspace_of(&ws).map_err(HttpError)?;
            let con = connection_of(&con).map_err(HttpError)?;
            let written = connections.cdc_script(&caller, (ws, con), &request).await;
            written.map(ApiJson).map_err(HttpError)
        },
    )
}

#[cfg(test)]
mod tests {
    #![expect(clippy::expect_used, reason = "tests")]

    use super::*;

    fn asked() -> CdcScriptRequest {
        CdcScriptRequest {
            role: "krishiv_cdc".into(),
            publication_name: "shop".into(),
            tables: vec![CdcTable {
                schema: "public".into(),
                table: "orders".into(),
            }],
            publication: PublicationOwner::Provided,
            service: SourceService::SelfManaged,
            new_role: None,
        }
    }

    #[test]
    fn a_provided_publication_is_in_the_script_with_the_new_role() {
        let script = written(&asked(), "sales", "reader")
            .expect("written")
            .script;
        assert!(script.contains(r#"CREATE ROLE "krishiv_cdc" LOGIN REPLICATION"#));
        assert!(script.contains(r#"CREATE PUBLICATION "shop" FOR TABLE "public"."orders""#));
    }

    #[test]
    fn a_managed_publication_grants_create_on_the_connections_database() {
        let request = CdcScriptRequest {
            publication: PublicationOwner::Managed,
            new_role: Some(false),
            ..asked()
        };
        let script = written(&request, "sales", "reader")
            .expect("written")
            .script;
        assert!(script.contains(r#"GRANT CREATE ON DATABASE "sales""#));
        assert!(!script.contains("CREATE ROLE"));
    }

    #[test]
    fn the_query_role_and_unusable_names_are_refused() {
        for request in [
            CdcScriptRequest {
                role: "reader".into(),
                ..asked()
            },
            CdcScriptRequest {
                publication_name: String::new(),
                ..asked()
            },
            CdcScriptRequest {
                tables: Vec::new(),
                ..asked()
            },
        ] {
            let refused = written(&request, "sales", "reader").expect_err("refused");
            assert_eq!(refused.status(), 400, "{request:?}");
        }
    }

    #[test]
    fn a_role_that_postgres_reads_as_another_is_refused() {
        for role in ["public", "pg_monitor", "pg_read_all_data"] {
            for new_role in [true, false] {
                let request = CdcScriptRequest {
                    role: role.into(),
                    new_role: Some(new_role),
                    ..asked()
                };
                let refused = written(&request, "sales", "reader").expect_err("refused");
                assert_eq!(refused.status(), 400, "{request:?}");
            }
        }
    }
}
