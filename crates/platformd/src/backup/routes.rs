// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The backup routes of a self-hosted install: the schedule, the list and "Back up
//! now". `serve` never touches a backup: these routes read and write the two tables and the worker does the rest.
//!
//! No route restores, deletes, downloads or verifies a backup, and none answers a store's address or an error's
//! text: a failed backup has one word, and the detail is in the worker's log on the host.

use axum::Extension;
use axum::body::Bytes;
use axum::extract::RawQuery;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::idempotency::{self, IdempotentRequest, StoredAnswer};
use krishiv_platform_api::openapi::{Answer, Doc, page_of, schema};
use krishiv_platform_api::operation_routes::{no_fields, signed_in};
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Audit, Caller, Credential, ETag, HttpError, IfMatch, Method,
    MountError, RouteEntry, VersionField, page, store_error,
};
use krishiv_platform_jobs::cron::{CronError, Dst, Schedule};
use krishiv_platform_store::records::audit::{Change, Object, RecordTable};
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::{
    ApiError, BackupId, ErrorCode, FieldProblem, Page, PageSize, PageToken, PlatformId as _,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{AssertSqlSafe, FromRow};
use uuid::Uuid;

use super::db::{KEYS_FINGERPRINT_KEY, WORKER_IS_THERE, WORKER_LOCK};
use super::targets::{BackupSettings, TargetName};

/// `error.class` when the install has no backup keys, or no worker to take a backup.
pub const NOT_SET_UP_CLASS: &str = "backup_not_set_up";
/// `error.class` when a backup is already waiting or running.
pub const RUNNING_CLASS: &str = "backup_running";
/// `error.class` for a target the host's settings do not name.
pub const TARGET_UNKNOWN_CLASS: &str = "backup_target_unknown";
/// `error.class` for a schedule that cannot be kept.
pub const INVALID_SCHEDULE_CLASS: &str = "invalid_schedule";

/// Two scheduled backups are at least this far apart.
const SHORTEST_INTERVAL: SignedDuration = SignedDuration::from_hours(1);
/// The most backups a schedule keeps.
const MOST_KEPT: i32 = 90;

const ORG_ADMIN: Credential = Credential::Needs {
    verb: "manage",
    resource_kind: "organization",
};

/// Where backups can go, by the name the host's settings give it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct BackupTarget {
    /// Its name: `install` is the install's own object store.
    pub name: String,
    /// Whether losing the install's machine loses these backups as well, as the host's settings say.
    pub same_machine: bool,
}

/// When backups are taken, how many are kept and where they go.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct BackupSchedule {
    /// Whether scheduled backups are taken.
    pub enabled: bool,
    /// The five-field cron expression.
    pub cron: String,
    /// The IANA time zone `cron` is read in.
    pub timezone: String,
    /// How many good backups are kept, 1 to 90. The one before an upgrade is not counted.
    pub keep: i32,
    /// The name of the target backups go to.
    pub target: String,
    /// Every target the host's settings name.
    pub targets: Vec<BackupTarget>,
    /// When the next one is due (RFC 3339, UTC); `null` while `enabled` is false.
    pub next_at: Option<String>,
    /// The version, which is also the `ETag`.
    pub version: i64,
}

/// The new schedule, whole.
#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BackupScheduleUpdate {
    /// Whether scheduled backups are taken.
    pub enabled: bool,
    /// A five-field cron expression that fires at most once an hour.
    #[schema(max_length = 200)]
    pub cron: String,
    /// An IANA time zone, such as `Asia/Kolkata`.
    #[schema(max_length = 100)]
    pub timezone: String,
    /// How many good backups to keep.
    #[schema(minimum = 1, maximum = 90)]
    pub keep: i32,
    /// The name of one of `targets`.
    pub target: String,
}

/// Where a backup is on its way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum BackupState {
    /// The worker has not started it.
    Queued,
    /// The worker is taking it.
    Running,
    /// Every part was read back and the manifest is written.
    Complete,
    /// It can not be restored; `reason` says why.
    Failed,
}

/// What asked for a backup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum BackupTrigger {
    /// The schedule.
    Schedule,
    /// A person, with "Back up now".
    Manual,
    /// The upgrade that followed it.
    Upgrade,
}

/// Why a backup failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum BackupReason {
    /// The target does not answer.
    TargetUnreachable,
    /// The target answers and refuses.
    TargetRefused,
    /// The database could not be read.
    DumpFailed,
    /// The target has no room.
    DiskFull,
    /// The worker stopped while it ran.
    Interrupted,
    /// It took too long.
    Timeout,
}

/// One backup of the install.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct Backup {
    /// Its id.
    pub id: BackupId,
    /// Where it is on its way.
    pub state: BackupState,
    /// What asked for it.
    pub trigger: BackupTrigger,
    /// When it was asked for (RFC 3339, UTC).
    pub requested_at: String,
    /// When the worker started it.
    pub started_at: Option<String>,
    /// When it was complete or failed.
    pub finished_at: Option<String>,
    /// Its size in the target, encrypted.
    pub size_bytes: Option<i64>,
    /// The release that took it.
    pub platform_version: Option<String>,
    /// The name of the target it went to.
    pub target: String,
    /// Why it failed.
    pub reason: Option<BackupReason>,
    /// When a restore was last tried with it on the host.
    pub verified_at: Option<String>,
}

/// `GET /api/v1/org/system/backup-schedule`.
pub static GET_SCHEDULE: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/org/system/backup-schedule",
    ORG_ADMIN,
    Audit::ReadNotRecorded,
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "get_backup_schedule",
    summary: "Self-hosted installs only: when backups of the install are taken, how many are kept, and the targets \
              the host's settings name.",
    request: None,
    answers: &[Answer::json(200, "The schedule.", schema::<BackupSchedule>)],
});

/// `PUT /api/v1/org/system/backup-schedule`.
pub static UPDATE_SCHEDULE: RouteEntry = RouteEntry::new(
    Method::Put,
    "/api/v1/org/system/backup-schedule",
    ORG_ADMIN,
    Audit::Action("backup_schedule.update"),
)
.phase(2)
.versioned(VersionField::Version)
.needs_version()
.doc(Doc {
    operation_id: "update_backup_schedule",
    summary: "Self-hosted installs only: replaces the schedule. `If-Match` is required. `409` `backup_not_set_up` \
              when it is turned on before the host made the backup keys; `422` `invalid_schedule` or \
              `backup_target_unknown` for a value that cannot be used.",
    request: Some(schema::<BackupScheduleUpdate>),
    answers: &[
        Answer::json(200, "The schedule.", schema::<BackupSchedule>),
        Answer::empty(409, "The host has not made the backup keys (`backup_not_set_up`)."),
        Answer::empty(422, "`invalid_schedule` or `backup_target_unknown`."),
    ],
});

/// `GET /api/v1/org/system/backups`.
pub static LIST: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/org/system/backups",
    ORG_ADMIN,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["requested_at", "id"])
.doc(Doc {
    operation_id: "list_backups",
    summary: "Self-hosted installs only: the backups of the install, newest first.",
    request: None,
    answers: &[Answer::json(200, "The backups.", page_of::<Backup>)],
});

/// `POST /api/v1/org/system/backups`.
pub static CREATE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/org/system/backups",
    ORG_ADMIN,
    Audit::Action("backup.create"),
)
.phase(2)
.doc(Doc {
    operation_id: "create_backup",
    summary: "Self-hosted installs only: asks for a backup now, to the schedule's target. The worker on the host \
              takes it; read the list for its progress. `409` `backup_running` with the open one's id in \
              `details.backup_id`, or `backup_not_set_up`.",
    request: None,
    answers: &[
        Answer::json(202, "The backup, queued.", schema::<Backup>),
        Answer::empty(409, "`backup_running` or `backup_not_set_up`."),
        Answer::empty(422, "`backup_target_unknown`: the host's settings no longer name the schedule's target."),
    ],
});

/// The backup routes' entries: `platformd serve` adds them to its table.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![&GET_SCHEDULE, &UPDATE_SCHEDULE, &LIST, &CREATE]
}

/// What the routes work with.
#[derive(Debug, Clone)]
pub struct Backups {
    store: Store,
    targets: Vec<TargetName>,
}

impl Backups {
    /// Over `store`, with the targets `settings` names; `install_has_store` when the install has an object store.
    #[must_use]
    pub fn new(store: Store, settings: &BackupSettings, install_has_store: bool) -> Self {
        Self {
            store,
            targets: settings.names(install_has_store),
        }
    }

    fn knows(&self, target: &str) -> Result<(), HttpError> {
        if self.targets.iter().any(|known| known.name == target) {
            return Ok(());
        }
        Err(HttpError(
            ApiError::unprocessable("The host's settings name no such backup target.")
                .with_class(TARGET_UNKNOWN_CLASS, None)
                .with_hint("Choose one of the schedule's `targets`, or add it to `[backup.targets]` on the host."),
        ))
    }

    fn view(&self, row: ScheduleRow) -> BackupSchedule {
        BackupSchedule {
            enabled: row.enabled,
            cron: row.cron,
            timezone: row.timezone,
            keep: row.keep,
            target: row.target,
            targets: self
                .targets
                .iter()
                .map(|t| BackupTarget {
                    name: t.name.clone(),
                    same_machine: t.same_machine,
                })
                .collect(),
            next_at: row.next_at,
            version: row.version,
        }
    }
}

/// Mounts the four routes.
///
/// # Errors
/// [`MountError`] when an entry is not in the router's table.
pub fn mount<S>(router: ApiRouter<S>, backups: &Backups) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let (get, put, all, new) = (
        backups.clone(),
        backups.clone(),
        backups.clone(),
        backups.clone(),
    );
    router
        .mount(&GET_SCHEDULE, move |caller: Option<Extension<Caller>>| {
            let api = get.clone();
            async move { schedule(&api, caller).await }
        })?
        .mount(
            &UPDATE_SCHEDULE,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  if_match: IfMatch,
                  ApiJson(body): ApiJson<BackupScheduleUpdate>| {
                let api = put.clone();
                async move { update(&api, caller, &recorder, if_match, body).await }
            },
        )?
        .mount(
            &LIST,
            move |caller: Option<Extension<Caller>>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(query): ApiQuery<ListQuery>| {
                let api = all.clone();
                async move { list(&api, caller, raw.as_deref(), query).await }
            },
        )?
        .mount(
            &CREATE,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  request: IdempotentRequest,
                  body: Bytes| {
                let api = new.clone();
                async move { create(&api, caller, &recorder, request, &body).await }
            },
        )
}

fn failure(error: StoreError) -> HttpError {
    HttpError(store_error(error))
}

fn db(error: sqlx::Error) -> HttpError {
    failure(error.into())
}

// ---------------------------------------------------------------------------------------------------------------
// the schedule

#[derive(Debug, FromRow)]
struct ScheduleRow {
    enabled: bool,
    cron: String,
    timezone: String,
    keep: i32,
    target: String,
    next_at: Option<String>,
    version: i64,
}

const SCHEDULE: &str = "SELECT enabled, cron, timezone, keep, target, version, \
     to_char(next_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS next_at FROM backup_schedule";

fn tagged(view: BackupSchedule) -> Response {
    (ETag(view.version.unsigned_abs()), ApiJson(view)).into_response()
}

async fn schedule(api: &Backups, caller: Option<Extension<Caller>>) -> Result<Response, HttpError> {
    let caller = signed_in(caller).map_err(HttpError)?;
    let mut tx = api
        .store
        .organization(caller.org_id)
        .await
        .map_err(failure)?;
    let row: ScheduleRow = sqlx::query_as(SCHEDULE)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
    Ok(tagged(api.view(row)))
}

fn unusable(field: &'static str, message: String) -> HttpError {
    let mut error = ApiError::unprocessable(message).with_class(INVALID_SCHEDULE_CLASS, None);
    error = error.with_hint(format!("Change `{field}`."));
    HttpError(error)
}

/// The times of `body`, when it can be kept.
fn times_of(body: &BackupScheduleUpdate, now: Timestamp) -> Result<Schedule, HttpError> {
    if !(1..=MOST_KEPT).contains(&body.keep) {
        return Err(unusable(
            "keep",
            format!("A schedule keeps 1 to {MOST_KEPT} backups."),
        ));
    }
    // The table's limits: a longer text is refused here and not by the database.
    for (field, text, most) in [("cron", &body.cron, 200), ("timezone", &body.timezone, 100)] {
        if text.chars().count() > most {
            return Err(unusable(
                field,
                format!("`{field}` is longer than {most} characters."),
            ));
        }
    }
    let times = Schedule::parse(&body.cron, &body.timezone).map_err(|e| {
        let field = if matches!(e, CronError::Zone) {
            "timezone"
        } else {
            "cron"
        };
        unusable(field, e.to_string())
    })?;
    if !far_enough_apart(&times, now) {
        return Err(unusable(
            "cron",
            "Two backups are at least one hour apart.".to_owned(),
        ));
    }
    Ok(times)
}

/// Whether two fires are always [`SHORTEST_INTERVAL`] apart. Fires closer than that share an hour, and an hour with
/// two fires has them in every hour it fires in, so among any three fires in a row two are too close. A fire that a
/// daylight-saving change moved says nothing about the expression and is passed over.
fn far_enough_apart(times: &Schedule, now: Timestamp) -> bool {
    let mut last = now;
    let mut before: Option<Timestamp> = None;
    let mut seen = 0;
    while seen < 3 {
        let Some(fire) = times.next_after(last) else {
            break;
        };
        last = fire.at;
        if fire.dst != Dst::None {
            before = None;
            seen = 0;
            continue;
        }
        if before.is_some_and(|b| fire.at.duration_since(b) < SHORTEST_INTERVAL) {
            return false;
        }
        before = Some(fire.at);
        seen += 1;
    }
    true
}

async fn update(
    api: &Backups,
    caller: Option<Extension<Caller>>,
    recorder: &Recorder,
    if_match: IfMatch,
    body: BackupScheduleUpdate,
) -> Result<Response, HttpError> {
    let caller = signed_in(caller).map_err(HttpError)?;
    if !if_match.is_present() {
        return Err(HttpError(
            ApiError::new(
                ErrorCode::InvalidRequest,
                "A change of the backup schedule needs `If-Match`.",
            )
            .with_hint("Send the `ETag` of the schedule as you read it."),
        ));
    }
    let now = Timestamp::now();
    let times = times_of(&body, now)?;
    api.knows(&body.target)?;

    let tx = api
        .store
        .organization(caller.org_id)
        .await
        .map_err(failure)?;
    let mut attempt = Attempt::begin(tx).await?;
    let old: ScheduleRow = sqlx::query_as(AssertSqlSafe(format!("{SCHEDULE} FOR UPDATE")))
        .fetch_one(&mut **attempt.tx())
        .await
        .map_err(db)?;
    let (old_keep, new_keep) = (old.keep.to_string(), body.keep.to_string());
    let fields = [
        ("enabled", word(old.enabled), word(body.enabled)),
        ("cron", old.cron.as_str(), body.cron.as_str()),
        ("timezone", old.timezone.as_str(), body.timezone.as_str()),
        ("keep", old_keep.as_str(), new_keep.as_str()),
        ("target", old.target.as_str(), body.target.as_str()),
    ];
    let changes: Vec<Change<'_>> = fields
        .into_iter()
        .filter(|(_, before, after)| before != after)
        .map(|(field, before, after)| Change {
            field,
            before: Some(before),
            after: Some(after),
            secret: false,
        })
        .collect();
    let on = Changed {
        table: RecordTable::Organization,
        object: Object {
            kind: "backup_schedule",
            id: None,
            name: None,
        },
        changes: &changes,
        details: &[],
        compute_id: None,
    };
    let made = async {
        if_match.check(old.version.unsigned_abs())?;
        if body.enabled && !keys_are_made(attempt.tx()).await? {
            return Err(no_keys());
        }
        // Nothing to change: the version stays, so nobody else's copy goes stale, and there is nothing to record.
        if changes.is_empty() {
            return Ok(None);
        }
        let same_times =
            old.enabled && old.cron == body.cron && old.timezone == body.timezone;
        // A due time that has passed stays: the worker takes that backup when it is back.
        let next = if !body.enabled {
            None
        } else if same_times {
            old.next_at.clone()
        } else {
            let fire = times
                .next_after(now)
                .ok_or_else(|| unusable("cron", "The schedule never fires.".to_owned()))?;
            Some(fire.at.to_string())
        };
        let new: ScheduleRow = sqlx::query_as(
            "UPDATE backup_schedule SET enabled = $1, cron = $2, timezone = $3, keep = $4, target = $5, \
                 next_at = $6::text::timestamptz, version = version + 1, updated_at = now(), updated_by = $7 \
             RETURNING enabled, cron, timezone, keep, target, version, \
                 to_char(next_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS next_at",
        )
        .bind(body.enabled)
        .bind(&body.cron)
        .bind(&body.timezone)
        .bind(body.keep)
        .bind(&body.target)
        .bind(next)
        .bind(caller.principal_id)
        .fetch_one(&mut **attempt.tx())
        .await
        .map_err(db)?;
        recorder
            .record(attempt.tx(), &UPDATE_SCHEDULE, &on)
            .await?;
        Ok(Some(new))
    }
    .await;
    let new = attempt.end(recorder, &UPDATE_SCHEDULE, &on, made).await?;
    Ok(tagged(api.view(new.unwrap_or(old))))
}

fn word(value: bool) -> &'static str {
    if value { "true" } else { "false" }
}

// ---------------------------------------------------------------------------------------------------------------
// the backups

/// The query of the list.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    page_size: Option<u32>,
    page_token: Option<PageToken>,
}

#[derive(Debug, FromRow)]
struct BackupRow {
    id: Uuid,
    state: String,
    trigger: String,
    requested_at: String,
    started_at: Option<String>,
    finished_at: Option<String>,
    size_bytes: Option<i64>,
    platform_version: Option<String>,
    target: String,
    reason: Option<String>,
    verified_at: Option<String>,
}

/// A backup's columns. The times keep their microseconds: `requested_at` is the list's key.
macro_rules! columns {
    () => {
        "id, state, trigger, target, size_bytes, platform_version, reason, \
         to_char(requested_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS requested_at, \
         to_char(started_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS started_at, \
         to_char(finished_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS finished_at, \
         to_char(verified_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS verified_at"
    };
}

impl TryFrom<BackupRow> for Backup {
    type Error = HttpError;

    fn try_from(row: BackupRow) -> Result<Self, HttpError> {
        let unknown = |column: &str| {
            HttpError(ApiError::new(
                ErrorCode::Internal,
                format!("A backup has an unknown {column}."),
            ))
        };
        let state = match row.state.as_str() {
            "queued" => BackupState::Queued,
            "running" => BackupState::Running,
            "complete" => BackupState::Complete,
            "failed" => BackupState::Failed,
            _ => return Err(unknown("state")),
        };
        let trigger = match row.trigger.as_str() {
            "schedule" => BackupTrigger::Schedule,
            "manual" => BackupTrigger::Manual,
            "upgrade" => BackupTrigger::Upgrade,
            _ => return Err(unknown("trigger")),
        };
        let reason = match row.reason.as_deref() {
            None => None,
            Some("target_unreachable") => Some(BackupReason::TargetUnreachable),
            Some("target_refused") => Some(BackupReason::TargetRefused),
            Some("dump_failed") => Some(BackupReason::DumpFailed),
            Some("disk_full") => Some(BackupReason::DiskFull),
            Some("interrupted") => Some(BackupReason::Interrupted),
            Some("timeout") => Some(BackupReason::Timeout),
            Some(_) => return Err(unknown("reason")),
        };
        Ok(Self {
            id: BackupId::from_uuid(row.id),
            state,
            trigger,
            requested_at: row.requested_at,
            started_at: row.started_at,
            finished_at: row.finished_at,
            size_bytes: row.size_bytes,
            platform_version: row.platform_version,
            target: row.target,
            reason,
            verified_at: row.verified_at,
        })
    }
}

fn bad_token() -> HttpError {
    HttpError(ApiError::invalid_fields(
        "The page token is not one this server wrote.",
        vec![FieldProblem {
            field: "page_token".to_owned(),
            problem: "is not valid".to_owned(),
        }],
    ))
}

/// The key a page token holds: the last row's `requested_at` and id.
fn key_of(values: &[Value]) -> Result<(String, Uuid), HttpError> {
    let [Value::String(at), Value::String(id)] = values else {
        return Err(bad_token());
    };
    let at: Timestamp = at.parse().map_err(|_| bad_token())?;
    let id = id.parse().map_err(|_| bad_token())?;
    Ok((at.to_string(), id))
}

async fn list(
    api: &Backups,
    caller: Option<Extension<Caller>>,
    raw: Option<&str>,
    query: ListQuery,
) -> Result<Response, HttpError> {
    let caller = signed_in(caller).map_err(HttpError)?;
    let size = PageSize::new(query.page_size)?.get();
    let filters = page::filters_of(raw);
    let after = match &query.page_token {
        Some(token) => Some(key_of(&page::decode(token, &filters, Timestamp::now())?)?),
        None => None,
    };
    let (at, id) = after.unzip();
    let mut tx = api
        .store
        .organization(caller.org_id)
        .await
        .map_err(failure)?;
    let mut rows: Vec<BackupRow> = sqlx::query_as(concat!(
        "SELECT ",
        columns!(),
        " FROM backups b WHERE $1::text IS NULL OR (b.requested_at, b.id) < ($1::text::timestamptz, $2::uuid) \
          ORDER BY b.requested_at DESC, b.id DESC LIMIT $3"
    ))
    .bind(at)
    .bind(id)
    .bind(i64::from(size) + 1)
    .fetch_all(&mut *tx)
    .await
    .map_err(db)?;
    let size = usize::try_from(size).unwrap_or(usize::MAX);
    let more = rows.len() > size;
    rows.truncate(size);
    let next_page_token = rows.last().filter(|_| more).map(|last| {
        page::encode(
            vec![
                Value::String(last.requested_at.clone()),
                Value::String(last.id.to_string()),
            ],
            &filters,
            Timestamp::now(),
        )
    });
    let items = rows
        .into_iter()
        .map(Backup::try_from)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(ApiJson(Page {
        items,
        next_page_token,
    })
    .into_response())
}

fn no_keys() -> HttpError {
    HttpError(
        ApiError::new(
            ErrorCode::Conflict,
            "Backups are not set up on this install.",
        )
        .with_class(NOT_SET_UP_CLASS, None)
        .with_hint(
            "Run `bin/krishiv-host backup init KIT_FILE` in the install folder on the host.",
        ),
    )
}

fn no_worker() -> HttpError {
    HttpError(
        ApiError::new(ErrorCode::Conflict, "The backup worker is not running.")
            .with_class(NOT_SET_UP_CLASS, None)
            .with_hint(
                "Start `platformd backup-worker` on the host. If backups were never set up there, run \
                 `bin/krishiv-host backup init KIT_FILE` in the install folder first.",
            ),
    )
}

async fn keys_are_made(tx: &mut TenantTx) -> Result<bool, HttpError> {
    sqlx::query_scalar("SELECT EXISTS (SELECT FROM install_settings WHERE key = $1)")
        .bind(KEYS_FINGERPRINT_KEY)
        .fetch_one(&mut **tx)
        .await
        .map_err(db)
}

/// The refusal of a second backup, with the open one's id. It may have ended since: then there is no id.
async fn already_open(tx: &mut TenantTx) -> Result<HttpError, HttpError> {
    let open: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM backups WHERE state IN ('queued', 'running')")
            .fetch_optional(&mut **tx)
            .await
            .map_err(db)?;
    let mut facts = serde_json::Map::new();
    if let Some(id) = open {
        facts.insert(
            "backup_id".to_owned(),
            Value::String(BackupId::from_uuid(id).to_string()),
        );
    }
    Ok(HttpError(
        ApiError::new(
            ErrorCode::Conflict,
            "A backup is already waiting or running.",
        )
        .with_class(RUNNING_CLASS, None)
        .with_hint("Wait until it has ended.")
        .with_facts(facts),
    ))
}

async fn create(
    api: &Backups,
    caller: Option<Extension<Caller>>,
    recorder: &Recorder,
    IdempotentRequest(reservation): IdempotentRequest,
    body: &Bytes,
) -> Result<Response, HttpError> {
    let caller = signed_in(caller).map_err(HttpError)?;
    no_fields(body).map_err(HttpError)?;
    let tx = api
        .store
        .organization(caller.org_id)
        .await
        .map_err(failure)?;
    let mut attempt = Attempt::begin(tx).await?;
    let id = Uuid::now_v7();
    let name = BackupId::from_uuid(id).to_string();
    let on = Changed {
        table: RecordTable::Organization,
        object: Object {
            kind: "backup",
            id: Some(&name),
            name: None,
        },
        changes: &[],
        details: &[],
        compute_id: None,
    };
    let made = async {
        let tx = attempt.tx();
        if !keys_are_made(tx).await? {
            return Err(no_keys());
        }
        let there: bool = sqlx::query_scalar(WORKER_IS_THERE)
            .bind(WORKER_LOCK)
            .fetch_one(&mut **tx)
            .await
            .map_err(db)?;
        if !there {
            return Err(no_worker());
        }
        let target: String = sqlx::query_scalar("SELECT target FROM backup_schedule")
            .fetch_one(&mut **tx)
            .await
            .map_err(db)?;
        api.knows(&target)?;
        let row: Option<BackupRow> = sqlx::query_as(concat!(
            "INSERT INTO backups (id, target, requested_by) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING RETURNING ",
            columns!()
        ))
        .bind(id)
        .bind(&target)
        .bind(caller.principal_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db)?;
        let Some(row) = row else {
            return Err(already_open(tx).await?);
        };
        let view = serde_json::to_value(Backup::try_from(row)?).map_err(|_| {
            HttpError(ApiError::new(
                ErrorCode::Internal,
                "The backup could not be written as JSON.",
            ))
        })?;
        let answer = StoredAnswer::new(StatusCode::ACCEPTED, view);
        recorder.record(tx, &CREATE, &on).await?;
        idempotency::store_answer(tx, reservation.as_ref(), &answer).await?;
        Ok(answer)
    }
    .await;
    let answer = attempt.end(recorder, &CREATE, &on, made).await?;
    Ok(answer.into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apart(cron: &str, zone: &str, now: &str) -> Result<bool, Box<dyn std::error::Error>> {
        Ok(far_enough_apart(
            &Schedule::parse(cron, zone)?,
            now.parse()?,
        ))
    }

    #[test]
    fn fires_that_share_an_hour_are_too_close() -> Result<(), Box<dyn std::error::Error>> {
        let now = "2026-12-23T10:10:00Z";
        for cron in ["*/30 * * * *", "0,59 2 * * *", "5,10 2 29 2 *", "* * * * *"] {
            assert!(!apart(cron, "UTC", now)?, "{cron}");
        }
        for cron in ["0 * * * *", "0 2 * * *", "30 2 * * 1-5", "0 0 29 2 *"] {
            assert!(apart(cron, "UTC", now)?, "{cron}");
        }
        Ok(())
    }

    /// Lord Howe moves by half an hour: an hourly schedule has two fires 30 minutes apart there once a year.
    #[test]
    fn a_daylight_saving_change_does_not_refuse_an_hourly_schedule()
    -> Result<(), Box<dyn std::error::Error>> {
        for now in [
            "2026-10-03T14:20:00Z",
            "2027-04-03T13:50:00Z",
            "2027-04-03T14:10:00Z",
        ] {
            assert!(apart("15 * * * *", "Australia/Lord_Howe", now)?, "{now}");
        }
        Ok(())
    }
}
