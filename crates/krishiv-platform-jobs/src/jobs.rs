// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The job routes: create, list,
//! read, change and delete a job, and list its versions. The tables are `jobs`, `job_versions` and `job_triggers`
//! of the store's `jobs_core`.
//!
//! **Who sees and changes a job.** A job's owner (its creator) holds `READ`, `WRITE` and `MANAGE` on it, as any
//! object's creator does; anyone else needs the verb on jobs in the workspace, which [`HoldsCheck`] answers (the
//! access module's: a workspace admin's), or a grant on the job or the workspace, which [`JobGrants`] answers. Each verb
//! is granted by itself: `RUN` or `WRITE` without `READ` leaves the job hidden. Hidden means absent: a job the caller may not
//! read is `404` `KRISHIV_JOB_NOT_FOUND`, in the list as by id or name; one they may read but not change is `403`.
//!
//! **A change makes a version.** `PATCH` with a `definition` inserts version *n + 1* and points the job at it; the
//! job's cron triggers are replaced by the new version's (`next_fire_at` is set here, from the database's time, and moved
//! by the Trigger loop). A fire that was due and not yet taken when the change commits is dropped, not caught up. A
//! `DELETE` is hard: the versions and triggers go with the job, its runs stay as history.
//!
//! **Who changes what a job does is who it runs as.** A `PATCH` with a `definition` is accepted only when the job's runs
//! execute as the caller, already or from this change on (`run_as` naming the caller): with `WRITE` alone, a person
//! could run their SQL as the job's creator. The owner is held to it too. Names, pauses and deletes are not.
//!
//! **Decisions of this module** *(mine; the API documents state them)*: a name is 1 to 128 characters with no
//! control character, unique in the workspace by its lower case (`409` `KRISHIV_JOB_NAME_TAKEN`); `{job}` is a
//! `job_…` id or a name; `run_as` other than the caller is refused (`KRISHIV_JOB_RUN_AS_NOT_ALLOWED`) until `USE`
//! on a service principal is checked (A2). `failing=false` lists the jobs `failing=true` does not. `q` is the start of
//! the name, in any case. A job's last result is that of its latest ended run that was not skipped.
//!
//! **Not here yet:** the limits are counted in the action's transaction, not locked (two creates at the 1,000th job can
//! both pass).

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Extension;
use axum::body::Bytes;
use axum::extract::{Path, RawQuery};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::access::HoldsCheck;
use krishiv_platform_api::audited::{Attempt, Recorder};
use krishiv_platform_api::idempotency::{self, IdempotentRequest, StoredAnswer};
use krishiv_platform_api::openapi::{Answer, Doc, QueryParam, page_of, schema};
use krishiv_platform_api::page::{decode, encode, filters_of};
use krishiv_platform_api::volumes::{NoVolumes, VolumeReader};
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Audit, Caller, Credential, ETag, HttpError, IfMatch, Method,
    MountError, RouteEntry, TextParam, VersionField, store_error, time_text,
};
use krishiv_platform_store::records::audit::{Change, Object};
use krishiv_platform_store::{Store, TenantTx, outbox};
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::names;
use krishiv_platform_types::{
    ApiError, BackfillId, ErrorCode, FieldProblem, JobId, Page, PageSize, PageToken, PersonId,
    PlatformId, RunId, ServicePrincipalId, VolumeId, WorkspaceId, has_id_form,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row as _;
use uuid::Uuid;

use crate::backfill::{CANCEL_BACKFILL, advance};

use crate::api::{CreateJob, Job, JobPrincipal, JobVersion, PatchJob, RunBrief, run_state_text};
use crate::cron::Schedule;
use crate::definition::{JobDefinition, Problem, TriggerDefinition};
use crate::granted::{Granted, JobGrants};
use crate::metrics::RunEnd;
use crate::outcome;
use crate::record::By;
use crate::runs::{CANCEL_RUN, actor, holder};
use crate::scheduler::{ACTIVE, DATABASE_NOW};

/// `KRISHIV_JOB_NOT_FOUND`: no job of that id or name the caller may read.
pub const KRISHIV_JOB_NOT_FOUND: &str = "KRISHIV_JOB_NOT_FOUND";
/// `KRISHIV_JOB_DEFINITION_INVALID`: `details` name each problem by its JSON pointer.
pub const KRISHIV_JOB_DEFINITION_INVALID: &str = "KRISHIV_JOB_DEFINITION_INVALID";
/// `KRISHIV_JOB_CYCLE`: the tasks' `after` lists make a cycle.
pub const KRISHIV_JOB_CYCLE: &str = "KRISHIV_JOB_CYCLE";
/// `KRISHIV_JOB_LIMIT_EXCEEDED`: 1,000 jobs in the workspace, a definition over 1 MiB,
/// parameters over 64 KiB, or 50 active runs of the job.
pub const KRISHIV_JOB_LIMIT_EXCEEDED: &str = "KRISHIV_JOB_LIMIT_EXCEEDED";
/// `KRISHIV_JOB_RUN_AS_NOT_ALLOWED`: a run-as principal the caller may not name, or one refused the run's compute.
pub const KRISHIV_JOB_RUN_AS_NOT_ALLOWED: &str = "KRISHIV_JOB_RUN_AS_NOT_ALLOWED";
/// `KRISHIV_JOB_NAME_TAKEN` *(mine)*: another job of the workspace has the name's lower case.
pub const KRISHIV_JOB_NAME_TAKEN: &str = "KRISHIV_JOB_NAME_TAKEN";

/// The most jobs of a workspace.
pub const MAX_JOBS: i64 = 1_000;
/// The largest definition, as stored JSON.
pub const MAX_DEFINITION_BYTES: usize = 1 << 20;
/// The largest parameters of a run, as JSON, the definition's defaults included.
pub const MAX_PARAMETERS_BYTES: usize = 64 << 10;
/// The longest name *(mine)*.
pub const MAX_NAME_CHARS: usize = 128;
/// The one name no job may have, in any case: `/jobs/fires` is kept for the route of the coming fires.
const RESERVED_NAME: &str = "fires";

/// What the read routes need: use of the workspace; which jobs a caller sees is this module's rule.
pub(crate) const WORKSPACE_USE: Credential = Credential::Needs {
    verb: "use",
    resource_kind: "workspace",
};

/// `GET /api/v1/w/{ws}/jobs`.
pub static LIST_JOBS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/jobs",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["created_at, newest first", "id"])
.query(&[
    QueryParam::optional("owner", "Only jobs this principal owns: `usr_…`, `sp_…` or `me`."),
    QueryParam::boolean(
        "failing",
        "`true`: only jobs whose latest ended run failed or timed out; `false`: only the others; absent: both.",
    ),
    QueryParam::optional("q", "Only jobs whose name starts with this text, in any case."),
    QueryParam::boolean(
        "paused",
        "`true`: only paused jobs; `false`: only the others; absent: both.",
    ),
    QueryParam::one_of(
        "shared",
        "`with_me`: only jobs of other owners that a grant lets the caller read.",
        &[SHARED_WITH_ME],
    ),
])
.text_query(&[TextParam {
    name: "last_result",
    description: "Only jobs whose latest ended run, skipped ones aside, ended in this state.",
    values: LAST_RESULTS,
    format: None,
}])
.doc(Doc {
    operation_id: "list_jobs",
    summary: "The workspace's jobs the caller may read, newest first; `owner` takes a principal's id or `me`; \
              `failing=true` keeps the jobs whose latest ended run failed or timed out; `q` searches by the start of \
              the name; `last_result`, `paused` and `shared` narrow the list further.",
    request: None,
    answers: &[Answer::json(200, "One page of jobs.", page_of::<Job>)],
});

/// `POST /api/v1/w/{ws}/jobs`.
pub static CREATE_JOB: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/jobs",
    Credential::Needs {
        verb: "create",
        resource_kind: "job",
    },
    Audit::Action("job.create"),
)
.phase(2)
.doc(Doc {
    operation_id: "create_job",
    summary: "Creates a job and its version 1; the creator owns it and its runs execute as the creator.",
    request: Some(schema::<CreateJob>),
    answers: &[Answer::json(201, "The job.", schema::<Job>)],
});

/// `GET /api/v1/w/{ws}/jobs/{job}`.
pub static GET_JOB: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/jobs/{job}",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "get_job",
    summary: "One job by id or name, with its current version's definition. `ETag` is the `version`.",
    request: None,
    answers: &[Answer::json(200, "The job.", schema::<Job>)],
});

/// `PATCH /api/v1/w/{ws}/jobs/{job}`.
pub static PATCH_JOB: RouteEntry = RouteEntry::new(
    Method::Patch,
    "/api/v1/w/{ws}/jobs/{job}",
    WORKSPACE_USE,
    Audit::Action("job.update"),
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "update_job",
    summary: "Renames a job or gives it a new definition (WRITE); a definition makes the next version. \
              A definition is taken only from the principal the job runs as: anyone else also sends `run_as` with \
              their own id, and later runs execute as them. \
              `If-Match` takes the `version` (stale: `412`). A `definition` replaces the whole definition and is not \
              merged into the old one.",
    request: Some(schema::<PatchJob>),
    answers: &[Answer::json(200, "The job.", schema::<Job>)],
});

/// `DELETE /api/v1/w/{ws}/jobs/{job}`.
pub static DELETE_JOB: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/w/{ws}/jobs/{job}",
    WORKSPACE_USE,
    Audit::Action("job.delete"),
)
.phase(2)
.query(&[QueryParam::boolean(
    "cancel_runs",
    "`true`: cancel the job's active runs; without it the delete is refused while one is active.",
)])
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "delete_job",
    summary: "Deletes a job with its versions and triggers (MANAGE); its runs stay as history. `If-Match` takes \
              the `version`. While a run is active it is refused with `409`, unless `cancel_runs=true`, which \
              cancels the active runs. `204` confirms the delete: a task that is running \
              stops afterwards.",
    request: None,
    answers: &[Answer::empty(204, "Deleted.")],
});

/// `GET /api/v1/w/{ws}/jobs/{job}/versions`.
pub static LIST_VERSIONS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/jobs/{job}/versions",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["number, newest first", "id"])
.doc(Doc {
    operation_id: "list_job_versions",
    summary: "A job's versions, newest first.",
    request: None,
    answers: &[Answer::json(
        200,
        "One page of versions.",
        page_of::<JobVersion>,
    )],
});

/// The job routes' entries, for the public table.
#[must_use]
pub fn job_entries() -> Vec<&'static RouteEntry> {
    vec![
        &LIST_JOBS,
        &CREATE_JOB,
        &GET_JOB,
        &PATCH_JOB,
        &DELETE_JOB,
        &LIST_VERSIONS,
    ]
}

/// The job routes over a store, with the access module's answer to what a caller holds.
#[derive(Clone)]
pub struct Jobs {
    pub(crate) store: Store,
    holds: Arc<dyn HoldsCheck>,
    pub(crate) volumes: Arc<dyn VolumeReader>,
    pub(crate) metrics: Arc<Metrics>,
    grants: Option<Arc<dyn JobGrants>>,
}

impl std::fmt::Debug for Jobs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Jobs").finish_non_exhaustive()
    }
}

/// The list's query.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    page_size: Option<u32>,
    page_token: Option<PageToken>,
    owner: Option<String>,
    failing: Option<bool>,
    q: Option<String>,
    paused: Option<bool>,
    last_result: Option<String>,
    shared: Option<String>,
}

/// The delete's query.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteQuery {
    #[serde(default)]
    cancel_runs: bool,
}

/// The versions list's query.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct PageQuery {
    page_size: Option<u32>,
    page_token: Option<PageToken>,
}

/// A job row with its current version.
pub(crate) struct Row {
    pub(crate) id: Uuid,
    pub(crate) name: String,
    pub(crate) paused: bool,
    pub(crate) managed_by: String,
    pub(crate) owner: Uuid,
    pub(crate) owner_kind: Option<String>,
    pub(crate) owner_name: Option<String>,
    pub(crate) run_as: Uuid,
    pub(crate) run_as_kind: Option<String>,
    pub(crate) run_as_name: Option<String>,
    pub(crate) version: i64,
    pub(crate) created_us: i64,
    pub(crate) updated_us: i64,
    pub(crate) number: i32,
    pub(crate) version_id: Uuid,
    pub(crate) definition: String,
    pub(crate) recent_runs: String,
    pub(crate) next_run_us: Option<i64>,
}

/// A run of [`Row::recent_runs`], as [`ROW_SELECT`] writes it.
#[derive(Deserialize)]
struct StoredBrief {
    id: Uuid,
    state: String,
    queued_us: i64,
}

/// Whether job `j`'s latest ended run ended `failed` or `timed_out`: a run still in
/// progress after a failed one does not clear it, nor does a skipped fire; a repaired run counts by its latest pass's
/// end.
const FAILING: &str = "(SELECT r.state IN ('failed', 'timed_out') FROM runs r \
     WHERE r.job_id = j.id AND r.ended_at IS NOT NULL AND r.state <> 'skipped' ORDER BY r.ended_at DESC, r.id DESC LIMIT 1)";

/// The state job `j`'s latest ended run ended in, by the same rule as [`FAILING`].
const LAST_RESULT: &str = "(SELECT r.state FROM runs r \
     WHERE r.job_id = j.id AND r.ended_at IS NOT NULL AND r.state <> 'skipped' ORDER BY r.ended_at DESC, r.id DESC LIMIT 1)";

/// The columns [`Row`] reads, over `jobs j` joined to its current version `v` and the principals. Who reads a job reads
/// its runs, so its last 10 come with it (one read of the index `runs_job` per job).
const ROW_SELECT: &str = "\
    SELECT j.id, j.name, j.paused, j.managed_by, j.owner_principal, op.kind AS owner_kind, op.name AS owner_name, \
           j.run_as_principal, rp.kind AS run_as_kind, rp.name AS run_as_name, j.version, \
           (extract(epoch FROM j.created_at) * 1000000)::bigint AS created_us, \
           (extract(epoch FROM j.updated_at) * 1000000)::bigint AS updated_us, \
           v.number, v.id AS version_id, v.definition::text AS definition, \
           (SELECT coalesce(json_agg(json_build_object('id', b.id, 'state', b.state, 'queued_us', \
                       (extract(epoch FROM b.queued_at) * 1000000)::bigint) ORDER BY b.queued_at DESC, b.id DESC), '[]') \
            FROM (SELECT r.id, r.state, r.queued_at FROM runs r \
                  WHERE r.org_id = j.org_id AND r.workspace_id = j.workspace_id AND r.job_id = j.id \
                  ORDER BY r.queued_at DESC, r.id DESC LIMIT 10) b)::text AS recent_runs, \
            (SELECT (extract(epoch FROM min(t.next_fire_at)) * 1000000)::bigint FROM job_triggers t \
             WHERE t.org_id = j.org_id AND t.workspace_id = j.workspace_id AND t.job_id = j.id AND t.enabled) \
                AS next_run_us \
    FROM jobs j \
    JOIN job_versions v ON v.org_id = j.org_id AND v.workspace_id = j.workspace_id AND v.id = j.current_version_id \
    LEFT JOIN principals op ON op.org_id = j.org_id AND op.id = j.owner_principal \
    LEFT JOIN principals rp ON rp.org_id = j.org_id AND rp.id = j.run_as_principal";

pub(crate) fn row_of(r: &sqlx::postgres::PgRow) -> Result<Row, sqlx::Error> {
    Ok(Row {
        id: r.try_get("id")?,
        name: r.try_get("name")?,
        paused: r.try_get("paused")?,
        managed_by: r.try_get("managed_by")?,
        owner: r.try_get("owner_principal")?,
        owner_kind: r.try_get("owner_kind")?,
        owner_name: r.try_get("owner_name")?,
        run_as: r.try_get("run_as_principal")?,
        run_as_kind: r.try_get("run_as_kind")?,
        run_as_name: r.try_get("run_as_name")?,
        version: r.try_get("version")?,
        created_us: r.try_get("created_us")?,
        updated_us: r.try_get("updated_us")?,
        number: r.try_get("number")?,
        version_id: r.try_get("version_id")?,
        definition: r.try_get("definition")?,
        recent_runs: r.try_get("recent_runs")?,
        next_run_us: r.try_get("next_run_us")?,
    })
}

/// A principal's API form: `sp_…` for a service principal, else `usr_…` (a principal with no row reads as a
/// person, without a name).
pub(crate) fn principal(id: Uuid, kind: Option<&str>, name: Option<String>) -> JobPrincipal {
    // A reader shows the id for an absent name, so an empty one is left out.
    let name = name.filter(|name| !name.is_empty());
    match kind {
        Some("service") => JobPrincipal {
            kind: "service".to_owned(),
            id: ServicePrincipalId::from_uuid(id).to_string(),
            name,
        },
        other => JobPrincipal {
            kind: other.unwrap_or("person").to_owned(),
            id: PersonId::from_uuid(id).to_string(),
            name,
        },
    }
}

/// [`Row::recent_runs`] in the API's form.
fn briefs(text: &str) -> Result<Vec<RunBrief>, ApiError> {
    let stored: Vec<StoredBrief> =
        serde_json::from_str(text).map_err(|_| internal("a job's recent runs do not parse"))?;
    stored
        .into_iter()
        .map(|run| {
            Ok(RunBrief {
                id: RunId::from_uuid(run.id).to_string(),
                state: run_state_text(&run.state).to_owned(),
                queued_at: time_text(run.queued_us)?,
            })
        })
        .collect()
}

fn run_as_not_allowed(message: &'static str, hint: &'static str) -> ApiError {
    ApiError::new(ErrorCode::PermissionDenied, message)
        .with_class(KRISHIV_JOB_RUN_AS_NOT_ALLOWED, None)
        .with_hint(hint)
}

/// A caller names only themselves as a job's `run_as` in this release.
fn names_caller(caller: &Caller, run_as: &str) -> Result<(), ApiError> {
    if principal_uuid(run_as) == Some(caller.principal_id) {
        return Ok(());
    }
    Err(run_as_not_allowed(
        "A job can run only as the person who sets it, in this release.",
        "Leave `run_as` out, or name yourself.",
    ))
}

pub(crate) fn stored_definition(text: &str) -> Result<JobDefinition, ApiError> {
    serde_json::from_str(text).map_err(|_| internal("a stored job definition does not parse"))
}

pub(crate) fn job_of(row: &Row) -> Result<Job, ApiError> {
    Ok(Job {
        id: JobId::from_uuid(row.id).to_string(),
        name: row.name.clone(),
        current_version: u32::try_from(row.number)
            .map_err(|_| internal("a stored number is out of range"))?,
        definition: stored_definition(&row.definition)?,
        paused: row.paused,
        owner: principal(row.owner, row.owner_kind.as_deref(), row.owner_name.clone()),
        run_as: principal(
            row.run_as,
            row.run_as_kind.as_deref(),
            row.run_as_name.clone(),
        ),
        managed_by: row.managed_by.clone(),
        created_at: time_text(row.created_us)?,
        updated_at: time_text(row.updated_us)?,
        recent_runs: briefs(&row.recent_runs)?,
        next_run_at: row.next_run_us.map(time_text).transpose()?,
        version: row.version,
    })
}

pub(crate) fn internal(cause: impl Into<Cause>) -> ApiError {
    ApiError::new(ErrorCode::Internal, "Something went wrong on our side.").with_cause(cause)
}

pub(crate) fn sql_error(error: sqlx::Error) -> ApiError {
    store_error(krishiv_platform_store::StoreError::from(error))
}

pub(crate) fn not_found(job: &str) -> ApiError {
    ApiError::not_found()
        .with_class(KRISHIV_JOB_NOT_FOUND, None)
        .with_cause(Cause::new("job ").length_of(job))
}

pub(crate) fn bad_field(field: &str, problem: &str) -> ApiError {
    ApiError::invalid_fields(
        format!("`{field}` {problem}."),
        vec![FieldProblem {
            field: field.to_owned(),
            problem: problem.to_owned(),
        }],
    )
}

pub(crate) fn workspace_of(text: &str) -> Result<Uuid, ApiError> {
    text.parse::<WorkspaceId>()
        .map(|ws| ws.as_uuid())
        .map_err(|_| {
            ApiError::not_found().with_cause(Cause::new("not a workspace id: ").length_of(text))
        })
}

pub(crate) fn signed_in(caller: Option<Extension<Caller>>) -> Result<Caller, ApiError> {
    caller
        .map(|Extension(c)| c)
        .ok_or_else(|| ApiError::new(ErrorCode::Unauthenticated, "Sign in first."))
}

/// A JSON object body as `T` (serde decodes a struct from an array by position too, so that is refused first).
pub(crate) fn object_body<T: serde::de::DeserializeOwned>(
    body: &[u8],
    what: &str,
) -> Result<T, ApiError> {
    if body.trim_ascii_start().first() != Some(&b'{') {
        return Err(ApiError::new(
            ErrorCode::InvalidRequest,
            format!("The body is not {what}: a JSON object is needed."),
        ));
    }
    serde_json::from_slice(body).map_err(|e| {
        ApiError::new(
            ErrorCode::InvalidRequest,
            format!("The body is not {what}: {}.", body_problem(&e)),
        )
    })
}

/// What an answer may say of a body that does not read. A type or value error of serde quotes the submitted value,
/// which may be a credential, so only the place is given; a field's name is not a value.
fn body_problem(e: &serde_json::Error) -> String {
    let text = e.to_string();
    let names_a_field = ["missing field ", "unknown field ", "duplicate field "]
        .iter()
        .any(|start| text.starts_with(start));
    if e.is_data() && !names_a_field {
        format!(
            "a value does not fit at line {} column {}",
            e.line(),
            e.column()
        )
    } else {
        text
    }
}

/// A name's key, or the field's refusal.
fn name_key(name: &str) -> Result<String, ApiError> {
    let chars = name.chars().count();
    if name.trim().is_empty() || chars > MAX_NAME_CHARS || name.chars().any(char::is_control) {
        return Err(bad_field(
            "name",
            "is 1 to 128 characters, not only spaces, with no control character",
        ));
    }
    // A router reads these as path steps, so a job of that name could not be reached by it.
    if name == "." || name == ".." {
        return Err(bad_field("name", "is reserved: choose another"));
    }
    let key = names::name_key(name);
    // `/jobs/fires` is a route of its own, so a job of that name could not be reached by it.
    if key == RESERVED_NAME {
        return Err(bad_field("name", "is reserved: choose another"));
    }
    // A path takes a job's id or its name, and reads the id first.
    if has_id_form(name) {
        return Err(bad_field("name", "has the form of an id: choose another"));
    }
    Ok(key)
}

/// The key to look a path's name up by. `None`, which matches no row, for text with U+0000: the database refuses
/// it and no job's name holds it.
fn path_key(name: &str) -> Option<String> {
    (!name.contains('\0')).then(|| names::name_key(name))
}

/// The `job` filter of a list: a job by its id or its name. A name no job has matches nothing, as an unknown id does.
pub(crate) struct JobFilter {
    pub(crate) id: Option<Uuid>,
    /// `None` beside an id, and for a name no job can have.
    pub(crate) name_key: Option<String>,
}

impl JobFilter {
    /// Reads the id first, as a path does; text in the form of another kind's id is refused.
    pub(crate) fn parse(text: &str) -> Result<Self, ApiError> {
        if let Ok(id) = text.parse::<JobId>() {
            return Ok(Self {
                id: Some(id.as_uuid()),
                name_key: None,
            });
        }
        if text.is_empty() || has_id_form(text) {
            return Err(bad_field("job", "is a job's id (`job_…`) or its name"));
        }
        Ok(Self {
            id: None,
            name_key: path_key(text),
        })
    }
}

/// The database's time: what decides a trigger's next fire. This copy's own clock may be ahead, and
/// a fire it takes for past would be lost.
async fn database_now(tx: &mut TenantTx) -> Result<jiff::Timestamp, ApiError> {
    let micros: i64 = sqlx::query_scalar(DATABASE_NOW)
        .fetch_one(&mut **tx)
        .await
        .map_err(sql_error)?;
    jiff::Timestamp::from_microsecond(micros)
        .map_err(|_| internal("the database's time is out of range"))
}

/// A trigger's first fire after `now`, in seconds of the Unix epoch (a fire is a whole second). `now` is
/// [`database_now`]'s.
fn next_fire(trigger: &TriggerDefinition, now: jiff::Timestamp) -> Result<Option<i64>, ApiError> {
    let TriggerDefinition::Cron {
        expression,
        time_zone,
        ..
    } = trigger
    else {
        return Ok(None);
    };
    let schedule = Schedule::parse(expression, time_zone)
        .map_err(|_| internal("a saved trigger's schedule does not parse"))?;
    Ok(schedule.next_after(now).map(|fire| fire.at.as_second()))
}

/// Refuses parameters over [`MAX_PARAMETERS_BYTES`].
pub(crate) fn parameters_fit(parameters: &BTreeMap<String, String>) -> Result<(), ApiError> {
    if parameters
        .iter()
        .any(|(name, value)| name.contains('\0') || value.contains('\0'))
    {
        return Err(bad_field("parameters", "must not hold a NUL character"));
    }
    let bytes =
        serde_json::to_vec(parameters).map_err(|_| internal("run parameters do not serialize"))?;
    if bytes.len() > MAX_PARAMETERS_BYTES {
        return Err(ApiError::new(
            ErrorCode::QuotaExceeded,
            "A run's parameters are at most 64 KiB, the job's defaults included.",
        )
        .with_class(KRISHIV_JOB_LIMIT_EXCEEDED, None));
    }
    Ok(())
}

/// The id and the name of the job a path names, for the record of a change that fails. Read before the change, whose
/// error may leave the transaction unusable.
pub(crate) struct Target(Option<(String, String)>);

impl Target {
    pub(crate) async fn read(tx: &mut TenantTx, job: &str) -> Result<Self, ApiError> {
        let id = job.parse::<JobId>().ok().map(|id| id.as_uuid());
        let found: Option<(Uuid, String)> = sqlx::query_as(
            "SELECT id, name FROM jobs WHERE CASE WHEN $1::uuid IS NULL THEN name_key = $2 ELSE id = $1 END FOR UPDATE",
        )
        .bind(id)
        .bind(path_key(job))
        .fetch_optional(&mut **tx)
        .await
        .map_err(sql_error)?;
        Ok(Self(found.map(|(id, name)| {
            (JobId::from_uuid(id).to_string(), name)
        })))
    }

    /// This target, or the job `id` named `name` when the job is no longer there.
    pub(crate) fn or_deleted(self, id: Uuid, name: String) -> Self {
        Self(
            self.0
                .or_else(|| Some((JobId::from_uuid(id).to_string(), name))),
        )
    }

    /// Empty for no such job: the change then answers `404`, which leaves no record.
    pub(crate) fn object(&self) -> Object<'_> {
        Object {
            kind: "job",
            id: self.0.as_ref().map(|(id, _)| id.as_str()),
            name: self.0.as_ref().map(|(_, name)| name.as_str()),
        }
    }
}

/// Whether a key or a string of `value` holds U+0000, which `jsonb` refuses.
fn holds_nul(value: &Value) -> bool {
    match value {
        Value::String(s) => s.contains('\0'),
        Value::Array(items) => items.iter().any(holds_nul),
        Value::Object(map) => map.iter().any(|(k, v)| k.contains('\0') || holds_nul(v)),
        _ => false,
    }
}

/// Why `definition` cannot be saved, by field of the body that carries it.
pub(crate) fn definition_problems(definition: &JobDefinition) -> Vec<FieldProblem> {
    fields_of(&definition.check())
}

/// `problems` as the fields of an error.
fn fields_of(problems: &[Problem]) -> Vec<FieldProblem> {
    problems
        .iter()
        .map(|p| FieldProblem {
            field: format!("/definition{}", p.pointer),
            problem: p.message.clone(),
        })
        .collect()
}

/// The definition as stored JSON with its hash, or why it cannot be saved.
pub(crate) fn checked_definition(definition: &JobDefinition) -> Result<(Value, Vec<u8>), ApiError> {
    let problems = definition.check();
    if !problems.is_empty() {
        let class = if problems.iter().any(|p| p.cycle) {
            KRISHIV_JOB_CYCLE
        } else {
            KRISHIV_JOB_DEFINITION_INVALID
        };
        let fields = fields_of(&problems);
        return Err(
            ApiError::invalid_fields("The job's definition cannot be saved.", fields)
                .with_class(class, None),
        );
    }
    let bytes = serde_json::to_vec(definition)
        .map_err(|_| internal("a job definition does not serialize"))?;
    if bytes.len() > MAX_DEFINITION_BYTES {
        return Err(ApiError::new(
            ErrorCode::QuotaExceeded,
            "A job's definition is at most 1 MiB.",
        )
        .with_class(KRISHIV_JOB_LIMIT_EXCEEDED, None));
    }
    // Every run starts from the defaults, a scheduled one too.
    parameters_fit(&definition.parameters)?;
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|_| internal("a job definition does not parse back"))?;
    if holds_nul(&value) {
        return Err(bad_field("definition", "must not hold a NUL character"));
    }
    Ok((value, Sha256::digest(&bytes).to_vec()))
}

/// The unique name index's refusal is `409` `KRISHIV_JOB_NAME_TAKEN`; any other error is ours.
fn taken(error: sqlx::Error, name: &str) -> ApiError {
    let unique = error
        .as_database_error()
        .is_some_and(|d| d.constraint() == Some("jobs_org_id_workspace_id_name_key_key"));
    if unique {
        ApiError::new(
            ErrorCode::Conflict,
            format!("A job named `{name}` exists in this workspace."),
        )
        .with_class(KRISHIV_JOB_NAME_TAKEN, None)
    } else {
        sql_error(error)
    }
}

/// A principal's id in its `usr_` or `sp_` form, as a uuid.
fn principal_uuid(text: &str) -> Option<Uuid> {
    text.parse::<PersonId>()
        .map(|p| p.as_uuid())
        .or_else(|_| text.parse::<ServicePrincipalId>().map(|p| p.as_uuid()))
        .ok()
}

/// The only value of the list's `shared`.
const SHARED_WITH_ME: &str = "with_me";

/// The values of the list's `last_result`: the states a run ends in, without `skipped`.
const LAST_RESULTS: &[&str] = &["succeeded", "failed", "cancelled", "timed_out"];

/// A trigger a save replaces: its id, the job it follows, its place in the events, its definition and when it last read
/// (as the database writes it).
type Followed = (
    Uuid,
    Option<Uuid>,
    Option<i64>,
    Value,
    String,
    Option<String>,
    Option<String>,
    Option<Value>,
    bool,
    Option<String>,
);

/// What a `file_arrived` trigger watches: the volume (`vol_…`) and the folder inside it.
type Watched = (String, String);

impl Jobs {
    /// Over `store`; `holds` answers whether a caller holds a verb on jobs in a workspace, and `metrics` counts the
    /// runs a request ends.
    #[must_use]
    pub fn new(store: Store, holds: Arc<dyn HoldsCheck>, metrics: Arc<Metrics>) -> Self {
        Self {
            store,
            holds,
            volumes: Arc::new(NoVolumes),
            metrics,
            grants: None,
        }
    }

    /// Also lets in who `grants` answers for. Without it only a job's owner and who `holds` answers for get in.
    #[must_use]
    pub fn with_grants(mut self, grants: Arc<dyn JobGrants>) -> Self {
        self.grants = Some(grants);
        self
    }

    /// The jobs `caller` holds `verb` on by a grant.
    async fn granted(
        &self,
        caller: &Caller,
        verb: &'static str,
        ws: Uuid,
    ) -> Result<Granted, ApiError> {
        match &self.grants {
            Some(grants) => grants.granted(caller, verb, ws).await,
            None => Ok(Granted::Only(Vec::new())),
        }
    }

    /// The jobs `caller` may `verb`: `None` is every job of the workspace, else those the first id owns and those
    /// listed.
    pub(crate) async fn reach(
        &self,
        caller: &Caller,
        verb: &'static str,
        ws: Uuid,
    ) -> Result<Option<(Uuid, Vec<Uuid>)>, ApiError> {
        if self.holds(caller, verb, ws).await? {
            return Ok(None);
        }
        Ok(match self.granted(caller, verb, ws).await? {
            Granted::All => None,
            Granted::Only(ids) => Some((caller.principal_id, ids)),
        })
    }

    /// Answers who may read a volume. Without it a `file_arrived` trigger cannot be saved.
    #[must_use]
    pub fn with_volumes(mut self, volumes: Arc<dyn VolumeReader>) -> Self {
        self.volumes = volumes;
        self
    }

    /// Whether `caller` holds `verb` on jobs of workspace `ws` beyond their own.
    pub(crate) async fn holds(
        &self,
        caller: &Caller,
        verb: &'static str,
        ws: Uuid,
    ) -> Result<bool, ApiError> {
        let params = [("ws".to_owned(), WorkspaceId::from_uuid(ws).to_string())];
        self.holds.holds(caller, verb, "job", &params).await
    }

    /// Whether `caller` may `verb` the job `job` of `owner`: the owner may, anyone else as [`Self::reach`] says.
    pub(crate) async fn may(
        &self,
        caller: &Caller,
        verb: &'static str,
        ws: Uuid,
        owner: Uuid,
        job: Uuid,
    ) -> Result<bool, ApiError> {
        if owner == caller.principal_id {
            return Ok(true);
        }
        Ok(self
            .reach(caller, verb, ws)
            .await?
            .is_none_or(|(_, granted)| granted.contains(&job)))
    }

    /// The job `{job}` names (an id or a name), locked for a change when `lock`.
    pub(crate) async fn find(
        tx: &mut TenantTx,
        job: &str,
        lock: bool,
    ) -> Result<Option<Row>, ApiError> {
        let mut id = job.parse::<JobId>().ok().map(|id| id.as_uuid());
        // Locked first, read second: a statement that waited for the lock does not see the version the other
        // change made, and its join would find no job.
        if lock {
            let found: Option<Uuid> = match id {
                Some(id) => {
                    sqlx::query_scalar("SELECT id FROM jobs WHERE id = $1 FOR UPDATE")
                        .bind(id)
                        .fetch_optional(&mut **tx)
                        .await
                }
                None => {
                    sqlx::query_scalar("SELECT id FROM jobs WHERE name_key = $1 FOR UPDATE")
                        .bind(path_key(job))
                        .fetch_optional(&mut **tx)
                        .await
                }
            }
            .map_err(sql_error)?;
            let Some(found) = found else {
                return Ok(None);
            };
            id = Some(found);
        }
        let found = match id {
            Some(id) => {
                let text = format!("{ROW_SELECT} WHERE j.id = $1");
                sqlx::query(sqlx::AssertSqlSafe(text))
                    .bind(id)
                    .fetch_optional(&mut **tx)
                    .await
            }
            None => {
                let text = format!("{ROW_SELECT} WHERE j.name_key = $1");
                sqlx::query(sqlx::AssertSqlSafe(text))
                    .bind(path_key(job))
                    .fetch_optional(&mut **tx)
                    .await
            }
        }
        .map_err(sql_error)?;
        found.as_ref().map(row_of).transpose().map_err(sql_error)
    }

    /// The job `{job}` names, if the caller may read it; locked when `lock`.
    pub(crate) async fn readable(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        ws: Uuid,
        job: &str,
        lock: bool,
    ) -> Result<Row, ApiError> {
        let row = Self::find(tx, job, lock)
            .await?
            .ok_or_else(|| not_found(job))?;
        if self.may(caller, "read", ws, row.owner, row.id).await? {
            Ok(row)
        } else {
            Err(not_found(job))
        }
    }

    async fn insert_version(
        tx: &mut TenantTx,
        caller: &Caller,
        ws: Uuid,
        job: Uuid,
        id: Uuid,
        number: i32,
        definition: &JobDefinition,
    ) -> Result<(), ApiError> {
        let (value, hash) = checked_definition(definition)?;
        sqlx::query(
            "INSERT INTO job_versions (org_id, workspace_id, id, job_id, number, definition, definition_hash, \
                                       source, created_by) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, 'api', $8)",
        )
        .bind(caller.org_id)
        .bind(ws)
        .bind(id)
        .bind(job)
        .bind(number)
        .bind(value)
        .bind(hash)
        .bind(caller.principal_id)
        .execute(&mut **tx)
        .await
        .map_err(sql_error)?;
        Ok(())
    }

    /// The jobs that `definition`'s `job_finished` triggers follow, in the order of its triggers (`None` for the other
    /// kinds). The caller reads each, and none of them follows `job`, at any distance: such jobs would start each other
    /// for ever.
    ///
    /// A `job` that the saved triggers have already is not looked up again: after a rename its name may be another job's
    /// or nobody's, and who edits the rest of the job need not read it. It is when that job is deleted.
    async fn upstreams(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        ws: Uuid,
        job: Uuid,
        definition: &JobDefinition,
    ) -> Result<Vec<Option<Uuid>>, ApiError> {
        let saved: Vec<(String, Uuid)> = sqlx::query_as(
            "SELECT t.spec->>'job', t.upstream_job_id FROM job_triggers t JOIN jobs j ON j.id = t.upstream_job_id \
             WHERE t.job_id = $1",
        )
        .bind(job)
        .fetch_all(&mut **tx)
        .await
        .map_err(sql_error)?;
        let mut found = Vec::with_capacity(definition.triggers.len());
        let mut locked = false;
        for (i, trigger) in definition.triggers.iter().enumerate() {
            let TriggerDefinition::JobFinished { job: name, .. } = trigger else {
                found.push(None);
                continue;
            };
            if let Some((_, upstream)) = saved.iter().find(|(text, _)| text == name) {
                found.push(Some(*upstream));
                continue;
            }
            let refused = |class, problem: &str| {
                let field = FieldProblem {
                    field: format!("/definition/triggers/{i}/job"),
                    problem: problem.to_owned(),
                };
                ApiError::invalid_fields("The job's definition cannot be saved.", vec![field])
                    .with_class(class, None)
            };
            if !locked {
                // Two saves at once could each miss the other's half of a cycle.
                sqlx::query(
                    "SELECT pg_advisory_xact_lock(hashtextextended('job_follows:' || $1::text, 0))",
                )
                .bind(ws)
                .execute(&mut **tx)
                .await
                .map_err(sql_error)?;
                locked = true;
            }
            let row = match Self::find(tx, name, false).await? {
                Some(row) if self.may(caller, "read", ws, row.owner, row.id).await? => row,
                _ => {
                    return Err(refused(
                        KRISHIV_JOB_DEFINITION_INVALID,
                        "names a job of this workspace that you can read",
                    ));
                }
            };
            let cycle: bool = sqlx::query_scalar(
                "WITH RECURSIVE follows(id) AS ( \
                     SELECT $1::uuid \
                     UNION SELECT t.upstream_job_id FROM job_triggers t JOIN follows f ON t.job_id = f.id \
                     WHERE t.upstream_job_id IS NOT NULL) \
                 SELECT EXISTS (SELECT 1 FROM follows WHERE id = $2)",
            )
            .bind(row.id)
            .bind(job)
            .fetch_one(&mut **tx)
            .await
            .map_err(sql_error)?;
            if cycle {
                return Err(refused(
                    KRISHIV_JOB_CYCLE,
                    "names this job, or a job that runs after it: they would start each other for ever",
                ));
            }
            found.push(Some(row.id));
        }
        Ok(found)
    }

    /// What `definition`'s `file_arrived` triggers watch, in the order of its triggers: `None` for the other kinds and
    /// for a volume that is not there or the caller may not read. The caller reads each volume, at every save; a path
    /// that the saved triggers of `job` have already keeps its volume, also after the volume is renamed.
    ///
    /// Before the save's transaction: the volumes open their own, and many saves that each hold one connection while
    /// they wait for a second would wait for each other.
    async fn watched(
        &self,
        caller: &Caller,
        ws: Uuid,
        job: Option<&str>,
        definition: &JobDefinition,
    ) -> Result<Vec<Option<Watched>>, ApiError> {
        let is_files = |t: &TriggerDefinition| matches!(t, TriggerDefinition::FileArrived { .. });
        if !definition.triggers.iter().any(is_files) {
            return Ok(definition.triggers.iter().map(|_| None).collect());
        }
        let mut saved: Vec<(String, String, String)> = Vec::new();
        if let Some(job) = job {
            let mut tx = self
                .store
                .workspace(caller.org_id, ws)
                .await
                .map_err(store_error)?;
            if let Some(row) = Self::find(&mut tx, job, false).await? {
                saved = sqlx::query_as(
                    "SELECT spec->>'path', volume_ref, volume_prefix FROM job_triggers \
                     WHERE job_id = $1 AND volume_ref IS NOT NULL",
                )
                .bind(row.id)
                .fetch_all(&mut *tx)
                .await
                .map_err(sql_error)?;
            }
            tx.rollback().await.map_err(store_error)?;
        }
        let mut found = Vec::with_capacity(definition.triggers.len());
        for trigger in &definition.triggers {
            let TriggerDefinition::FileArrived { path, .. } = trigger else {
                found.push(None);
                continue;
            };
            found.push(match saved.iter().find(|(text, ..)| text == path) {
                Some((_, volume, prefix)) => {
                    let id = volume
                        .parse::<VolumeId>()
                        .map_err(|_| internal("a stored volume id does not read"))?;
                    self.volumes
                        .may_read(caller, ws, id.as_uuid())
                        .await?
                        .then(|| (volume.clone(), prefix.clone()))
                }
                None => self
                    .volumes
                    .resolve(caller, ws, path)
                    .await?
                    .map(|v| (VolumeId::from_uuid(v.volume_id).to_string(), v.prefix)),
            });
        }
        Ok(found)
    }

    /// Replaces the job's triggers by `definition`'s; enabled, each with its next fire or its place in the events,
    /// unless the job is paused. A trigger that follows the same job as before keeps its row and its place, so a save
    /// loses no event and the run it has queued is still its own.
    async fn set_triggers(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        ws: Uuid,
        job: Uuid,
        (definition, watched): (&JobDefinition, Vec<Option<Watched>>),
        paused: bool,
    ) -> Result<(), ApiError> {
        // One answer for a volume that is not there and one the caller may not read.
        let unwatched =
            definition.triggers.iter().zip(&watched).position(|(t, w)| {
                matches!(t, TriggerDefinition::FileArrived { .. }) && w.is_none()
            });
        if let Some(i) = unwatched {
            let field = FieldProblem {
                field: format!("/definition/triggers/{i}/path"),
                problem: "names a volume of this workspace that you can read".to_owned(),
            };
            return Err(ApiError::invalid_fields(
                "The job's definition cannot be saved.",
                vec![field],
            )
            .with_class(KRISHIV_JOB_DEFINITION_INVALID, None));
        }
        let upstreams = self.upstreams(tx, caller, ws, job, definition).await?;
        // The Trigger's lock order: a fire that runs now ends first, and its place is read after it.
        sqlx::query("SELECT 1 FROM job_triggers WHERE job_id = $1 ORDER BY id FOR UPDATE")
            .bind(job)
            .execute(&mut **tx)
            .await
            .map_err(sql_error)?;
        let mut followed: Vec<Followed> = sqlx::query_as(
            "DELETE FROM job_triggers WHERE job_id = $1 \
             RETURNING id, upstream_job_id, feed_position, spec, feed_read_at::text, volume_ref, volume_prefix, \
                       feed_pending, feed_volume_closed, feed_lost_before::text",
        )
        .bind(job)
        .fetch_all(&mut **tx)
        .await
        .map_err(sql_error)?;
        followed.sort_unstable_by_key(|(id, ..)| *id);
        let now = database_now(tx).await?;
        let mut saved = Vec::with_capacity(definition.triggers.len());
        for ((trigger, upstream), watched) in definition.triggers.iter().zip(upstreams).zip(watched)
        {
            let spec = serde_json::to_value(trigger)
                .map_err(|_| internal("a trigger does not serialize"))?;
            saved.push((trigger, upstream, watched, spec, None::<Followed>));
        }
        // All equal specs take their rows first, then the changed ones what is left of the same folder or job: a trigger
        // put in front of another does not take its place and waiting files.
        for equal in [true, false] {
            for (_, upstream, watched, spec, kept) in &mut saved {
                if kept.is_some() {
                    continue;
                }
                let same = |f: &Followed| {
                    upstream.is_some_and(|u| f.1 == Some(u))
                        || watched.as_ref().is_some_and(|(v, p)| {
                            f.5.as_ref() == Some(v) && f.6.as_ref() == Some(p)
                        })
                };
                *kept = followed
                    .iter()
                    .position(|f| same(f) && (!equal || f.3 == *spec))
                    .map(|at| followed.remove(at));
            }
        }
        for (trigger, upstream, watched, spec, kept) in saved {
            let reads_events = upstream.is_some() || watched.is_some();
            let position = match &kept {
                _ if !reads_events || paused => None,
                Some((_, _, Some(position), ..)) => Some(*position),
                _ => Some(outbox::start_position(tx).await.map_err(store_error)?),
            };
            let next = if paused {
                None
            } else {
                next_fire(trigger, now)?
            };
            // With other states than before, what ended until now was not waited for, so it is not missed either.
            let read_at = kept.as_ref().filter(|f| f.3 == spec).map(|f| f.4.as_str());
            // What waits for a run stays with the trigger, unless it stops reading.
            let waiting = kept.as_ref().filter(|_| position.is_some());
            sqlx::query(
                "INSERT INTO job_triggers (org_id, workspace_id, id, job_id, kind, spec, enabled, created_by, \
                                           next_fire_at, upstream_job_id, feed_position, feed_read_at, \
                                           volume_ref, volume_prefix, feed_pending, feed_volume_closed, \
                                           feed_lost_before) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, to_timestamp($9::bigint), $10, $11, \
                         coalesce($12::text::timestamptz, clock_timestamp()), $13, $14, $15, $16, \
                         $17::text::timestamptz)",
            )
            .bind(caller.org_id)
            .bind(ws)
            .bind(kept.as_ref().map_or_else(Uuid::now_v7, |f| f.0))
            .bind(job)
            .bind(trigger.kind())
            .bind(spec)
            .bind(!paused)
            .bind(caller.principal_id)
            .bind(next)
            .bind(upstream)
            .bind(position)
            .bind(read_at)
            .bind(watched.as_ref().map(|(volume, _)| volume))
            .bind(watched.as_ref().map(|(_, prefix)| prefix))
            .bind(waiting.and_then(|f| f.7.as_ref()))
            .bind(waiting.is_some_and(|f| f.8))
            .bind(waiting.and_then(|f| f.9.as_deref()))
            .execute(&mut **tx)
            .await
            .map_err(sql_error)?;
        }
        Ok(())
    }

    /// Turns a job's triggers off, or on with their next fire from now: a resume does not catch up on the fires or the
    /// events of the pause.
    pub(crate) async fn turn_triggers(
        tx: &mut TenantTx,
        job: Uuid,
        on: bool,
    ) -> Result<(), ApiError> {
        let rows = sqlx::query("SELECT id, spec FROM job_triggers WHERE job_id = $1 ORDER BY id")
            .bind(job)
            .fetch_all(&mut **tx)
            .await
            .map_err(sql_error)?;
        let now = database_now(tx).await?;
        for row in rows {
            let id: Uuid = row.try_get("id").map_err(sql_error)?;
            let (next, position) = if on {
                let spec: Value = row.try_get("spec").map_err(sql_error)?;
                let trigger: TriggerDefinition = serde_json::from_value(spec)
                    .map_err(|_| internal("a saved trigger does not read"))?;
                let position = match trigger {
                    TriggerDefinition::JobFinished { .. }
                    | TriggerDefinition::FileArrived { .. } => {
                        Some(outbox::start_position(tx).await.map_err(store_error)?)
                    }
                    _ => None,
                };
                (next_fire(&trigger, now)?, position)
            } else {
                (None, None)
            };
            sqlx::query(
                "UPDATE job_triggers SET enabled = $2, next_fire_at = to_timestamp($3::bigint), \
                                         feed_position = $4, feed_read_at = clock_timestamp(), updated_at = now(), \
                                         feed_pending = NULL, feed_volume_closed = false, feed_lost_before = NULL \
                 WHERE id = $1",
            )
            .bind(id)
            .bind(on)
            .bind(next)
            .bind(position)
            .execute(&mut **tx)
            .await
            .map_err(sql_error)?;
        }
        Ok(())
    }

    async fn create(
        &self,
        by: By,
        ws: Uuid,
        body: &[u8],
        reservation: Option<idempotency::Reservation>,
    ) -> Result<Response, ApiError> {
        let caller = by.caller;
        let body: CreateJob = object_body(body, "a job")?;
        let key = name_key(&body.name)?;
        checked_definition(&body.definition)?;
        if let Some(run_as) = &body.run_as {
            names_caller(&caller, run_as)?;
        }
        let watched = self.watched(&caller, ws, None, &body.definition).await?;
        let tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let mut attempt = Attempt::begin(tx).await.map_err(|HttpError(e)| e)?;
        let made = self
            .create_in(
                attempt.tx(),
                &by,
                ws,
                (&body, &key, watched),
                reservation.as_ref(),
            )
            .await;
        let object = Object {
            kind: "job",
            id: None,
            name: Some(&body.name),
        };
        let answer = by.end(attempt, &CREATE_JOB, object, made).await?;
        Ok(answer.into_response())
    }

    /// The create, in its transaction, with its answer.
    async fn create_in(
        &self,
        tx: &mut TenantTx,
        by: &By,
        ws: Uuid,
        (body, key, watched): (&CreateJob, &str, Vec<Option<Watched>>),
        reservation: Option<&idempotency::Reservation>,
    ) -> Result<StoredAnswer, ApiError> {
        let caller = &by.caller;
        // One create at a time in a workspace, so two do not both take the last place.
        sqlx::query(
            "SELECT pg_advisory_xact_lock(hashtextextended('jobs.create:' || $1::text, 0))",
        )
        .bind(ws)
        .execute(&mut **tx)
        .await
        .map_err(sql_error)?;
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs")
            .fetch_one(&mut **tx)
            .await
            .map_err(sql_error)?;
        if count >= MAX_JOBS {
            return Err(ApiError::new(
                ErrorCode::QuotaExceeded,
                "A workspace has at most 1,000 jobs.",
            )
            .with_class(KRISHIV_JOB_LIMIT_EXCEEDED, None)
            .with_hint("Delete a job you no longer need."));
        }
        // The job's foreign key to its current version is deferred; the version's to the job is not, so the
        // job goes first.
        let id = Uuid::now_v7();
        let version = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO jobs (org_id, workspace_id, id, name, name_key, current_version_id, owner_principal, \
                               run_as_principal, created_by) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $7, $7)",
        )
        .bind(caller.org_id)
        .bind(ws)
        .bind(id)
        .bind(&body.name)
        .bind(key)
        .bind(version)
        .bind(caller.principal_id)
        .execute(&mut **tx)
        .await
        .map_err(|e| taken(e, &body.name))?;
        Self::insert_version(tx, caller, ws, id, version, 1, &body.definition).await?;
        self.set_triggers(tx, caller, ws, id, (&body.definition, watched), false)
            .await?;
        let job_text = JobId::from_uuid(id).to_string();
        let row = Self::find(tx, &job_text, false)
            .await?
            .ok_or_else(|| internal("the job just inserted is not found"))?;
        let version = [("definition_version", "1")];
        by.job(tx, &CREATE_JOB, (id, &row.name), &[], &version)
            .await?;
        let job = job_of(&row)?;
        let location = format!("/api/v1/w/{}/jobs/{}", WorkspaceId::from_uuid(ws), job.id);
        let answer = StoredAnswer::new(
            StatusCode::CREATED,
            serde_json::to_value(&job).map_err(|_| internal("a job does not serialize"))?,
        )
        .location(location)
        .etag(format!("\"{}\"", job.version));
        idempotency::store_answer(tx, reservation, &answer).await?;
        Ok(answer)
    }

    async fn list(
        &self,
        caller: Caller,
        ws: Uuid,
        query: &ListQuery,
        raw: Option<&str>,
    ) -> Result<Page<Job>, ApiError> {
        let size = PageSize::new(query.page_size)?.get();
        let owner = match query.owner.as_deref() {
            None => None,
            Some("me") => Some(caller.principal_id),
            Some(text) => Some(
                principal_uuid(text)
                    .ok_or_else(|| bad_field("owner", "is `me` or a `usr_` or `sp_` id"))?,
            ),
        };
        let filter_text = filters_of(raw);
        let now = jiff::Timestamp::now();
        let after = match &query.page_token {
            None => None,
            Some(token) => {
                let key = decode(token, &filter_text, now)?;
                Some(after_of(&key).ok_or_else(|| bad_field("page_token", "is not valid"))?)
            }
        };
        if let Some(state) = &query.last_result
            && !LAST_RESULTS.contains(&state.as_str())
        {
            return Err(bad_field(
                "last_result",
                &format!("is one of {}", LAST_RESULTS.join(", ")),
            ));
        }
        if query.shared.as_deref().is_some_and(|s| s != SHARED_WITH_ME) {
            return Err(bad_field("shared", "is `with_me`"));
        }
        // No name holds a NUL, and the database refuses one in a text.
        let prefix = match query.q.as_deref().filter(|q| !q.is_empty()) {
            Some(q) if q.contains('\0') => return Ok(Page::last(Vec::new())),
            q => q.map(names::name_key),
        };
        // Someone who holds READ on the workspace's jobs sees them all; anyone else their own and those granted to them.
        let only = self.reach(&caller, "read", ws).await?;
        let shared = match &query.shared {
            None => None,
            Some(_) => Some(self.granted(&caller, "read", ws).await?),
        };
        let mut text = format!("{ROW_SELECT} WHERE true");
        let mut n = 0;
        let mut next = || {
            n += 1;
            n
        };
        if only.is_some() {
            let (a, b) = (next(), next());
            text.push_str(&format!(
                " AND (j.owner_principal = ${a} OR j.id = ANY(${b}))"
            ));
        }
        if owner.is_some() {
            text.push_str(&format!(" AND j.owner_principal = ${}", next()));
        }
        if let Some(failing) = query.failing {
            text.push_str(
                if failing {
                    " AND coalesce(".to_owned() + FAILING + ", false)"
                } else {
                    " AND NOT coalesce(".to_owned() + FAILING + ", false)"
                }
                .as_str(),
            );
        }
        if prefix.is_some() {
            text.push_str(&format!(" AND starts_with(j.name_key, ${})", next()));
        }
        if query.paused.is_some() {
            text.push_str(&format!(" AND j.paused = ${}", next()));
        }
        if query.last_result.is_some() {
            text.push_str(&format!(" AND {LAST_RESULT} = ${}", next()));
        }
        if let Some(granted) = &shared {
            text.push_str(&format!(" AND j.owner_principal <> ${}", next()));
            if matches!(granted, Granted::Only(_)) {
                text.push_str(&format!(" AND j.id = ANY(${})", next()));
            }
        }
        if after.is_some() {
            let (a, b) = (next(), next());
            text.push_str(&format!(
                " AND (j.created_at, j.id) < (to_timestamp(${a}::bigint / 1000000.0), ${b})"
            ));
        }
        text.push_str(&format!(
            " ORDER BY j.created_at DESC, j.id DESC LIMIT {}",
            u64::from(size) + 1
        ));
        let mut sql = sqlx::query(sqlx::AssertSqlSafe(text));
        if let Some((me, granted)) = only {
            sql = sql.bind(me).bind(granted);
        }
        if let Some(owner) = owner {
            sql = sql.bind(owner);
        }
        if let Some(prefix) = prefix {
            sql = sql.bind(prefix);
        }
        if let Some(paused) = query.paused {
            sql = sql.bind(paused);
        }
        if let Some(state) = query.last_result.clone() {
            sql = sql.bind(state);
        }
        if let Some(granted) = shared {
            sql = sql.bind(caller.principal_id);
            if let Granted::Only(ids) = granted {
                sql = sql.bind(ids);
            }
        }
        if let Some((micros, id)) = after {
            sql = sql.bind(micros).bind(id);
        }
        let mut tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let rows = sql.fetch_all(&mut *tx).await.map_err(sql_error)?;
        tx.rollback().await.map_err(store_error)?;
        let mut rows = rows
            .iter()
            .map(row_of)
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?;
        let more = rows.len() > usize::try_from(size).unwrap_or(usize::MAX);
        rows.truncate(usize::try_from(size).unwrap_or(usize::MAX));
        let token = rows.last().filter(|_| more).map(|last| {
            encode(
                vec![json!(last.created_us), json!(last.id.to_string())],
                &filter_text,
                now,
            )
        });
        let items = rows.iter().map(job_of).collect::<Result<Vec<_>, _>>()?;
        Ok(match token {
            Some(token) => Page::with_next(items, token),
            None => Page::last(items),
        })
    }

    async fn get(&self, caller: Caller, ws: Uuid, job: &str) -> Result<Job, ApiError> {
        let mut tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let row = self.readable(&mut tx, &caller, ws, job, false).await?;
        tx.rollback().await.map_err(store_error)?;
        job_of(&row)
    }

    async fn patch(
        &self,
        by: By,
        ws: Uuid,
        job: &str,
        if_match: &IfMatch,
        body: &[u8],
    ) -> Result<Job, ApiError> {
        let caller = by.caller;
        let patch: PatchJob = object_body(body, "a job's change")?;
        let key = patch.name.as_deref().map(name_key).transpose()?;
        if let Some(definition) = &patch.definition {
            checked_definition(definition)?;
        }
        let watched = match &patch.definition {
            Some(definition) => self.watched(&caller, ws, Some(job), definition).await?,
            None => Vec::new(),
        };
        let mut tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let target = Target::read(&mut tx, job).await?;
        let mut attempt = Attempt::begin(tx).await.map_err(|HttpError(e)| e)?;
        let made = self
            .patch_in(
                attempt.tx(),
                &by,
                ws,
                job,
                if_match,
                (&patch, key.as_deref(), watched),
            )
            .await;
        by.end(attempt, &PATCH_JOB, target.object(), made).await
    }

    /// The change, in its transaction; a patch that changes nothing writes nothing.
    async fn patch_in(
        &self,
        tx: &mut TenantTx,
        by: &By,
        ws: Uuid,
        job: &str,
        if_match: &IfMatch,
        (patch, key, watched): (&PatchJob, Option<&str>, Vec<Option<Watched>>),
    ) -> Result<Job, ApiError> {
        let caller = &by.caller;
        let row = self.readable(tx, caller, ws, job, true).await?;
        if !self.may(caller, "write", ws, row.owner, row.id).await? {
            return Err(ApiError::new(
                ErrorCode::PermissionDenied,
                "Changing this job needs WRITE on it.",
            ));
        }
        if let Some(run_as) = &patch.run_as {
            names_caller(caller, run_as)?;
        } else if patch.definition.is_some() && row.run_as != caller.principal_id {
            return Err(run_as_not_allowed(
                "This job runs as someone else, so only they change what it does.",
                "Send `run_as` with your own id too: later runs then execute as you.",
            ));
        }
        let new_run_as = patch.run_as.is_some() && row.run_as != caller.principal_id;
        if_match
            .check(
                u64::try_from(row.version)
                    .map_err(|_| internal("a stored number is out of range"))?,
            )
            .map_err(|HttpError(e)| e)?;
        // The name it has already is no change.
        let new_name = patch.name.as_ref().filter(|name| **name != row.name);
        if new_name.is_none() && patch.definition.is_none() && !new_run_as {
            return job_of(&row);
        }
        if let (Some(name), Some(key)) = (new_name, &key) {
            sqlx::query("UPDATE jobs SET name = $2, name_key = $3 WHERE id = $1")
                .bind(row.id)
                .bind(name)
                .bind(key)
                .execute(&mut **tx)
                .await
                .map_err(|e| taken(e, name))?;
        }
        if new_run_as {
            sqlx::query("UPDATE jobs SET run_as_principal = $2 WHERE id = $1")
                .bind(row.id)
                .bind(caller.principal_id)
                .execute(&mut **tx)
                .await
                .map_err(sql_error)?;
        }
        if let Some(definition) = &patch.definition {
            let number = row.number + 1;
            let version = Uuid::now_v7();
            Self::insert_version(tx, caller, ws, row.id, version, number, definition).await?;
            sqlx::query("UPDATE jobs SET current_version_id = $2 WHERE id = $1")
                .bind(row.id)
                .bind(version)
                .execute(&mut **tx)
                .await
                .map_err(sql_error)?;
            self.set_triggers(tx, caller, ws, row.id, (definition, watched), row.paused)
                .await?;
        }
        sqlx::query("UPDATE jobs SET version = version + 1, updated_at = now() WHERE id = $1")
            .bind(row.id)
            .execute(&mut **tx)
            .await
            .map_err(sql_error)?;
        let id_text = JobId::from_uuid(row.id).to_string();
        let before = row;
        let row = Self::find(tx, &id_text, false)
            .await?
            .ok_or_else(|| internal("the job just changed is not found"))?;
        let mut changes = Vec::new();
        if before.name != row.name {
            changes.push(Change {
                field: "name",
                before: Some(&before.name),
                after: Some(&row.name),
                secret: false,
            });
        }
        let ran_as = principal(before.run_as, before.run_as_kind.as_deref(), None).id;
        let runs_as = principal(row.run_as, row.run_as_kind.as_deref(), None).id;
        if ran_as != runs_as {
            changes.push(Change {
                field: "run_as",
                before: Some(&ran_as),
                after: Some(&runs_as),
                secret: false,
            });
        }
        let number = row.number.to_string();
        let mut details = Vec::new();
        if before.number != row.number {
            details.push(("definition_version", number.as_str()));
        }
        by.job(tx, &PATCH_JOB, (row.id, &row.name), &changes, &details)
            .await?;
        job_of(&row)
    }

    async fn delete(
        &self,
        by: By,
        ws: Uuid,
        job: &str,
        if_match: &IfMatch,
        cancel_runs: bool,
    ) -> Result<(), ApiError> {
        let mut tx = self
            .store
            .workspace(by.caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let target = Target::read(&mut tx, job).await?;
        let mut attempt = Attempt::begin(tx).await.map_err(|HttpError(e)| e)?;
        let made = self
            .delete_in(attempt.tx(), &by, ws, job, if_match, cancel_runs)
            .await;
        let run_ends = by.end(attempt, &DELETE_JOB, target.object(), made).await?;
        for end in run_ends {
            end.count(&self.metrics);
        }
        Ok(())
    }

    /// The delete, in its transaction. Answers the ends of the runs it cancelled, to count after the commit.
    async fn delete_in(
        &self,
        tx: &mut TenantTx,
        by: &By,
        ws: Uuid,
        job: &str,
        if_match: &IfMatch,
        cancel_runs: bool,
    ) -> Result<Vec<RunEnd>, ApiError> {
        let caller = &by.caller;
        // Locks are taken in the order backfill, job, run, as the Trigger loop takes them.
        let id = self.readable(tx, caller, ws, job, false).await?.id;
        let backfills = open_backfills(tx, id).await?;
        // By id: the name may have moved to another job, whose backfills are not locked.
        let id = JobId::from_uuid(id).to_string();
        let row = self.readable(tx, caller, ws, &id, true).await?;
        if !self.may(caller, "manage", ws, row.owner, row.id).await? {
            return Err(ApiError::new(
                ErrorCode::PermissionDenied,
                "Deleting this job needs MANAGE on it.",
            ));
        }
        if_match
            .check(
                u64::try_from(row.version)
                    .map_err(|_| internal("a stored number is out of range"))?,
            )
            .map_err(|HttpError(e)| e)?;
        // One may have been made or repaired before the job was locked; none can be now. It is not locked here,
        // since a backfill is locked before its job.
        let now_open: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM backfills WHERE job_id = $1 AND state IN ('running', 'stopping')",
        )
        .bind(row.id)
        .fetch_all(&mut **tx)
        .await
        .map_err(sql_error)?;
        if now_open
            .iter()
            .any(|open| !backfills.iter().any(|b| b.id == *open))
        {
            return Err(ApiError::new(
                ErrorCode::NotReady,
                "A backfill of the job changed while it was being deleted.",
            )
            .with_hint("Delete the job again."));
        }
        if let Some(open) = backfills.first()
            && !cancel_runs
        {
            let open = BackfillId::from_uuid(open.id);
            return Err(ApiError::new(
                ErrorCode::NotReady,
                format!("The job has a backfill that is not over: {open}."),
            )
            .with_hint("Wait for it, cancel it, or delete with `cancel_runs=true`."));
        }
        // The Trigger locks a trigger before the job's runs, so this does too. With both locks held, no loop and no
        // manual run (it locks the job) adds a run before the commit.
        sqlx::query("SELECT 1 FROM job_triggers WHERE job_id = $1 ORDER BY id FOR UPDATE")
            .bind(row.id)
            .execute(&mut **tx)
            .await
            .map_err(sql_error)?;
        let active: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT id FROM runs WHERE job_id = $1 AND state IN {ACTIVE} ORDER BY id FOR UPDATE"
        )))
        .bind(row.id)
        .fetch_all(&mut **tx)
        .await
        .map_err(sql_error)?;
        if !active.is_empty() && !cancel_runs {
            return Err(
                ApiError::new(ErrorCode::NotReady, "The job has a run that is not over.")
                    .with_hint("Wait for it, cancel it, or delete with `cancel_runs=true`."),
            );
        }
        let id_text = JobId::from_uuid(row.id).to_string();
        let mut run_ends = Vec::new();
        for run in active {
            let (cancelled, end) = outcome::cancel(tx, &holder(caller, ws), actor(caller), run)
                .await
                .map_err(store_error)?;
            run_ends.extend(end);
            if cancelled {
                let details = [("job_id", id_text.as_str()), ("reason", "job.delete")];
                by.run(tx, &CANCEL_RUN, run, &details).await?;
            }
        }
        sqlx::query("DELETE FROM jobs WHERE id = $1")
            .bind(row.id)
            .execute(&mut **tx)
            .await
            .map_err(sql_error)?;
        if let Some(grants) = &self.grants {
            grants.forget(tx, caller.org_id, ws, row.id).await?;
        }
        // With the job gone, each backfill starts nothing more and ends once its runs do.
        for backfill in backfills {
            sqlx::query("UPDATE backfills SET state = 'stopping', force = true WHERE id = $1")
                .bind(backfill.id)
                .execute(&mut **tx)
                .await
                .map_err(sql_error)?;
            advance(tx, &holder(caller, ws), actor(caller), backfill.id).await?;
            // One already cancelled with `force` is recorded already.
            if backfill.forced {
                continue;
            }
            let backfill_id = BackfillId::from_uuid(backfill.id).to_string();
            let details = [("backfill_id", backfill_id.as_str())];
            by.job(tx, &CANCEL_BACKFILL, (row.id, &row.name), &[], &details)
                .await?;
        }
        by.job(tx, &DELETE_JOB, (row.id, &row.name), &[], &[])
            .await?;
        Ok(run_ends)
    }

    async fn versions(
        &self,
        caller: Caller,
        ws: Uuid,
        job: &str,
        query: &PageQuery,
        raw: Option<&str>,
    ) -> Result<Page<JobVersion>, ApiError> {
        let size = PageSize::new(query.page_size)?.get();
        let filter_text = filters_of(raw);
        let now = jiff::Timestamp::now();
        let after = match &query.page_token {
            None => i32::MAX,
            Some(token) => {
                let key = decode(token, &filter_text, now)?;
                match key.as_slice() {
                    [Value::Number(n)] => n
                        .as_i64()
                        .and_then(|n| i32::try_from(n).ok())
                        .ok_or_else(|| bad_field("page_token", "is not valid"))?,
                    _ => return Err(bad_field("page_token", "is not valid")),
                }
            }
        };
        let mut tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let row = self.readable(&mut tx, &caller, ws, job, false).await?;
        let rows = sqlx::query(
            "SELECT v.number, v.definition::text AS definition, v.source, v.created_by, p.kind, p.name, \
                    (extract(epoch FROM v.created_at) * 1000000)::bigint AS created_us \
             FROM job_versions v LEFT JOIN principals p ON p.org_id = v.org_id AND p.id = v.created_by \
             WHERE v.job_id = $1 AND v.number < $2 ORDER BY v.number DESC LIMIT $3",
        )
        .bind(row.id)
        .bind(after)
        .bind(i64::from(size) + 1)
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_error)?;
        tx.rollback().await.map_err(store_error)?;
        let mut items = Vec::with_capacity(rows.len());
        for r in &rows {
            let number: i32 = r.try_get("number").map_err(sql_error)?;
            let definition: String = r.try_get("definition").map_err(sql_error)?;
            let kind: Option<String> = r.try_get("kind").map_err(sql_error)?;
            items.push(JobVersion {
                id: number.to_string(),
                number: u32::try_from(number)
                    .map_err(|_| internal("a stored number is out of range"))?,
                definition: stored_definition(&definition)?,
                source: r.try_get("source").map_err(sql_error)?,
                created_by: principal(
                    r.try_get("created_by").map_err(sql_error)?,
                    kind.as_deref(),
                    r.try_get("name").map_err(sql_error)?,
                ),
                created_at: time_text(r.try_get("created_us").map_err(sql_error)?)?,
            });
        }
        let room = usize::try_from(size).unwrap_or(usize::MAX);
        let more = items.len() > room;
        items.truncate(room);
        let token = items
            .last()
            .filter(|_| more)
            .map(|last| encode(vec![json!(last.number)], &filter_text, now));
        Ok(match token {
            Some(token) => Page::with_next(items, token),
            None => Page::last(items),
        })
    }
}

/// A backfill that is not over.
struct OpenBackfill {
    id: Uuid,
    /// Cancelled with `force` already.
    forced: bool,
}

/// The job's backfills that are not over, locked.
async fn open_backfills(tx: &mut TenantTx, job: Uuid) -> Result<Vec<OpenBackfill>, ApiError> {
    let rows: Vec<(Uuid, bool)> = sqlx::query_as(
        "SELECT id, state = 'stopping' AND force FROM backfills \
         WHERE job_id = $1 AND state IN ('running', 'stopping') ORDER BY id FOR UPDATE",
    )
    .bind(job)
    .fetch_all(&mut **tx)
    .await
    .map_err(sql_error)?;
    Ok(rows
        .into_iter()
        .map(|(id, forced)| OpenBackfill { id, forced })
        .collect())
}

/// The list token's key: the last item's creation time (micros) and id.
pub(crate) fn after_of(key: &[Value]) -> Option<(i64, Uuid)> {
    match key {
        [Value::Number(micros), Value::String(id)] => {
            // A time the database cannot read would be its error, not the token's.
            let micros = micros
                .as_i64()
                .filter(|m| *m >= 0 && jiff::Timestamp::from_microsecond(*m).is_ok())?;
            Some((micros, id.parse().ok()?))
        }
        _ => None,
    }
}

pub(crate) fn with_etag(job: Job) -> Response {
    let tag = ETag(u64::try_from(job.version).unwrap_or_default());
    (tag, ApiJson(job)).into_response()
}

/// Mounts the job routes.
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount_jobs<S>(router: ApiRouter<S>, jobs: &Jobs) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let (list, create, get, patch, delete, versions) = (
        jobs.clone(),
        jobs.clone(),
        jobs.clone(),
        jobs.clone(),
        jobs.clone(),
        jobs.clone(),
    );
    router
        .mount(
            &LIST_JOBS,
            move |caller: Option<Extension<Caller>>,
                  Path(ws): Path<String>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(query): ApiQuery<ListQuery>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                list.list(caller, ws, &query, raw.as_deref())
                    .await
                    .map(|page| ApiJson(page).into_response())
                    .map_err(HttpError)
            },
        )?
        .mount(
            &CREATE_JOB,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path(ws): Path<String>,
                  IdempotentRequest(reservation): IdempotentRequest,
                  body: Bytes| async move {
                let by = By::of(caller, recorder).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                create
                    .create(by, ws, &body, reservation)
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            &GET_JOB,
            move |caller: Option<Extension<Caller>>, Path((ws, job)): Path<(String, String)>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                get.get(caller, ws, &job)
                    .await
                    .map(with_etag)
                    .map_err(HttpError)
            },
        )?
        .mount(
            &PATCH_JOB,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, job)): Path<(String, String)>,
                  if_match: IfMatch,
                  body: Bytes| async move {
                let by = By::of(caller, recorder).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                patch
                    .patch(by, ws, &job, &if_match, &body)
                    .await
                    .map(with_etag)
                    .map_err(HttpError)
            },
        )?
        .mount(
            &DELETE_JOB,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, job)): Path<(String, String)>,
                  ApiQuery(query): ApiQuery<DeleteQuery>,
                  if_match: IfMatch| async move {
                let by = By::of(caller, recorder).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                delete
                    .delete(by, ws, &job, &if_match, query.cancel_runs)
                    .await
                    .map(|()| StatusCode::NO_CONTENT.into_response())
                    .map_err(HttpError)
            },
        )?
        .mount(
            &LIST_VERSIONS,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, job)): Path<(String, String)>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(query): ApiQuery<PageQuery>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                versions
                    .versions(caller, ws, &job, &query, raw.as_deref())
                    .await
                    .map(|page| ApiJson(page).into_response())
                    .map_err(HttpError)
            },
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_body_error_names_no_submitted_value() {
        #[derive(Debug, Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Body {
            #[expect(dead_code, reason = "read by serde only")]
            timeout_seconds: u32,
        }
        let said = |body: &str| {
            object_body::<Body>(body.as_bytes(), "a job")
                .err()
                .map(|e| format!("{e:?}"))
                .unwrap_or_default()
        };
        let typed = said(r#"{"timeout_seconds": "s3cret"}"#);
        assert!(!typed.contains("s3cret"), "{typed}");
        assert!(typed.contains("line 1 column"), "{typed}");
        assert!(said("{}").contains("missing field `timeout_seconds`"));
        assert!(said(r#"{"other": 1}"#).contains("unknown field `other`"));
    }

    #[test]
    fn a_name_is_checked_and_folded() {
        assert_eq!(
            name_key("Nightly Load").ok().as_deref(),
            Some("nightly load")
        );
        for bad in ["", "   ", "a\nb", &"x".repeat(129)] {
            assert_eq!(
                name_key(bad).err().map(|e| e.status()),
                Some(400),
                "{bad:?}"
            );
        }
        assert!(name_key(&"é".repeat(128)).is_ok());
    }

    #[test]
    fn a_list_token_key_round_trips_and_a_bad_one_is_refused() {
        let id = Uuid::nil();
        assert_eq!(after_of(&[json!(5), json!(id.to_string())]), Some((5, id)));
        assert_eq!(after_of(&[json!("5"), json!(id.to_string())]), None);
        assert_eq!(after_of(&[json!(5), json!("x")]), None);
        assert_eq!(after_of(&[]), None);
        assert_eq!(after_of(&[json!(-1), json!(id.to_string())]), None);
        assert_eq!(after_of(&[json!(i64::MAX), json!(id.to_string())]), None);
    }

    #[test]
    fn a_principal_reads_by_its_kind() {
        let id = Uuid::nil();
        assert!(principal(id, Some("service"), None).id.starts_with("sp_"));
        assert!(principal(id, None, None).id.starts_with("usr_"));
        assert_eq!(principal(id, None, Some(String::new())).name, None);
        assert_eq!(principal(id, Some("agent"), None).kind, "agent");
        let person = PersonId::from_uuid(id).to_string();
        assert_eq!(principal_uuid(&person), Some(id));
        assert_eq!(principal_uuid("job_x"), None);
    }
}
