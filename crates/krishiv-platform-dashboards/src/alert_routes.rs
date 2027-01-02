// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The alerts' handlers, with the rules of `routes`: a caller has every verb on an alert they made and otherwise what
//! they hold on the kind; one they may not read is absent. A saved alert is evaluated on its schedule by
//! [`AlertEvaluator`](crate::evaluator::AlertEvaluator); `:evaluate` is a trial: it keeps no
//! evaluation and leaves the alert's state as it is. The audit log has its call.
//!
//! Whoever saves a document becomes the principal the alert runs as. So the saver must be able to read the saved query
//! at every save, also when the alert already read it.

use std::sync::Arc;

use axum::Extension;
use axum::body::Bytes;
use axum::extract::{Path, RawQuery};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::idempotency::{self, IdempotentRequest, Reservation, StoredAnswer};
use krishiv_platform_api::page::{decode, encode, filters_of};
use krishiv_platform_api::statement_read::StatementReads;
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Caller, ETag, HttpError, IfMatch, MountError, RouteEntry,
    store_error, time_text,
};
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{
    AlertId, ApiError, ErrorCode, FieldProblem, Page, PageSize, PersonId, PlatformId, StatementId,
    WorkspaceId,
};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::alert::Alert;
use crate::alert_api::{
    AlertEvaluation, AlertObject, CREATE_ALERT, CreateAlert, DELETE_ALERT, EVALUATE_ALERT,
    EXPORT_ALERT, GET_ALERT, LIST_ALERTS, LIST_EVALUATIONS, UPDATE_ALERT, UpdateAlert,
};
use crate::alert_recipients::{self, MAX_RECIPIENTS};
use crate::alert_store::{
    self, ALERT, AlertChange, AlertError, AlertRow, EvaluationRow, MAX_ENABLED, Saved,
};
use crate::api::{ObjectExport, ObjectPrivilege};
use crate::evaluate::Evaluations;
use crate::routes::{
    Act, Dashboards, ListQuery, PageQuery, Readable, author, bad_field, creator, cut, exported,
    internal, object_body, on_row, page, recorded_as, refused, signed_in, workspace_of,
};
use crate::store::{Author, Kind, ListFilter};

/// No alert of that id that the caller may read.
pub const KRISHIV_ALERT_NOT_FOUND: &str = "KRISHIV_ALERT_NOT_FOUND";
/// The saved query is at another version than the one the save names.
pub const KRISHIV_ALERT_QUERY_MOVED: &str = "KRISHIV_ALERT_QUERY_MOVED";
/// The caller may not be the principal an alert runs as.
pub const KRISHIV_ALERT_RUN_AS_NOT_ALLOWED: &str = "KRISHIV_ALERT_RUN_AS_NOT_ALLOWED";
/// The workspace has as many enabled alerts as it may have.
pub const KRISHIV_ALERT_LIMIT_EXCEEDED: &str = "KRISHIV_ALERT_LIMIT_EXCEEDED";

pub(crate) fn no_alert(text: &str) -> ApiError {
    absent(ApiError::not_found(), text)
}

/// [`no_alert`] for an alert that is there and that the caller may not read: the same answer, marked for the record.
fn hidden(text: &str) -> ApiError {
    absent(ApiError::hidden(), text)
}

fn absent(error: ApiError, text: &str) -> ApiError {
    error
        .with_class(KRISHIV_ALERT_NOT_FOUND, None)
        .with_cause(Cause::new("alert ").length_of(text))
}

/// An alert store call's refusal as the API answers it.
pub(crate) fn alert_refused(error: AlertError) -> ApiError {
    match error {
        AlertError::Store(error) => refused(error),
        AlertError::QueryMoved {
            name,
            named,
            current,
        } => ApiError::new(
            ErrorCode::Conflict,
            format!(
                "The saved query `{name}` is at version {current}, not {named}. Read it again before the alert runs it."
            ),
        )
        .with_class(KRISHIV_ALERT_QUERY_MOVED, None),
        AlertError::Parameter(problem) => {
            let problem = problem.to_string();
            let field = FieldProblem {
                field: "document".to_owned(),
                problem: problem.clone(),
            };
            ApiError::invalid_fields(problem, vec![field])
        }
        AlertError::NoPanel => bad_field(
            "document",
            "names a dashboard panel that this workspace does not have",
        ),
        AlertError::Destinations => bad_field("document", "names destinations, which do not exist yet"),
        AlertError::RunAs => ApiError::new(
            ErrorCode::PermissionDenied,
            "An alert runs as a person or a service principal, so only they save one or turn it on.",
        )
        .with_class(KRISHIV_ALERT_RUN_AS_NOT_ALLOWED, None),
        AlertError::NotRunAs => ApiError::new(
            ErrorCode::PermissionDenied,
            "Only the principal this alert runs as turns it on. Save its document, and it runs as you.",
        )
        .with_class(KRISHIV_ALERT_RUN_AS_NOT_ALLOWED, None),
        AlertError::TooMany => ApiError::new(
            ErrorCode::QuotaExceeded,
            format!("A workspace has at most {MAX_ENABLED} enabled alerts. Turn one off first."),
        )
        .with_class(KRISHIV_ALERT_LIMIT_EXCEEDED, None),
        AlertError::TooManyRecipients => bad_field(
            "recipients",
            &format!("has more than {MAX_RECIPIENTS} people"),
        ),
        AlertError::RecipientTwice => bad_field("recipients", "names a person twice"),
        AlertError::NoRecipient => bad_field(
            "recipients",
            "names someone who is not an active person of this workspace",
        ),
    }
}

fn object_of(row: AlertRow, privileges: Vec<ObjectPrivilege>) -> Result<AlertObject, ApiError> {
    Ok(AlertObject {
        id: AlertId::from_uuid(row.id).to_string(),
        name: row.name,
        document: row.document,
        enabled: row.enabled,
        state: row.state,
        state_since: time_text(row.state_since_micros)?,
        last_evaluated_at: row.last_evaluated_micros.map(time_text).transpose()?,
        run_as: author(
            row.run_as,
            row.run_as_kind.as_deref(),
            row.run_as_name.as_deref(),
        ),
        query_changed: row.query_changed,
        saved_query_version: row.query_version,
        recipients: row
            .recipients
            .iter()
            .map(|(id, name)| author(*id, Some("person"), Some(name)))
            .collect(),
        created_by: creator(&row.head),
        created_at: time_text(row.head.created_micros)?,
        updated_at: time_text(row.head.updated_micros)?,
        version: row.version,
        privileges,
    })
}

pub(crate) fn evaluation_of(row: EvaluationRow) -> Result<AlertEvaluation, ApiError> {
    Ok(AlertEvaluation {
        id: row.id.to_string(),
        state: row.state,
        observed: row.observed,
        alert_version: row.alert_version,
        statement_id: row
            .statement_id
            .map(|id| StatementId::from_uuid(id).to_string()),
        error_class: row.error_class,
        started_at: time_text(row.started_micros)?,
        ended_at: time_text(row.ended_micros)?,
    })
}

/// The people that a body's `recipients` names. A text that is no person's id is refused as an unknown person is.
fn people_of(recipients: Option<&[String]>) -> Result<Option<Vec<Uuid>>, ApiError> {
    recipients
        .map(|texts| {
            texts
                .iter()
                .map(|text| text.parse::<PersonId>().map(|id| id.as_uuid()))
                .collect::<Result<_, _>>()
                .map_err(|_| alert_refused(AlertError::NoRecipient))
        })
        .transpose()
}

/// What an update asks for, its fields checked against each other; `people` are those of its `recipients`.
fn change_of<'a>(
    body: &'a UpdateAlert,
    people: Option<&'a [Uuid]>,
) -> Result<AlertChange<'a>, ApiError> {
    let saved = match (&body.document, body.saved_query_version) {
        (Some(document), Some(query_version)) => Some(Saved {
            document,
            query_version,
            note: body.note.as_deref(),
        }),
        (Some(_), None) => {
            return Err(bad_field(
                "saved_query_version",
                "is needed with `document`",
            ));
        }
        (None, Some(_)) => {
            return Err(bad_field(
                "saved_query_version",
                "goes with `document` only",
            ));
        }
        (None, None) if body.note.is_some() => {
            return Err(bad_field("note", "goes with `document` only"));
        }
        (None, None) if body.enabled.is_none() && people.is_none() => {
            return Err(bad_field(
                "document",
                "or `enabled` or `recipients` is needed",
            ));
        }
        (None, None) => None,
    };
    Ok(AlertChange {
        saved,
        enabled: body.enabled,
        recipients: people,
    })
}

impl Dashboards {
    /// The alert `{alert}`, if the caller may read it. It opens and ends a transaction and then asks what the caller
    /// holds: not for a caller that holds one.
    pub(crate) async fn readable_alert(
        &self,
        caller: &Caller,
        ws: Uuid,
        text: &str,
    ) -> Result<Readable, ApiError> {
        let id = text
            .parse::<AlertId>()
            .map_err(|_| no_alert(text))?
            .as_uuid();
        let mut tx = self.begin(caller, ws).await?;
        let row = Self::alert_row(&mut tx, (caller.org_id, ws), id, text).await?;
        tx.rollback().await.map_err(store_error)?;
        let own = row.head.created_by == caller.principal_id;
        if !own && !self.holds_on(caller, "read", ALERT, ws).await? {
            return Err(hidden(text));
        }
        Ok(Readable {
            id,
            name: row.name,
            own,
        })
    }

    /// The alert `{alert}`, if the caller may read it and holds `verb` on it.
    async fn changeable_alert(
        &self,
        caller: &Caller,
        verb: &'static str,
        ws: Uuid,
        text: &str,
    ) -> Result<Readable, ApiError> {
        let alert = self.readable_alert(caller, ws, text).await?;
        if alert.own || self.holds_on(caller, verb, ALERT, ws).await? {
            return Ok(alert);
        }
        Err(ApiError::new(
            ErrorCode::PermissionDenied,
            format!("Changing this alert needs {} on it.", verb.to_uppercase()),
        ))
    }

    async fn alert_row(
        tx: &mut TenantTx,
        at: (Uuid, Uuid),
        id: Uuid,
        text: &str,
    ) -> Result<AlertRow, ApiError> {
        alert_store::get(tx, at, id)
            .await
            .map_err(alert_refused)?
            .ok_or_else(|| no_alert(text))
    }

    /// The caller as the author of the alert `document`; asks about dashboards only when it names a panel of one.
    async fn alert_author(
        &self,
        caller: &Caller,
        ws: Uuid,
        document: &Alert,
    ) -> Result<Author, ApiError> {
        let reads_all_dashboards =
            document.panel.is_some() && self.holds(caller, "read", Kind::Dashboard, ws).await?;
        Ok(Author {
            reads_all_dashboards,
            ..self.author(caller, ws).await?
        })
    }

    async fn list_alerts(
        &self,
        caller: &Caller,
        ws: Uuid,
        query: &ListQuery,
        raw: Option<&str>,
    ) -> Result<Page<AlertObject>, ApiError> {
        let size = PageSize::new(query.page_size)?.get();
        let mine = query.mine()?;
        if query.name.as_deref().is_some_and(|n| n.contains('\0')) {
            return Err(bad_field("name", "cannot hold the character U+0000"));
        }
        let filters = filters_of(raw);
        let now = jiff::Timestamp::now();
        let after = match &query.page_token {
            None => None,
            Some(token) => match decode(token, &filters, now)?.as_slice() {
                [Value::String(name)] => Some(name.clone()),
                _ => return Err(bad_field("page_token", "is not valid")),
            },
        };
        let all = !mine && self.holds_on(caller, "read", ALERT, ws).await?;
        // Without `all` the page holds the caller's own only.
        let on_others = self.privileges(caller, ALERT, ws, !all).await?;
        let filter = ListFilter {
            created_by: (!all).then_some(caller.principal_id),
            name: query.name.as_deref(),
            after: after.as_deref(),
        };
        let mut tx = self.begin(caller, ws).await?;
        let mut rows = alert_store::list(&mut tx, (caller.org_id, ws), filter, i64::from(size) + 1)
            .await
            .map_err(alert_refused)?;
        tx.rollback().await.map_err(store_error)?;
        let more = cut(&mut rows, size);
        let next = rows
            .last()
            .filter(|_| more)
            .map(|last| encode(vec![json!(last.name)], &filters, now));
        let items = rows
            .into_iter()
            .map(|row| {
                let privileges = on_row(caller, &row.head, &on_others);
                object_of(row, privileges)
            })
            .collect::<Result<_, _>>()?;
        Ok(page(items, next))
    }

    async fn create_alert(
        &self,
        act: &Act<'_>,
        body: &[u8],
        reservation: Option<&Reservation>,
    ) -> Result<Response, ApiError> {
        let (caller, ws) = (act.caller, act.ws);
        let body: CreateAlert = object_body(body)?;
        let people = people_of(body.recipients.as_deref())?;
        let author = self.alert_author(caller, ws, &body.document).await?;
        let at = (caller.org_id, ws);
        let saved = Saved {
            document: &body.document,
            query_version: body.saved_query_version,
            note: body.note.as_deref(),
        };
        let mut attempt = self.attempt(act).await?;
        let tx = attempt.tx();
        let made = async {
            alert_store::check(saved).map_err(alert_refused)?;
            let id = alert_store::create(tx, at, &body.name, saved, author)
                .await
                .map_err(alert_refused)?;
            if let Some(people) = &people {
                alert_recipients::set(tx, at, id, people)
                    .await
                    .map_err(alert_refused)?;
            }
            let alert = AlertId::from_uuid(id).to_string();
            act.allowed(tx, &recorded_as(ALERT, Some(&alert), &body.name))
                .await?;
            let row = Self::alert_row(tx, at, id, &alert).await?;
            let tag = ETag(row.version).text();
            let object = serde_json::to_value(object_of(row, ObjectPrivilege::ALL.to_vec())?)
                .map_err(|_| internal("an alert does not serialize"))?;
            let location = format!("/api/v1/w/{}/alerts/{alert}", WorkspaceId::from_uuid(ws));
            let answer = StoredAnswer::new(StatusCode::CREATED, object)
                .etag(tag)
                .location(location);
            idempotency::store_answer(tx, reservation, &answer).await?;
            Ok(answer)
        }
        .await;
        let on = recorded_as(ALERT, None, &body.name);
        let answer = act.end(attempt, &on, made).await?;
        Ok(answer.into_response())
    }

    async fn get_alert(&self, caller: &Caller, ws: Uuid, text: &str) -> Result<Response, ApiError> {
        let alert = self.readable_alert(caller, ws, text).await?;
        let privileges = self.privileges(caller, ALERT, ws, alert.own).await?;
        let mut tx = self.begin(caller, ws).await?;
        let row = Self::alert_row(&mut tx, (caller.org_id, ws), alert.id, text).await?;
        tx.rollback().await.map_err(store_error)?;
        Ok((ETag(row.version), ApiJson(object_of(row, privileges)?)).into_response())
    }

    async fn export_alert(
        &self,
        caller: &Caller,
        ws: Uuid,
        text: &str,
    ) -> Result<ObjectExport, ApiError> {
        let id = self.readable_alert(caller, ws, text).await?.id;
        let mut tx = self.begin(caller, ws).await?;
        let row = Self::alert_row(&mut tx, (caller.org_id, ws), id, text).await?;
        tx.rollback().await.map_err(store_error)?;
        exported(ALERT, &row.name, &row.document)
    }

    async fn update_alert(
        &self,
        act: &Act<'_>,
        text: &str,
        if_match: &IfMatch,
        body: &[u8],
    ) -> Result<Response, ApiError> {
        let (caller, ws) = (act.caller, act.ws);
        let body: UpdateAlert = object_body(body)?;
        let people = people_of(body.recipients.as_deref())?;
        let change = change_of(&body, people.as_deref())?;
        let alert = self.changeable_alert(caller, "write", ws, text).await?;
        let privileges = self.privileges(caller, ALERT, ws, alert.own).await?;
        let author = match change.saved {
            Some(saved) => self.alert_author(caller, ws, saved.document).await?,
            None => caller.principal_id.into(),
        };
        let at = (caller.org_id, ws);
        let alert_id = AlertId::from_uuid(alert.id).to_string();
        let on = recorded_as(ALERT, Some(&alert_id), &alert.name);
        let mut attempt = self.attempt(act).await?;
        let tx = attempt.tx();
        let made = async {
            if let Some(saved) = change.saved {
                alert_store::check(saved).map_err(alert_refused)?;
            }
            let found = alert_store::update(tx, at, alert.id, if_match, change, author)
                .await
                .map_err(alert_refused)?;
            if !found {
                return Err(no_alert(text));
            }
            act.allowed(tx, &on).await?;
            Self::alert_row(tx, at, alert.id, text).await
        }
        .await;
        let row = act.end(attempt, &on, made).await?;
        Ok((ETag(row.version), ApiJson(object_of(row, privileges)?)).into_response())
    }

    async fn delete_alert(
        &self,
        act: &Act<'_>,
        text: &str,
        if_match: &IfMatch,
    ) -> Result<Response, ApiError> {
        let (caller, ws) = (act.caller, act.ws);
        let alert = self.changeable_alert(caller, "manage", ws, text).await?;
        let alert_id = AlertId::from_uuid(alert.id).to_string();
        let on = recorded_as(ALERT, Some(&alert_id), &alert.name);
        let mut attempt = self.attempt(act).await?;
        let tx = attempt.tx();
        let made = async {
            let deleted = alert_store::delete(tx, (caller.org_id, ws), alert.id, if_match)
                .await
                .map_err(alert_refused)?;
            if !deleted {
                return Err(no_alert(text));
            }
            act.allowed(tx, &on).await
        }
        .await;
        act.end(attempt, &on, made).await?;
        Ok(StatusCode::NO_CONTENT.into_response())
    }

    async fn list_evaluations(
        &self,
        caller: &Caller,
        ws: Uuid,
        text: &str,
        query: &PageQuery,
        raw: Option<&str>,
    ) -> Result<Page<AlertEvaluation>, ApiError> {
        let size = PageSize::new(query.page_size)?.get();
        let filters = filters_of(raw);
        let now = jiff::Timestamp::now();
        let after = match &query.page_token {
            None => None,
            Some(token) => {
                let fields = decode(token, &filters, now)?;
                let place = match fields.as_slice() {
                    [Value::Number(at), Value::String(id)] => at.as_i64().zip(id.parse().ok()),
                    _ => None,
                };
                Some(place.ok_or_else(|| bad_field("page_token", "is not valid"))?)
            }
        };
        let id = self.readable_alert(caller, ws, text).await?.id;
        let mut tx = self.begin(caller, ws).await?;
        let mut rows =
            alert_store::evaluations(&mut tx, (caller.org_id, ws), id, after, i64::from(size) + 1)
                .await
                .map_err(alert_refused)?;
        tx.rollback().await.map_err(store_error)?;
        let more = cut(&mut rows, size);
        let next = rows.last().filter(|_| more).map(|last| {
            encode(
                vec![json!(last.started_micros), json!(last.id.to_string())],
                &filters,
                now,
            )
        });
        let items = rows
            .into_iter()
            .map(evaluation_of)
            .collect::<Result<_, _>>()?;
        Ok(page(items, next))
    }
}

fn act_of<'a>(
    caller: &'a Caller,
    ws: Uuid,
    recorder: &'a Recorder,
    entry: &'static RouteEntry,
) -> Act<'a> {
    Act {
        caller,
        ws,
        recorder,
        entry,
    }
}

/// Mounts the alerts' routes; `reads` runs what `:evaluate` asks for.
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount_alerts<S>(
    router: ApiRouter<S>,
    api: &Dashboards,
    reads: Arc<dyn StatementReads>,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    type SignedIn = Option<Extension<Caller>>;
    let at = |caller: SignedIn, ws: &str| -> Result<(Caller, Uuid), HttpError> {
        Ok((
            signed_in(caller).map_err(HttpError)?,
            workspace_of(ws).map_err(HttpError)?,
        ))
    };
    let (list, create, get, export, update, delete, evaluations) = (
        api.clone(),
        api.clone(),
        api.clone(),
        api.clone(),
        api.clone(),
        api.clone(),
        api.clone(),
    );
    let evaluations_now = Evaluations::new(api.clone(), reads);
    router
        .mount(
            &LIST_ALERTS,
            move |caller: SignedIn,
                  Path(ws): Path<String>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(query): ApiQuery<ListQuery>| async move {
                let (caller, ws) = at(caller, &ws)?;
                list.list_alerts(&caller, ws, &query, raw.as_deref())
                    .await
                    .map(ApiJson)
                    .map_err(HttpError)
            },
        )?
        .mount(
            &CREATE_ALERT,
            move |caller: SignedIn,
                  recorder: Recorder,
                  Path(ws): Path<String>,
                  IdempotentRequest(reservation): IdempotentRequest,
                  body: Bytes| async move {
                let (caller, ws) = at(caller, &ws)?;
                let act = act_of(&caller, ws, &recorder, &CREATE_ALERT);
                create
                    .create_alert(&act, &body, reservation.as_ref())
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            &GET_ALERT,
            move |caller: SignedIn, Path((ws, id)): Path<(String, String)>| async move {
                let (caller, ws) = at(caller, &ws)?;
                get.get_alert(&caller, ws, &id).await.map_err(HttpError)
            },
        )?
        .mount(
            &EXPORT_ALERT,
            move |caller: SignedIn, Path((ws, id)): Path<(String, String)>| async move {
                let (caller, ws) = at(caller, &ws)?;
                export
                    .export_alert(&caller, ws, &id)
                    .await
                    .map(ApiJson)
                    .map_err(HttpError)
            },
        )?
        .mount(
            &UPDATE_ALERT,
            move |caller: SignedIn,
                  recorder: Recorder,
                  Path((ws, id)): Path<(String, String)>,
                  if_match: IfMatch,
                  body: Bytes| async move {
                let (caller, ws) = at(caller, &ws)?;
                let act = act_of(&caller, ws, &recorder, &UPDATE_ALERT);
                update
                    .update_alert(&act, &id, &if_match, &body)
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            &DELETE_ALERT,
            move |caller: SignedIn,
                  recorder: Recorder,
                  Path((ws, id)): Path<(String, String)>,
                  if_match: IfMatch| async move {
                let (caller, ws) = at(caller, &ws)?;
                let act = act_of(&caller, ws, &recorder, &DELETE_ALERT);
                delete
                    .delete_alert(&act, &id, &if_match)
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            &EVALUATE_ALERT,
            move |caller: SignedIn,
                  recorder: Recorder,
                  Path((ws, id)): Path<(String, String)>| async move {
                let (caller, ws) = at(caller, &ws)?;
                evaluations_now
                    .evaluate(caller, recorder, ws, id)
                    .await
                    .map(ApiJson)
                    .map_err(HttpError)
            },
        )?
        .mount(
            &LIST_EVALUATIONS,
            move |caller: SignedIn,
                  Path((ws, id)): Path<(String, String)>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(query): ApiQuery<PageQuery>| async move {
                let (caller, ws) = at(caller, &ws)?;
                evaluations
                    .list_evaluations(&caller, ws, &id, &query, raw.as_deref())
                    .await
                    .map(ApiJson)
                    .map_err(HttpError)
            },
        )
}
