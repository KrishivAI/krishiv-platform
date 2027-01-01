// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The audit record of a refused call: the access check in front of
//! every [`crate::Credential::Needs`] entry writes one for each `403` of an entry that makes records, whether the
//! check, the token's limits, the sign-in stage or the handler refused. One place, so a new route has it without a
//! line of its own.
//!
//! The record is committed before the answer is sent, in a transaction of its own: a refused call has changed
//! nothing. When it cannot be written the answer is `503 unavailable`, not the refusal. Equal refusals are counted
//! ([`count_denial`], section 5.4), so a loop on a missing grant does not fill the table.
//!
//! A handler that decides on an object only it can name (the request's body names it) writes the record of its `403`
//! itself and its entry says so ([`RouteEntry::records_own_denials`]).
//!
//! **A `404` that hides an object which is there** ([`ApiError::hidden`]) is a refusal too and leaves the same record,
//! for every entry. One for an object that is not there leaves none: nothing was refused. Nothing in the answer may
//! tell the two apart, so the second runs the same transaction and rolls it back: a record that cannot be written
//! answers `503` for both. Its reason is [`HIDDEN_REASON`], and the audit search shows such a record to admins only: a
//! member who read it among their own would learn that the object is there.
//!
//! **A `404` for a name** ([`ApiError::unseen_name`]) always leaves a record, the same one whether an object has the
//! name or none has: a member reads the records of their own calls.
//!
//! **What the record names** is never the text of the path, which may be anything (a token's secret, pasted where its
//! id belongs): a parameter counts only when it parses as an id of its kind, is a key on the list of settings or is the
//! name of a compute, a job, a project or a target that is there, and the record holds its canonical form. With none, it names the next one before
//! it in the path, and at last the caller or the organization. A name counts only in a `403` of the handler
//! ([`Refuser::Handler`]), which looked at the object first: a refusal before it, and a `404`, leave the name out.

use std::str::FromStr;
use std::sync::Arc;

use jiff::Timestamp;
use krishiv_platform_store::records::audit::{
    AuditRecord, Object, Outcome, Party, RecordTable, write_record,
};
use krishiv_platform_store::records::denials::{Denial, HIDDEN_REASON, Verdict, count_denial};
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::clock::Clock;
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::names::name_key;
use krishiv_platform_types::{
    AccessRequestId, AlertId, ApiError, AuditRecordId, CdcSlotId, ComputeId, ConnectionId,
    CredentialId, DashboardId, ErrorCode, ExternalLocationId, GitCopyId, HiddenObject, JobId,
    KernelId, NotebookSessionId, NoticeId, OidcProviderId, OperationId, OrgId, PersonId,
    PipelineId, PipelineUpdateId, PlatformId, ProjectDeploymentId, ProposalId, ResultShareId,
    RunId, SandboxId, SavedQueryId, ServicePrincipalId, SessionId, StatementId,
    StorageCredentialId, TagId, TeamId, TokenId, VolumeId, WorkspaceId,
};
use uuid::Uuid;

use crate::audited::{Recorder, party};
use crate::db::store_error;
use crate::{Audit, Caller, Credential, RouteEntry};

/// The path parameters that name an object a record may name, and the object's kind. A parameter that is a secret
/// (a code) is not here: the record then names the caller or the place, and `platformd`'s `audit_registry` test lists
/// those parameters. A route of a workspace means a notebook session by `session`, and a route of the caller their own
/// sign-in. A group for each area of the platform, so that a new parameter changes the lines of its area only.
pub const OBJECT_PARAMS: &[&[(&str, &str)]] = &[
    // Git.
    &[("copy", "git_copy")],
    // Access.
    &[
        ("principal", "principal"),
        ("request", "access_request"),
        ("notice", "notice"),
        ("tag", "tag"),
        // A kind word (`…/objects/{type}/{id}/…`): it names no object itself, the `id` or `tag` with it does.
        ("type", "object"),
    ],
    // Agents.
    &[("agent", "agent"), ("proposal", "proposal")],
    // Catalog.
    &[
        ("branch", "branch"),
        ("cat", "catalog"),
        ("con", "connection"),
        ("id", "object"),
        ("item", "context_item"),
        ("sch", "schema"),
        ("scr", "storage_credential"),
        ("share", "result_share"),
        ("slot", "cdc_slot"),
        ("vol", "volume"),
        ("xlc", "external_location"),
    ],
    // Computes.
    &[
        ("compute", "compute"),
        ("policy", "compute_policy"),
        ("statement", "statement"),
    ],
    // Cost.
    &[("budget", "budget")],
    // Dashboards.
    &[
        ("alert", "alert"),
        ("dashboard", "dashboard"),
        ("saved_query", "saved_query"),
    ],
    // Identity.
    &[
        ("credential", "credential"),
        ("session", "session"),
        ("token", "token"),
    ],
    // Jobs.
    &[("job", "job"), ("run", "run"), ("backfill", "backfill")],
    // Notebooks.
    &[("kernel", "kernel")],
    // Organization.
    &[
        ("holder", "quota"),
        ("key", "workspace_setting"),
        ("person", "person"),
        ("provider", "oidc_provider"),
        // The quota's word: it names no object itself, the `holder` with it does.
        ("quota", "quota"),
        ("service_principal", "service_principal"),
        ("team", "team"),
        ("ws", "workspace"),
    ],
    // Pipelines.
    &[("pipeline", "pipeline"), ("update", "pipeline_run")],
    // Platform.
    &[
        ("flag", "flag"),
        ("op", "operation"),
        ("scope", "flag_scope"),
        ("scope_id", "flag_scope"),
        ("webhook", "webhook"),
    ],
    // Projects.
    &[
        ("deployment", "project_deployment"),
        ("project", "project"),
        ("target", "project_target_name"),
    ],
    // Records.
    &[("record", "audit_record"), ("rule", "alert_rule")],
    // Sandboxes.
    &[("sandbox", "sandbox")],
];

/// Writes the records of refused calls ([the module](self)). Cheap to clone.
#[derive(Debug, Clone)]
pub struct Denials {
    store: Store,
    clock: Arc<dyn Clock>,
    settings: Arc<[&'static str]>,
}

/// What refused a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refuser {
    /// The sign-in stage, the token's limits or the access check: none of them looked up a name of the path.
    Gate,
    /// The handler, which answers `403` only for what its caller may see.
    Handler,
}

/// The object a record names.
struct Named {
    kind: &'static str,
    /// `None` when the call gave a name that names nothing the caller may see.
    id: Option<String>,
    name: Option<String>,
}

impl Named {
    const fn new(kind: &'static str, id: String) -> Self {
        Self {
            kind,
            id: Some(id),
            name: None,
        }
    }
}

impl Denials {
    /// Over `store`, counting in the minutes of `clock` (`platformd`'s; a test pins it).
    #[must_use]
    pub fn new(store: Store, clock: Arc<dyn Clock>) -> Self {
        Self {
            store,
            clock,
            settings: Arc::from([]),
        }
    }

    /// Lets a record name these setting keys; any other text in a `{key}` is left out of it.
    #[must_use]
    pub fn settings(mut self, keys: impl IntoIterator<Item = &'static str>) -> Self {
        self.settings = keys.into_iter().collect();
        self
    }

    /// Commits the record of the refusal `refused` of a call of `entry` with the path's `params`, when it leaves one:
    /// `audit` is what this call leaves ([`RouteEntry::audit_of`]).
    ///
    /// # Errors
    /// What to answer instead of `refused`: `503`, the record could not be written.
    pub(crate) async fn record(
        &self,
        recorder: &Recorder,
        (entry, audit): (&'static RouteEntry, Audit),
        params: &[(String, String)],
        (refuser, refused): (Refuser, &ApiError),
    ) -> Result<(), ApiError> {
        let (Audit::Action(action) | Audit::AuditedRead(action), Some(caller)) =
            (audit, recorder.caller())
        else {
            return Ok(());
        };
        if !refuses(refused) {
            return Ok(());
        }
        self.write(
            recorder,
            caller,
            (entry, action),
            params,
            (refuser, refused),
        )
        .await
        .map_err(|e| unrecorded(&e))
    }

    async fn write(
        &self,
        recorder: &Recorder,
        caller: Caller,
        (entry, action): (&'static RouteEntry, &'static str),
        params: &[(String, String)],
        (refuser, refused): (Refuser, &ApiError),
    ) -> Result<(), ApiError> {
        let (mut tx, table, live) = self.place(caller, entry, params).await?;
        let (kind, principal) = party(&mut tx, caller.principal_id).await?;
        let hidden = refused.hides().and_then(|h| h.object.as_ref());
        let of_body = match hidden {
            Some(object) => of_body(&mut tx, object).await?,
            None => None,
        };
        // A `404` refuses only what is there. A checker may mark one of a workspace that is not (the decision over
        // grants does not read whether it is), and a compute that the body names may be deleted since the handler found
        // it. One that the path names is not told from a hidden workspace's here: its record names the workspace. A
        // name that names nothing the caller may see is always recorded.
        let nothing_refused = refused.code() == ErrorCode::NotFound
            && (refused.hides().is_none() || !live || (hidden.is_some() && of_body.is_none()));
        let object = match of_body {
            Some(object) => object,
            None => {
                let names =
                    refuser == Refuser::Handler && refused.code() == ErrorCode::PermissionDenied;
                self.object(&mut tx, entry, (params, names), (caller, &principal))
                    .await?
            }
        };
        // A name's record is the same whether an object has it or none has, so its caller may read it.
        let by_name = hidden.is_some_and(|object| object.id.is_none());
        let reason = if refused.code() == ErrorCode::NotFound && !by_name {
            HIDDEN_REASON
        } else {
            refused
                .class()
                .unwrap_or(ErrorCode::PermissionDenied.as_str())
        };
        let chain = refused.chain().map(ToString::to_string);
        let mut record = AuditRecord::new(
            Uuid::new_v4(),
            table,
            action,
            Outcome::Denied {
                chain: chain.as_deref(),
                reason_class: Some(reason),
            },
        );
        record.principal = Some(Party {
            id: &principal,
            name: None,
            kind,
        });
        record.object = Some(Object {
            kind: object.kind,
            id: object.id.as_deref(),
            name: object.name.as_deref(),
        });
        record.compute_id = object
            .id
            .as_deref()
            .filter(|_| object.kind == ComputeId::KIND.name);
        let privilege = match (hidden, entry.credential) {
            (Some(object), _) => Some(object.privilege.to_owned()),
            (None, Credential::Needs { verb, .. }) => Some(verb.to_ascii_uppercase()),
            (None, _) => None,
        };
        record.privilege = privilege.as_deref();
        recorder.fill(&mut record);
        // Refusals of a name count as one object of their kind.
        let counted = object.id.as_deref().unwrap_or(object.kind);
        let denial = match table {
            RecordTable::Workspace => Denial::Data {
                principal_id: &principal,
                action,
                object_id: counted,
                reason_class: reason,
            },
            RecordTable::Organization => Denial::OrgData {
                principal_id: &principal,
                action,
                object_id: counted,
                reason_class: reason,
            },
        };
        let now = self.clock.now();
        let minute =
            Timestamp::from_second(now.as_second() - now.as_second().rem_euclid(60)).unwrap_or(now);
        if count_denial(&mut tx, &denial, minute, record.id)
            .await
            .map_err(store_error)?
            == Verdict::Write
        {
            write_record(&mut tx, &record).await.map_err(store_error)?;
        }
        if nothing_refused {
            // The same work as for a hidden object, taken back.
            return tx.rollback().await.map_err(store_error);
        }
        tx.commit().await.map_err(store_error)
    }

    /// What the call asked for: the last of the path's `params` that names an object ([the module](self)), else the
    /// caller for a route of their own, else the organization. A parameter that is a name is looked up when `names`.
    async fn object(
        &self,
        tx: &mut TenantTx,
        entry: &RouteEntry,
        (params, names): (&[(String, String)], bool),
        (caller, principal): (Caller, &str),
    ) -> Result<Named, ApiError> {
        for (name, text) in params.iter().rev() {
            let Some((_, kind)) = OBJECT_PARAMS
                .iter()
                .copied()
                .flatten()
                .find(|(param, _)| param == name)
            else {
                continue;
            };
            let named = match name.as_str() {
                "compute" | "project" | "target" if !names => None,
                "job" if !names => canonical(name, text).map(|id| Named::new(kind, id)),
                "compute" => compute(tx, None, Some(text)).await?,
                "job" => job(tx, text).await?,
                "project" => project(tx, text).await?,
                "target" => target(tx, params, text).await?,
                "key" => {
                    let of_org = !entry.path.starts_with("/api/v1/w/");
                    let kind = if of_org { "org_setting" } else { *kind };
                    self.settings
                        .contains(&text.as_str())
                        .then(|| Named::new(kind, text.clone()))
                }
                "session" if entry.path.starts_with("/api/v1/w/") => text
                    .parse::<NotebookSessionId>()
                    .ok()
                    .map(|id| Named::new(NotebookSessionId::KIND.name, id.to_string())),
                _ => canonical(name, text).map(|id| Named::new(kind, id)),
            };
            if let Some(named) = named {
                return Ok(named);
            }
        }
        Ok(match entry.credential {
            Credential::Needs {
                resource_kind: "principal",
                ..
            } => Named::new("principal", principal.to_owned()),
            _ => Named::new("organization", OrgId::from_uuid(caller.org_id).to_string()),
        })
    }

    /// The transaction the record goes in, its table, and whether the place is there and not deleted: the workspace's for
    /// a route of one, else the organization's. A workspace that is not one of the organization's is refused by a token's limit before any
    /// decision looked for it; its refusal is the organization's, so the answer does not tell that it is missing.
    async fn place(
        &self,
        caller: Caller,
        entry: &RouteEntry,
        params: &[(String, String)],
    ) -> Result<(TenantTx, RecordTable, bool), ApiError> {
        let named = if entry.path.starts_with("/api/v1/w/") {
            params
                .iter()
                .find(|(name, _)| name == "ws")
                .and_then(|(_, text)| text.parse::<WorkspaceId>().ok())
        } else {
            None
        };
        let mut live = true;
        if let Some(ws) = named {
            let mut tx = self
                .store
                .workspace(caller.org_id, ws.as_uuid())
                .await
                .map_err(store_error)?;
            let found: Option<bool> = sqlx::query_scalar(
                "SELECT deleted_at IS NULL FROM workspaces WHERE org_id = $1 AND id = $2",
            )
            .bind(caller.org_id)
            .bind(ws.as_uuid())
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| store_error(StoreError::from(e)))?;
            if let Some(live) = found {
                return Ok((tx, RecordTable::Workspace, live));
            }
            live = false;
            tx.rollback().await.map_err(store_error)?;
        }
        let tx = self
            .store
            .organization(caller.org_id)
            .await
            .map_err(store_error)?;
        Ok((tx, RecordTable::Organization, live))
    }
}

/// Whether `error` is the answer of a refusal, or the `404` that a hidden object and a missing one share (a `410` names
/// what the caller may know of).
pub(crate) fn refuses(error: &ApiError) -> bool {
    match error.code() {
        ErrorCode::PermissionDenied => true,
        ErrorCode::NotFound => error.status() == 404,
        _ => false,
    }
}

/// `text` as the id that the path parameter `param` takes, in its one spelling.
fn canonical(param: &str, text: &str) -> Option<String> {
    fn id<T: PlatformId + FromStr + ToString>(text: &str) -> Option<String> {
        text.parse::<T>().ok().map(|id| id.to_string())
    }
    match param {
        "alert" => id::<AlertId>(text),
        // A catalog's securables are named by their row's UUID.
        "cat" | "id" | "sch" => text.parse::<Uuid>().ok().map(|id| id.to_string()),
        "con" => id::<ConnectionId>(text),
        "copy" => id::<GitCopyId>(text),
        "scr" => id::<StorageCredentialId>(text),
        "slot" => id::<CdcSlotId>(text),
        "xlc" => id::<ExternalLocationId>(text),
        "credential" => id::<CredentialId>(text),
        "dashboard" => id::<DashboardId>(text),
        // A key as the table takes it; a flag's scope is not named.
        "flag" => ((3..=64).contains(&text.len())
            && text
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_.".contains(&b)))
        .then(|| text.to_owned()),
        "deployment" => id::<ProjectDeploymentId>(text),
        // Whom a quota is for, as its audit record names it: a person, a service principal, or `default`.
        "holder" => (text == "default")
            .then(|| text.to_owned())
            .or_else(|| id::<PersonId>(text))
            .or_else(|| id::<ServicePrincipalId>(text)),
        "job" => id::<JobId>(text),
        "kernel" => id::<KernelId>(text),
        "op" => id::<OperationId>(text),
        "person" => id::<PersonId>(text),
        "pipeline" => id::<PipelineId>(text),
        "update" => id::<PipelineUpdateId>(text),
        "principal" => id::<PersonId>(text)
            .or_else(|| id::<ServicePrincipalId>(text))
            .or_else(|| id::<TeamId>(text)),
        "proposal" => id::<ProposalId>(text),
        "provider" => id::<OidcProviderId>(text),
        "request" => id::<AccessRequestId>(text),
        "notice" => id::<NoticeId>(text),
        "run" => id::<RunId>(text),
        "sandbox" => id::<SandboxId>(text),
        "saved_query" => id::<SavedQueryId>(text),
        // An alert rule's id: `alr_` and 26 lower case Crockford base32 characters.
        "rule" => text
            .strip_prefix("alr_")
            .filter(|rest| {
                rest.len() == 26
                    && rest
                        .bytes()
                        .all(|b| b"0123456789abcdefghjkmnpqrstvwxyz".contains(&b))
            })
            .map(|_| text.to_owned()),
        "record" => text.parse::<AuditRecordId>().ok().map(|id| id.to_string()),
        "agent" | "service_principal" => id::<ServicePrincipalId>(text),
        "session" => id::<SessionId>(text),
        "share" => id::<ResultShareId>(text),
        "statement" => id::<StatementId>(text),
        "tag" => id::<TagId>(text),
        "team" => id::<TeamId>(text),
        "token" => id::<TokenId>(text),
        "vol" => id::<VolumeId>(text),
        "ws" => id::<WorkspaceId>(text),
        // `type` is a kind word and `quota` a quota's word, never an object of its own.
        _ => None,
    }
}

/// The live compute of the transaction's workspace with this `id` or `name`.
async fn compute(
    tx: &mut TenantTx,
    id: Option<Uuid>,
    name: Option<&str>,
) -> Result<Option<Named>, ApiError> {
    // Postgres takes no U+0000, and no name holds one.
    if name.is_some_and(|n| n.contains('\0')) {
        return Ok(None);
    }
    let row: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT id, name FROM computes \
         WHERE workspace_id = nullif(current_setting('krishiv.workspace_id', true), '')::uuid \
           AND (id = $1 OR name_key = $2) AND deleted_at IS NULL",
    )
    .bind(id)
    .bind(name.map(name_key))
    .fetch_optional(&mut **tx)
    .await
    .map_err(|e| store_error(StoreError::from(e)))?;
    Ok(row.map(|(id, name)| Named {
        kind: ComputeId::KIND.name,
        id: Some(ComputeId::from_uuid(id).to_string()),
        name: Some(name),
    }))
}

/// The job of the transaction's workspace that `text`, its id or its name, asks for.
async fn job(tx: &mut TenantTx, text: &str) -> Result<Option<Named>, ApiError> {
    if text.contains('\0') {
        return Ok(None);
    }
    let id = text.parse::<JobId>().ok().map(|id| id.as_uuid());
    let row: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT id, name FROM jobs \
         WHERE NOT starts_with(managed_by, 'pipeline:') AND workspace_id = nullif(current_setting('krishiv.workspace_id', true), '')::uuid \
           AND (id = $1 OR name_key = $2)",
    )
    .bind(id)
    .bind(id.is_none().then(|| name_key(text)))
    .fetch_optional(&mut **tx)
    .await
    .map_err(|e| store_error(StoreError::from(e)))?;
    Ok(row.map(|(id, name)| Named {
        kind: "job",
        id: Some(JobId::from_uuid(id).to_string()),
        name: Some(name),
    }))
}

/// The project of the transaction's workspace with this name. A project has no public id, so the record holds its
/// row's.
async fn project(tx: &mut TenantTx, name: &str) -> Result<Option<Named>, ApiError> {
    if name.contains('\0') {
        return Ok(None);
    }
    let row: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT id, name FROM projects \
         WHERE workspace_id = nullif(current_setting('krishiv.workspace_id', true), '')::uuid AND name = $1",
    )
    .bind(name)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|e| store_error(StoreError::from(e)))?;
    Ok(row.map(|(id, name)| Named {
        kind: "project",
        id: Some(id.to_string()),
        name: Some(name),
    }))
}

/// The target name that `name` and the path's `project` ask for.
async fn target(
    tx: &mut TenantTx,
    params: &[(String, String)],
    name: &str,
) -> Result<Option<Named>, ApiError> {
    let project = params.iter().find(|(param, _)| param == "project");
    let Some((_, project)) = project else {
        return Ok(None);
    };
    if name.contains('\0') || project.contains('\0') {
        return Ok(None);
    }
    let row: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT t.id, t.name FROM project_target_names t \
         JOIN projects p ON p.org_id = t.org_id AND p.workspace_id = t.workspace_id AND p.id = t.project_id \
         WHERE t.workspace_id = nullif(current_setting('krishiv.workspace_id', true), '')::uuid \
           AND p.name = $1 AND t.name = $2",
    )
    .bind(project)
    .bind(name)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|e| store_error(StoreError::from(e)))?;
    Ok(row.map(|(id, name)| Named {
        kind: "project_target_name",
        id: Some(id.to_string()),
        name: Some(name),
    }))
}

/// The object a hidden answer names; `None` for a compute that is no longer there.
async fn of_body(tx: &mut TenantTx, object: &HiddenObject) -> Result<Option<Named>, ApiError> {
    if object.kind == ComputeId::KIND.name
        && let Some(id) = &object.id
        && let Ok(id) = id.parse::<ComputeId>()
    {
        return compute(tx, Some(id.as_uuid()), None).await;
    }
    Ok(Some(Named {
        kind: object.kind,
        id: object.id.clone(),
        name: None,
    }))
}

/// A refusal whose record could not be written: `503 unavailable`, with the cause kept for the log.
fn unrecorded(error: &ApiError) -> ApiError {
    ApiError::new(
        ErrorCode::Unavailable,
        "The service cannot record this refusal right now; try again.",
    )
    .with_cause(
        error
            .cause()
            .cloned()
            .unwrap_or_else(|| Cause::new("a refusal's record was not written")),
    )
}
