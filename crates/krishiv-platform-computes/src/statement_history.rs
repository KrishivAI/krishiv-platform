// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A statement's query history row (J6-D): when a statement run ends, the transaction that makes its
//! `console_statements` row final also writes the query's platform end, so the Queries page lists it before the
//! engine's own events reach the platform.
//!
//! The query is the engine's: its key is (`compute_id`, `session_id`, `query_id` = the statement's operation id), the
//! ids `platformd` chose and sent with the submit. The write is the spec's **platform end**: a `query_live` row `ended`
//! with `ended_by = platform` and `seq` 0, and a `query_history` row with `ended_by = platform`, `seq` null and the
//! usage columns null. An engine end of the same key that the collector ingests later has a higher `seq`, so it
//! replaces the platform's history row by's rule (one row per query, the engine's numbers win). This rests on an engine
//! end never carrying `seq` 0: the engine's counter starts at 0 per event bus and a query's first event is its
//! `Submitted`, so its end has `seq` 1 or more. The engine's events after the platform's row are its `Submitted` (which
//! fills the statement text and the "who" columns, the `ended` row's state stays), `Queued` and `Started` (stale,
//! dropped) and its end (replaces). This end sends no `query.state` event: an open Queries page sees the query at its
//! next read.
//!
//! **Only a query the platform has not seen yet.** The live row is inserted with `ON CONFLICT DO NOTHING`, and the
//! history row only when that insert made the live row: a key the collector already holds (the engine's events came
//! first) is the ingest loop's to end, so a query is never listed twice.
//!
//! **Only a statement that reached a member.** A row that names no member was never submitted (`NOT_RUN`, a refusal
//! before the submit): no engine query exists, so there is no history row. A row's later change from `succeeded` to
//! `failed` [`ROW_TOO_LARGE`](crate::statements::ROW_TOO_LARGE) is the console's read failing, not the query: its
//! history row stays `finished`.
//!
//! What the platform knows of the query: the owner (its principal, kind and name), the compute and its name, the
//! state and error class, the submit and end times (`wall_ns` between them). `console_statements` holds no statement
//! text (metadata only), so `statement_text` stays null until the engine's `Submitted` fills it. `tags.source` says
//! where it came from: `sql_editor` for the console's routes, `agent` for the platform MCP's.
//!
//! The housekeeping's ends run as the cross-organization role under the row's holder: it inserts `query_live` and
//! `query_history` content columns by its column grants (migration `records_statement_history`), and reads back only
//! the live row's key.

use krishiv_platform_store::StoreError;
use krishiv_platform_types::{PersonId, PlatformId as _, ServicePrincipalId};
use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;

/// One ended statement, as the history write reads it.
#[derive(sqlx::FromRow)]
struct Ended {
    id: Uuid,
    compute_id: Uuid,
    session_id: Uuid,
    operation_id: Uuid,
    member_id: Uuid,
    owner_principal: Uuid,
    origin: String,
    state: String,
    error_class: Option<String>,
    submitted_us: i64,
    started_us: Option<i64>,
    finished_us: i64,
    compute_name: Option<String>,
    principal_kind: Option<String>,
    principal_name: Option<String>,
}

/// The history's `state` for a final statement state; `None` for one with no query end (`not_started`).
fn history_state(state: &str) -> Option<&'static str> {
    match state {
        "succeeded" => Some("finished"),
        "failed" => Some("failed"),
        "cancelled" => Some("cancelled"),
        _ => None,
    }
}

/// The principal's id as the records hold it (`usr_`, `sp_`) and its kind; `None` for a kind the records do not take
/// (a team never owns a statement) or a principal that is gone.
fn principal(kind: Option<&str>, id: Uuid) -> Option<(String, &'static str)> {
    match kind? {
        "person" => Some((PersonId::from_uuid(id).to_string(), "person")),
        "service" => Some((ServicePrincipalId::from_uuid(id).to_string(), "service")),
        _ => None,
    }
}

/// `tags.source` for a statement's origin.
fn source(origin: &str) -> &'static str {
    match origin {
        "mcp" => "agent",
        // A table load: no client of the list ran it.
        "load" => "other",
        _ => "sql_editor",
    }
}

/// A housekeeping end: the row and the class it ended with.
pub(crate) type Classed = (Uuid, Option<String>);

/// Which ended statements [`record_ends`] writes.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Ends<'a> {
    /// These rows, their error class read from the row (a route's end, as the application role).
    Ids(&'a [Uuid]),
    /// These rows with the error class each ended with (a housekeeping step's: its role never reads a row's
    /// `error_class` or `error`, so the step passes the class it wrote).
    Classed(&'a [Classed]),
}

/// The ended rows' read, with `$class` as its error class column: final, with a member, among `$3`.
macro_rules! select_ended {
    ($class:literal) => {
        concat!(
            "SELECT s.id, s.compute_id, s.session_id, s.operation_id, s.member_id AS member_id, \
                    s.owner_principal, s.origin, s.state, ",
            $class,
            ", (extract(epoch FROM coalesce(s.submitted_at, s.created_at)) * 1000000)::bigint AS submitted_us, \
                (extract(epoch FROM s.submitted_at) * 1000000)::bigint AS started_us, \
                (extract(epoch FROM s.finished_at) * 1000000)::bigint AS finished_us, \
                c.name AS compute_name, p.kind AS principal_kind, p.name AS principal_name \
             FROM console_statements s \
             LEFT JOIN computes c ON c.org_id = s.org_id AND c.workspace_id = s.workspace_id \
                  AND c.id = s.compute_id \
             LEFT JOIN principals p ON p.org_id = s.org_id AND p.id = s.owner_principal \
             WHERE s.org_id = $1 AND s.workspace_id = $2 AND s.id = ANY($3) \
               AND s.member_id IS NOT NULL AND s.finished_at IS NOT NULL \
               AND s.state IN ('succeeded', 'failed', 'cancelled') \
             ORDER BY s.id"
        )
    };
}

/// A route's read (the application role reads the row's class).
const ROUTE_SELECT: &str = select_ended!("s.error_class");
/// The housekeeping's read: no `error_class`, which its role may not read.
const HOUSEKEEPING_SELECT: &str = select_ended!("NULL::text AS error_class");

/// Writes the platform end of each statement [`Ends`] names that is final and named a member, in the caller's
/// transaction (the one that made the rows final), under its holder (`org_id`, `workspace_id`). A statement whose
/// query key is already in `query_live` (the engine's events, or this write before) is left as it is, so a repeat
/// writes nothing. A failed or cancelled end also gets its `query_diagnoses_due` row in the same statement (OP-1
/// piece 6). Answers the history rows written.
///
/// # Errors
/// The database (a day partition that does not exist refuses the insert, and with it the caller's end).
pub(crate) async fn record_ends(
    conn: &mut PgConnection,
    org_id: Uuid,
    workspace_id: Uuid,
    which: Ends<'_>,
) -> Result<u64, StoreError> {
    let (ids, classes): (Vec<Uuid>, Option<&[Classed]>) = match which {
        Ends::Ids(ids) => (ids.to_vec(), None),
        Ends::Classed(ends) => (ends.iter().map(|(id, _)| *id).collect(), Some(ends)),
    };
    if ids.is_empty() {
        return Ok(0);
    }
    let sql = if classes.is_some() {
        HOUSEKEEPING_SELECT
    } else {
        ROUTE_SELECT
    };
    let mut ended: Vec<Ended> = sqlx::query_as(sql)
        .bind(org_id)
        .bind(workspace_id)
        .bind(&ids)
        .fetch_all(&mut *conn)
        .await?;
    if let Some(classes) = classes {
        for e in &mut ended {
            e.error_class = classes
                .iter()
                .find(|(id, _)| *id == e.id)
                .and_then(|(_, class)| class.clone());
        }
    }
    let mut written = 0;
    for e in ended {
        let Some(state) = history_state(&e.state) else {
            continue;
        };
        let who = principal(e.principal_kind.as_deref(), e.owner_principal);
        let (principal_id, principal_kind) = match &who {
            Some((id, kind)) => (Some(id.as_str()), Some(*kind)),
            None => (None, None),
        };
        let principal_name = who.as_ref().and(e.principal_name.as_deref());
        let wall_ns = e
            .finished_us
            .saturating_sub(e.submitted_us)
            .max(0)
            .saturating_mul(1000);
        let tags = json!({ "source": source(&e.origin) });
        // The diagnosis queue's part takes the key from the live part and the state from the bind value: the
        // cross-organization role may not read the history row's `state`. Due 2 minutes after the end, or now.
        let written_now: i64 = sqlx::query_scalar(
            "WITH live AS ( \
                 INSERT INTO query_live (org_id, workspace_id, compute_id, session_id, query_id, member_id, state, \
                     principal_id, principal_name, principal_kind, submitted_at, started_at, ended_at, ended_by, seq) \
                 VALUES ($1, $2, $3, $4, $5, $6, 'ended', $7, $8, $9, \
                     to_timestamp($10::bigint / 1000000.0), to_timestamp($11::bigint / 1000000.0), \
                     to_timestamp($12::bigint / 1000000.0), 'platform', 0) \
                 ON CONFLICT DO NOTHING \
                 RETURNING org_id, workspace_id, compute_id, session_id, query_id), \
             history AS ( \
                 INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, ended_at, \
                     compute_name, member_id, principal_id, principal_name, principal_kind, state, error_class, \
                     submitted_at, started_at, wall_ns, tags, ended_by) \
                 SELECT org_id, workspace_id, compute_id, session_id, query_id, \
                     to_timestamp($12::bigint / 1000000.0), $13, $6, $7, $8, $9, $14, $15, \
                     to_timestamp($10::bigint / 1000000.0), to_timestamp($11::bigint / 1000000.0), $16, $17, 'platform' \
                 FROM live \
                 RETURNING 1), \
             due AS ( \
                 INSERT INTO query_diagnoses_due (org_id, workspace_id, compute_id, session_id, query_id, ended_at, \
                     due_at) \
                 SELECT org_id, workspace_id, compute_id, session_id, query_id, \
                     to_timestamp($12::bigint / 1000000.0), \
                     greatest(to_timestamp($12::bigint / 1000000.0) + interval '2 minutes', now()) \
                 FROM live WHERE $14::text IN ('failed', 'cancelled')) \
             SELECT count(*) FROM history",
        )
        .bind(org_id)
        .bind(workspace_id)
        .bind(e.compute_id.to_string())
        .bind(e.session_id.to_string())
        .bind(e.operation_id.to_string())
        .bind(e.member_id.to_string())
        .bind(principal_id)
        .bind(principal_name)
        .bind(principal_kind)
        .bind(e.submitted_us)
        .bind(e.started_us)
        .bind(e.finished_us)
        .bind(e.compute_name)
        .bind(state)
        .bind(e.error_class)
        .bind(wall_ns)
        .bind(tags)
        .fetch_one(&mut *conn)
        .await?;
        written += u64::try_from(written_now).unwrap_or(0);
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_final_state_with_a_query_end_has_a_history_state() {
        assert_eq!(history_state("succeeded"), Some("finished"));
        assert_eq!(history_state("failed"), Some("failed"));
        assert_eq!(history_state("cancelled"), Some("cancelled"));
        assert_eq!(history_state("not_started"), None);
        assert_eq!(history_state("running"), None);
    }

    #[test]
    fn a_person_and_a_service_principal_keep_their_id_forms() {
        let id = Uuid::now_v7();
        let person = principal(Some("person"), id);
        assert_eq!(
            person,
            Some((PersonId::from_uuid(id).to_string(), "person"))
        );
        assert!(person.is_some_and(|(p, _)| p.starts_with("usr_")));
        let sp = principal(Some("service"), id);
        assert!(sp.is_some_and(|(p, k)| p.starts_with("sp_") && k == "service"));
        assert_eq!(principal(Some("team"), id), None);
        assert_eq!(principal(None, id), None);
    }

    #[test]
    fn the_console_is_the_sql_editor_the_mcp_an_agent_and_a_load_no_client() {
        assert_eq!(source("console"), "sql_editor");
        assert_eq!(source("load"), "other");
        assert_eq!(source("mcp"), "agent");
    }
}
