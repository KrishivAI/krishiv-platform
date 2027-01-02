// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The store of alerts.
//!
//! A save copies the saved query's document into the alert, in the version the saver named, and the saver becomes the
//! principal the alert runs as. So a change of the saved query changes nothing until someone saves the alert again.
//! Whom it writes to is no part of the document: changing that moves the version and nothing else.
//! The state an evaluation writes is a row of its own: an evaluation does not move the alert's version.

use krishiv_platform_http::IfMatch;
use krishiv_platform_types::Parameters;
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::alert::Alert;
use crate::alert_events::{self, Closed, Subject};
use crate::alert_recipients::{self, MAX_RECIPIENTS};
use crate::document::{DocumentError, check_name};
use crate::saved_query::SavedQuery;
use crate::store::{
    Author, Head, Keep, ListFilter, StoreError, check_note, check_unmanaged, holds_nul,
    keep_version, version_of,
};
use crate::values::{ParameterProblem, named};

/// The kind of an alert's kept versions, and its resource kind.
pub const ALERT: &str = "alert";

/// The most enabled alerts of a workspace.
pub const MAX_ENABLED: i64 = 100;

/// Why an alert was not stored or read.
#[derive(Debug, thiserror::Error)]
pub enum AlertError {
    /// What saved queries and dashboards fail with too.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The saved query is at another version than the one the saver has seen (`409`).
    #[error("the saved query '{name}' is at version {current}, not {named}")]
    QueryMoved {
        /// The saved query.
        name: String,
        /// The version the request names.
        named: u64,
        /// The version it is at.
        current: u64,
    },
    /// The document names a dashboard panel that is not there, or that the saver may not read.
    #[error("no such dashboard panel")]
    NoPanel,
    /// The document gives the saved query's parameters no value that binds.
    #[error(transparent)]
    Parameter(#[from] ParameterProblem),
    /// The document names a destination; nothing delivers yet.
    #[error("an alert has no destinations yet")]
    Destinations,
    /// The principal may not be one an alert runs as.
    #[error("an alert runs as a person or a service principal only")]
    RunAs,
    /// Someone else than the run-as principal turns the alert on.
    #[error("only the principal an alert runs as turns it on")]
    NotRunAs,
    /// The workspace has [`MAX_ENABLED`] enabled alerts.
    #[error("a workspace has at most {MAX_ENABLED} enabled alerts")]
    TooMany,
    /// More than [`MAX_RECIPIENTS`] people to write to.
    #[error("an alert writes to at most {MAX_RECIPIENTS} people")]
    TooManyRecipients,
    /// The same person twice among those to write to.
    #[error("a recipient is named twice")]
    RecipientTwice,
    /// One to write to is no active person of the workspace.
    #[error("a recipient is not a person of the workspace")]
    NoRecipient,
}

impl From<sqlx::Error> for AlertError {
    fn from(error: sqlx::Error) -> Self {
        Self::Store(error.into())
    }
}

impl From<serde_json::Error> for AlertError {
    fn from(error: serde_json::Error) -> Self {
        Self::Store(error.into())
    }
}

/// A live alert with its state; times in microseconds since the Unix epoch.
#[derive(Clone, Debug, PartialEq)]
pub struct AlertRow {
    /// The alert's id.
    pub id: Uuid,
    /// Its name.
    pub name: String,
    /// The current document.
    pub document: Alert,
    /// The current version.
    pub version: u64,
    /// Whether it is evaluated.
    pub enabled: bool,
    /// `pending`, `ok`, `triggered`, `no_data` or `error`.
    pub state: String,
    /// Since when.
    pub state_since_micros: i64,
    /// When it was last evaluated.
    pub last_evaluated_micros: Option<i64>,
    /// The principal it runs as.
    pub run_as: Uuid,
    /// That principal's kind; `None` when no principal row is left.
    pub run_as_kind: Option<String>,
    /// That principal's display name, as its kind.
    pub run_as_name: Option<String>,
    /// The saved query's version it runs.
    pub query_version: u64,
    /// Whether the saved query has changed or is gone since.
    pub query_changed: bool,
    /// Whom it writes to, by name: those who are active people of the workspace now, with their ids.
    pub recipients: Vec<(Uuid, String)>,
    /// Who made it and when.
    pub head: Head,
}

/// What an evaluation runs: the alert's document and its own copy of the saved query.
#[derive(Clone, Debug, PartialEq)]
pub struct AlertCopy {
    /// The alert's document.
    pub document: Alert,
    /// The saved query as the run-as principal saved it.
    pub query: SavedQuery,
    /// The alert's version.
    pub version: u64,
}

/// One evaluation; times in microseconds since the Unix epoch.
#[derive(Clone, Debug, PartialEq)]
pub struct EvaluationRow {
    /// The evaluation's id.
    pub id: Uuid,
    /// The alert's version it is of.
    pub alert_version: u64,
    /// `ok`, `triggered`, `no_data` or `error`.
    pub state: String,
    /// The number the threshold was compared with.
    pub observed: Option<f64>,
    /// The statement it ran.
    pub statement_id: Option<Uuid>,
    /// The class of a failed evaluation's error.
    pub error_class: Option<String>,
    /// When it started.
    pub started_micros: i64,
    /// When it ended.
    pub ended_micros: i64,
}

/// A document to save, with the version of its saved query that the saver has seen.
#[derive(Clone, Copy, Debug)]
pub struct Saved<'a> {
    /// The document.
    pub document: &'a Alert,
    /// The saved query's version.
    pub query_version: u64,
    /// The kept version's note.
    pub note: Option<&'a str>,
}

/// What an update changes; its parts can come together.
#[derive(Clone, Copy, Debug, Default)]
pub struct AlertChange<'a> {
    /// The new document.
    pub saved: Option<Saved<'a>>,
    /// Whether it is evaluated.
    pub enabled: Option<bool>,
    /// Whom it writes to from now on.
    pub recipients: Option<&'a [Uuid]>,
}

/// The statement's parameters as an evaluation binds them.
///
/// # Errors
/// The first [`ParameterProblem`].
pub fn bound(alert: &Alert, query: &SavedQuery) -> Result<Parameters, ParameterProblem> {
    named(&query.parameters, &alert.parameters)
}

/// Creates an alert at version 1, enabled, that runs as `author` and writes to them when they are a person of the
/// workspace.
///
/// # Errors
/// [`AlertError`]; the caller rolls its transaction back.
pub async fn create(
    conn: &mut PgConnection,
    at: (Uuid, Uuid),
    name: &str,
    saved: Saved<'_>,
    author: impl Into<Author>,
) -> Result<Uuid, AlertError> {
    let reader = author.into();
    let author = reader.id;
    if check_name(name).is_err() {
        return Err(StoreError::Name(name.to_owned()).into());
    }
    check(saved)?;
    may_run_as(conn, at.0, author).await?;
    seen_panel(conn, at, saved.document, reader).await?;
    let query = seen_query(conn, at, saved, reader).await?;
    room_for_one(conn, at).await?;
    let id = Uuid::now_v7();
    let json = serde_json::to_string(saved.document)?;
    let inserted = sqlx::query(
        "INSERT INTO alerts (org_id, workspace_id, id, name, document, run_as, query_id, query_document, \
                             query_version, created_by) \
         VALUES ($1, $2, $3, $4, $5::text::jsonb, $6, $7, $8::text::jsonb, $9, $6)",
    )
    .bind(at.0)
    .bind(at.1)
    .bind(id)
    .bind(name)
    .bind(json.as_str())
    .bind(author)
    .bind(query.id)
    .bind(query.json.as_str())
    .bind(query.version)
    .execute(&mut *conn)
    .await;
    if let Err(sqlx::Error::Database(e)) = &inserted
        && e.is_unique_violation()
        && e.constraint() == Some("alerts_live_name")
    {
        return Err(StoreError::NameTaken(name.to_owned()).into());
    }
    inserted?;
    sqlx::query(
        "INSERT INTO alert_states (org_id, workspace_id, alert_id, next_due_at) \
         VALUES ($1, $2, $3, now() + make_interval(secs => $4))",
    )
    .bind(at.0)
    .bind(at.1)
    .bind(id)
    .bind(offset_seconds(id, saved.document))
    .execute(&mut *conn)
    .await?;
    keep_version(conn, at, ALERT, id, &json, (author, saved.note), Keep::Add).await?;
    alert_recipients::default_for(conn, at, id, author).await?;
    Ok(id)
}

/// Saves a document, turns the alert on or off, changes whom it writes to, or several of these; `false` when there is
/// no such live alert.
///
/// An alert that a project declares is turned on and off here too, and its people are set here: neither is a field of
/// a project's.
///
/// An evaluation under way keeps its claim: it finds that the alert moved on, and drops its result. A change of the
/// people alone leaves it as it is.
///
/// # Errors
/// [`AlertError`]; the caller rolls its transaction back.
pub async fn update(
    conn: &mut PgConnection,
    at: (Uuid, Uuid),
    id: Uuid,
    if_match: &IfMatch,
    change: AlertChange<'_>,
    author: impl Into<Author>,
) -> Result<bool, AlertError> {
    let reader = author.into();
    let author = reader.id;
    if let Some(saved) = change.saved {
        check(saved)?;
    }
    let Some(mut now) = lock(conn, at, id).await? else {
        return Ok(false);
    };
    if change.saved.is_some() {
        check_unmanaged(conn, at, ALERT, id).await?;
    }
    if if_match.check(now.version).is_err() {
        return Err(StoreError::Stale.into());
    }
    let was_enabled = now.enabled;
    let enabled = change.enabled.unwrap_or(was_enabled);
    let turned_on = enabled && !was_enabled;
    let writes_to_others = match change.recipients {
        Some(people) => alert_recipients::set(conn, at, id, people).await?,
        None => false,
    };
    if change.saved.is_none() && enabled == was_enabled {
        if writes_to_others {
            only_people_changed(conn, at, id).await?;
        }
        return Ok(true);
    }
    if change.saved.is_some() || turned_on {
        may_run_as(conn, at.0, author).await?;
    }
    if let Some(saved) = change.saved {
        // One kept as it is may be of a dashboard deleted since: that must not make the alert unsaveable.
        if saved.document.panel != now.document.panel {
            seen_panel(conn, at, saved.document, reader).await?;
        }
        let query = seen_query(conn, at, saved, reader).await?;
        let asks_the_same = query.id == now.query_id
            && query.document == now.query
            && saved.document.parameters == now.document.parameters
            && saved.document.condition == now.document.condition;
        store_document(conn, at, id, saved, &query, author).await?;
        // Whoever saved it is who it runs as now.
        alert_events::close(conn, at, id, Subject::RunAs, Closed::Changed).await?;
        if !asks_the_same {
            back_to_pending(conn, at, id).await?;
        }
        now.run_as = author;
        now.document = saved.document.clone();
    }
    if turned_on {
        if now.run_as != author {
            return Err(AlertError::NotRunAs);
        }
        room_for_one(conn, at).await?;
    }
    sqlx::query(
        "UPDATE alerts SET enabled = $4, version = version + 1, updated_at = statement_timestamp() \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
    )
    .bind(at.0)
    .bind(at.1)
    .bind(id)
    .bind(enabled)
    .execute(&mut *conn)
    .await?;
    if was_enabled && !enabled {
        back_to_pending(conn, at, id).await?;
    }
    schedule(conn, at, id, &now.document, (was_enabled, enabled)).await?;
    Ok(true)
}

/// Deletes an alert; `false` when there is no such live one.
///
/// # Errors
/// [`StoreError::Managed`], [`StoreError::Stale`] and the database's.
pub async fn delete(
    conn: &mut PgConnection,
    at: (Uuid, Uuid),
    id: Uuid,
    if_match: &IfMatch,
) -> Result<bool, AlertError> {
    let Some(now) = lock(conn, at, id).await? else {
        return Ok(false);
    };
    check_unmanaged(conn, at, ALERT, id).await?;
    if if_match.check(now.version).is_err() {
        return Err(StoreError::Stale.into());
    }
    sqlx::query(
        "UPDATE alerts SET deleted_at = statement_timestamp(), version = version + 1, \
                           updated_at = statement_timestamp() \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
    )
    .bind(at.0)
    .bind(at.1)
    .bind(id)
    .execute(&mut *conn)
    .await?;
    // A deleted alert does not fire.
    back_to_pending(conn, at, id).await?;
    alert_events::delete(conn, at, id).await?;
    sqlx::query(
        "UPDATE alert_states SET next_due_at = NULL WHERE org_id = $1 AND workspace_id = $2 AND alert_id = $3",
    )
    .bind(at.0)
    .bind(at.1)
    .bind(id)
    .execute(&mut *conn)
    .await?;
    Ok(true)
}

/// The columns of an [`AlertRow`], after the parameters `$1` (organization) and `$2` (workspace).
macro_rules! select_alerts {
    ($rest:literal) => {
        concat!(
            "WITH people AS MATERIALIZED ( \
                 SELECT p.id, p.name, p.name_key FROM principals p \
                 WHERE p.org_id = $1 AND p.kind = 'person' AND p.state = 'active' \
                   AND p.id IN (SELECT x.principal_id FROM alert_recipients x \
                                WHERE x.org_id = $1 AND x.workspace_id = $2) \
                   AND EXISTS (SELECT 1 FROM workspace_memberships_of($2, p.id))), \
             told AS ( \
                 SELECT x.alert_id, p.id, p.name, p.name_key FROM alert_recipients x \
                 JOIN people p ON p.id = x.principal_id WHERE x.org_id = $1 AND x.workspace_id = $2) \
             SELECT a.id, a.name, a.document::text AS document, a.version, a.enabled, s.state, \
                    (extract(epoch FROM s.state_since) * 1000000)::bigint AS state_since, \
                    (extract(epoch FROM s.last_evaluated_at) * 1000000)::bigint AS last_evaluated, \
                    a.run_as, r.kind AS run_as_kind, r.name AS run_as_name, a.query_version, \
                    NOT EXISTS (SELECT 1 FROM saved_queries q \
                                WHERE q.org_id = a.org_id AND q.workspace_id = a.workspace_id AND q.id = a.query_id \
                                  AND q.version = a.query_version AND q.deleted_at IS NULL) AS query_changed, \
                    a.created_by, c.kind AS created_by_kind, c.name AS created_by_name, \
                    (extract(epoch FROM a.created_at) * 1000000)::bigint AS created, \
                    (extract(epoch FROM a.updated_at) * 1000000)::bigint AS updated, \
                    ARRAY(SELECT t.id FROM told t WHERE t.alert_id = a.id ORDER BY t.name_key, t.id) \
                        AS recipient_ids, \
                    ARRAY(SELECT t.name FROM told t WHERE t.alert_id = a.id ORDER BY t.name_key, t.id) \
                        AS recipient_names \
             FROM alerts a \
             JOIN alert_states s ON s.org_id = a.org_id AND s.workspace_id = a.workspace_id AND s.alert_id = a.id \
             LEFT JOIN principals r ON r.org_id = a.org_id AND r.id = a.run_as \
             LEFT JOIN principals c ON c.org_id = a.org_id AND c.id = a.created_by \
             WHERE a.org_id = $1 AND a.workspace_id = $2 AND a.deleted_at IS NULL ",
            $rest
        )
    };
}

/// A live alert.
///
/// # Errors
/// The database's, and a stored document that does not read.
pub async fn get(
    conn: &mut PgConnection,
    at: (Uuid, Uuid),
    id: Uuid,
) -> Result<Option<AlertRow>, AlertError> {
    sqlx::query(select_alerts!("AND a.id = $3"))
        .bind(at.0)
        .bind(at.1)
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?
        .as_ref()
        .map(alert_row)
        .transpose()
}

/// The current document of a live alert. The transaction's row security limits it to the
/// workspace.
pub(crate) async fn live_document(
    conn: &mut PgConnection,
    id: Uuid,
) -> Result<Option<Alert>, StoreError> {
    let document: Option<String> = sqlx::query_scalar(
        "SELECT document::text FROM alerts WHERE id = $1 AND deleted_at IS NULL",
    )
    .bind(id)
    .fetch_optional(conn)
    .await?;
    Ok(document
        .map(|document| serde_json::from_str(&document))
        .transpose()?)
}

/// The live alert named `name`, in the workspace of the transaction's row security.
pub(crate) async fn live_id(
    conn: &mut PgConnection,
    name: &str,
) -> Result<Option<Uuid>, StoreError> {
    Ok(
        sqlx::query_scalar("SELECT id FROM alerts WHERE name = $1 AND deleted_at IS NULL")
            .bind(name)
            .fetch_optional(conn)
            .await?,
    )
}

/// Locks the live alert `id`, in the workspace of the transaction's row security, until the transaction ends.
pub(crate) async fn lock_by_id(conn: &mut PgConnection, id: Uuid) -> Result<(), StoreError> {
    sqlx::query("SELECT id FROM alerts WHERE id = $1 AND deleted_at IS NULL FOR UPDATE")
        .bind(id)
        .execute(conn)
        .await?;
    Ok(())
}

/// At most `limit` live alerts in the order of their names.
///
/// # Errors
/// The database's, and a stored document that does not read.
pub async fn list(
    conn: &mut PgConnection,
    at: (Uuid, Uuid),
    filter: ListFilter<'_>,
    limit: i64,
) -> Result<Vec<AlertRow>, AlertError> {
    sqlx::query(select_alerts!(
        "AND ($3::uuid IS NULL OR a.created_by = $3) AND ($4::text IS NULL OR a.name = $4) \
         AND ($5::text IS NULL OR a.name COLLATE \"C\" > $5) \
         ORDER BY a.name COLLATE \"C\" LIMIT $6"
    ))
    .bind(at.0)
    .bind(at.1)
    .bind(filter.created_by)
    .bind(filter.name)
    .bind(filter.after)
    .bind(limit)
    .fetch_all(&mut *conn)
    .await?
    .iter()
    .map(alert_row)
    .collect()
}

/// What an evaluation of a live alert runs.
///
/// # Errors
/// The database's, and a stored document that does not read.
pub async fn copy(
    conn: &mut PgConnection,
    at: (Uuid, Uuid),
    id: Uuid,
) -> Result<Option<AlertCopy>, AlertError> {
    let row: Option<(String, String, i64)> = sqlx::query_as(
        "SELECT document::text, query_document::text, version FROM alerts \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND deleted_at IS NULL",
    )
    .bind(at.0)
    .bind(at.1)
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    row.map(|(document, query, version)| {
        Ok(AlertCopy {
            document: serde_json::from_str(&document)?,
            query: serde_json::from_str(&query)?,
            version: version_of(version),
        })
    })
    .transpose()
}

/// At most `limit` evaluations of an alert, newest first, older than `after` (`started_micros`, `id`).
///
/// # Errors
/// The database's.
pub async fn evaluations(
    conn: &mut PgConnection,
    at: (Uuid, Uuid),
    alert: Uuid,
    after: Option<(i64, Uuid)>,
    limit: i64,
) -> Result<Vec<EvaluationRow>, AlertError> {
    let (after_at, after_id) = after.unzip();
    sqlx::query(
        "SELECT id, alert_version, state, observed, statement_id, error_class, \
                (extract(epoch FROM started_at) * 1000000)::bigint AS started, \
                (extract(epoch FROM ended_at) * 1000000)::bigint AS ended \
         FROM alert_evaluations \
         WHERE org_id = $1 AND workspace_id = $2 AND alert_id = $3 \
           AND ($4::bigint IS NULL \
                OR (started_at, id) < (timestamptz 'epoch' + $4 * interval '1 microsecond', $5::uuid)) \
         ORDER BY started_at DESC, id DESC LIMIT $6",
    )
    .bind(at.0)
    .bind(at.1)
    .bind(alert)
    .bind(after_at)
    .bind(after_id)
    .bind(limit)
    .fetch_all(&mut *conn)
    .await?
    .iter()
    .map(|row| {
        Ok(EvaluationRow {
            id: row.try_get("id")?,
            alert_version: version_of(row.try_get("alert_version")?),
            state: row.try_get("state")?,
            observed: row.try_get("observed")?,
            statement_id: row.try_get("statement_id")?,
            error_class: row.try_get("error_class")?,
            started_micros: row.try_get("started")?,
            ended_micros: row.try_get("ended")?,
        })
    })
    .collect()
}

fn alert_row(row: &PgRow) -> Result<AlertRow, AlertError> {
    let ids: Vec<Uuid> = row.try_get("recipient_ids")?;
    let names: Vec<String> = row.try_get("recipient_names")?;
    Ok(AlertRow {
        id: row.try_get("id")?,
        name: row.try_get("name")?,
        document: serde_json::from_str(row.try_get("document")?)?,
        version: version_of(row.try_get("version")?),
        enabled: row.try_get("enabled")?,
        state: row.try_get("state")?,
        state_since_micros: row.try_get("state_since")?,
        last_evaluated_micros: row.try_get("last_evaluated")?,
        run_as: row.try_get("run_as")?,
        run_as_kind: row.try_get("run_as_kind")?,
        run_as_name: row.try_get("run_as_name")?,
        query_version: version_of(row.try_get("query_version")?),
        query_changed: row.try_get("query_changed")?,
        recipients: ids.into_iter().zip(names).collect(),
        head: Head {
            created_by: row.try_get("created_by")?,
            created_by_kind: row.try_get("created_by_kind")?,
            created_by_name: row.try_get("created_by_name")?,
            created_micros: row.try_get("created")?,
            updated_micros: row.try_get("updated")?,
        },
    })
}

/// What needs no database.
pub(crate) fn check(saved: Saved<'_>) -> Result<(), AlertError> {
    check_note(saved.note)?;
    saved.document.validate().map_err(StoreError::from)?;
    if holds_nul(&serde_json::to_value(saved.document)?) {
        return Err(StoreError::from(DocumentError::Nul).into());
    }
    if !saved.document.destinations.is_empty() {
        return Err(AlertError::Destinations);
    }
    Ok(())
}

/// An agent's right ends with its run, so no alert runs as one. A person's or a service principal's does not.
///
/// A principal that another one manages joins the refused ones when `principals` says who is managed.
async fn may_run_as(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal: Uuid,
) -> Result<(), AlertError> {
    let kind: Option<String> =
        sqlx::query_scalar("SELECT kind FROM principals WHERE org_id = $1 AND id = $2")
            .bind(org_id)
            .bind(principal)
            .fetch_optional(&mut *conn)
            .await?;
    match kind.as_deref() {
        Some("person" | "service") => Ok(()),
        _ => Err(AlertError::RunAs),
    }
}

/// The saved query of a save, as the saver has seen it.
struct SeenQuery {
    id: Uuid,
    version: i64,
    json: String,
    document: SavedQuery,
}

/// Refuses a document whose panel is not in the workspace. One of a dashboard that the saver may not read is refused as
/// if it did not exist.
async fn seen_panel(
    conn: &mut PgConnection,
    at: (Uuid, Uuid),
    document: &Alert,
    reader: Author,
) -> Result<(), AlertError> {
    let Some(panel) = &document.panel else {
        return Ok(());
    };
    let found: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM dashboards \
         WHERE org_id = $1 AND workspace_id = $2 AND name = $3 AND deleted_at IS NULL \
           AND ($4 OR created_by = $5) \
           AND document->'panels' @> jsonb_build_array(jsonb_build_object('id', $6::text)))",
    )
    .bind(at.0)
    .bind(at.1)
    .bind(&panel.dashboard)
    .bind(reader.reads_all_dashboards)
    .bind(reader.id)
    .bind(&panel.panel)
    .fetch_one(&mut *conn)
    .await?;
    if found {
        Ok(())
    } else {
        Err(AlertError::NoPanel)
    }
}

/// Reads the document's saved query and holds it against a change until the transaction ends. One that the saver may
/// not read is refused as if it did not exist, also when the alert already reads it: a save copies the query as it is
/// now.
async fn seen_query(
    conn: &mut PgConnection,
    at: (Uuid, Uuid),
    saved: Saved<'_>,
    reader: Author,
) -> Result<SeenQuery, AlertError> {
    let name = &saved.document.saved_query;
    let row: Option<(Uuid, i64, String)> = sqlx::query_as(
        "SELECT id, version, document::text FROM saved_queries \
         WHERE org_id = $1 AND workspace_id = $2 AND name = $3 AND deleted_at IS NULL \
           AND ($4 OR created_by = $5) FOR SHARE",
    )
    .bind(at.0)
    .bind(at.1)
    .bind(name)
    .bind(reader.reads_all_queries)
    .bind(reader.id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((id, version, json)) = row else {
        return Err(StoreError::NoSavedQuery(name.clone()).into());
    };
    let current = version_of(version);
    if current != saved.query_version {
        return Err(AlertError::QueryMoved {
            name: name.clone(),
            named: saved.query_version,
            current,
        });
    }
    let document: SavedQuery = serde_json::from_str(&json)?;
    bound(saved.document, &document)?;
    Ok(SeenQuery {
        id,
        version,
        json,
        document,
    })
}

/// Refuses one more enabled alert than [`MAX_ENABLED`]. The lock makes two requests at once count one after the other.
async fn room_for_one(conn: &mut PgConnection, at: (Uuid, Uuid)) -> Result<(), AlertError> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('enabled_alerts:' || $1::text, 0))")
        .bind(at.1)
        .execute(&mut *conn)
        .await?;
    let enabled: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM alerts \
         WHERE org_id = $1 AND workspace_id = $2 AND enabled AND deleted_at IS NULL",
    )
    .bind(at.0)
    .bind(at.1)
    .fetch_one(&mut *conn)
    .await?;
    if enabled >= MAX_ENABLED {
        return Err(AlertError::TooMany);
    }
    Ok(())
}

/// A live alert, locked.
struct Locked {
    version: u64,
    enabled: bool,
    run_as: Uuid,
    document: Alert,
    query_id: Uuid,
    query: SavedQuery,
}

async fn lock(
    conn: &mut PgConnection,
    at: (Uuid, Uuid),
    id: Uuid,
) -> Result<Option<Locked>, AlertError> {
    let row: Option<(i64, bool, Uuid, String, Uuid, String)> = sqlx::query_as(
        "SELECT version, enabled, run_as, document::text, query_id, query_document::text FROM alerts \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(at.0)
    .bind(at.1)
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    row.map(|(version, enabled, run_as, document, query_id, query)| {
        Ok(Locked {
            version: version_of(version),
            enabled,
            run_as,
            document: serde_json::from_str(&document)?,
            query_id,
            query: serde_json::from_str(&query)?,
        })
    })
    .transpose()
}

/// Writes the document, its query's copy and who it runs as; the caller moves the version.
async fn store_document(
    conn: &mut PgConnection,
    at: (Uuid, Uuid),
    id: Uuid,
    saved: Saved<'_>,
    query: &SeenQuery,
    author: Uuid,
) -> Result<(), AlertError> {
    let json = serde_json::to_string(saved.document)?;
    sqlx::query(
        "UPDATE alerts SET document = $4::text::jsonb, run_as = $5, query_id = $6, \
                           query_document = $7::text::jsonb, query_version = $8 \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
    )
    .bind(at.0)
    .bind(at.1)
    .bind(id)
    .bind(json.as_str())
    .bind(author)
    .bind(query.id)
    .bind(query.json.as_str())
    .bind(query.version)
    .execute(&mut *conn)
    .await?;
    keep_version(conn, at, ALERT, id, &json, (author, saved.note), Keep::Fold).await?;
    Ok(())
}

/// Moves the version of an alert whose people changed. What it evaluates is the same, so an evaluation of the version
/// before goes on as one of this version.
async fn only_people_changed(
    conn: &mut PgConnection,
    at: (Uuid, Uuid),
    id: Uuid,
) -> Result<(), AlertError> {
    sqlx::query(
        "WITH a AS (UPDATE alerts SET version = version + 1, updated_at = statement_timestamp() \
                    WHERE org_id = $1 AND workspace_id = $2 AND id = $3 RETURNING version) \
         UPDATE alert_states s SET alert_version = a.version FROM a \
         WHERE s.org_id = $1 AND s.workspace_id = $2 AND s.alert_id = $3 AND s.alert_version = a.version - 1",
    )
    .bind(at.0)
    .bind(at.1)
    .bind(id)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// The state of an alert that has not been evaluated as it is now. Its events close.
async fn back_to_pending(
    conn: &mut PgConnection,
    at: (Uuid, Uuid),
    id: Uuid,
) -> Result<(), AlertError> {
    sqlx::query(
        "UPDATE alert_states SET state = 'pending', holds_since = NULL, firing = false, \
                state_since = CASE WHEN state = 'pending' THEN state_since ELSE now() END \
         WHERE org_id = $1 AND workspace_id = $2 AND alert_id = $3",
    )
    .bind(at.0)
    .bind(at.1)
    .bind(id)
    .execute(&mut *conn)
    .await?;
    alert_events::close_all(conn, at, id).await?;
    Ok(())
}

/// Sets when the alert is next due after a change from `was` to `enabled`.
async fn schedule(
    conn: &mut PgConnection,
    at: (Uuid, Uuid),
    id: Uuid,
    document: &Alert,
    (was, enabled): (bool, bool),
) -> Result<(), AlertError> {
    // Already on: a shorter period counts from now, and a save never puts an evaluation off.
    let (sooner, seconds) = match (was, enabled) {
        (_, false) => (false, None),
        (false, true) => (false, Some(offset_seconds(id, document))),
        (true, true) => (true, Some(f64::from(document.every_minutes) * 60.0)),
    };
    sqlx::query(
        "UPDATE alert_states \
         SET next_due_at = CASE WHEN $4 THEN LEAST(next_due_at, now() + make_interval(secs => $5)) \
                                ELSE now() + make_interval(secs => $5) END \
         WHERE org_id = $1 AND workspace_id = $2 AND alert_id = $3",
    )
    .bind(at.0)
    .bind(at.1)
    .bind(id)
    .bind(sooner)
    .bind(seconds)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Where in its period an alert starts, from its id, so alerts of one period do not all run at once.
fn offset_seconds(id: Uuid, document: &Alert) -> f64 {
    let period = u128::from(document.every_minutes.max(1)) * 60;
    u32::try_from(id.as_u128() % period).map_or(0.0, f64::from)
}
