// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The five routes of the storage credentials.

use axum::Extension;
use axum::body::Bytes;
use axum::extract::{Path, RawQuery};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::Attempt;
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::idempotency::{self, IdempotentRequest, Reservation, StoredAnswer};
use krishiv_platform_api::openapi::{Answer, Doc, page_of, schema};
use krishiv_platform_api::operation_routes::{no_fields, signed_in, workspace_of};
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Audit, Caller, Credential, ETag, HttpError, IfMatch, Method,
    MountError, RouteEntry, VersionField, page,
};
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{
    ApiError, ErrorCode, Page, PlatformId, StorageCredentialId, WorkspaceId,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use super::check::{self, CheckedCredential, StorageIdentity};
use super::store::{self, CredentialRow};
use super::{
    CredentialNeed, Edits, LocationNeed, OBJECT_IN_USE, Storage, StorageKind, StorageView, allowed,
    changes, object, refused_for, write_failed,
};
use crate::connections::routes::{Asked, ListQuery, changed};
use crate::connections::{ROUND, ROUNDS, Right, db_failed, internal, store_failed};
use crate::context::paging::Paging;
use crate::context::store::{Author, Tenant};

/// A new storage credential.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateStorageCredential {
    /// Its name, unique in the workspace.
    pub name: String,
    /// The cloud of the storage: `aws`.
    pub cloud: String,
    /// The identity that reaches the storage. Never a key.
    pub identity: StorageIdentity,
}

/// Changes to a storage credential. What is not given stays.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateStorageCredential {
    /// The new name.
    #[serde(default)]
    pub name: Option<String>,
    /// Another identity.
    #[serde(default)]
    pub identity: Option<StorageIdentity>,
}

/// A storage credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct StorageCredential {
    /// Its id.
    pub id: StorageCredentialId,
    /// Its name.
    pub name: String,
    /// The cloud of the storage.
    pub cloud: String,
    /// The identity that reaches the storage. Null for a caller without `MANAGE`.
    pub identity: Option<StorageIdentity>,
    /// The id of the principal who owns it.
    pub owner: String,
    /// When it was made.
    #[schema(value_type = String, format = DateTime)]
    pub created_at: String,
    /// Its version, for `If-Match`.
    pub version: u64,
}

const LIST_PATH: &str = "/api/v1/w/{ws}/storage-credentials";
const ONE_PATH: &str = "/api/v1/w/{ws}/storage-credentials/{scr}";
const OBJECT: &str = "storage_credential";
const TAKEN: &str = "The workspace has a storage credential with this name.";

const WS_USER: Credential = Credential::Needs {
    verb: "use",
    resource_kind: "workspace",
};
const USER: Credential = Credential::Needs {
    verb: "use",
    resource_kind: OBJECT,
};
const MANAGER: Credential = Credential::Needs {
    verb: "manage",
    resource_kind: OBJECT,
};

/// Lists the storage credentials.
pub static LIST_STORAGE_CREDENTIALS: RouteEntry =
    RouteEntry::new(Method::Get, LIST_PATH, WS_USER, Audit::ReadNotRecorded)
        .phase(2)
        .lists(&["name", "id"])
        .doc(Doc {
            operation_id: "list_storage_credentials",
            summary: "Lists the storage credentials that the caller may use. A page can hold fewer than asked for, \
                      or none, and still name a next page.",
            request: None,
            answers: &[Answer::json(
                200,
                "The storage credentials.",
                page_of::<StorageCredential>,
            )],
        });

/// Makes a storage credential.
pub static CREATE_STORAGE_CREDENTIAL: RouteEntry = RouteEntry::new(
    Method::Post,
    LIST_PATH,
    WS_USER,
    Audit::Action("storage_credential.create"),
)
.phase(2)
.doc(Doc {
    operation_id: "create_storage_credential",
    summary: "Makes a storage credential: the name of a cloud identity that reaches your own storage. It holds no \
              key. Needs `CREATE STORAGE CREDENTIAL` on the workspace. The platform does not use the identity yet, \
              and does not check that it exists.",
    request: Some(schema::<CreateStorageCredential>),
    answers: &[Answer::json(
        201,
        "The storage credential.",
        schema::<StorageCredential>,
    )],
});

/// Shows a storage credential.
pub static GET_STORAGE_CREDENTIAL: RouteEntry =
    RouteEntry::new(Method::Get, ONE_PATH, USER, Audit::ReadNotRecorded)
        .phase(2)
        .doc(Doc {
            operation_id: "get_storage_credential",
            summary: "Shows a storage credential.",
            request: None,
            answers: &[Answer::json(
                200,
                "The storage credential.",
                schema::<StorageCredential>,
            )],
        });

/// Changes a storage credential.
pub static UPDATE_STORAGE_CREDENTIAL: RouteEntry = RouteEntry::new(
    Method::Patch,
    ONE_PATH,
    MANAGER,
    Audit::Action("storage_credential.update"),
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "update_storage_credential",
    summary: "Changes the name or the identity of a storage credential. A new identity reaches every external \
              location that uses the credential.",
    request: Some(schema::<UpdateStorageCredential>),
    answers: &[Answer::json(
        200,
        "The storage credential.",
        schema::<StorageCredential>,
    )],
});

/// Deletes a storage credential.
pub static DELETE_STORAGE_CREDENTIAL: RouteEntry = RouteEntry::new(
    Method::Delete,
    ONE_PATH,
    MANAGER,
    Audit::Action("storage_credential.delete"),
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "delete_storage_credential",
    summary: "Deletes a storage credential and the grants on it, for good. Refused while an external location uses \
              it; `details` names the ones that the caller may see.",
    request: None,
    answers: &[Answer::empty(204, "It is deleted.")],
});

/// The routes.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![
        &LIST_STORAGE_CREDENTIALS,
        &CREATE_STORAGE_CREDENTIAL,
        &GET_STORAGE_CREDENTIAL,
        &UPDATE_STORAGE_CREDENTIAL,
        &DELETE_STORAGE_CREDENTIAL,
    ]
}

fn id_of(text: &str) -> Result<Uuid, ApiError> {
    text.parse::<StorageCredentialId>()
        .map(|id| id.as_uuid())
        .map_err(|_| ApiError::not_found())
}

fn version_of(row: &CredentialRow) -> Result<u64, ApiError> {
    u64::try_from(row.version).map_err(|_| internal("a stored version is negative".into()))
}

/// The credential as the caller may see it.
fn shown(view: &dyn StorageView, row: CredentialRow) -> Result<StorageCredential, ApiError> {
    let manages = view.credential(row.id, row.owner_id, CredentialNeed::Manage) == Right::Allowed;
    Ok(StorageCredential {
        id: StorageCredentialId::from_uuid(row.id),
        owner: row.owner(),
        version: version_of(&row)?,
        name: row.name,
        cloud: row.cloud,
        identity: manages.then_some(row.identity),
        created_at: row.created_at,
    })
}

fn edits(old: &CredentialRow, new: &CheckedCredential) -> Edits {
    [
        ("name", old.name.clone(), new.name.name.clone()),
        (
            "identity",
            old.identity.role_arn.clone(),
            new.identity.role_arn.clone(),
        ),
    ]
    .into_iter()
    .filter(|(_, before, after)| before != after)
    .collect()
}

impl Storage {
    async fn list_credentials(
        &self,
        caller: &Caller,
        workspace_id: Uuid,
        paging: &Paging,
    ) -> Result<Page<StorageCredential>, ApiError> {
        let mut tx = self.begin(caller, workspace_id).await?;
        let view = self.view(&mut tx, caller, workspace_id).await?;
        let mut after = paging.after.clone();
        let mut rows: Vec<CredentialRow> = Vec::new();
        let mut more = true;
        'rounds: for _ in 0..ROUNDS {
            let round = store::credentials(
                &mut tx,
                Tenant {
                    org_id: caller.org_id,
                    workspace_id,
                },
                after.as_ref(),
                ROUND,
            )
            .await
            .map_err(db_failed)?;
            let last = i64::try_from(round.len()).unwrap_or(i64::MAX) < ROUND;
            for row in round {
                let seen =
                    view.credential(row.id, row.owner_id, CredentialNeed::Use) != Right::Hidden;
                if seen && rows.len() == paging.size {
                    after = rows.last().map(CredentialRow::list_position);
                    break 'rounds;
                }
                after = Some(row.list_position());
                if seen {
                    rows.push(row);
                }
            }
            if last {
                more = false;
                break;
            }
        }
        tx.rollback().await.map_err(store_failed)?;
        let items = rows
            .into_iter()
            .map(|row| shown(view.as_ref(), row))
            .collect::<Result<_, _>>()?;
        Ok(match after.filter(|_| more) {
            Some(next) => Page::with_next(items, paging.token(&next)),
            None => Page::last(items),
        })
    }

    async fn get_credential(
        &self,
        caller: &Caller,
        (workspace_id, id): (Uuid, Uuid),
    ) -> Result<StorageCredential, ApiError> {
        let mut tx = self.begin(caller, workspace_id).await?;
        let view = self.view(&mut tx, caller, workspace_id).await?;
        let row = store::credential(
            &mut tx,
            Tenant {
                org_id: caller.org_id,
                workspace_id,
            },
            id,
        )
        .await
        .map_err(db_failed)?;
        tx.rollback().await.map_err(store_failed)?;
        let row = row
            .filter(|r| view.credential(r.id, r.owner_id, CredentialNeed::Use) != Right::Hidden)
            .ok_or_else(ApiError::not_found)?;
        shown(view.as_ref(), row)
    }

    async fn create_credential(
        &self,
        asked: &Asked<'_>,
        item: CreateStorageCredential,
        reservation: Option<&Reservation>,
    ) -> Result<Response, HttpError> {
        let new = check::credential(&item.name, &item.cloud, item.identity).map_err(HttpError)?;
        let tx = self
            .begin(asked.caller, asked.workspace_id)
            .await
            .map_err(HttpError)?;
        let mut attempt = Attempt::begin(tx).await?;
        let made = self
            .create_credential_in(attempt.tx(), asked, &new, reservation)
            .await;
        let on = changed(object(OBJECT, None, Some(&new.name.name)), &[]);
        let answer = attempt
            .end(asked.recorder, &CREATE_STORAGE_CREDENTIAL, &on, made)
            .await?;
        Ok(answer.into_response())
    }

    async fn create_credential_in(
        &self,
        tx: &mut TenantTx,
        asked: &Asked<'_>,
        new: &CheckedCredential,
        reservation: Option<&Reservation>,
    ) -> Result<StoredAnswer, HttpError> {
        let (caller, workspace_id) = (asked.caller, asked.workspace_id);
        let view = self
            .held_view(tx, caller, workspace_id)
            .await
            .map_err(HttpError)?;
        if !view.may_create_credential() {
            return Err(HttpError(ApiError::new(
                ErrorCode::PermissionDenied,
                "This needs CREATE STORAGE CREDENTIAL on the workspace.",
            )));
        }
        let author = Author {
            org_id: caller.org_id,
            workspace_id,
            principal_id: caller.principal_id,
        };
        let row = store::insert_credential(tx, author, new)
            .await
            .map_err(|e| HttpError(write_failed(e, TAKEN)))?;
        let shown = shown(view.as_ref(), row).map_err(HttpError)?;
        let id = shown.id.to_string();
        let on = changed(object(OBJECT, Some(&id), Some(&shown.name)), &[]);
        asked
            .recorder
            .record(tx, &CREATE_STORAGE_CREDENTIAL, &on)
            .await?;
        let body = serde_json::to_value(&shown)
            .map_err(|_| HttpError(internal("a storage credential is not JSON".into())))?;
        let ws = WorkspaceId::from_uuid(workspace_id);
        let answer = StoredAnswer::new(StatusCode::CREATED, body)
            .location(format!("/api/v1/w/{ws}/storage-credentials/{id}"))
            .etag(ETag(shown.version).text());
        idempotency::store_answer(tx, reservation, &answer)
            .await
            .map_err(HttpError)?;
        Ok(answer)
    }

    /// The credential, locked, for a caller who manages it, at the version that they name.
    async fn locked_credential(
        &self,
        tx: &mut TenantTx,
        asked: &Asked<'_>,
        id: Uuid,
        if_match: &IfMatch,
    ) -> Result<(CredentialRow, Box<dyn StorageView>), HttpError> {
        // The rights are held first and the row second: the order of a grant on the credential.
        let view = self
            .held_view(tx, asked.caller, asked.workspace_id)
            .await
            .map_err(HttpError)?;
        let row = store::lock_credential(tx, asked.tenant(), id)
            .await
            .map_err(|e| HttpError(db_failed(e)))?
            .ok_or_else(|| HttpError(ApiError::not_found()))?;
        allowed(
            view.credential(row.id, row.owner_id, CredentialNeed::Manage),
            "MANAGE on the storage credential",
        )
        .map_err(HttpError)?;
        if_match.check(version_of(&row).map_err(HttpError)?)?;
        Ok((row, view))
    }

    async fn update_credential(
        &self,
        asked: &Asked<'_>,
        id: Uuid,
        item: UpdateStorageCredential,
        if_match: &IfMatch,
    ) -> Result<Response, HttpError> {
        let tx = self
            .begin(asked.caller, asked.workspace_id)
            .await
            .map_err(HttpError)?;
        let mut attempt = Attempt::begin(tx).await?;
        let made = self
            .update_credential_in(attempt.tx(), asked, id, item, if_match)
            .await;
        let id = StorageCredentialId::from_uuid(id).to_string();
        let on = changed(object(OBJECT, Some(&id), None), &[]);
        let shown = attempt
            .end(asked.recorder, &UPDATE_STORAGE_CREDENTIAL, &on, made)
            .await?;
        Ok((ETag(shown.version), ApiJson(shown)).into_response())
    }

    async fn update_credential_in(
        &self,
        tx: &mut TenantTx,
        asked: &Asked<'_>,
        id: Uuid,
        item: UpdateStorageCredential,
        if_match: &IfMatch,
    ) -> Result<StorageCredential, HttpError> {
        let (old, view) = self.locked_credential(tx, asked, id, if_match).await?;
        let name = item.name.as_deref().unwrap_or(&old.name);
        let identity = item.identity.unwrap_or_else(|| old.identity.clone());
        let new = check::credential(name, &old.cloud, identity).map_err(HttpError)?;
        let edits = edits(&old, &new);
        if edits.is_empty() {
            return shown(view.as_ref(), old).map_err(HttpError);
        }
        let row = store::update_credential(tx, asked.tenant(), id, &new)
            .await
            .map_err(|e| HttpError(write_failed(e, TAKEN)))?;
        let id = StorageCredentialId::from_uuid(id).to_string();
        let changes = changes(&edits);
        let on = changed(object(OBJECT, Some(&id), Some(&row.name)), &changes);
        asked
            .recorder
            .record(tx, &UPDATE_STORAGE_CREDENTIAL, &on)
            .await?;
        shown(view.as_ref(), row).map_err(HttpError)
    }

    async fn delete_credential(
        &self,
        asked: &Asked<'_>,
        id: Uuid,
        if_match: &IfMatch,
    ) -> Result<StatusCode, HttpError> {
        let tx = self
            .begin(asked.caller, asked.workspace_id)
            .await
            .map_err(HttpError)?;
        let mut attempt = Attempt::begin(tx).await?;
        let made = self
            .delete_credential_in(attempt.tx(), asked, id, if_match)
            .await;
        let id = StorageCredentialId::from_uuid(id).to_string();
        let on = changed(object(OBJECT, Some(&id), None), &[]);
        attempt
            .end(asked.recorder, &DELETE_STORAGE_CREDENTIAL, &on, made)
            .await?;
        Ok(StatusCode::NO_CONTENT)
    }

    async fn delete_credential_in(
        &self,
        tx: &mut TenantTx,
        asked: &Asked<'_>,
        id: Uuid,
        if_match: &IfMatch,
    ) -> Result<(), HttpError> {
        let (old, view) = self.locked_credential(tx, asked, id, if_match).await?;
        let locations = store::locations_of(tx, asked.tenant(), id)
            .await
            .map_err(|e| HttpError(db_failed(e)))?;
        if !locations.is_empty() {
            let seen = locations
                .iter()
                .filter(|l| view.location(l.id, l.owner_id, LocationNeed::Use) != Right::Hidden)
                .map(|l| l.name.clone())
                .collect();
            let text = "An external location uses this storage credential. Delete the location first, or give it \
                        another credential.";
            let refused = refused_for(
                (OBJECT_IN_USE, text),
                "external_locations",
                seen,
                locations.len(),
            );
            return Err(HttpError(refused));
        }
        let org = asked.caller.org_id;
        self.rights
            .purge(tx, org, asked.workspace_id, StorageKind::Credential, id)
            .await
            .map_err(|e| HttpError(store_failed(e)))?;
        store::delete_credential(tx, asked.tenant(), id)
            .await
            .map_err(|e| HttpError(db_failed(e)))?;
        let id = StorageCredentialId::from_uuid(id).to_string();
        let on = changed(object(OBJECT, Some(&id), Some(&old.name)), &[]);
        asked
            .recorder
            .record(tx, &DELETE_STORAGE_CREDENTIAL, &on)
            .await
    }
}

/// Mounts the five routes.
///
/// # Errors
/// [`MountError`] when a route cannot be mounted.
pub fn mount_storage_credentials<S>(
    router: ApiRouter<S>,
    storage: &Storage,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let [list, create, get, update, delete] = std::array::from_fn(|_| storage.clone());
    router
        .mount(
            &LIST_STORAGE_CREDENTIALS,
            move |caller: Option<Extension<Caller>>,
                  Path(ws): Path<String>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(query): ApiQuery<ListQuery>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                let filters = page::filters_of(raw.as_deref());
                let paging = Paging::new(filters, query.page_size, query.page_token.as_ref())
                    .map_err(HttpError)?;
                let page = list.list_credentials(&caller, ws, &paging).await;
                page.map(ApiJson).map_err(HttpError)
            },
        )?
        .mount(
            &CREATE_STORAGE_CREDENTIAL,
            move |caller: Option<Extension<Caller>>,
                  Path(ws): Path<String>,
                  recorder: Recorder,
                  IdempotentRequest(reservation): IdempotentRequest,
                  ApiJson(item): ApiJson<CreateStorageCredential>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let asked = Asked {
                    caller: &caller,
                    workspace_id: workspace_of(&ws).map_err(HttpError)?,
                    recorder: &recorder,
                };
                create
                    .create_credential(&asked, item, reservation.as_ref())
                    .await
            },
        )?
        .mount(
            &GET_STORAGE_CREDENTIAL,
            move |caller: Option<Extension<Caller>>, Path((ws, id)): Path<(String, String)>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                let id = id_of(&id).map_err(HttpError)?;
                let shown = get
                    .get_credential(&caller, (ws, id))
                    .await
                    .map_err(HttpError)?;
                Ok::<_, HttpError>((ETag(shown.version), ApiJson(shown)))
            },
        )?
        .mount(
            &UPDATE_STORAGE_CREDENTIAL,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, id)): Path<(String, String)>,
                  recorder: Recorder,
                  if_match: IfMatch,
                  ApiJson(item): ApiJson<UpdateStorageCredential>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let asked = Asked {
                    caller: &caller,
                    workspace_id: workspace_of(&ws).map_err(HttpError)?,
                    recorder: &recorder,
                };
                let id = id_of(&id).map_err(HttpError)?;
                update.update_credential(&asked, id, item, &if_match).await
            },
        )?
        .mount(
            &DELETE_STORAGE_CREDENTIAL,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, id)): Path<(String, String)>,
                  recorder: Recorder,
                  if_match: IfMatch,
                  body: Bytes| async move {
                no_fields(&body).map_err(HttpError)?;
                let caller = signed_in(caller).map_err(HttpError)?;
                let asked = Asked {
                    caller: &caller,
                    workspace_id: workspace_of(&ws).map_err(HttpError)?,
                    recorder: &recorder,
                };
                let id = id_of(&id).map_err(HttpError)?;
                delete.delete_credential(&asked, id, &if_match).await
            },
        )
}
