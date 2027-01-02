// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The handlers of [`crate::access_requests`]: ask for verbs on an object, list, approve and decline.
//!
//! **Who may ask.** An active person who sees the object and lacks one of the verbs. An object the caller cannot see
//! is the same `404` as one that does not exist, on every route, and both are decided by the same reads.
//!
//! **One open request per person and object.** Asking takes an advisory lock on the requester, so two asks at once
//! make one row and the count behind [`OPEN_MAX`] is exact.
//!
//! **Notices.** A new request tells the object's owner, or the owning team's members in the workspace; asking again
//! tells nobody. A decision tells the requester, whose approval also brings the grant's own `share.received`.
//!
//! **Deciding** is one transaction: the permission lock, the caller's `MANAGE`, the request row, the requester's own
//! standing, the grant, the audit record, the event and the requester's notice. A refusal rolls all of it back
//! and the request stays open.
//!
//! **The list** follows `shared.rs`'s paging rule: rounds of candidates, at most [`ROUNDS`], and a token that names
//! only a row the caller was shown.

use std::collections::BTreeSet;

use axum::extract::{Path, RawQuery};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Caller, HttpError, MountError, RouteEntry, page,
};
use krishiv_platform_store::notices::{self, NewNotice};
use krishiv_platform_store::records::audit::{
    AuditRecord, Object, Outcome as RecordOutcome, Party, RecordTable,
};
use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_types::{
    AccessRequestId, ApiError, ErrorCode, PageSize, PageToken, PersonId, PlatformId, PrincipalKind,
    PrincipalRef, ServicePrincipalId,
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::access_requests::{
    ACCESS_REQUEST_APPROVE, ACCESS_REQUEST_CREATE, ACCESS_REQUEST_DECLINE, ACCESS_REQUESTS,
    AccessRequest, AccessRequestApprove, AccessRequestCreate, AccessRequestPage,
    AccessRequestState, MESSAGE_MAX, OPEN_MAX, askable, asks,
};
use crate::check::workspace_node;
use crate::decide::failure;
use crate::decision::{Kind, Node, Outcome, State, Verb};
use crate::grant_read::{Named, principal_refs};
use crate::grant_routes::{
    GrantRoutes, Listed, Refusal, action, hidden_from, parse_object, principal_party, problem,
    signed_in, unkeyed, workspace_of,
};
use crate::read::{decide_many, lock_permissions, lock_principal, read_in};
use crate::shared::{After, ROUND, ROUNDS, after_of};
use crate::write::{self, Add, End, Entry, GrantOutcome, GrantWrite, Securable, WriteError};

/// The columns of [`Row`], in order.
const COLUMNS: &str = "id, requester_id, object_type, object_id, verbs, message, state, \
     to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created, \
     to_char(decided_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS decided, \
     decided_by, version";

/// One row of `access_requests`.
#[derive(Debug, Clone, sqlx::FromRow)]
struct Row {
    id: Uuid,
    requester_id: Uuid,
    object_type: String,
    object_id: String,
    verbs: Vec<String>,
    message: String,
    state: String,
    created: String,
    decided: Option<String>,
    decided_by: Option<Uuid>,
    version: i64,
}

/// `?page_size=&page_token=`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    page_size: Option<u32>,
    page_token: Option<PageToken>,
}

/// What a decision does to the request.
enum Decide {
    Approve(Vec<String>),
    Decline,
}

/// A decision under way: the caller's side of it and the object it is about.
struct Deciding<'a> {
    caller: Caller,
    recorder: &'a Recorder,
    entry: &'static RouteEntry,
    workspace: Uuid,
    request: Uuid,
    kind: Kind,
    listed: &'a Listed,
    object: &'a Named,
}

fn db(error: sqlx::Error) -> ApiError {
    failure(&StoreError::from(error))
}

/// The verbs of a body: at least one, each once, each one that may be asked for on `kind`; a single value of a tag
/// (`tag/<id>=<value>`) takes `READ` only.
fn verbs_of(kind: Kind, wire: &str, words: &[String]) -> Result<Vec<Verb>, ApiError> {
    let refuse = |why: &str| {
        let words: Vec<&str> = askable(kind).iter().map(|v| v.columns().0).collect();
        let error = ApiError::invalid_fields(
            "These verbs cannot be asked for on this object.",
            vec![problem("verbs", why)],
        );
        if words.is_empty() {
            error.with_hint("Ask an admin of the workspace for access to it.")
        } else {
            error.with_hint(format!("Send one or more of {}.", words.join(", ")))
        }
    };
    let one_value = matches!(kind, Kind::Tag) && wire.contains('=');
    let mut verbs: Vec<Verb> = Vec::new();
    for word in words {
        let verb = Verb::from_columns(word, "")
            .filter(|&v| asks(kind, v) && (!one_value || v == Verb::Read))
            .ok_or_else(|| refuse("holds a verb that cannot be asked for here"))?;
        if verbs.contains(&verb) {
            return Err(refuse("names a verb twice"));
        }
        verbs.push(verb);
    }
    if verbs.is_empty() {
        return Err(refuse("is empty"));
    }
    Ok(verbs)
}

fn words_of(verbs: &[Verb]) -> Vec<String> {
    verbs.iter().map(|v| v.columns().0.to_owned()).collect()
}

fn state_of(word: &str) -> Result<AccessRequestState, ApiError> {
    match word {
        "open" => Ok(AccessRequestState::Open),
        "approved" => Ok(AccessRequestState::Approved),
        "declined" => Ok(AccessRequestState::Declined),
        "withdrawn" => Ok(AccessRequestState::Withdrawn),
        _ => Err(unkeyed("access_requests.state holds an unknown word")),
    }
}

/// The rows as the wire has them; `rows` pairs each with its object as the caller may see it.
async fn wire(tx: &mut TenantTx, rows: Vec<(Row, Listed)>) -> Result<Vec<AccessRequest>, ApiError> {
    let ids: BTreeSet<Uuid> = rows
        .iter()
        .flat_map(|(row, _)| [Some(row.requester_id), row.decided_by])
        .flatten()
        .collect();
    let refs = principal_refs(tx, &ids).await.map_err(|e| failure(&e))?;
    // A principal deleted since keeps its id and has no name: only a person asks, and only a service principal is
    // ever deleted after it decided.
    let named = |id: Uuid, kind: PrincipalKind| {
        refs.get(&id).cloned().unwrap_or_else(|| PrincipalRef {
            id: if kind == PrincipalKind::Person {
                PersonId::from_uuid(id).to_string()
            } else {
                ServicePrincipalId::from_uuid(id).to_string()
            },
            kind,
            name: None,
        })
    };
    rows.into_iter()
        .map(|(row, listed)| {
            Ok(AccessRequest {
                id: AccessRequestId::from_uuid(row.id).to_string(),
                object: listed
                    .path
                    .last()
                    .map(Named::object)
                    .ok_or_else(|| unkeyed("an object has no path"))?,
                name: listed.name,
                requester: named(row.requester_id, PrincipalKind::Person),
                verbs: row.verbs,
                message: row.message,
                state: state_of(&row.state)?,
                created_at: row.created,
                decided_at: row.decided,
                decided_by: row
                    .decided_by
                    .map(|id| named(id, PrincipalKind::ServicePrincipal)),
                version: row.version,
            })
        })
        .collect()
}

async fn wire_one(tx: &mut TenantTx, row: Row, listed: Listed) -> Result<Response, ApiError> {
    let mut made = wire(tx, vec![(row, listed)]).await?;
    let one = made
        .pop()
        .ok_or_else(|| unkeyed("the request was not read back"))?;
    Ok(Json(one).into_response())
}

/// The live event of a changed request: the console reads the list again.
async fn announce(
    tx: &mut TenantTx,
    caller: Caller,
    workspace: Uuid,
    entry: &'static RouteEntry,
    row: &Row,
) -> Result<(), ApiError> {
    let actor = json!({ "principal_id": caller.principal_id.to_string() }).to_string();
    write::event(
        tx,
        workspace,
        &actor,
        action(entry),
        ("access_request", row.id, row.version),
        &json!({}),
    )
    .await
    .map_err(|e| failure(&e))
}

/// Writes a notice about the request `row` to each of `people`.
async fn tell(
    tx: &mut TenantTx,
    caller: Caller,
    workspace: Uuid,
    kind: notices::Kind,
    row: &Row,
    people: &[Uuid],
) -> Result<(), ApiError> {
    let actor = json!({ "principal_id": caller.principal_id.to_string() }).to_string();
    let notice = NewNotice {
        kind,
        workspace: Some(workspace),
        subject_kind: "access_request",
        subject_id: &AccessRequestId::from_uuid(row.id).to_string(),
        actor: &actor,
    };
    notices::write(tx, &notice, people)
        .await
        .map_err(|e| failure(&e))
}

fn grant_failure(error: &WriteError) -> ApiError {
    match error {
        WriteError::Agent { .. } => ApiError::new(
            ErrorCode::Conflict,
            "The requester is an agent, which takes no such grant.",
        ),
        WriteError::NoGrantee(_) => gone_requester(),
        WriteError::InTrash { .. } | WriteError::Gone { .. } => ApiError::not_found(),
        WriteError::Store(e) => failure(e),
        WriteError::Both(_) | WriteError::EndOnManage(_) | WriteError::PastEnd(_) => {
            unkeyed("an approval wrote a grant that cannot be")
        }
    }
}

fn gone_requester() -> ApiError {
    ApiError::new(
        ErrorCode::Conflict,
        "The person who asked can no longer use this workspace.",
    )
    .with_hint("Decline the request, or approve it once they are back.")
}

impl GrantRoutes {
    /// `details.access_request` of a refused, visible object: what the caller would ask for and who owns it. `None`
    /// when nothing can be asked for: a kind without askable verbs or without a resolver, an object without an owner,
    /// and a caller who is not an active person.
    ///
    /// # Errors
    ///
    /// The store's failure.
    pub(crate) async fn request_detail(
        &self,
        caller: &Caller,
        workspace: Uuid,
        node: &Node,
    ) -> Result<Option<serde_json::Map<String, Value>>, ApiError> {
        let (Some(resolver), Some(owner)) = (self.resolver(node.kind), node.owner) else {
            return Ok(None);
        };
        if askable(node.kind).is_empty() {
            return Ok(None);
        }
        let mut tx = self.begin(*caller, workspace).await?;
        let path = [workspace_node(workspace)];
        let read = read_in(&mut tx, workspace, caller.principal_id, &[&path])
            .await
            .map_err(|e| failure(&e))?;
        if !read.subject.person || read.subject.state != State::Active {
            return Ok(None);
        }
        let owner = principal_refs(&mut tx, &BTreeSet::from([owner]))
            .await
            .map_err(|e| failure(&e))?
            .into_values()
            .next();
        drop(tx);
        let ids = [node.id.clone()];
        let listed = resolver
            .listed(self.store(), caller.org_id, workspace, &ids)
            .await
            .map_err(|e| failure(&e))?
            .into_iter()
            .next()
            .flatten();
        let (Some(owner), Some(listed)) = (owner, listed) else {
            return Ok(None);
        };
        let Some(object) = listed.path.last().map(Named::object) else {
            return Ok(None);
        };
        let detail = json!({
            "object": object,
            "name": listed.name,
            "owner": { "id": owner.id, "name": owner.name },
        });
        Ok(Some(serde_json::Map::from_iter([(
            "access_request".to_owned(),
            detail,
        )])))
    }

    /// The object of a stored request, by its node id; `None` when it is gone, in the trash or of a kind this server
    /// does not resolve.
    async fn stored(
        &self,
        caller: Caller,
        workspace: Uuid,
        row: &Row,
    ) -> Result<Option<(Kind, Listed)>, ApiError> {
        let Some(kind) = Kind::from_word(&row.object_type) else {
            return Ok(None);
        };
        let Some(resolver) = self.resolver(kind) else {
            return Ok(None);
        };
        let ids = [row.object_id.clone()];
        let found = resolver
            .listed(self.store(), caller.org_id, workspace, &ids)
            .await
            .map_err(|e| failure(&e))?;
        Ok(found.into_iter().next().flatten().map(|l| (kind, l)))
    }

    /// `POST …/access-requests`.
    async fn ask(
        &self,
        caller: Caller,
        recorder: &Recorder,
        ws: &str,
        body: AccessRequestCreate,
    ) -> Result<Response, ApiError> {
        let workspace = workspace_of(ws)?;
        let (kind, wire_id) = parse_object(&body.object)?;
        let verbs = verbs_of(kind, wire_id, &body.verbs)?;
        let message = body.message.unwrap_or_default();
        if message.contains('\0') {
            return Err(ApiError::invalid_fields(
                "The message has a character that cannot be stored.",
                vec![problem("message", "has a NUL character")],
            ));
        }
        if message.chars().count() > MESSAGE_MAX {
            return Err(ApiError::invalid_fields(
                "The message is too long.",
                vec![problem("message", "is longer than 500 characters")],
            ));
        }
        let found = self.resolve(caller.org_id, workspace, &body.object).await?;
        let nodes = Self::nodes(workspace, &body.object, found.as_deref());

        // Read before the locks, so no second connection is taken while they are held; also for an object that is not
        // there, so that the time of the answer does not tell it from a hidden one. An id that finds nothing is read
        // as it was given: the form of an id decides how many reads it takes.
        let object = found.as_deref().and_then(<[Named]>::last);
        let resolver = self.resolver(kind);
        let node_id = match object {
            Some(object) => object.node.id.clone(),
            None if resolver.is_some_and(|r| r.is_id(wire_id)) => wire_id.to_owned(),
            None => Uuid::nil().to_string(),
        };
        let listed = match resolver {
            Some(resolver) => resolver
                .listed(
                    self.store(),
                    caller.org_id,
                    workspace,
                    std::slice::from_ref(&node_id),
                )
                .await
                .map_err(|e| failure(&e))?
                .into_iter()
                .next()
                .flatten(),
            None => None,
        };

        // One transaction decides and writes: a right lost or an object dropped meanwhile is seen, or waits.
        let mut tx = self.begin(caller, workspace).await?;
        lock_permissions(&mut tx, workspace)
            .await
            .map_err(|e| failure(&e))?;
        lock_principal(&mut tx, caller.principal_id)
            .await
            .map_err(|e| failure(&e))?;
        let read = read_in(&mut tx, workspace, caller.principal_id, &[&nodes])
            .await
            .map_err(|e| failure(&e))?;
        if !read.subject.person || read.subject.state != State::Active {
            return Err(ApiError::new(
                ErrorCode::PermissionDenied,
                "Only a person can ask for access.",
            )
            .with_hint("Ask an admin of the workspace to grant it."));
        }
        let outcomes: Vec<Outcome> = verbs
            .iter()
            .map(|&verb| read.decide(workspace, &nodes, verb).outcome)
            .collect();
        // The record names the first verb asked for, whichever one hides the object.
        let asked = verbs.first().map_or("USE", |verb| verb.columns().0);
        let Some(object) = object else {
            return Err(self.unseen(&body.object, None, asked));
        };
        if outcomes.contains(&Outcome::Hidden) {
            return Err(self.unseen(&body.object, Some(&object.wire), asked));
        }
        let live = matches!(
            write::lock_securable(&mut tx, (caller.org_id, workspace), kind, &object.node.id)
                .await
                .map_err(|e| failure(&e))?,
            Securable::Live | Securable::NoTrash
        );
        let Some(listed) = listed.filter(|_| live) else {
            return Err(ApiError::not_found());
        };

        let mut attempt = Attempt::begin(tx).await.map_err(|e| e.0)?;
        let words = words_of(&verbs);
        let made = async {
            if outcomes.iter().all(|o| *o == Outcome::Allowed) {
                return Err(ApiError::invalid_fields(
                    "You already have this access.",
                    vec![problem("verbs", "are all held already")],
                ));
            }
            let tx = attempt.tx();
            let row = save(tx, caller, workspace, object, &words, &message).await?;
            announce(tx, caller, workspace, &ACCESS_REQUEST_CREATE, &row).await?;
            // The first ask only: asking again changes the open request.
            if row.version == 1
                && let Some(owner) = object.node.owner
            {
                let mut owners = notices::members_reached(tx, workspace, &[owner])
                    .await
                    .map_err(|e| failure(&e))?;
                owners.retain(|person| *person != caller.principal_id);
                let kind = notices::Kind::AccessRequestReceived;
                tell(tx, caller, workspace, kind, &row, &owners).await?;
            }
            let id = AccessRequestId::from_uuid(row.id).to_string();
            Ok::<_, ApiError>((wire_one(tx, row, listed).await?, id))
        }
        .await;
        let (made, id) = match made {
            Ok((response, id)) => (Ok(response), id),
            Err(error) => (Err(error), String::new()),
        };
        end(
            attempt,
            recorder,
            &ACCESS_REQUEST_CREATE,
            (kind, &object.wire),
            &[("request", &id), ("verbs", &words.join(","))],
            made,
        )
        .await
    }

    /// `POST …/access-requests/{request}:approve` and `:decline`.
    async fn answer_request(
        &self,
        caller: Caller,
        recorder: &Recorder,
        (ws, request): (&str, &str),
        verbs: Option<&[String]>,
    ) -> Result<Response, ApiError> {
        let workspace = workspace_of(ws)?;
        let request = request
            .parse::<AccessRequestId>()
            .map_err(|_| ApiError::not_found())?
            .as_uuid();
        let mut tx = self.begin(caller, workspace).await?;
        let row = one(&mut tx, workspace, request, false).await?;
        drop(tx);
        let row = row.ok_or_else(ApiError::not_found)?;
        let (kind, listed) = self
            .stored(caller, workspace, &row)
            .await?
            .ok_or_else(ApiError::not_found)?;
        let object = listed
            .path
            .last()
            .ok_or_else(|| unkeyed("an object has no path"))?;
        let deciding = Deciding {
            caller,
            recorder,
            entry: if verbs.is_some() {
                &ACCESS_REQUEST_APPROVE
            } else {
                &ACCESS_REQUEST_DECLINE
            },
            workspace,
            request,
            kind,
            listed: &listed,
            object,
        };

        let nodes: Vec<Node> = listed.path.iter().map(|n| n.node.clone()).collect();
        let mut tx = self.begin(caller, workspace).await?;
        // The requester's row before the permission lock, as a deactivation takes them: the other order would be a
        // deadlock with it. It is held for `requester_stands`.
        if verbs.is_some() {
            lock_principal(&mut tx, row.requester_id)
                .await
                .map_err(|e| failure(&e))?;
        }
        // Takes the permission lock and locks the caller's own rows.
        let refusal = match Self::manage_in(&mut tx, caller, workspace, &nodes).await? {
            Outcome::Hidden => return Err(hidden_from(kind, &object.wire, "MANAGE")),
            Outcome::Allowed if row.requester_id == caller.principal_id => Some(
                ApiError::new(
                    ErrorCode::PermissionDenied,
                    "You cannot decide your own request.",
                )
                .with_hint("Somebody else who manages the object decides it."),
            ),
            Outcome::Allowed => None,
            Outcome::Denied | Outcome::Inactive(_) => Some(
                ApiError::new(
                    ErrorCode::PermissionDenied,
                    "Deciding a request needs MANAGE on the object.",
                )
                .with_hint("Ask someone who manages the object to decide it."),
            ),
        };
        if let Some(error) = refusal {
            drop(tx);
            self.refused(
                &Refusal {
                    caller,
                    recorder,
                    workspace,
                    entry: deciding.entry,
                    kind,
                    wire_id: &object.wire,
                },
                None,
            )
            .await?;
            return Err(error);
        }
        // Read only now: whoever may not decide learns nothing about the verbs of the kind or the request's state.
        let decide = match verbs {
            Some(words) => Decide::Approve(words_of(&verbs_of(kind, &object.wire, words)?)),
            None => Decide::Decline,
        };
        deciding.finish(tx, &decide).await
    }

    /// `GET …/access-requests` (module doc).
    async fn requests(
        &self,
        caller: Caller,
        ws: &str,
        raw: Option<&str>,
        query: ListQuery,
    ) -> Result<Response, ApiError> {
        let workspace = workspace_of(ws)?;
        let size = usize::try_from(PageSize::new(query.page_size)?.get()).unwrap_or(usize::MAX);
        let filters = page::filters_of(raw);
        let mut after = match &query.page_token {
            None => None,
            Some(token) => Some(after_of(&page::decode(
                token,
                &filters,
                jiff::Timestamp::now(),
            )?)?),
        };
        // One row over the page says whether there is a next one.
        let wanted = size.saturating_add(1);
        let mut kept: Vec<(Row, Listed)> = Vec::new();
        let mut ended = false;
        for _ in 0..ROUNDS {
            let mut tx = self.begin(caller, workspace).await?;
            let round = candidates(&mut tx, workspace, caller.principal_id, after.as_ref()).await?;
            drop(tx);
            ended = i64::try_from(round.len()).unwrap_or(i64::MAX) < ROUND;
            after = round.last().map(|r| (r.created.clone(), r.id)).or(after);
            kept.extend(self.allowed(caller, workspace, round).await?);
            if ended || kept.len() >= wanted {
                break;
            }
        }
        let more = kept.len() > size;
        kept.truncate(size);
        let next_page_token = match kept.last() {
            Some((last, _)) if more => Some(page::encode(
                vec![
                    Value::String(last.created.clone()),
                    Value::String(last.id.to_string()),
                ],
                &filters,
                jiff::Timestamp::now(),
            )),
            _ => None,
        };
        let mut tx = self.begin(caller, workspace).await?;
        let items = wire(&mut tx, kept).await?;
        Ok(Json(AccessRequestPage {
            items,
            truncated: !ended && !more,
            next_page_token,
        })
        .into_response())
    }

    /// The rows of `round` the caller is shown: the object is visible, and the request is the caller's own or on an
    /// object they manage.
    async fn allowed(
        &self,
        caller: Caller,
        workspace: Uuid,
        round: Vec<Row>,
    ) -> Result<Vec<(Row, Listed)>, ApiError> {
        let objects: Vec<(&str, &str)> = round
            .iter()
            .map(|r| (r.object_type.as_str(), r.object_id.as_str()))
            .collect();
        let visible = self.visible(caller, workspace, &objects).await?;
        let seen: Vec<(Row, Listed)> = round
            .into_iter()
            .zip(visible)
            .filter_map(|(row, listed)| Some((row, listed?)))
            .collect();
        let paths: Vec<Vec<Node>> = seen
            .iter()
            .filter(|(row, _)| row.requester_id != caller.principal_id)
            .map(|(_, l)| l.path.iter().map(|n| n.node.clone()).collect())
            .collect();
        let slices: Vec<&[Node]> = paths.iter().map(Vec::as_slice).collect();
        let mut manages = if slices.is_empty() {
            Vec::new()
        } else {
            decide_many(
                self.store(),
                caller.org_id,
                workspace,
                caller.principal_id,
                Verb::Manage,
                &slices,
            )
            .await
            .map_err(|e| failure(&e))?
        }
        .into_iter();
        Ok(seen
            .into_iter()
            .filter(|(row, _)| {
                row.requester_id == caller.principal_id
                    || manages
                        .next()
                        .is_some_and(|d| d.outcome == Outcome::Allowed)
            })
            .collect())
    }
}

/// Ends `attempt`: the allowed record in its transaction, then the commit; or, for a refusal, nothing but the failed
/// record.
async fn end(
    mut attempt: Attempt,
    recorder: &Recorder,
    entry: &'static RouteEntry,
    (kind, wire_id): (Kind, &str),
    details: &[(&str, &str)],
    made: Result<Response, ApiError>,
) -> Result<Response, ApiError> {
    let on = Changed {
        table: RecordTable::Workspace,
        object: Object {
            kind: kind.word(),
            id: Some(wire_id),
            name: None,
        },
        changes: &[],
        details,
        compute_id: None,
    };
    let made = match made {
        Ok(response) => recorder
            .record(attempt.tx(), entry, &on)
            .await
            .map(|()| response),
        Err(error) => Err(HttpError(error)),
    };
    attempt
        .end(recorder, entry, &on, made)
        .await
        .map_err(|e| e.0)
}

impl Deciding<'_> {
    /// Decides in `tx`, which holds the permission lock and has allowed the caller.
    async fn finish(self, tx: TenantTx, decide: &Decide) -> Result<Response, ApiError> {
        let mut attempt = Attempt::begin(tx).await.map_err(|e| e.0)?;
        let made = self.decided(attempt.tx(), decide).await;
        let id = AccessRequestId::from_uuid(self.request).to_string();
        let (made, requester, verbs) = match made {
            Ok((response, row)) => (
                Ok(response),
                row.requester_id.to_string(),
                row.verbs.join(","),
            ),
            Err(error) => (Err(error), String::new(), String::new()),
        };
        end(
            attempt,
            self.recorder,
            self.entry,
            (self.kind, &self.object.wire),
            &[
                ("request", &id),
                ("requester", &requester),
                ("verbs", &verbs),
            ],
            made,
        )
        .await
    }

    async fn decided(
        &self,
        tx: &mut TenantTx,
        decide: &Decide,
    ) -> Result<(Response, Row), ApiError> {
        // The object before the request, as a purge takes them (it deletes the object's requests while it holds the
        // object's row). Only the lock is wanted here, so what it found is dropped: `grant_write` reads the state again
        // under the same lock, and it is what refuses an object that is in the trash or gone.
        if matches!(decide, Decide::Approve(_)) {
            write::lock_securable(
                tx,
                (self.caller.org_id, self.workspace),
                self.kind,
                &self.object.node.id,
            )
            .await
            .map_err(|e| failure(&e))?;
        }
        let row = one(tx, self.workspace, self.request, true)
            .await?
            .ok_or_else(ApiError::not_found)?;
        if row.state != "open" {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                "The request has been decided already.",
            )
            .with_hint("Read the list again."));
        }
        let (state, verbs) = match decide {
            Decide::Decline => ("declined", row.verbs.clone()),
            Decide::Approve(words) => {
                self.requester_stands(tx, row.requester_id).await?;
                self.grant(tx, row.requester_id, words).await?;
                ("approved", words.clone())
            }
        };
        let row: Row = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "UPDATE access_requests SET state = $3, verbs = $4, decided_by = $5, decided_at = now(), \
             version = version + 1 WHERE workspace_id = $1 AND id = $2 RETURNING {COLUMNS}"
        )))
        .bind(self.workspace)
        .bind(self.request)
        .bind(state)
        .bind(&verbs)
        .bind(self.caller.principal_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(db)?;
        announce(tx, self.caller, self.workspace, self.entry, &row).await?;
        let kind = match decide {
            Decide::Approve(_) => notices::Kind::AccessRequestApproved,
            Decide::Decline => notices::Kind::AccessRequestDeclined,
        };
        // Nobody who has left the workspace.
        let requester = notices::members_reached(tx, self.workspace, &[row.requester_id])
            .await
            .map_err(|e| failure(&e))?;
        tell(tx, self.caller, self.workspace, kind, &row, &requester).await?;
        let response = wire_one(tx, row.clone(), self.listed.clone()).await?;
        Ok((response, row))
    }

    /// The requester, whose row `tx` has locked, is still an active person who can use the workspace.
    async fn requester_stands(&self, tx: &mut TenantTx, requester: Uuid) -> Result<(), ApiError> {
        let path = [workspace_node(self.workspace)];
        let read = read_in(tx, self.workspace, requester, &[&path])
            .await
            .map_err(|e| failure(&e))?;
        let stands = read.subject.person
            && read.subject.state == State::Active
            && read.decide(self.workspace, &path, Verb::Use).outcome == Outcome::Allowed;
        if stands {
            Ok(())
        } else {
            Err(gone_requester())
        }
    }

    async fn grant(
        &self,
        tx: &mut TenantTx,
        grantee: Uuid,
        words: &[String],
    ) -> Result<(), ApiError> {
        let adds: Vec<Add> = words
            .iter()
            .filter_map(|word| Verb::from_columns(word, ""))
            .map(|verb| Add {
                entry: Entry { verb, grantee },
                end: End::Keep,
            })
            .collect();
        let principal = principal_party(tx, self.caller.principal_id).await?;
        let mut record = AuditRecord::new(
            Uuid::nil(),
            RecordTable::Workspace,
            action(&crate::grants::GRANT_ADD),
            RecordOutcome::Allowed,
        );
        record.principal = Some(Party {
            id: &principal.0,
            name: None,
            kind: principal.1,
        });
        self.recorder.fill(&mut record);
        let actor = json!({ "principal_id": self.caller.principal_id.to_string() }).to_string();
        let written = write::grant_write(
            tx,
            &GrantWrite {
                org: self.caller.org_id,
                workspace: self.workspace,
                kind: self.kind,
                object_id: &self.object.node.id,
                object_wire: &self.object.wire,
                adds: &adds,
                removes: &[],
                granted_by: self.caller.principal_id,
                if_match: None,
                record,
                actor: &actor,
            },
        )
        .await
        .map_err(|e| grant_failure(&e))?;
        match written {
            GrantOutcome::Stale { .. } => Err(unkeyed("a grant without If-Match was stale")),
            _ => Ok(()),
        }
    }
}

/// One request of the workspace; `lock` takes the row for the transaction.
async fn one(
    tx: &mut TenantTx,
    workspace: Uuid,
    request: Uuid,
    lock: bool,
) -> Result<Option<Row>, ApiError> {
    let lock = if lock { "FOR UPDATE" } else { "" };
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM access_requests WHERE workspace_id = $1 AND id = $2 {lock}"
    )))
    .bind(workspace)
    .bind(request)
    .fetch_optional(&mut **tx)
    .await
    .map_err(db)
}

/// Writes the caller's open request on `object`: the open one changed, or a new one within [`OPEN_MAX`].
async fn save(
    tx: &mut TenantTx,
    caller: Caller,
    workspace: Uuid,
    object: &Named,
    verbs: &[String],
    message: &str,
) -> Result<Row, ApiError> {
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended('access_requests:' || $1::text, 0))",
    )
    .bind(caller.principal_id)
    .execute(&mut **tx)
    .await
    .map_err(db)?;
    let changed: Option<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "UPDATE access_requests SET verbs = $5, message = $6, version = version + 1 \
         WHERE workspace_id = $1 AND requester_id = $2 AND object_type = $3 AND object_id = $4 AND state = 'open' \
         RETURNING {COLUMNS}"
    )))
    .bind(workspace)
    .bind(caller.principal_id)
    .bind(object.node.kind.word())
    .bind(&object.node.id)
    .bind(verbs)
    .bind(message)
    .fetch_optional(&mut **tx)
    .await
    .map_err(db)?;
    if let Some(row) = changed {
        return Ok(row);
    }
    let open: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM access_requests WHERE workspace_id = $1 AND requester_id = $2 AND state = 'open'",
    )
    .bind(workspace)
    .bind(caller.principal_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(db)?;
    if open >= OPEN_MAX {
        return Err(ApiError::new(
            ErrorCode::QuotaExceeded,
            "You have 100 open access requests in this workspace.",
        )
        .with_hint("Wait until some are decided."));
    }
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "INSERT INTO access_requests (org_id, workspace_id, id, requester_id, object_type, object_id, verbs, message) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8) RETURNING {COLUMNS}"
    )))
    .bind(caller.org_id)
    .bind(workspace)
    .bind(Uuid::now_v7())
    .bind(caller.principal_id)
    .bind(object.node.kind.word())
    .bind(&object.node.id)
    .bind(verbs)
    .bind(message)
    .fetch_one(&mut **tx)
    .await
    .map_err(db)
}

/// The next [`ROUND`] rows after `after`, newest first: the caller's own in any state and everybody's open ones.
async fn candidates(
    tx: &mut TenantTx,
    workspace: Uuid,
    principal: Uuid,
    after: Option<&After>,
) -> Result<Vec<Row>, ApiError> {
    // Two limited reads, so each walks its own index.
    let (at, id) = after.map_or((None, None), |(at, id)| (Some(at.as_str()), Some(*id)));
    let page = "($3::text IS NULL OR (created_at, id) < ($3::text::timestamptz, $4::uuid)) \
                ORDER BY created_at DESC, id DESC LIMIT $5";
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM (\
           (SELECT * FROM access_requests WHERE workspace_id = $1 AND requester_id = $2 AND {page}) \
           UNION ALL \
           (SELECT * FROM access_requests WHERE workspace_id = $1 AND state = 'open' AND requester_id <> $2 AND {page})\
         ) AS found ORDER BY created_at DESC, id DESC LIMIT $5"
    )))
    .bind(workspace)
    .bind(principal)
    .bind(at)
    .bind(id)
    .bind(ROUND)
    .fetch_all(&mut **tx)
    .await
    .map_err(db)
}

/// Mounts the routes of [`crate::access_requests`] on `router`, answered from `routes`, whose resolvers say which
/// kinds can be asked for.
///
/// # Errors
///
/// A [`MountError`] when a route is mounted twice.
pub fn mount_access_requests<S>(
    router: ApiRouter<S>,
    routes: &GrantRoutes,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let list = routes.clone();
    let ask = routes.clone();
    let approve = routes.clone();
    let decline = routes.clone();
    router
        .mount(
            &ACCESS_REQUESTS,
            move |caller: Option<Extension<Caller>>,
                  Path(ws): Path<String>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(query): ApiQuery<ListQuery>| async move {
                let caller = signed_in(caller)?;
                list.requests(caller, &ws, raw.as_deref(), query)
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            &ACCESS_REQUEST_CREATE,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path(ws): Path<String>,
                  ApiJson(body): ApiJson<AccessRequestCreate>| async move {
                let caller = signed_in(caller)?;
                ask.ask(caller, &recorder, &ws, body)
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            &ACCESS_REQUEST_APPROVE,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, request)): Path<(String, String)>,
                  ApiJson(body): ApiJson<AccessRequestApprove>| async move {
                let caller = signed_in(caller)?;
                approve
                    .answer_request(caller, &recorder, (&ws, &request), Some(&body.verbs))
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            &ACCESS_REQUEST_DECLINE,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, request)): Path<(String, String)>| async move {
                let caller = signed_in(caller)?;
                decline
                    .answer_request(caller, &recorder, (&ws, &request), None)
                    .await
                    .map_err(HttpError)
            },
        )
}
