// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the reads of projects, targets and deployments answer, and who sees it.
//!
//! A shared target is its owner's. On a per-person target each has a row of their own. An admin of the workspace
//! sees all of them. Whoever may not see a target gets the `404` of one that does not exist.

use jiff::Timestamp;
use krishiv_platform_api::{page, store_error, time_text};
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{
    ApiError, ComputeId, FieldProblem, JobId, Page, PageSize, PageToken, PersonId, PlatformId,
    ProjectDeploymentId, ServicePrincipalId, TableId,
};
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::routes::is_name;

/// The most rows of other people that a per-person target's answer lists.
pub const PEOPLE: usize = 1_000;

/// A person or service principal, as these answers name one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct ProjectPrincipal {
    /// Its id (`usr_...`, `sp_...`).
    pub id: String,
    /// Its name.
    pub name: String,
    /// Whether it is active. The runs of a deployment whose people are not may fail.
    pub active: bool,
}

/// A target in the list of projects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct ProjectTargetItem {
    /// The project's name.
    pub project: String,
    /// The target's name.
    pub target: String,
    /// Whether each person has a row of their own (`isolate: per-user`).
    pub per_person: bool,
    /// The owner: of a per-person target the caller, or null if they have no row yet.
    pub owner: Option<ProjectPrincipal>,
    /// The id of the current deployment, of the caller's own row on a per-person target. Null before the first.
    pub current_deployment: Option<String>,
    /// For an admin, of a per-person target: how many people have a row. Null for everyone else.
    pub people: Option<i64>,
    /// For an admin, of a per-person target: how many of them are not active. Null for everyone else.
    pub inactive_people: Option<i64>,
}

/// One person's row of a per-person target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct ProjectTargetPerson {
    /// Whose it is.
    pub person: ProjectPrincipal,
    /// The id of its current deployment, or null before the first.
    pub current_deployment: Option<String>,
}

/// One target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct ProjectTarget {
    /// The project's name.
    pub project: String,
    /// The target's name.
    pub target: String,
    /// Whether each person has a row of their own (`isolate: per-user`).
    pub per_person: bool,
    /// The owner, or the person whose row this is. Null if the caller has no row of a per-person target yet.
    pub owner: Option<ProjectPrincipal>,
    /// The current deployment, or null before the first.
    pub current: Option<ProjectDeployment>,
    /// For an admin, of a per-person target: who has a row, by name, at most 1000. Null for everyone else.
    pub people: Option<Vec<ProjectTargetPerson>>,
    /// Whether `people` leaves some out.
    pub people_truncated: bool,
}

/// One deployment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct ProjectDeployment {
    /// Its id.
    pub id: String,
    /// The version deployed: `sha256:` and the hash of the bundle.
    pub version: String,
    /// The version of the deployment before it, or null if there was none or it is no longer kept.
    pub previous: Option<String>,
    /// `applying`, `done`, `partial`, `cancelled`, or `superseded` once a later one took its place.
    pub state: String,
    /// How it ended, also once it is superseded: `done`, `partial` or `cancelled`. `applying` until then.
    pub outcome: String,
    /// Whether its files and resources are still stored, so that a rollback can go back to it.
    pub stored: bool,
    /// The name of who deployed it.
    pub by: String,
    /// The id of who deployed it.
    pub by_id: String,
    /// Who its jobs run as, or null: who deployed it.
    pub run_as: Option<ProjectPrincipal>,
    /// The id of the deployment that this one went back to, if it was a rollback.
    pub rollback_to: Option<String>,
    /// When it was accepted.
    pub created_at: String,
    /// When it ended.
    pub ended_at: Option<String>,
    /// Whether someone asked to cancel it.
    pub cancel_asked: bool,
}

/// One deployment with how far each resource is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct ProjectDeploymentDetail {
    /// The deployment.
    #[serde(flatten)]
    pub deployment: ProjectDeployment,
    /// The resources it changes, in the order in which they are applied.
    pub resources: Vec<ProjectDeploymentResource>,
}

/// One resource of a deployment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct ProjectDeploymentResource {
    /// Its address in the project, `kind/name`.
    pub address: String,
    /// `create`, `update` or `delete`.
    pub action: String,
    /// The object's id, once there is one.
    pub object_id: Option<String>,
    /// `pending`, `done`, `failed` or `not_run`.
    pub state: String,
    /// Why it failed.
    pub error: Option<String>,
    /// The class of that failure.
    pub error_class: Option<String>,
}

/// What the caller may see beyond their own.
#[derive(Debug, Clone, Copy)]
pub struct Sees {
    /// Who asks.
    pub caller: Uuid,
    /// Whether they administer the workspace: they see every row.
    pub admin: bool,
    /// Whether they may make projects: they see per-person names without a row of theirs, which they may remove.
    pub maker: bool,
}

/// A page of a list as the request asked for it.
#[derive(Debug, Clone)]
pub struct Paging {
    size: usize,
    filters: String,
    now: Timestamp,
    after: Option<Vec<Value>>,
}

impl Paging {
    /// Reads the page's size and token; `query` is the whole query string.
    ///
    /// # Errors
    /// `400` for a size out of range, or a token that is not this list's.
    pub fn new(
        query: Option<&str>,
        size: Option<u32>,
        token: Option<&PageToken>,
    ) -> Result<Self, ApiError> {
        let size = usize::try_from(PageSize::new(size)?.get()).unwrap_or(usize::MAX);
        let filters = page::filters_of(query);
        let now = Timestamp::now();
        let after = token
            .map(|token| page::decode(token, &filters, now))
            .transpose()?;
        Ok(Self {
            size,
            filters,
            now,
            after,
        })
    }

    /// The rows to ask for: one more than the page, which says whether another follows.
    fn limit(&self) -> i64 {
        i64::try_from(self.size)
            .unwrap_or(i64::MAX)
            .saturating_add(1)
    }

    fn page<R, T>(
        &self,
        mut rows: Vec<R>,
        key: impl Fn(&R) -> Vec<Value>,
        item: impl Fn(R) -> Result<T, ApiError>,
    ) -> Result<Page<T>, ApiError> {
        let more = rows.len() > self.size;
        rows.truncate(self.size);
        let next = rows
            .last()
            .filter(|_| more)
            .map(|last| page::encode(key(last), &self.filters, self.now));
        let items = rows
            .into_iter()
            .map(item)
            .collect::<Result<Vec<T>, ApiError>>()?;
        Ok(match next {
            Some(next) => Page::with_next(items, next),
            None => Page::last(items),
        })
    }
}

/// `sha256:` and the lower case digits of `hash`: how every answer and path writes a version.
#[must_use]
pub fn version_text(hash: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut text = String::with_capacity(7 + hash.len() * 2);
    text.push_str("sha256:");
    for byte in hash {
        // Writing to a string cannot fail.
        let _ = write!(text, "{byte:02x}");
    }
    text
}

fn principal_id(kind: &str, id: Uuid) -> String {
    if kind == "person" {
        PersonId::from_uuid(id).to_string()
    } else {
        ServicePrincipalId::from_uuid(id).to_string()
    }
}

/// The principal that `text` names, of a person or a service principal.
///
/// # Errors
/// `400` if it is neither's id.
pub fn person_of(text: &str) -> Result<Uuid, ApiError> {
    text.parse::<PersonId>()
        .map(|id| id.as_uuid())
        .or_else(|_| text.parse::<ServicePrincipalId>().map(|id| id.as_uuid()))
        .map_err(|_| {
            let problem = FieldProblem {
                field: "person".to_owned(),
                problem: "is not the id of a person or a service principal".to_owned(),
            };
            ApiError::invalid_fields("The person is not valid.", vec![problem])
        })
}

/// The id of the object at `address` as its own routes write it. Schemas and secrets have no id form of their own.
pub(crate) fn object_text(address: &str, id: Uuid) -> String {
    match address.split_once('/').map(|(kind, _)| kind) {
        Some("job") => JobId::from_uuid(id).to_string(),
        Some("table") => TableId::from_uuid(id).to_string(),
        Some("compute") => ComputeId::from_uuid(id).to_string(),
        _ => id.to_string(),
    }
}

/// The deployment's id in a path.
pub(crate) fn deployment_id(text: &str) -> Result<ProjectDeploymentId, ApiError> {
    text.parse().map_err(|_| ApiError::not_found())
}

fn deployment_text(id: Uuid) -> String {
    ProjectDeploymentId::from_uuid(id).to_string()
}

#[derive(sqlx::FromRow)]
struct PrincipalRow {
    principal: Option<Uuid>,
    kind: Option<String>,
    name: Option<String>,
    active: Option<bool>,
}

impl PrincipalRow {
    /// `None` if the row is of nobody.
    fn read(self) -> Option<ProjectPrincipal> {
        Some(ProjectPrincipal {
            id: principal_id(&self.kind?, self.principal?),
            name: self.name?,
            active: self.active?,
        })
    }
}

#[derive(sqlx::FromRow)]
struct ItemRow {
    project: String,
    target: String,
    per_person: bool,
    #[sqlx(flatten)]
    owner: PrincipalRow,
    current_deployment_id: Option<Uuid>,
    people: i64,
    inactive_people: i64,
}

/// The targets the caller may use, by project and target name. An admin gets all of them.
///
/// # Errors
/// `400` for a token of another list; the store refused.
pub async fn projects(
    tx: &mut TenantTx,
    sees: Sees,
    paging: &Paging,
) -> Result<Page<ProjectTargetItem>, ApiError> {
    let (project, target) = match paging.after.as_deref() {
        None => (None, None),
        // The token is not signed, so what it holds is input.
        Some([Value::String(project), Value::String(target)])
            if is_name(project) && is_name(target) =>
        {
            (Some(project.clone()), Some(target.clone()))
        }
        Some(_) => return Err(bad_token()),
    };
    // `t` is the shared row, or the caller's own of a per-person name.
    let rows: Vec<ItemRow> = sqlx::query_as(
        "SELECT p.name AS project, n.name AS target, n.per_person, \
                o.id AS principal, o.kind, o.name, o.state = 'active' AS active, \
                t.current_deployment_id, people.people, people.inactive_people \
         FROM project_target_names n \
         JOIN projects p ON (p.org_id, p.workspace_id, p.id) = (n.org_id, n.workspace_id, n.project_id) \
         LEFT JOIN project_targets t \
           ON (t.org_id, t.workspace_id, t.target_name_id) = (n.org_id, n.workspace_id, n.id) \
              AND (NOT n.per_person OR t.person_id = $1) \
         LEFT JOIN principals o ON (o.org_id, o.id) = (t.org_id, t.owner_id) \
         CROSS JOIN LATERAL ( \
             SELECT count(*) AS people, count(*) FILTER (WHERE r.state <> 'active') AS inactive_people \
             FROM project_targets a JOIN principals r ON (r.org_id, r.id) = (a.org_id, a.owner_id) \
             WHERE $2 AND n.per_person \
               AND (a.org_id, a.workspace_id, a.target_name_id) = (n.org_id, n.workspace_id, n.id)) people \
         WHERE ($2 OR t.owner_id = $1 OR ($3 AND n.per_person)) \
           AND ($4::text IS NULL OR (p.name COLLATE \"C\", n.name COLLATE \"C\") > ($4 COLLATE \"C\", $5 COLLATE \"C\")) \
         ORDER BY p.name COLLATE \"C\", n.name COLLATE \"C\", n.id LIMIT $6",
    )
    .bind(sees.caller)
    .bind(sees.admin)
    .bind(sees.maker)
    .bind(project)
    .bind(target)
    .bind(paging.limit())
    .fetch_all(&mut **tx)
    .await
    .map_err(refused)?;
    paging.page(
        rows,
        |row| vec![json!(row.project), json!(row.target)],
        |row| {
            let counted = sees.admin && row.per_person;
            Ok(ProjectTargetItem {
                project: row.project,
                target: row.target,
                per_person: row.per_person,
                owner: row.owner.read(),
                current_deployment: row.current_deployment_id.map(deployment_text),
                people: counted.then_some(row.people),
                inactive_people: counted.then_some(row.inactive_people),
            })
        },
    )
}

/// A target name the caller may see, with the row the request means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    name_id: Uuid,
    per_person: bool,
    /// The row: none if the caller has none of a per-person target yet.
    pub row: Option<Uuid>,
    owner: Option<ProjectPrincipal>,
    current: Option<Uuid>,
}

impl Found {
    /// Whose row it is, on a target with a row for each person.
    pub(crate) fn person(&self) -> Option<&str> {
        let owner = self.owner.as_ref().filter(|_| self.per_person);
        owner.map(|owner| owner.id.as_str())
    }
}

#[derive(sqlx::FromRow)]
struct FoundRow {
    name_id: Uuid,
    per_person: bool,
    id: Option<Uuid>,
    #[sqlx(flatten)]
    owner: PrincipalRow,
    current_deployment_id: Option<Uuid>,
}

/// The target `target` of `project`, on a per-person target the row of `person`, or the caller's own without one.
///
/// # Errors
/// `404` if it is not there or the caller may not see it; `400` for a `person` on a shared target.
pub async fn find(
    tx: &mut TenantTx,
    sees: Sees,
    (project, target): (&str, &str),
    person: Option<Uuid>,
) -> Result<Found, ApiError> {
    if !(is_name(project) && is_name(target)) {
        return Err(ApiError::not_found());
    }
    let row: Option<FoundRow> = sqlx::query_as(
        "SELECT n.id AS name_id, n.per_person, t.id, t.current_deployment_id, \
                o.id AS principal, o.kind, o.name, o.state = 'active' AS active \
         FROM project_target_names n \
         JOIN projects p ON (p.org_id, p.workspace_id, p.id) = (n.org_id, n.workspace_id, n.project_id) \
         LEFT JOIN project_targets t \
           ON (t.org_id, t.workspace_id, t.target_name_id) = (n.org_id, n.workspace_id, n.id) \
              AND (NOT n.per_person OR t.person_id = $3) \
         LEFT JOIN principals o ON (o.org_id, o.id) = (t.org_id, t.owner_id) \
         WHERE p.name = $1 AND n.name = $2",
    )
    .bind(project)
    .bind(target)
    .bind(person.unwrap_or(sees.caller))
    .fetch_optional(&mut **tx)
    .await
    .map_err(refused)?;
    let row = row.ok_or_else(ApiError::not_found)?;
    let another = person.is_some_and(|person| person != sees.caller);
    if row.per_person {
        if another && (!sees.admin || row.id.is_none()) {
            return Err(ApiError::not_found());
        }
    } else {
        let own = row.owner.principal == Some(sees.caller);
        if row.id.is_none() || !(sees.admin || own) {
            return Err(ApiError::not_found());
        }
        if person.is_some() {
            let problem = FieldProblem {
                field: "person".to_owned(),
                problem: "is only for a target with a row for each person".to_owned(),
            };
            return Err(ApiError::invalid_fields(
                "The target is shared.",
                vec![problem],
            ));
        }
    }
    Ok(Found {
        name_id: row.name_id,
        per_person: row.per_person,
        row: row.id,
        owner: row.owner.read(),
        current: row.current_deployment_id,
    })
}

#[derive(sqlx::FromRow)]
struct PersonRow {
    #[sqlx(flatten)]
    person: PrincipalRow,
    current_deployment_id: Option<Uuid>,
}

/// The deployment in force at the target `found`, or `None` before the first.
///
/// # Errors
/// The store refused.
pub(crate) async fn current(
    tx: &mut TenantTx,
    found: &Found,
) -> Result<Option<ProjectDeployment>, ApiError> {
    match (found.row, found.current) {
        (Some(row), Some(id)) => deployment_rows(tx, row, Some(id), None, 1)
            .await?
            .pop()
            .map(deployment)
            .transpose(),
        _ => Ok(None),
    }
}

/// The answer for the target `found`.
///
/// # Errors
/// The store refused.
pub async fn target(
    tx: &mut TenantTx,
    sees: Sees,
    (project, target): (&str, &str),
    found: Found,
) -> Result<ProjectTarget, ApiError> {
    let current = current(tx, &found).await?;
    let mut people = None;
    let mut people_truncated = false;
    if sees.admin && found.per_person {
        let rows: Vec<PersonRow> = sqlx::query_as(
            "SELECT o.id AS principal, o.kind, o.name, o.state = 'active' AS active, t.current_deployment_id \
             FROM project_targets t JOIN principals o ON (o.org_id, o.id) = (t.org_id, t.owner_id) \
             WHERE t.target_name_id = $1 ORDER BY o.name_key, o.id LIMIT $2",
        )
        .bind(found.name_id)
        .bind(i64::try_from(PEOPLE).unwrap_or(i64::MAX).saturating_add(1))
        .fetch_all(&mut **tx)
        .await
        .map_err(refused)?;
        people_truncated = rows.len() > PEOPLE;
        let listed = rows.into_iter().take(PEOPLE).filter_map(|row| {
            Some(ProjectTargetPerson {
                person: row.person.read()?,
                current_deployment: row.current_deployment_id.map(deployment_text),
            })
        });
        people = Some(listed.collect());
    }
    Ok(ProjectTarget {
        project: project.to_owned(),
        target: target.to_owned(),
        per_person: found.per_person,
        owner: found.owner,
        current,
        people,
        people_truncated,
    })
}

#[derive(sqlx::FromRow)]
struct DeploymentRow {
    id: Uuid,
    bundle_hash: Vec<u8>,
    previous_hash: Option<Vec<u8>>,
    is_current: bool,
    outcome: String,
    storage: String,
    by_id: Uuid,
    by_kind: String,
    by_name: String,
    #[sqlx(flatten)]
    run_as: PrincipalRow,
    rollback_to_id: Option<Uuid>,
    created_us: i64,
    ended_us: Option<i64>,
    cancel_asked: bool,
}

/// The deployments of the target's row `row`, newest first: only `id` if given, only those after `after`.
async fn deployment_rows(
    tx: &mut TenantTx,
    row: Uuid,
    id: Option<Uuid>,
    after: Option<(i64, Uuid)>,
    limit: i64,
) -> Result<Vec<DeploymentRow>, ApiError> {
    sqlx::query_as(
        "SELECT d.id, d.bundle_hash, before.bundle_hash AS previous_hash, \
                coalesce(t.current_deployment_id = d.id, false) AS is_current, d.outcome, d.storage, \
                b.id AS by_id, b.kind AS by_kind, b.name AS by_name, \
                r.id AS principal, r.kind, r.name, r.state = 'active' AS active, d.rollback_to_id, \
                (extract(epoch FROM d.created_at) * 1000000)::bigint AS created_us, \
                (extract(epoch FROM d.ended_at) * 1000000)::bigint AS ended_us, \
                d.cancel_asked_at IS NOT NULL AS cancel_asked \
         FROM project_deployments d \
         JOIN project_targets t ON (t.org_id, t.workspace_id, t.id) = (d.org_id, d.workspace_id, d.target_id) \
         JOIN principals b ON (b.org_id, b.id) = (d.org_id, d.deployed_by) \
         LEFT JOIN principals r ON (r.org_id, r.id) = (d.org_id, d.run_as) \
         LEFT JOIN project_deployments before \
           ON (before.org_id, before.workspace_id, before.target_id, before.id) \
              = (d.org_id, d.workspace_id, d.target_id, d.previous_deployment_id) \
         WHERE d.target_id = $1 AND ($2::uuid IS NULL OR d.id = $2) \
           AND ($3::bigint IS NULL \
                OR (d.created_at, d.id) < ('epoch'::timestamptz + $3 * interval '1 microsecond', $4::uuid)) \
         ORDER BY d.created_at DESC, d.id DESC LIMIT $5",
    )
    .bind(row)
    .bind(id)
    .bind(after.map(|(at, _)| at))
    .bind(after.map(|(_, id)| id))
    .bind(limit)
    .fetch_all(&mut **tx)
    .await
    .map_err(refused)
}

fn deployment(row: DeploymentRow) -> Result<ProjectDeployment, ApiError> {
    // What is applying is always the current one, so only an ended one can be superseded.
    let state = if row.is_current || row.outcome == "applying" {
        row.outcome.clone()
    } else {
        "superseded".to_owned()
    };
    Ok(ProjectDeployment {
        id: deployment_text(row.id),
        version: version_text(&row.bundle_hash),
        previous: row.previous_hash.as_deref().map(version_text),
        state,
        outcome: row.outcome,
        stored: row.storage != "lost",
        by: row.by_name,
        by_id: principal_id(&row.by_kind, row.by_id),
        run_as: row.run_as.read(),
        rollback_to: row.rollback_to_id.map(deployment_text),
        created_at: time_text(row.created_us)?,
        ended_at: row.ended_us.map(time_text).transpose()?,
        cancel_asked: row.cancel_asked,
    })
}

/// The deployments of `found`, newest first; none if the caller has no row of a per-person target yet.
///
/// # Errors
/// `400` for a token of another list; the store refused.
pub async fn deployments(
    tx: &mut TenantTx,
    found: &Found,
    paging: &Paging,
) -> Result<Page<ProjectDeployment>, ApiError> {
    let after = match paging.after.as_deref() {
        None => None,
        Some([at, Value::String(id)]) => {
            let id = id.parse::<ProjectDeploymentId>().ok();
            // Only a time that the database can have written: it takes no others either.
            let at = at
                .as_i64()
                .filter(|at| *at >= 0 && Timestamp::from_microsecond(*at).is_ok());
            Some(at.zip(id).ok_or_else(bad_token)?)
        }
        Some(_) => return Err(bad_token()),
    };
    let Some(row) = found.row else {
        return Ok(Page::last(Vec::new()));
    };
    let after = after.map(|(at, id)| (at, id.as_uuid()));
    let rows = deployment_rows(tx, row, None, after, paging.limit()).await?;
    paging.page(
        rows,
        |row| vec![json!(row.created_us), json!(deployment_text(row.id))],
        deployment,
    )
}

type ResourceRow = (
    String,
    String,
    Option<Uuid>,
    String,
    Option<String>,
    Option<String>,
);

/// The deployment `id` of `found`, with its resources.
///
/// # Errors
/// `404` if that target has no such deployment; the store refused.
pub async fn one_deployment(
    tx: &mut TenantTx,
    found: &Found,
    id: &str,
) -> Result<ProjectDeploymentDetail, ApiError> {
    let id = deployment_id(id)?.as_uuid();
    let row = found.row.ok_or_else(ApiError::not_found)?;
    let read = deployment_rows(tx, row, Some(id), None, 1).await?.pop();
    let deployment = deployment(read.ok_or_else(ApiError::not_found)?)?;
    let rows: Vec<ResourceRow> = sqlx::query_as(
        "SELECT address, action, object_id, state, error_message, error_class \
         FROM project_deployment_resources WHERE deployment_id = $1 ORDER BY turn",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await
    .map_err(refused)?;
    let resources = rows
        .into_iter()
        .map(
            |(address, action, object, state, error, error_class)| ProjectDeploymentResource {
                object_id: object.map(|id| object_text(&address, id)),
                address,
                action,
                state,
                error,
                error_class,
            },
        )
        .collect();
    Ok(ProjectDeploymentDetail {
        deployment,
        resources,
    })
}

fn refused(e: sqlx::Error) -> ApiError {
    store_error(e.into())
}

fn bad_token() -> ApiError {
    let problem = FieldProblem {
        field: "page_token".to_owned(),
        problem: "is not valid".to_owned(),
    };
    ApiError::invalid_fields(
        "The page token is not one this server wrote.",
        vec![problem],
    )
}
