// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The test plug-in's directory: one route that adds or renames a person and puts them in a team.

use axum::Extension;
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::{
    ApiJson, Audit, Caller, Credential, HttpError, Method, RouteEntry, store_error,
};
use krishiv_platform_identity::directory::{By, Directory};
use krishiv_platform_identity::org::NewPerson;
use krishiv_platform_store::Store;
use krishiv_platform_types::{ApiError, AuditAction, AuditRecords, ErrorCode};
use serde::{Deserialize, Serialize};

/// The action of a call that is refused; a change has the platform's own action.
const SYNC: &str = "test_person.sync";

/// A person as the directory has them.
#[derive(Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct TestPerson {
    /// The directory's id.
    external_id: String,
    /// The name.
    name: String,
    /// The address.
    email: String,
    /// The name of their team, which is its external id too.
    team: String,
}

/// `PUT /api/v1/org/test-people`.
pub(crate) static SYNC_PERSON: RouteEntry = RouteEntry::new(
    Method::Put,
    "/api/v1/org/test-people",
    Credential::Needs {
        verb: "manage",
        resource_kind: "organization",
    },
    Audit::Action(SYNC),
)
.doc(Doc {
    operation_id: "sync_test_person",
    summary: "Adds or renames a person of the directory.",
    request: Some(schema::<TestPerson>),
    answers: &[Answer::json(200, "The person.", schema::<TestPerson>)],
});

pub(crate) const ACTION: AuditAction = AuditAction {
    action: SYNC,
    operations: &["sync_test_person"],
    audited_read: false,
    changes: &[],
    records: AuditRecords::EachObject,
};

pub(crate) async fn sync(
    store: &Store,
    caller: Option<Extension<Caller>>,
    recorder: &Recorder,
    body: TestPerson,
) -> Result<ApiJson<TestPerson>, HttpError> {
    let Some(Extension(caller)) = caller else {
        return Err(HttpError(ApiError::new(
            ErrorCode::Unauthenticated,
            "Sign in to continue.",
        )));
    };
    let by = By { recorder, caller };
    let directory = Directory::new(store, "test").map_err(store_error)?;
    let mut tx = store
        .organization(caller.org_id)
        .await
        .map_err(store_error)?;
    let known = directory
        .person(&mut tx, caller.org_id, &body.external_id)
        .await?;
    if let Some(id) = known {
        directory
            .rename_person(&mut tx, by, id, &body.name)
            .await??;
    } else {
        let new = NewPerson {
            name: body.name.clone(),
            email: body.email.clone(),
        };
        let person = directory
            .add_person(&mut tx, by, &new, &body.external_id)
            .await??;
        let team = directory.team(&mut tx, caller.org_id, &body.team).await?;
        let team = match team {
            Some(team) => team,
            None => {
                directory
                    .create_team(&mut tx, by, &body.team, &body.team)
                    .await??
                    .id
            }
        };
        directory.add_member(&mut tx, by, team, person.id).await??;
    }
    tx.commit().await.map_err(store_error)?;
    Ok(ApiJson(body))
}
