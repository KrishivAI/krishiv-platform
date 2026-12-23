// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! The inbox of a workspace: the proposals that agents filed, as a list, one with its payload, and the proposer taking
//! one back, and a person accepting or rejecting it ([`super::apply`]). A person sees a proposal that they filed
//! themselves, or one whose verb they hold on its object.

use std::sync::Arc;

use axum::Extension;
use axum::body::Bytes;
use axum::extract::{Path, RawQuery};
use axum::response::{IntoResponse, Response};
use jiff::Timestamp;
use krishiv_platform_agent::api::{Proposal, ProposalDetail, ProposalPayload};
use krishiv_platform_agent::proposal::ProposalState;
use krishiv_platform_api::access::HoldsCheck;
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::openapi::{Answer, Doc, page_of, schema};
use krishiv_platform_api::operation_routes::{no_fields, signed_in, workspace_of};
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Audit, Caller, Credential, HttpError, Method, MountError,
    RouteEntry, page, store_cause,
};
use krishiv_platform_store::records::audit::{Object, RecordTable};
use krishiv_platform_store::{Store, TenantTx};
use krishiv_platform_types::{
    ApiError, ErrorCode, Page, PageSize, PageToken, PersonId, PlatformId, PrincipalKind,
    PrincipalRef, ProposalId, ServicePrincipalId,
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::apply::{self, Decision};
use super::events;
use super::store::{self, Filter, ProposalRow, StoredPayload};

const WS_USER: Credential = Credential::Needs {
    verb: "use",
    resource_kind: "workspace",
};

/// Lists the proposals the caller may see.
pub static LIST_PROPOSALS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/proposals",
    WS_USER,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["created_at", "id"])
.doc(Doc {
    operation_id: "list_proposals",
    summary: "Lists the workspace's proposals, newest first: the ones the caller filed, and the ones whose verb \
              they hold on the object. A page can hold fewer proposals than asked for, or none, and still name a \
              next page.",
    request: None,
    answers: &[Answer::json(200, "The proposals.", page_of::<Proposal>)],
});

/// Reads one proposal.
pub static GET_PROPOSAL: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/proposals/{proposal}",
    WS_USER,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "get_proposal",
    summary: "Reads a proposal with its payload in full: what a person decides on.",
    request: None,
    answers: &[Answer::json(200, "The proposal.", schema::<ProposalDetail>)],
});

/// Takes a proposal back.
pub static WITHDRAW_PROPOSAL: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/proposals/{proposal}:withdraw",
    WS_USER,
    Audit::Action("proposal.withdraw"),
)
.phase(2)
.doc(Doc {
    operation_id: "withdraw_proposal",
    summary: "Takes back a proposal that is still open. Only its proposer can.",
    request: None,
    answers: &[Answer::json(200, "The proposal.", schema::<Proposal>)],
});

/// Who decides: the only operations that take proposals need `manage` on the workspace.
const WS_ADMIN: Credential = Credential::Needs {
    verb: "manage",
    resource_kind: "workspace",
};

/// Accepts a proposal and applies it.
pub static ACCEPT_PROPOSAL: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/proposals/{proposal}:accept",
    WS_ADMIN,
    Audit::Action("proposal.accept"),
)
.phase(2)
.doc(Doc {
    operation_id: "accept_proposal",
    summary: "Accepts an open proposal and applies its change as the caller, who must be a person. The answer is \
              `applied`, or `failed` with the error's class.",
    request: None,
    answers: &[Answer::json(200, "The proposal.", schema::<Proposal>)],
});

/// Rejects a proposal.
pub static REJECT_PROPOSAL: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/proposals/{proposal}:reject",
    WS_ADMIN,
    Audit::Action("proposal.reject"),
)
.phase(2)
.doc(Doc {
    operation_id: "reject_proposal",
    summary: "Rejects an open proposal. The caller must be a person.",
    request: None,
    answers: &[Answer::json(200, "The proposal.", schema::<Proposal>)],
});

/// The entries of this module.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![
        &LIST_PROPOSALS,
        &GET_PROPOSAL,
        &WITHDRAW_PROPOSAL,
        &ACCEPT_PROPOSAL,
        &REJECT_PROPOSAL,
    ]
}

/// The inbox of the workspaces.
#[derive(Clone)]
pub struct Proposals {
    store: Store,
    holds: Arc<dyn HoldsCheck>,
}

impl std::fmt::Debug for Proposals {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Proposals").finish_non_exhaustive()
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    state: Option<ProposalState>,
    page_size: Option<u32>,
    page_token: Option<PageToken>,
}

/// Rows read per round, and rounds, as the context list does.
const ROUND: i64 = 500;
const ROUNDS: usize = 20;

fn internal(cause: krishiv_platform_types::log::Cause) -> ApiError {
    ApiError::new(ErrorCode::Internal, "The server failed to answer.").with_cause(cause)
}

fn db_failed(error: sqlx::Error) -> ApiError {
    internal(store_cause(&error.into()))
}

fn field(name: &str, problem: &str) -> ApiError {
    ApiError::invalid_fields(
        "The request has a field that cannot be used.",
        vec![krishiv_platform_types::FieldProblem {
            field: name.to_owned(),
            problem: problem.to_owned(),
        }],
    )
}

fn proposal_of(text: &str) -> Result<Uuid, ApiError> {
    text.parse::<ProposalId>()
        .map(|id| id.as_uuid())
        .map_err(|_| ApiError::not_found())
}

fn at(us: i64) -> Result<Timestamp, ApiError> {
    Timestamp::from_microsecond(us).map_err(|_| internal("a time is out of range".into()))
}

/// What the API says about one row.
fn answered(row: &ProposalRow) -> Result<Proposal, ApiError> {
    Ok(Proposal {
        id: ProposalId::from_uuid(row.id),
        kind: row.kind,
        proposer: PrincipalRef {
            kind: PrincipalKind::Agent,
            id: ServicePrincipalId::from_uuid(row.proposer_id).to_string(),
            name: Some(row.proposer_name.clone()),
        },
        target: row.target.clone(),
        summary: row.summary.clone(),
        object_type: row.object_type.clone(),
        object_id: row.object_id.clone(),
        verb: row.verb.clone(),
        state: row.state,
        created_at: at(row.created_us)?,
        expires_at: at(row.expires_us)?,
        decided_by: row.decided_by.map(|id| PrincipalRef {
            kind: PrincipalKind::Person,
            id: PersonId::from_uuid(id).to_string(),
            name: None,
        }),
        error_class: row.error_class.clone(),
    })
}

fn payload_of(stored: StoredPayload) -> ProposalPayload {
    match stored {
        StoredPayload::Here(arguments) => ProposalPayload::Here { arguments },
        StoredPayload::Object {
            object,
            sha256,
            bytes,
        } => ProposalPayload::Storage {
            object,
            sha256,
            bytes,
        },
    }
}

pub(super) fn on_proposal(id: &str) -> Changed<'_> {
    Changed {
        table: RecordTable::Workspace,
        object: Object {
            kind: ProposalId::KIND.name,
            id: Some(id),
            name: None,
        },
        changes: &[],
        details: &[],
        compute_id: None,
    }
}

/// A page's request: its size, its place and the filters its token is good for.
struct Paging {
    size: usize,
    after: Option<(i64, Uuid)>,
    filters: String,
    now: Timestamp,
}

impl Paging {
    fn new(
        filters: String,
        size: Option<u32>,
        token: Option<&PageToken>,
    ) -> Result<Self, ApiError> {
        let size = usize::try_from(PageSize::new(size)?.get()).unwrap_or(usize::MAX);
        let now = Timestamp::now();
        let after = match token {
            Some(token) => Some(position(&page::decode(token, &filters, now)?)?),
            None => None,
        };
        Ok(Self {
            size,
            after,
            filters,
            now,
        })
    }

    fn token(&self, (created_us, id): (i64, Uuid)) -> PageToken {
        page::encode(
            vec![json!(created_us), json!(id.to_string())],
            &self.filters,
            self.now,
        )
    }
}

fn position(values: &[Value]) -> Result<(i64, Uuid), ApiError> {
    let found = match values {
        [Value::Number(us), Value::String(id)] => us.as_i64().zip(Uuid::parse_str(id).ok()),
        _ => None,
    };
    found.ok_or_else(|| field("page_token", "It is not a token of this list."))
}

fn place(row: &ProposalRow) -> (i64, Uuid) {
    (row.created_us, row.id)
}

impl Proposals {
    /// The inbox in `store`. `holds` says who may decide on what.
    #[must_use]
    pub fn new(store: Store, holds: Arc<dyn HoldsCheck>) -> Self {
        Self { store, holds }
    }

    async fn begin(&self, caller: &Caller, workspace_id: Uuid) -> Result<TenantTx, ApiError> {
        self.store
            .workspace(caller.org_id, workspace_id)
            .await
            .map_err(|e| internal(store_cause(&e)))
    }

    /// Whether the caller sees the proposal. `admin` is whether they hold `manage` on the workspace.
    fn sees(caller: &Caller, row: &ProposalRow, admin: bool) -> bool {
        row.proposer_id == caller.principal_id
            || (admin && row.verb == "manage" && row.object_type == "workspace")
    }

    async fn admin(&self, caller: &Caller, ws: &str) -> Result<bool, ApiError> {
        let params = [("ws".to_owned(), ws.to_owned())];
        self.holds
            .holds(caller, "manage", "workspace", &params)
            .await
    }

    async fn list(
        &self,
        caller: &Caller,
        ws: &str,
        state: Option<ProposalState>,
        paging: &Paging,
    ) -> Result<Page<Proposal>, ApiError> {
        let workspace_id = workspace_of(ws)?;
        let admin = self.admin(caller, ws).await?;
        let mut tx = self.begin(caller, workspace_id).await?;
        let mut filter = Filter {
            state,
            proposer: None,
            after: paging.after,
        };
        let mut rows: Vec<ProposalRow> = Vec::new();
        let mut next = None;
        'rounds: for _ in 0..ROUNDS {
            let round = store::list(&mut tx, &filter, ROUND)
                .await
                .map_err(db_failed)?;
            let last = i64::try_from(round.len()).unwrap_or(i64::MAX) < ROUND;
            let scanned = round.last().map(place);
            for row in round {
                if !Self::sees(caller, &row, admin) {
                    continue;
                }
                if rows.len() == paging.size {
                    next = rows.last().map(place);
                    break 'rounds;
                }
                rows.push(row);
            }
            if last {
                next = None;
                break;
            }
            filter.after = scanned;
            next = scanned;
        }
        tx.rollback().await.map_err(|e| internal(store_cause(&e)))?;
        let items = rows.iter().map(answered).collect::<Result<Vec<_>, _>>()?;
        Ok(match next {
            Some(next) => Page::with_next(items, paging.token(next)),
            None => Page::last(items),
        })
    }

    async fn detail(
        &self,
        caller: &Caller,
        ws: &str,
        id: Uuid,
    ) -> Result<ProposalDetail, ApiError> {
        let workspace_id = workspace_of(ws)?;
        let admin = self.admin(caller, ws).await?;
        let mut tx = self.begin(caller, workspace_id).await?;
        let row = store::get(&mut tx, id).await.map_err(db_failed)?;
        let stored = match &row {
            Some(row) if Self::sees(caller, row, admin) => {
                store::payload(&mut tx, id).await.map_err(db_failed)?
            }
            _ => None,
        };
        tx.rollback().await.map_err(|e| internal(store_cause(&e)))?;
        match (row, stored) {
            (Some(row), Some(stored)) => Ok(ProposalDetail {
                proposal: answered(&row)?,
                payload: payload_of(stored),
            }),
            _ => Err(ApiError::not_found()),
        }
    }

    async fn decide(
        &self,
        caller: &Caller,
        ws: &str,
        id: Uuid,
        accepted: bool,
        recorder: &Recorder,
    ) -> Result<Response, HttpError> {
        let workspace_id = workspace_of(ws).map_err(HttpError)?;
        let tx = self.begin(caller, workspace_id).await.map_err(HttpError)?;
        let mut attempt = Attempt::begin(tx).await?;
        let decision = Decision {
            workspace: workspace_id,
            id,
            approver: caller.principal_id,
            recorder,
        };
        let (entry, made): (&'static RouteEntry, _) = if accepted {
            let made = apply::accept(attempt.tx(), &decision, &ACCEPT_PROPOSAL).await;
            (&ACCEPT_PROPOSAL, made)
        } else {
            let made = apply::reject(attempt.tx(), &decision, &REJECT_PROPOSAL).await;
            (&REJECT_PROPOSAL, made)
        };
        let text = ProposalId::from_uuid(id).to_string();
        let row = attempt
            .end(recorder, entry, &on_proposal(&text), made)
            .await?;
        Ok(ApiJson(answered(&row).map_err(HttpError)?).into_response())
    }

    async fn withdraw(
        &self,
        caller: &Caller,
        ws: &str,
        id: Uuid,
        recorder: &Recorder,
    ) -> Result<Response, HttpError> {
        let workspace_id = workspace_of(ws).map_err(HttpError)?;
        let admin = self.admin(caller, ws).await.map_err(HttpError)?;
        let tx = self.begin(caller, workspace_id).await.map_err(HttpError)?;
        let mut attempt = Attempt::begin(tx).await?;
        let made = withdraw_in(attempt.tx(), workspace_id, caller, admin, id, recorder).await;
        let text = ProposalId::from_uuid(id).to_string();
        let row = attempt
            .end(recorder, &WITHDRAW_PROPOSAL, &on_proposal(&text), made)
            .await?;
        Ok(ApiJson(answered(&row).map_err(HttpError)?).into_response())
    }
}

async fn withdraw_in(
    tx: &mut TenantTx,
    workspace: Uuid,
    caller: &Caller,
    admin: bool,
    id: Uuid,
    recorder: &Recorder,
) -> Result<ProposalRow, HttpError> {
    if let Some(row) = store::withdraw(tx, id, caller.principal_id)
        .await
        .map_err(|e| HttpError(db_failed(e)))?
    {
        let text = ProposalId::from_uuid(id).to_string();
        recorder
            .record(tx, &WITHDRAW_PROPOSAL, &on_proposal(&text))
            .await?;
        let actor = serde_json::json!({ "principal_id": caller.principal_id.to_string() });
        events::emit(tx, workspace, "proposal.withdrawn", &row, &actor)
            .await
            .map_err(|e| {
                HttpError(
                    ApiError::new(ErrorCode::Internal, "The server failed to answer.")
                        .with_cause(krishiv_platform_api::store_cause(&e)),
                )
            })?;
        return Ok(row);
    }
    // Not withdrawn: say why to a caller who sees it, and nothing to one who does not.
    let row = store::get(tx, id)
        .await
        .map_err(|e| HttpError(db_failed(e)))?
        .filter(|row| Proposals::sees(caller, row, admin))
        .ok_or_else(|| HttpError(ApiError::not_found()))?;
    if row.proposer_id != caller.principal_id {
        return Err(HttpError(ApiError::new(
            ErrorCode::PermissionDenied,
            "Only the proposer can take a proposal back.",
        )));
    }
    Err(HttpError(ApiError::new(
        ErrorCode::Conflict,
        "The proposal is not open any more.",
    )))
}

/// Mounts the five routes.
///
/// # Errors
/// [`MountError`] when a route cannot be mounted.
pub fn mount_proposals<S>(
    router: ApiRouter<S>,
    inbox: &Proposals,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let (list, get, withdraw) = (inbox.clone(), inbox.clone(), inbox.clone());
    let (accept, reject) = (inbox.clone(), inbox.clone());
    router
        .mount(
            &LIST_PROPOSALS,
            move |caller: Option<Extension<Caller>>,
                  Path(ws): Path<String>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(query): ApiQuery<ListQuery>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let filters = page::filters_of(raw.as_deref());
                let paging = Paging::new(filters, query.page_size, query.page_token.as_ref())
                    .map_err(HttpError)?;
                let page = list.list(&caller, &ws, query.state, &paging).await;
                page.map(ApiJson).map_err(HttpError)
            },
        )?
        .mount(
            &GET_PROPOSAL,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, id)): Path<(String, String)>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let id = proposal_of(&id).map_err(HttpError)?;
                get.detail(&caller, &ws, id)
                    .await
                    .map(ApiJson)
                    .map_err(HttpError)
            },
        )?
        .mount(
            &WITHDRAW_PROPOSAL,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, id)): Path<(String, String)>,
                  recorder: Recorder,
                  body: Bytes| async move {
                no_fields(&body).map_err(HttpError)?;
                let caller = signed_in(caller).map_err(HttpError)?;
                let id = proposal_of(&id).map_err(HttpError)?;
                withdraw.withdraw(&caller, &ws, id, &recorder).await
            },
        )?
        .mount(
            &ACCEPT_PROPOSAL,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, id)): Path<(String, String)>,
                  recorder: Recorder,
                  body: Bytes| async move {
                no_fields(&body).map_err(HttpError)?;
                let caller = signed_in(caller).map_err(HttpError)?;
                let id = proposal_of(&id).map_err(HttpError)?;
                accept.decide(&caller, &ws, id, true, &recorder).await
            },
        )?
        .mount(
            &REJECT_PROPOSAL,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, id)): Path<(String, String)>,
                  recorder: Recorder,
                  body: Bytes| async move {
                no_fields(&body).map_err(HttpError)?;
                let caller = signed_in(caller).map_err(HttpError)?;
                let id = proposal_of(&id).map_err(HttpError)?;
                reject.decide(&caller, &ws, id, false, &recorder).await
            },
        )
}
