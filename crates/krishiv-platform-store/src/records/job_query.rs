// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The query of a job's statement, in `query_live` before its engine has it (CO-1). This row is why a query's time can be charged to a job: the
//! job comes from what the platform sent, never from a tag that a client can set.
//!
//! - [`queued`] writes the row in the transaction that stores the statement's query id, before the submit. Its `seq` is
//!   [`UNSEEN`], below any an engine sends, and it names no member: nobody knows yet which one will run the statement.
//! - The engine's events change it from then on; none of them writes the job columns, and its end copies them to the
//!   history.
//! - [`ended`] ends a row that no event reached, with its history row. An engine end that comes later replaces it.

use serde_json::{Value, json};
use uuid::Uuid;

use krishiv_platform_types::{JobId, PersonId, PlatformId as _, RunId, ServicePrincipalId};

use crate::outbox::{self, NewEvent, query_subject_id};
use crate::{CrossOrgTx, StoreError, TenantTx};

/// The `seq` of a row that no engine event has reached: an engine counts from 0.
pub const UNSEEN: i64 = -1;

/// A principal's id as the records hold it (`usr_`, `sp_`), and its kind; `None` for a kind that runs no query, or a
/// principal that is gone.
#[must_use]
pub fn principal(kind: Option<&str>, id: Uuid) -> Option<(String, &'static str)> {
    match kind? {
        "person" => Some((PersonId::from_uuid(id).to_string(), "person")),
        "service" => Some((ServicePrincipalId::from_uuid(id).to_string(), "service")),
        _ => None,
    }
}

/// A query's key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryKey {
    /// The organization.
    pub org_id: Uuid,
    /// The workspace.
    pub workspace_id: Uuid,
    /// The compute, as the records hold it.
    pub compute_id: String,
    /// The engine session.
    pub session_id: String,
    /// The engine's query id.
    pub query_id: String,
}

impl QueryKey {
    /// The `query.state` event of this query, sent by the platform's own `system` part.
    fn event(&self, seq: i64, state: &str, system: &str) -> NewEvent {
        NewEvent {
            id: Uuid::new_v4(),
            kind: "query.state".to_owned(),
            workspace_id: Some(self.workspace_id),
            subject_type: "query".to_owned(),
            subject_id: query_subject_id(
                self.workspace_id,
                &self.compute_id,
                &self.session_id,
                &self.query_id,
            ),
            seq,
            actor: json!({ "system": system }).to_string(),
            data: json!({
                "compute_id": self.compute_id,
                "session_id": self.session_id,
                "query_id": self.query_id,
                "state": state,
            })
            .to_string(),
            schema: 1,
        }
    }
}

/// What a statement runs for.
#[derive(Debug, Clone, Copy)]
pub struct Work<'a> {
    /// The job.
    pub job_id: Uuid,
    /// The run.
    pub run_id: Uuid,
    /// The task.
    pub task_key: &'a str,
    /// The principal the run acts as.
    pub run_as: Uuid,
}

/// Writes the row of a query that is about to be submitted for `work`, and its event; `false` when the query has a row
/// already (a repeat, or a copy that took the attempt over). `system` names the writer in the event.
///
/// # Errors
/// The database; [`StoreError::Refused`] for a key of another workspace than `tx`'s.
pub async fn queued(
    tx: &mut TenantTx,
    key: &QueryKey,
    work: Work<'_>,
    system: &str,
) -> Result<bool, StoreError> {
    let found: Option<(String, String)> =
        sqlx::query_as("SELECT kind, name FROM principals WHERE org_id = $1 AND id = $2")
            .bind(key.org_id)
            .bind(work.run_as)
            .fetch_optional(&mut **tx)
            .await?;
    let (kind, name) = found.unzip();
    let (id, kind) = principal(kind.as_deref(), work.run_as).unzip();
    let made = sqlx::query(
        "INSERT INTO query_live (org_id, workspace_id, compute_id, session_id, query_id, state, principal_id, \
             principal_name, principal_kind, submitted_at, job_id, job_run_id, task_key, seq, state_seq) \
         VALUES ($1, $2, $3, $4, $5, 'queued', $6, $7, $8, clock_timestamp(), $9, $10, $11, $12, 1) \
         ON CONFLICT DO NOTHING",
    )
    .bind(key.org_id)
    .bind(key.workspace_id)
    .bind(&key.compute_id)
    .bind(&key.session_id)
    .bind(&key.query_id)
    .bind(&id)
    // A name without its principal would be nobody's.
    .bind(name.filter(|_| id.is_some()))
    .bind(kind)
    .bind(JobId::from_uuid(work.job_id).to_string())
    .bind(RunId::from_uuid(work.run_id).to_string())
    .bind(work.task_key)
    .bind(UNSEEN)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if made == 0 {
        return Ok(false);
    }
    outbox::append(tx, &key.event(1, "queued", system)).await?;
    Ok(true)
}

/// How a query ended that no engine event told of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct End {
    /// `finished`, `failed` or `cancelled`, as `query_history` has it.
    pub state: &'static str,
    /// Why it failed.
    pub error_class: Option<String>,
    /// When, as the database's text.
    pub ended_at: String,
    /// The compute's name.
    pub compute_name: Option<String>,
}

/// Ends the row of `key` and writes its history row and its event, in a transaction that has the key's workspace set;
/// `false` when an engine event has reached the row, or it is ended. It has no start, so it is in no hour's usage.
///
/// # Errors
/// The database, also when the day of `ended_at` has no partition.
pub async fn ended(
    tx: &mut CrossOrgTx,
    key: &QueryKey,
    end: &End,
    system: &str,
) -> Result<bool, StoreError> {
    let seq: Option<i64> = sqlx::query_scalar(
        "UPDATE query_live SET state = 'ended', ended_at = $6::timestamptz, ended_by = 'platform', seq = 0, \
             state_seq = state_seq + 1, updated_at = now() \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND session_id = $4 AND query_id = $5 \
           AND seq = -1 AND state = 'queued' RETURNING state_seq",
    )
    .bind(key.org_id)
    .bind(key.workspace_id)
    .bind(&key.compute_id)
    .bind(&key.session_id)
    .bind(&key.query_id)
    .bind(&end.ended_at)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(seq) = seq else {
        return Ok(false);
    };
    let row: Value = json!({
        "ended_at": end.ended_at,
        "ended_by": "platform",
        "state": end.state,
        "error_class": end.error_class,
        "compute_name": end.compute_name,
    });
    let written: bool = sqlx::query_scalar("SELECT query_history_end($1, $2, $3, $4, $5, $6)")
        .bind(key.org_id)
        .bind(key.workspace_id)
        .bind(&key.compute_id)
        .bind(&key.session_id)
        .bind(&key.query_id)
        .bind(row)
        .fetch_one(&mut **tx)
        .await?;
    if !written {
        return Err(StoreError::Refused(
            "query_history_end found no live row in its own transaction".to_owned(),
        ));
    }
    outbox::append_holder(tx, &key.event(seq, end.state, system)).await?;
    outbox::wake_relay(tx).await?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
