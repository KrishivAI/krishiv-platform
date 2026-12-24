// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The five routes of the external locations.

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
    ApiError, ErrorCode, ExternalLocationId, Page, PlatformId, StorageCredentialId, WorkspaceId,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use super::check;
use super::store::{self, LocationRow, NewLocation};
use super::{
    CredentialNeed, Edits, LOCATION_OVERLAP, LocationNeed, OBJECT_IN_USE, Storage, StorageKind,
    StorageView, allowed, changes, object, refused_for, write_failed,
};
use crate::connections::routes::{Asked, ListQuery, changed};
use crate::connections::{ROUND, ROUNDS, Right, db_failed, field, internal, store_failed};
use crate::context::paging::Paging;
use crate::context::store::{Author, Tenant};

/// A new external location.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateExternalLocation {
    /// Its name, unique in the workspace.
    pub name: String,
    /// The folder in your own storage: `s3://bucket/folder`.
    pub url: String,
    /// The storage credential that reaches it.
    pub credential_id: StorageCredentialId,
    /// Whether nothing may be written there. False when not given.
    #[serde(default)]
    pub read_only: bool,
}

/// Changes to an external location. What is not given stays.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateExternalLocation {
    /// The new name.
    #[serde(default)]
    pub name: Option<String>,
    /// Another folder.
    #[serde(default)]
    pub url: Option<String>,
    /// Another storage credential.
    #[serde(default)]
    pub credential_id: Option<StorageCredentialId>,
    /// Whether nothing may be written there.
    #[serde(default)]
    pub read_only: Option<bool>,
}

/// An external location.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ExternalLocation {
    /// Its id.
    pub id: ExternalLocationId,
    /// Its name.
    pub name: String,
    /// The folder.
    pub url: String,
    /// The storage credential that reaches it. Null when the caller may not see the credential.
    pub credential_id: Option<StorageCredentialId>,
    /// Whether nothing may be written there.
    pub read_only: bool,
    /// The id of the principal who owns it.
    pub owner: String,
    /// When it was made.
    #[schema(value_type = String, format = DateTime)]
    pub created_at: String,
    /// Its version, for `If-Match`.
    pub version: u64,
}

const LIST_PATH: &str = "/api/v1/w/{ws}/external-locations";
const ONE_PATH: &str = "/api/v1/w/{ws}/external-locations/{xlc}";
const OBJECT: &str = "external_location";
const TAKEN: &str = "The workspace has an external location with this name.";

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

/// Lists the external locations.
pub static LIST_EXTERNAL_LOCATIONS: RouteEntry =
    RouteEntry::new(Method::Get, LIST_PATH, WS_USER, Audit::ReadNotRecorded)
        .phase(2)
        .lists(&["name", "id"])
        .doc(Doc {
            operation_id: "list_external_locations",
            summary: "Lists the external locations that the caller may use. A page can hold fewer than asked for, \
                      or none, and still name a next page.",
            request: None,
            answers: &[Answer::json(
                200,
                "The external locations.",
                page_of::<ExternalLocation>,
            )],
        });

/// Makes an external location.
pub static CREATE_EXTERNAL_LOCATION: RouteEntry = RouteEntry::new(
    Method::Post,
    LIST_PATH,
    WS_USER,
    Audit::Action("external_location.create"),
)
.phase(2)
.doc(Doc {
    operation_id: "create_external_location",
    summary: "Makes an external location: a folder in your own storage, and the storage credential that reaches it. \
              Needs `CREATE EXTERNAL LOCATION` on the credential. Two locations of a workspace never overlap, and \
              none lies in the storage of the platform. The platform does not read the folder yet, and does not \
              check that it can.",
    request: Some(schema::<CreateExternalLocation>),
    answers: &[Answer::json(
        201,
        "The external location.",
        schema::<ExternalLocation>,
    )],
});

/// Shows an external location.
pub static GET_EXTERNAL_LOCATION: RouteEntry =
    RouteEntry::new(Method::Get, ONE_PATH, USER, Audit::ReadNotRecorded)
        .phase(2)
        .doc(Doc {
            operation_id: "get_external_location",
            summary: "Shows an external location.",
            request: None,
            answers: &[Answer::json(
                200,
                "The external location.",
                schema::<ExternalLocation>,
            )],
        });

/// Changes an external location.
pub static UPDATE_EXTERNAL_LOCATION: RouteEntry = RouteEntry::new(
    Method::Patch,
    ONE_PATH,
    MANAGER,
    Audit::Action("external_location.update"),
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "update_external_location",
    summary: "Changes an external location. Another folder, another credential, or an end to `read_only` also \
              needs `CREATE EXTERNAL LOCATION` on the credential. The folder cannot change while a catalog \
              uses it.",
    request: Some(schema::<UpdateExternalLocation>),
    answers: &[Answer::json(
        200,
        "The external location.",
        schema::<ExternalLocation>,
    )],
});

/// Deletes an external location.
pub static DELETE_EXTERNAL_LOCATION: RouteEntry = RouteEntry::new(
    Method::Delete,
    ONE_PATH,
    MANAGER,
    Audit::Action("external_location.delete"),
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "delete_external_location",
    summary: "Deletes an external location and the grants on it, for good. The files stay. Refused while a catalog \
              uses it, also one in the trash; `details` names the ones that the caller may see.",
    request: None,
    answers: &[Answer::empty(204, "It is deleted.")],
});

/// The routes.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![
        &LIST_EXTERNAL_LOCATIONS,
        &CREATE_EXTERNAL_LOCATION,
        &GET_EXTERNAL_LOCATION,
        &UPDATE_EXTERNAL_LOCATION,
        &DELETE_EXTERNAL_LOCATION,
    ]
}

fn id_of(text: &str) -> Result<Uuid, ApiError> {
    text.parse::<ExternalLocationId>()
        .map(|id| id.as_uuid())
        .map_err(|_| ApiError::not_found())
}

fn version_of(row: &LocationRow) -> Result<u64, ApiError> {
    u64::try_from(row.version).map_err(|_| internal("a stored version is negative".into()))
}

/// The location as the caller may see it.
fn shown(view: &dyn StorageView, row: LocationRow) -> Result<ExternalLocation, ApiError> {
    let credential = view.credential(
        row.credential_id,
        row.credential_owner_id,
        CredentialNeed::Use,
    );
    Ok(ExternalLocation {
        id: ExternalLocationId::from_uuid(row.id),
        owner: row.owner(),
        version: version_of(&row)?,
        name: row.name,
        url: row.url,
        credential_id: (credential != Right::Hidden)
            .then(|| StorageCredentialId::from_uuid(row.credential_id)),
        read_only: row.read_only,
        created_at: row.created_at,
    })
}

fn edits(old: &LocationRow, new: &NewLocation) -> Edits {
    let credential = |id| StorageCredentialId::from_uuid(id).to_string();
    [
        ("name", old.name.clone(), new.name.name.clone()),
        ("url", old.url.clone(), new.url.as_str().to_owned()),
        (
            "credential_id",
            credential(old.credential_id),
            credential(new.credential_id),
        ),
        (
            "read_only",
            old.read_only.to_string(),
            new.read_only.to_string(),
        ),
    ]
    .into_iter()
    .filter(|(_, before, after)| before != after)
    .collect()
}

/// Refuses a folder that overlaps another location. The answer names only what the caller may see.
async fn no_overlap(
    tx: &mut TenantTx,
    tenant: Tenant,
    view: &dyn StorageView,
    new: &NewLocation,
    except: Option<Uuid>,
) -> Result<(), ApiError> {
    let others = store::overlapping(tx, tenant, &new.url, except)
        .await
        .map_err(db_failed)?;
    if others.is_empty() {
        return Ok(());
    }
    let seen = others
        .iter()
        .filter(|l| view.location(l.id, l.owner_id, LocationNeed::Use) != Right::Hidden)
        .map(|l| l.name.clone())
        .collect();
    Err(refused_for(
        (
            LOCATION_OVERLAP,
            "The folder is, holds or lies in the folder of another external location of the workspace.",
        ),
        "external_locations",
        seen,
        others.len(),
    ))
}

/// Refuses while a catalog uses the location.
async fn no_catalogs(
    tx: &mut TenantTx,
    tenant: Tenant,
    view: &dyn StorageView,
    id: Uuid,
    text: &str,
) -> Result<(), ApiError> {
    let catalogs = store::catalogs_of(tx, tenant, id)
        .await
        .map_err(db_failed)?;
    if catalogs.is_empty() {
        return Ok(());
    }
    let seen = catalogs
        .iter()
        .filter(|c| view.sees_catalog(c.id, c.owner_id))
        .map(|c| c.name.clone())
        .collect();
    Err(refused_for(
        (OBJECT_IN_USE, text),
        "catalogs",
        seen,
        catalogs.len(),
    ))
}

/// Whether the caller may put a location on the credential. A credential that the caller does not see is a
/// problem of the field when they named it, and a missing right when they did not.
async fn may_locate(
    tx: &mut TenantTx,
    tenant: Tenant,
    view: &dyn StorageView,
    credential_id: Uuid,
    named: bool,
) -> Result<(), ApiError> {
    let right = store::credential(tx, tenant, credential_id)
        .await
        .map_err(db_failed)?
        .map_or(Right::Hidden, |row| {
            view.credential(row.id, row.owner_id, CredentialNeed::CreateLocation)
        });
    match right {
        Right::Allowed => Ok(()),
        Right::Hidden if named => Err(field(
            "credential_id",
            "The workspace has no storage credential with this id that you may use.",
        )),
        _ => Err(ApiError::new(
            ErrorCode::PermissionDenied,
            "This needs CREATE EXTERNAL LOCATION on the storage credential.",
        )),
    }
}

impl Storage {
    async fn list_locations(
        &self,
        caller: &Caller,
        workspace_id: Uuid,
        paging: &Paging,
    ) -> Result<Page<ExternalLocation>, ApiError> {
        let mut tx = self.begin(caller, workspace_id).await?;
        let view = self.view(&mut tx, caller, workspace_id).await?;
        let mut after = paging.after.clone();
        let mut rows: Vec<LocationRow> = Vec::new();
        let mut more = true;
        'rounds: for _ in 0..ROUNDS {
            let round = store::locations(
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
                let seen = view.location(row.id, row.owner_id, LocationNeed::Use) != Right::Hidden;
                if seen && rows.len() == paging.size {
                    after = rows.last().map(LocationRow::list_position);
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

    async fn get_location(
        &self,
        caller: &Caller,
        (workspace_id, id): (Uuid, Uuid),
    ) -> Result<ExternalLocation, ApiError> {
        let mut tx = self.begin(caller, workspace_id).await?;
        let view = self.view(&mut tx, caller, workspace_id).await?;
        let row = store::location(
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
            .filter(|r| view.location(r.id, r.owner_id, LocationNeed::Use) != Right::Hidden)
            .ok_or_else(ApiError::not_found)?;
        shown(view.as_ref(), row)
    }

    async fn create_location(
        &self,
        asked: &Asked<'_>,
        item: CreateExternalLocation,
        reservation: Option<&Reservation>,
    ) -> Result<Response, HttpError> {
        let checked =
            check::location(self.lake.as_ref(), &item.name, &item.url).map_err(HttpError)?;
        let new = NewLocation {
            name: checked.name,
            url: checked.url,
            credential_id: item.credential_id.as_uuid(),
            read_only: item.read_only,
        };
        let tx = self
            .begin(asked.caller, asked.workspace_id)
            .await
            .map_err(HttpError)?;
        let mut attempt = Attempt::begin(tx).await?;
        let made = self
            .create_location_in(attempt.tx(), asked, &new, reservation)
            .await;
        let on = changed(object(OBJECT, None, Some(&new.name.name)), &[]);
        let answer = attempt
            .end(asked.recorder, &CREATE_EXTERNAL_LOCATION, &on, made)
            .await?;
        Ok(answer.into_response())
    }

    async fn create_location_in(
        &self,
        tx: &mut TenantTx,
        asked: &Asked<'_>,
        new: &NewLocation,
        reservation: Option<&Reservation>,
    ) -> Result<StoredAnswer, HttpError> {
        let (caller, workspace_id) = (asked.caller, asked.workspace_id);
        let view = self
            .held_view(tx, caller, workspace_id)
            .await
            .map_err(HttpError)?;
        may_locate(tx, asked.tenant(), view.as_ref(), new.credential_id, true)
            .await
            .map_err(HttpError)?;
        no_overlap(tx, asked.tenant(), view.as_ref(), new, None)
            .await
            .map_err(HttpError)?;
        let author = Author {
            org_id: caller.org_id,
            workspace_id,
            principal_id: caller.principal_id,
        };
        let row = store::insert_location(tx, author, new)
            .await
            .map_err(|e| HttpError(write_failed(e, TAKEN)))?;
        let shown = shown(view.as_ref(), row).map_err(HttpError)?;
        let id = shown.id.to_string();
        let on = changed(object(OBJECT, Some(&id), Some(&shown.name)), &[]);
        asked
            .recorder
            .record(tx, &CREATE_EXTERNAL_LOCATION, &on)
            .await?;
        let body = serde_json::to_value(&shown)
            .map_err(|_| HttpError(internal("an external location is not JSON".into())))?;
        let ws = WorkspaceId::from_uuid(workspace_id);
        let answer = StoredAnswer::new(StatusCode::CREATED, body)
            .location(format!("/api/v1/w/{ws}/external-locations/{id}"))
            .etag(ETag(shown.version).text());
        idempotency::store_answer(tx, reservation, &answer)
            .await
            .map_err(HttpError)?;
        Ok(answer)
    }

    /// The location, locked, for a caller who manages it, at the version that they name.
    async fn locked_location(
        &self,
        tx: &mut TenantTx,
        asked: &Asked<'_>,
        id: Uuid,
        if_match: &IfMatch,
    ) -> Result<(LocationRow, Box<dyn StorageView>), HttpError> {
        // The rights are held first and the row second: the order of a grant on the location.
        let view = self
            .held_view(tx, asked.caller, asked.workspace_id)
            .await
            .map_err(HttpError)?;
        let row = store::lock_location(tx, asked.tenant(), id)
            .await
            .map_err(|e| HttpError(db_failed(e)))?
            .ok_or_else(|| HttpError(ApiError::not_found()))?;
        allowed(
            view.location(row.id, row.owner_id, LocationNeed::Manage),
            "MANAGE on the external location",
        )
        .map_err(HttpError)?;
        if_match.check(version_of(&row).map_err(HttpError)?)?;
        Ok((row, view))
    }

    async fn update_location(
        &self,
        asked: &Asked<'_>,
        id: Uuid,
        item: UpdateExternalLocation,
        if_match: &IfMatch,
    ) -> Result<Response, HttpError> {
        let tx = self
            .begin(asked.caller, asked.workspace_id)
            .await
            .map_err(HttpError)?;
        let mut attempt = Attempt::begin(tx).await?;
        let made = self
            .update_location_in(attempt.tx(), asked, id, item, if_match)
            .await;
        let id = ExternalLocationId::from_uuid(id).to_string();
        let on = changed(object(OBJECT, Some(&id), None), &[]);
        let shown = attempt
            .end(asked.recorder, &UPDATE_EXTERNAL_LOCATION, &on, made)
            .await?;
        Ok((ETag(shown.version), ApiJson(shown)).into_response())
    }

    async fn update_location_in(
        &self,
        tx: &mut TenantTx,
        asked: &Asked<'_>,
        id: Uuid,
        item: UpdateExternalLocation,
        if_match: &IfMatch,
    ) -> Result<ExternalLocation, HttpError> {
        let (old, view) = self.locked_location(tx, asked, id, if_match).await?;
        // The stored folder is not checked again: a rename must not fail on a rule that is newer than the folder.
        let lake = item.url.as_ref().and(self.lake.as_ref());
        let name = item.name.as_deref().unwrap_or(&old.name);
        let url = item.url.as_deref().unwrap_or(&old.url);
        let checked = check::location(lake, name, url).map_err(HttpError)?;
        let new = NewLocation {
            name: checked.name,
            url: checked.url,
            credential_id: item
                .credential_id
                .map_or(old.credential_id, |id| id.as_uuid()),
            read_only: item.read_only.unwrap_or(old.read_only),
        };
        let edits = edits(&old, &new);
        if edits.is_empty() {
            return shown(view.as_ref(), old).map_err(HttpError);
        }
        let moved = edits.iter().any(|(name, _, _)| *name == "url");
        let other_credential = new.credential_id != old.credential_id;
        if moved || other_credential || (old.read_only && !new.read_only) {
            may_locate(
                tx,
                asked.tenant(),
                view.as_ref(),
                new.credential_id,
                other_credential,
            )
            .await
            .map_err(HttpError)?;
        }
        if moved {
            let text = "A catalog keeps its tables in this external location, so its folder cannot change.";
            no_catalogs(tx, asked.tenant(), view.as_ref(), id, text)
                .await
                .map_err(HttpError)?;
            no_overlap(tx, asked.tenant(), view.as_ref(), &new, Some(id))
                .await
                .map_err(HttpError)?;
        }
        let row = store::update_location(tx, asked.tenant(), id, &new)
            .await
            .map_err(|e| HttpError(write_failed(e, TAKEN)))?;
        let id = ExternalLocationId::from_uuid(id).to_string();
        let changes = changes(&edits);
        let on = changed(object(OBJECT, Some(&id), Some(&row.name)), &changes);
        asked
            .recorder
            .record(tx, &UPDATE_EXTERNAL_LOCATION, &on)
            .await?;
        shown(view.as_ref(), row).map_err(HttpError)
    }

    async fn delete_location(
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
            .delete_location_in(attempt.tx(), asked, id, if_match)
            .await;
        let id = ExternalLocationId::from_uuid(id).to_string();
        let on = changed(object(OBJECT, Some(&id), None), &[]);
        attempt
            .end(asked.recorder, &DELETE_EXTERNAL_LOCATION, &on, made)
            .await?;
        Ok(StatusCode::NO_CONTENT)
    }

    async fn delete_location_in(
        &self,
        tx: &mut TenantTx,
        asked: &Asked<'_>,
        id: Uuid,
        if_match: &IfMatch,
    ) -> Result<(), HttpError> {
        let (old, view) = self.locked_location(tx, asked, id, if_match).await?;
        let text = "A catalog keeps its tables in this external location. Delete the catalog for good first.";
        no_catalogs(tx, asked.tenant(), view.as_ref(), id, text)
            .await
            .map_err(HttpError)?;
        let org = asked.caller.org_id;
        self.rights
            .purge(tx, org, asked.workspace_id, StorageKind::Location, id)
            .await
            .map_err(|e| HttpError(store_failed(e)))?;
        store::delete_location(tx, asked.tenant(), id)
            .await
            .map_err(|e| HttpError(db_failed(e)))?;
        let id = ExternalLocationId::from_uuid(id).to_string();
        let on = changed(object(OBJECT, Some(&id), Some(&old.name)), &[]);
        asked
            .recorder
            .record(tx, &DELETE_EXTERNAL_LOCATION, &on)
            .await
    }
}

/// Mounts the five routes.
///
/// # Errors
/// [`MountError`] when a route cannot be mounted.
pub fn mount_external_locations<S>(
    router: ApiRouter<S>,
    storage: &Storage,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let [list, create, get, update, delete] = std::array::from_fn(|_| storage.clone());
    router
        .mount(
            &LIST_EXTERNAL_LOCATIONS,
            move |caller: Option<Extension<Caller>>,
                  Path(ws): Path<String>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(query): ApiQuery<ListQuery>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                let filters = page::filters_of(raw.as_deref());
                let paging = Paging::new(filters, query.page_size, query.page_token.as_ref())
                    .map_err(HttpError)?;
                let page = list.list_locations(&caller, ws, &paging).await;
                page.map(ApiJson).map_err(HttpError)
            },
        )?
        .mount(
            &CREATE_EXTERNAL_LOCATION,
            move |caller: Option<Extension<Caller>>,
                  Path(ws): Path<String>,
                  recorder: Recorder,
                  IdempotentRequest(reservation): IdempotentRequest,
                  ApiJson(item): ApiJson<CreateExternalLocation>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let asked = Asked {
                    caller: &caller,
                    workspace_id: workspace_of(&ws).map_err(HttpError)?,
                    recorder: &recorder,
                };
                create
                    .create_location(&asked, item, reservation.as_ref())
                    .await
            },
        )?
        .mount(
            &GET_EXTERNAL_LOCATION,
            move |caller: Option<Extension<Caller>>, Path((ws, id)): Path<(String, String)>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                let id = id_of(&id).map_err(HttpError)?;
                let shown = get
                    .get_location(&caller, (ws, id))
                    .await
                    .map_err(HttpError)?;
                Ok::<_, HttpError>((ETag(shown.version), ApiJson(shown)))
            },
        )?
        .mount(
            &UPDATE_EXTERNAL_LOCATION,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, id)): Path<(String, String)>,
                  recorder: Recorder,
                  if_match: IfMatch,
                  ApiJson(item): ApiJson<UpdateExternalLocation>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let asked = Asked {
                    caller: &caller,
                    workspace_id: workspace_of(&ws).map_err(HttpError)?,
                    recorder: &recorder,
                };
                let id = id_of(&id).map_err(HttpError)?;
                update.update_location(&asked, id, item, &if_match).await
            },
        )?
        .mount(
            &DELETE_EXTERNAL_LOCATION,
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
                delete.delete_location(&asked, id, &if_match).await
            },
        )
}
