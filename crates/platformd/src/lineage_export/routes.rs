// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `/api/v1/w/{ws}/settings/lineage-export`: where a workspace's lineage is sent, and a test of the connection. Each
//! route asks for `manage` on the workspace.
//!
//! The header's value is write-only. It belongs to the address's origin and the header's name: a change of either
//! needs the value again, so a changed address cannot be given a value that was meant for another receiver.

use axum::Extension;
use axum::extract::rejection::PathRejection;
use axum::extract::{FromRef, Path, State};
use axum::response::{IntoResponse, Response};
use http::header::{
    CONNECTION, CONTENT_LENGTH, CONTENT_TYPE, HOST, HeaderName, HeaderValue, TRANSFER_ENCODING,
};
use jiff::Timestamp;
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::operation_routes::workspace_of;
use krishiv_platform_api::{
    ApiJson, ApiRouter, Audit, Caller, Credential, ETag, HttpError, IfMatch, Method, MountError,
    RouteEntry, store_error,
};
use krishiv_platform_records::openlineage::{Job, Outcome, Run, run_events};
use krishiv_platform_store::records::audit::{Change, Object, RecordTable};
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::{
    ApiError, ErrorCode, FieldProblem, PlatformId as _, Secret, WorkspaceId,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::sealer::{HeaderOf, HeaderSealer};
use super::sender::{Poster, receiver};
use super::store::{self, MAX_WAITING, Setting};
use crate::webhook_routes::Webhooks;

const MAX_NAMESPACE: usize = 256;
const MAX_HEADER_NAME: usize = 100;
const MAX_HEADER_VALUE: usize = 4096;

/// What the routes share.
#[derive(Debug, Clone)]
pub(crate) struct LineageExports {
    store: Store,
    /// Checks an address as a webhook's is checked.
    addresses: Webhooks,
    sealer: HeaderSealer,
    poster: Poster,
}

/// The setting as the API answers it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub(crate) struct LineageExport {
    /// Whether finished runs are sent.
    pub enabled: bool,
    /// The address each event is posted to.
    pub url: Option<String>,
    /// The header that is sent with each event.
    pub header_name: Option<String>,
    /// Whether the header has a value. The value itself is never answered.
    pub header_set: bool,
    /// The namespace of the jobs in the events.
    pub namespace: String,
    /// Whether a query's SQL text is sent.
    pub include_sql: bool,
    /// Whether the tables in people's own schemas are sent.
    pub include_personal: bool,
    /// The version, also the `ETag`; 0 before the first change.
    pub version: i64,
    /// How the sending goes.
    pub status: LineageExportStatus,
}

/// How the sending goes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub(crate) struct LineageExportStatus {
    /// When the receiver last took a run.
    pub last_success_at: Option<String>,
    /// The last problem: `status_<HTTP status>`, or a word such as `no_connection`.
    pub last_error: Option<String>,
    /// When it was.
    pub last_error_at: Option<String>,
    /// Since when the receiver fails; none while it answers.
    pub failing_since: Option<String>,
    /// When the next attempt is made, while it fails.
    pub next_try_at: Option<String>,
    /// The runs that were not taken: refused by the receiver, or given up after a day.
    pub failed_runs: i64,
    /// The lineage records that wait to be sent, counted up to 10,000.
    pub waiting: i64,
    /// Since when the oldest of them waits.
    pub waiting_since: Option<String>,
}

/// The whole setting, as it is to be.
#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct LineageExportChange {
    /// Whether finished runs are sent. From off to on, sending starts with the runs that end after it.
    pub enabled: bool,
    /// An `https` address; needed while it is on.
    pub url: Option<String>,
    /// A header to send with each event, such as `authorization`; none when left out.
    pub header: Option<LineageExportHeader>,
    /// The namespace of the jobs; when left out it stays, and is `krishiv://<workspace>` at first.
    pub namespace: Option<String>,
    /// Whether a query's SQL text is sent.
    pub include_sql: bool,
    /// Whether the tables in people's own schemas are sent.
    pub include_personal: bool,
}

/// A header of the receiver's own.
#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct LineageExportHeader {
    /// Its name.
    pub name: String,
    /// Its value. When left out, the stored one is kept; a new address or name needs the value again.
    pub value: Option<Secret>,
}

/// What the receiver did with a test event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub(crate) struct LineageExportTest {
    /// Whether the receiver took it.
    pub ok: bool,
    /// Why not: `status_<HTTP status>`, or a word such as `no_connection`.
    pub problem: Option<String>,
}

const MANAGE: Credential = Credential::Needs {
    verb: "manage",
    resource_kind: "workspace",
};

/// `GET /api/v1/w/{ws}/settings/lineage-export`.
pub(crate) static GET: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/settings/lineage-export",
    MANAGE,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "get_lineage_export",
    summary: "Where the workspace's lineage is sent as OpenLineage events, and how the sending goes.",
    request: None,
    answers: &[Answer::json(200, "The setting.", schema::<LineageExport>)],
});

/// `PUT /api/v1/w/{ws}/settings/lineage-export`.
pub(crate) static UPDATE: RouteEntry = RouteEntry::new(
    Method::Put,
    "/api/v1/w/{ws}/settings/lineage-export",
    MANAGE,
    Audit::Action("lineage_export.update"),
)
.phase(2)
.doc(Doc {
    operation_id: "update_lineage_export",
    summary: "Sets where the workspace's lineage is sent. The events name its tables and storage paths.",
    request: Some(schema::<LineageExportChange>),
    answers: &[Answer::json(200, "The setting.", schema::<LineageExport>)],
});

/// `POST /api/v1/w/{ws}/settings/lineage-export:test`.
pub(crate) static TEST: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/settings/lineage-export:test",
    MANAGE,
    Audit::Action("lineage_export.test"),
)
.phase(2)
.doc(Doc {
    operation_id: "test_lineage_export",
    summary: "Sends one event of a made-up run, without any table, to the stored address.",
    request: None,
    answers: &[Answer::json(
        200,
        "What the receiver did with it.",
        schema::<LineageExportTest>,
    )],
});

/// The entries of this module.
pub(crate) fn entries() -> Vec<&'static RouteEntry> {
    vec![&GET, &UPDATE, &TEST]
}

/// Mounts the routes.
///
/// # Errors
/// As [`ApiRouter::mount`].
pub(crate) fn mount<S>(router: ApiRouter<S>) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
    LineageExports: FromRef<S>,
{
    router
        .mount(&GET, get)?
        .mount(&UPDATE, update)?
        .mount(&TEST, test)
}

fn bad_field(field: &str, problem: &str) -> ApiError {
    ApiError::invalid_fields(
        format!("`{field}` {problem}."),
        vec![FieldProblem {
            field: field.to_owned(),
            problem: problem.to_owned(),
        }],
    )
}

fn caller_of(caught: Option<Extension<Caller>>) -> Result<Caller, HttpError> {
    caught.map(|Extension(c)| c).ok_or_else(|| {
        HttpError(ApiError::new(
            ErrorCode::Unauthenticated,
            "Sign in to continue.",
        ))
    })
}

fn workspace_path(path: Result<Path<String>, PathRejection>) -> Result<Uuid, HttpError> {
    let Path(ws) = path.map_err(|_| HttpError(ApiError::not_found()))?;
    workspace_of(&ws).map_err(HttpError)
}

fn failure(error: StoreError) -> HttpError {
    HttpError(store_error(error))
}

fn time(micros: Option<i64>) -> Option<String> {
    Timestamp::from_microsecond(micros?)
        .ok()
        .map(|t| t.to_string())
}

/// The setting of a workspace whose admin has set none.
async fn unset(tx: &mut TenantTx, org: Uuid, ws: Uuid) -> Result<Setting, HttpError> {
    let name = store::workspace_name(tx, org, ws)
        .await
        .map_err(failure)?
        .ok_or_else(|| HttpError(ApiError::not_found()))?;
    Ok(Setting {
        enabled: false,
        url: None,
        header_name: None,
        header_value: None,
        namespace: format!("krishiv://{name}"),
        include_sql: false,
        include_personal: false,
        version: 0,
        position: 0,
        attempts: 0,
        failing_since: None,
        next_try_at: None,
        last_success_at: None,
        last_error: None,
        last_error_at: None,
        failed_runs: 0,
    })
}

async fn answer(
    tx: &mut TenantTx,
    org: Uuid,
    ws: Uuid,
    setting: Setting,
) -> Result<LineageExport, HttpError> {
    let (waiting, since) = if setting.enabled {
        store::waiting(tx, org, ws, setting.position)
            .await
            .map_err(failure)?
    } else {
        (0, None)
    };
    Ok(LineageExport {
        enabled: setting.enabled,
        url: setting.url,
        header_name: setting.header_name,
        header_set: setting.header_value.is_some(),
        namespace: setting.namespace,
        include_sql: setting.include_sql,
        include_personal: setting.include_personal,
        version: setting.version,
        status: LineageExportStatus {
            last_success_at: time(setting.last_success_at),
            last_error: setting.last_error,
            last_error_at: time(setting.last_error_at),
            failing_since: time(setting.failing_since),
            next_try_at: time(setting.next_try_at),
            failed_runs: setting.failed_runs,
            waiting: waiting.min(MAX_WAITING),
            waiting_since: time(since),
        },
    })
}

/// The header's name in lower case. The names that the request itself needs are refused.
fn header_name(name: &str) -> Result<HeaderName, ApiError> {
    let own = [
        CONNECTION,
        CONTENT_LENGTH,
        CONTENT_TYPE,
        HOST,
        TRANSFER_ENCODING,
    ];
    HeaderName::from_bytes(name.as_bytes())
        .ok()
        .filter(|name| name.as_str().len() <= MAX_HEADER_NAME && !own.contains(name))
        .ok_or_else(|| bad_field("header.name", "is not the name of a header that can be set"))
}

fn header_value(value: &Secret) -> Result<(), ApiError> {
    let text = value.expose();
    if text.is_empty() || text.len() > MAX_HEADER_VALUE || HeaderValue::from_str(text).is_err() {
        return Err(bad_field(
            "header.value",
            "takes 1 to 4096 visible characters",
        ));
    }
    Ok(())
}

fn namespace(text: &str) -> Result<String, ApiError> {
    if text.is_empty()
        || text.len() > MAX_NAMESPACE
        || text.trim() != text
        || text.chars().any(char::is_control)
    {
        return Err(bad_field("namespace", "takes 1 to 256 characters"));
    }
    Ok(text.to_owned())
}

/// The parts of a change that are made before the row is locked: the address is looked up, and the value is sealed.
struct Made {
    url: Option<Result<String, ApiError>>,
    sealed: Option<Result<Vec<u8>, ApiError>>,
}

impl LineageExports {
    /// Over `store`; `addresses` has the install's rules for an address, `poster` sends the test.
    pub(crate) fn new(
        store: Store,
        addresses: Webhooks,
        sealer: HeaderSealer,
        poster: Poster,
    ) -> Self {
        Self {
            store,
            addresses,
            sealer,
            poster,
        }
    }

    async fn workspace(&self, caller: &Caller, ws: Uuid) -> Result<TenantTx, HttpError> {
        self.store
            .workspace(caller.org_id, ws)
            .await
            .map_err(failure)
    }

    async fn make(&self, org_id: Uuid, workspace_id: Uuid, body: &LineageExportChange) -> Made {
        let url = match &body.url {
            Some(url) => Some(self.addresses.check_url(url).await),
            None => None,
        };
        let sealed = match (&body.header, &body.url) {
            (
                Some(LineageExportHeader {
                    name,
                    value: Some(value),
                }),
                Some(sent),
            ) => {
                // The address that will be stored: the checked one, or the stored one sent back as it is.
                let to = url
                    .as_ref()
                    .and_then(|url| url.as_ref().ok())
                    .unwrap_or(sent);
                Some(self.seal(org_id, workspace_id, to, name, value).await)
            }
            _ => None,
        };
        Made { url, sealed }
    }

    async fn seal(
        &self,
        org_id: Uuid,
        workspace_id: Uuid,
        url: &str,
        name: &str,
        value: &Secret,
    ) -> Result<Vec<u8>, ApiError> {
        let name = header_name(name)?;
        header_value(value)?;
        let of = HeaderOf {
            org_id,
            workspace_id,
            origin: super::origin(url),
            name: name.as_str(),
        };
        self.sealer.seal(of, value).await.map_err(|_| {
            ApiError::new(
                ErrorCode::Unavailable,
                "This server cannot store the header's value.",
            )
            .with_hint("It needs a root key for its secrets.")
        })
    }
}

/// `GET /api/v1/w/{ws}/settings/lineage-export`.
async fn get(
    State(api): State<LineageExports>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, HttpError> {
    let caller = caller_of(caught)?;
    let ws = workspace_path(path)?;
    let org = caller.org_id;
    let mut tx = api.workspace(&caller, ws).await?;
    let setting = match store::read(&mut tx, org, ws).await.map_err(failure)? {
        Some(setting) => setting,
        None => unset(&mut tx, org, ws).await?,
    };
    let body = answer(&mut tx, org, ws, setting).await?;
    tx.rollback().await.map_err(failure)?;
    Ok((ETag(body.version.unsigned_abs()), ApiJson(body)).into_response())
}

/// What the record says the change was on: the workspace.
fn on<'a>(ws: &'a str, changes: &'a [Change<'a>]) -> Changed<'a> {
    Changed {
        table: RecordTable::Workspace,
        object: Object {
            kind: "workspace",
            id: Some(ws),
            name: None,
        },
        changes,
        details: &[],
        compute_id: None,
    }
}

fn change<'a>(field: &'a str, before: Option<&'a str>, after: Option<&'a str>) -> Change<'a> {
    Change {
        field,
        before,
        after,
        secret: matches!(field, "url" | "header_value"),
    }
}

fn changes<'a>(old: &'a Setting, new: &'a Setting) -> Vec<Change<'a>> {
    let flag = |on: bool| Some(if on { "true" } else { "false" });
    // Only that it changed: the record gets neither the value nor its sealed form.
    let value = |set: &Option<Vec<u8>>| set.as_ref().map(|_| "set");
    let mut changes: Vec<_> = [
        change("enabled", flag(old.enabled), flag(new.enabled)),
        change("url", old.url.as_deref(), new.url.as_deref()),
        change(
            "header_name",
            old.header_name.as_deref(),
            new.header_name.as_deref(),
        ),
        change("namespace", Some(&old.namespace), Some(&new.namespace)),
        change("include_sql", flag(old.include_sql), flag(new.include_sql)),
        change(
            "include_personal",
            flag(old.include_personal),
            flag(new.include_personal),
        ),
    ]
    .into_iter()
    .filter(|change| change.before != change.after)
    .collect();
    if old.header_value != new.header_value {
        changes.push(change(
            "header_value",
            value(&old.header_value),
            value(&new.header_value),
        ));
    }
    changes
}

/// `PUT /api/v1/w/{ws}/settings/lineage-export`.
async fn update(
    State(api): State<LineageExports>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<String>, PathRejection>,
    recorder: Recorder,
    if_match: IfMatch,
    ApiJson(body): ApiJson<LineageExportChange>,
) -> Result<Response, HttpError> {
    let caller = caller_of(caught)?;
    let ws = workspace_path(path)?;
    let org = caller.org_id;
    let wire = WorkspaceId::from_uuid(ws).to_string();
    let made = api.make(org, ws, &body).await;
    let mut attempt = Attempt::begin(api.workspace(&caller, ws).await?).await?;
    let old = match store::lock(attempt.tx(), org, ws).await.map_err(failure)? {
        Some(old) => old,
        None => unset(attempt.tx(), org, ws).await?,
    };
    let new = match if_match.check(old.version.unsigned_abs()) {
        Ok(()) => edit(&old, body, made).map_err(HttpError),
        Err(refused) => Err(refused),
    };
    let (new, refused) = match new {
        Ok(new) => (new, None),
        Err(refused) => (old.clone(), Some(refused)),
    };
    let changes = changes(&old, &new);
    let on = on(&wire, &changes);
    let stored = match refused {
        Some(refused) => Err(refused),
        // A change that changes nothing keeps the version and leaves no record.
        None if changes.is_empty() => answer(attempt.tx(), org, ws, old.clone()).await,
        None => store_new(attempt.tx(), &recorder, (org, ws), &caller, &old, &new, &on).await,
    };
    let body = attempt.end(&recorder, &UPDATE, &on, stored).await?;
    Ok((ETag(body.version.unsigned_abs()), ApiJson(body)).into_response())
}

async fn store_new(
    tx: &mut TenantTx,
    recorder: &Recorder,
    (org, ws): (Uuid, Uuid),
    caller: &Caller,
    old: &Setting,
    new: &Setting,
    on: &Changed<'_>,
) -> Result<LineageExport, HttpError> {
    let mut new = new.clone();
    if new.enabled && !old.enabled {
        new.position = store::newest_position(tx, org, ws).await.map_err(failure)?;
    }
    store::write(tx, org, ws, caller.principal_id, &new)
        .await
        .map_err(failure)?;
    recorder.record(tx, &UPDATE, on).await?;
    let stored = store::read(tx, org, ws)
        .await
        .map_err(failure)?
        .ok_or_else(|| HttpError(ApiError::not_found()))?;
    answer(tx, org, ws, stored).await
}

/// The setting after the change.
fn edit(old: &Setting, body: LineageExportChange, made: Made) -> Result<Setting, ApiError> {
    let mut new = old.clone();
    new.enabled = body.enabled;
    new.include_sql = body.include_sql;
    new.include_personal = body.include_personal;
    if let Some(text) = body.namespace {
        new.namespace = namespace(&text)?;
    }
    // The stored address is kept as it is, also while its host does not resolve.
    if body.url != old.url {
        new.url = made.url.transpose()?;
    }
    if new.enabled && new.url.is_none() {
        return Err(bad_field("url", "is needed while the export is on"));
    }
    let Some(header) = body.header else {
        new.header_name = None;
        new.header_value = None;
        return Ok(new);
    };
    let Some(url) = &new.url else {
        return Err(bad_field("header", "needs an address"));
    };
    if !url.starts_with("https://") {
        return Err(bad_field("header", "is sent to an `https` address only"));
    }
    let name = header_name(&header.name)?.as_str().to_owned();
    if header.value.is_some() {
        new.header_value = made.sealed.transpose()?;
    } else {
        let same = old.header_name.as_ref() == Some(&name)
            && old
                .url
                .as_deref()
                .is_some_and(|old| super::origin(old) == super::origin(url));
        if !same {
            return Err(bad_field(
                "header.value",
                "is needed again for a new address or a new header",
            ));
        }
    }
    new.header_name = Some(name);
    Ok(new)
}

/// `POST /api/v1/w/{ws}/settings/lineage-export:test`.
async fn test(
    State(api): State<LineageExports>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<String>, PathRejection>,
    recorder: Recorder,
) -> Result<ApiJson<LineageExportTest>, HttpError> {
    let caller = caller_of(caught)?;
    let ws = workspace_path(path)?;
    let org = caller.org_id;
    let wire = WorkspaceId::from_uuid(ws).to_string();
    let on = on(&wire, &[]);
    let mut attempt = Attempt::begin(api.workspace(&caller, ws).await?).await?;
    let made = async {
        let setting = store::read(attempt.tx(), org, ws)
            .await
            .map_err(failure)?
            .filter(|setting| setting.url.is_some())
            .ok_or_else(|| {
                HttpError(
                    ApiError::new(ErrorCode::Conflict, "The export has no address to test.")
                        .with_hint("Save an address first."),
                )
            })?;
        recorder.record(attempt.tx(), &TEST, &on).await?;
        Ok(setting)
    }
    .await;
    // Recorded before it is sent, and no transaction waits for the receiver.
    let setting = attempt.end(&recorder, &TEST, &on, made).await?;
    let now = Timestamp::now();
    let [_, event] = run_events(&Run {
        run_id: Uuid::now_v7(),
        job: Job {
            namespace: setting.namespace.clone(),
            name: "krishiv.connection_test".to_owned(),
        },
        parent: None,
        started_at: now,
        ended_at: now,
        outcome: Outcome::Complete,
        inputs: Vec::new(),
        outputs: Vec::new(),
        sql: None,
    });
    let sent = match receiver(&api.sealer, org, ws, &setting).await {
        Ok(to) => api.poster.post(&to, &event).await,
        Err(problem) => Err(problem),
    };
    Ok(ApiJson(LineageExportTest {
        ok: sent.is_ok(),
        problem: sent.err().map(|problem| problem.word().to_owned()),
    }))
}

#[cfg(test)]
mod tests {
    #![expect(clippy::expect_used, reason = "tests")]

    use super::*;

    fn old() -> Setting {
        Setting {
            enabled: true,
            url: Some("https://a.example/v1".to_owned()),
            header_name: Some("authorization".to_owned()),
            header_value: Some(vec![1]),
            namespace: "krishiv://prod".to_owned(),
            include_sql: false,
            include_personal: false,
            version: 3,
            position: 7,
            attempts: 0,
            failing_since: None,
            next_try_at: None,
            last_success_at: None,
            last_error: None,
            last_error_at: None,
            failed_runs: 0,
        }
    }

    fn body(url: &str, name: &str, value: Option<&str>) -> LineageExportChange {
        LineageExportChange {
            enabled: true,
            url: Some(url.to_owned()),
            header: Some(LineageExportHeader {
                name: name.to_owned(),
                value: value.map(Secret::new),
            }),
            namespace: None,
            include_sql: false,
            include_personal: false,
        }
    }

    fn edited(body: LineageExportChange) -> Result<Setting, ApiError> {
        let made = Made {
            url: body.url.clone().map(Ok),
            sealed: Some(Ok(vec![2])),
        };
        edit(&old(), body, made)
    }

    #[test]
    fn a_stored_value_stays_with_its_receiver_and_its_header() {
        let kept = edited(body("https://a.example/v2", "Authorization", None)).expect("kept");
        assert_eq!(kept.header_value, Some(vec![1]));
        for (url, name) in [
            ("https://b.example/v1", "authorization"),
            ("https://a.example:8443/v1", "authorization"),
            ("https://a.example/v1", "x-api-key"),
        ] {
            assert!(edited(body(url, name, None)).is_err(), "{url} {name}");
            let new = edited(body(url, name, Some("v"))).expect("a new value");
            assert_eq!(new.header_value, Some(vec![2]));
        }
    }

    #[test]
    fn a_header_is_not_sent_in_the_clear_and_cannot_be_one_of_the_requests_own() {
        assert!(edited(body("http://a.example/v1", "x-api-key", Some("v"))).is_err());
        for name in ["Host", "content-length", "a b", ""] {
            assert!(
                edited(body("https://a.example/v1", name, Some("v"))).is_err(),
                "{name}"
            );
        }
        assert!(header_value(&Secret::new("a\r\nb: c")).is_err());
    }

    #[test]
    fn a_header_left_out_is_removed_and_an_address_is_needed_while_on() {
        let mut none = body("https://a.example/v1", "x", None);
        none.header = None;
        let new = edited(none.clone()).expect("no header");
        assert_eq!((new.header_name, new.header_value), (None, None));
        none.url = None;
        assert!(edited(none.clone()).is_err());
        none.enabled = false;
        assert_eq!(edited(none).expect("off").url, None);
    }

    #[test]
    fn the_record_says_that_the_value_changed_and_not_what_it_is() {
        let mut new = old();
        new.header_value = Some(vec![9]);
        let old = old();
        let changes = changes(&old, &new);
        let [change] = changes.as_slice() else {
            panic!("one change: {changes:?}");
        };
        assert_eq!((change.field, change.after), ("header_value", Some("set")));
        assert!(change.secret);
    }
}
