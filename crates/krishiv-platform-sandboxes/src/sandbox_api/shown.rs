// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The one statement that reads sandboxes for the API.

use jiff::Timestamp;
use krishiv_platform_api::sandboxes::SandboxKey;
use krishiv_platform_store::StoreError;
use krishiv_platform_types::{
    ComputeId, NotebookSessionId, OrgId, PersonId, PlatformId, SandboxId, ServicePrincipalId,
    WorkspaceId,
};
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

use super::wire::{Sandbox, SandboxEnd, SandboxFor, SandboxPrincipal, SandboxTrouble};
use crate::row;

/// Which sandboxes of a workspace.
#[derive(Debug, Clone, Copy)]
pub(super) struct Asked<'a> {
    pub org: OrgId,
    pub workspace: WorkspaceId,
    /// The principal that sees only its own; `None` for who manages the workspace.
    pub viewer: Option<Uuid>,
    pub id: Option<SandboxId>,
    pub owner: Option<Uuid>,
    pub profile: Option<&'a str>,
    pub state: Option<&'a str>,
    /// The last sandbox of the page before: its time in microseconds and its id.
    pub after: Option<(i64, Uuid)>,
    pub limit: i64,
}

impl Asked<'_> {
    /// One sandbox by its key.
    pub(super) const fn one(key: &SandboxKey, viewer: Option<Uuid>) -> Self {
        Self {
            org: key.org,
            workspace: key.workspace,
            viewer,
            id: Some(key.id),
            owner: None,
            profile: None,
            state: None,
            after: None,
            limit: 1,
        }
    }
}

/// A sandbox and its place in the list.
#[derive(Debug)]
pub(super) struct Shown {
    pub sandbox: Sandbox,
    pub place: (i64, Uuid),
}

/// The sandboxes asked for, newest first.
pub(super) async fn read(
    conn: &mut PgConnection,
    asked: &Asked<'_>,
) -> Result<Vec<Shown>, StoreError> {
    let (after_us, after_id) = asked.after.unzip();
    let rows = sqlx::query!(
        r#"SELECT s.id, s.profile, s.owner_principal_id, s.requested_by, s.compute_id, s.cpu_millis::bigint AS "cpu!",
               s.memory_bytes, s.disk_bytes, s.state, s.stop_reason, s.problem_class, s.problem, s.end_kind, s.end_value,
               (extract(epoch FROM s.state_since) * 1000000)::bigint AS "state_since!",
               (extract(epoch FROM s.created_at) * 1000000)::bigint AS "created_at!",
               (extract(epoch FROM s.finished_at) * 1000000)::bigint AS finished_at,
               (extract(epoch FROM s.last_activity_at) * 1000000)::bigint AS last_activity_at,
               p.kind AS "owner_kind?", p.name AS "owner_name?"
           FROM sandboxes s
           LEFT JOIN principals p ON p.org_id = s.org_id AND p.id = s.owner_principal_id
           WHERE s.org_id = $1 AND s.workspace_id = $2
             AND ($3::uuid IS NULL OR s.id = $3)
             AND ($4::uuid IS NULL OR s.owner_principal_id = $4)
             AND ($5::uuid IS NULL OR s.owner_principal_id = $5)
             AND ($6::text IS NULL OR s.profile = $6)
             AND ($7::text IS NULL OR s.state = $7)
             AND ($8::bigint IS NULL OR s.created_at < to_timestamp($8::bigint / 1000000.0)
                  OR (s.created_at = to_timestamp($8::bigint / 1000000.0) AND s.id > $9::uuid))
           ORDER BY s.created_at DESC, s.id
           LIMIT $10"#,
        asked.org.as_uuid(),
        asked.workspace.as_uuid(),
        asked.id.map(|id| id.as_uuid()),
        asked.viewer,
        asked.owner,
        asked.profile,
        asked.state,
        after_us,
        after_id,
        asked.limit,
    )
    .fetch_all(conn)
    .await?;
    rows.into_iter()
        .map(|r| {
            Ok(Shown {
                place: (r.created_at, r.id),
                sandbox: Sandbox {
                    id: SandboxId::from_uuid(r.id).to_string(),
                    profile: r.profile,
                    owner: principal(r.owner_principal_id, r.owner_kind.as_deref(), r.owner_name),
                    requested_by: made_for(&r.requested_by),
                    compute_id: r.compute_id.map(|id| ComputeId::from_uuid(id).to_string()),
                    state: r.state,
                    state_since: text(r.state_since)?,
                    stop_reason: r.stop_reason,
                    problem: r.problem_class.map(|class| SandboxTrouble {
                        class,
                        message: r.problem.unwrap_or_default(),
                    }),
                    end: r.end_kind.map(|kind| SandboxEnd {
                        kind,
                        value: r.end_value,
                    }),
                    cpu_millis: r.cpu,
                    memory_bytes: r.memory_bytes,
                    disk_bytes: r.disk_bytes,
                    last_activity_at: r.last_activity_at.map(text).transpose()?,
                    created_at: text(r.created_at)?,
                    finished_at: r.finished_at.map(text).transpose()?,
                },
            })
        })
        .collect()
}

fn text(us: i64) -> Result<String, StoreError> {
    row::time(us).map(|t: Timestamp| t.to_string())
}

fn principal(id: Uuid, kind: Option<&str>, name: Option<String>) -> SandboxPrincipal {
    // A removed person keeps its row and a service principal does not, so an owner without one was a service principal.
    let (kind, id) = if kind == Some("person") {
        ("person", PersonId::from_uuid(id).to_string())
    } else {
        (
            "service_principal",
            ServicePrincipalId::from_uuid(id).to_string(),
        )
    };
    SandboxPrincipal {
        kind: kind.to_owned(),
        id,
        name,
    }
}

/// What [`row::requested_by`] wrote, for a reader: the ids that other routes take.
fn made_for(stored: &Value) -> SandboxFor {
    let word = |key: &str| stored.get(key).and_then(Value::as_str).map(str::to_owned);
    let number = |key: &str| stored.get(key).and_then(Value::as_i64);
    SandboxFor {
        kind: word("kind").unwrap_or_default(),
        session_id: word("session").map(|id| {
            id.parse::<Uuid>()
                .map_or(id, |id| NotebookSessionId::from_uuid(id).to_string())
        }),
        job_id: word("job"),
        run_id: word("run"),
        task: word("task"),
        repair_pass: number("repair_pass"),
        attempt: number("attempt"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_git_operation_shows_its_kind_and_not_its_host() {
        let shown = made_for(&serde_json::json!({
            "kind": "git_operation", "copy": "c", "operation": "o", "host": "git.example.com", "port": 443,
        }));
        assert_eq!(shown.kind, "git_operation");
        assert_eq!((shown.session_id, shown.run_id), (None, None));
    }

    #[test]
    fn a_notebook_session_is_named_as_other_routes_take_it() {
        let session = Uuid::from_u128(9);
        let shown = made_for(&serde_json::json!({"kind": "notebook", "session": session}));
        assert_eq!(
            shown.session_id,
            Some(NotebookSessionId::from_uuid(session).to_string())
        );
    }

    #[test]
    fn an_owner_is_named_by_its_kind() {
        let id = Uuid::from_u128(7);
        let service = principal(id, Some("service"), Some("etl".to_owned()));
        assert_eq!(service.kind, "service_principal");
        assert!(service.id.starts_with("sp_"));
        let removed = principal(id, None, None);
        assert_eq!(removed.kind, "service_principal");
        assert!(removed.id.starts_with("sp_"));
        let person = principal(id, Some("person"), None);
        assert_eq!(person.kind, "person");
        assert!(person.id.starts_with("usr_"));
    }
}
