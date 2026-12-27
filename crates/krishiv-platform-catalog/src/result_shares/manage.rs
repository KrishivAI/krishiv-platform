// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Changes of a share: who can read it, when it ends, and ending it now.

use jiff::Timestamp;
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::{Caller, HttpError, store_error};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::records::audit::{Object, RecordTable};
use krishiv_platform_store::result_shares::{EndReason, share_workspace, sharing_enabled};
use krishiv_platform_types::{
    ApiError, ErrorCode, FieldProblem, PersonId, PlatformId, ResultShareId,
};
use uuid::Uuid;

use super::create::{people_of, sql};
use super::people::{active_members, is_admin};
use super::read::ended;
use super::route::{CHANGE, END};
use super::view::{Row, select_share};
use super::wire::{ChangeResultShare, ResultShare};
use super::{MAX_LIFE, MIN_LIFE, ResultShares};

/// What a change did, for its audit record.
#[derive(Default)]
struct Diff {
    added: Vec<Uuid>,
    removed: Vec<Uuid>,
}

impl ResultShares {
    /// Changes who can read the share or when it ends. Only its sharer can.
    pub(super) async fn change(
        &self,
        caller: Caller,
        workspace_id: Uuid,
        share: Uuid,
        request: &ChangeResultShare,
        recorder: &Recorder,
    ) -> Result<ResultShare, HttpError> {
        let now = self.clock.now();
        let tx = self
            .store
            .workspace(caller.org_id, workspace_id)
            .await
            .map_err(|e| HttpError(store_error(e)))?;
        let mut attempt = Attempt::begin(tx).await?;
        let mut diff = Diff::default();
        let made = apply(
            attempt.tx(),
            (caller, workspace_id, share),
            request,
            now,
            &mut diff,
        )
        .await
        .map_err(HttpError);
        let id = ResultShareId::from_uuid(share).to_string();
        let ids = |people: &[Uuid]| {
            let people: Vec<String> = people
                .iter()
                .map(|id| PersonId::from_uuid(*id).to_string())
                .collect();
            people.join(" ")
        };
        let (added, removed) = (ids(&diff.added), ids(&diff.removed));
        let ends_at = made
            .as_ref()
            .map(|share| share.ends_at.clone())
            .unwrap_or_default();
        let mut details: Vec<(&str, &str)> = Vec::with_capacity(3);
        if !added.is_empty() {
            details.push(("added", &added));
        }
        if !removed.is_empty() {
            details.push(("removed", &removed));
        }
        if request.ends_at.is_some() && !ends_at.is_empty() {
            details.push(("ends_at", &ends_at));
        }
        let on = on(&id, &details);
        let made = match made {
            Ok(share) => recorder
                .record(attempt.tx(), &CHANGE, &on)
                .await
                .map(|_| share),
            Err(error) => Err(error),
        };
        attempt.end(recorder, &CHANGE, &on, made).await
    }

    /// Ends the share. Its sharer and the workspace's admins can. The sweep removes the files.
    pub(super) async fn end(
        &self,
        caller: Caller,
        workspace_id: Uuid,
        share: Uuid,
        recorder: &Recorder,
    ) -> Result<(), HttpError> {
        let now = self.clock.now();
        let tx = self
            .store
            .workspace(caller.org_id, workspace_id)
            .await
            .map_err(|e| HttpError(store_error(e)))?;
        let mut attempt = Attempt::begin(tx).await?;
        let id = ResultShareId::from_uuid(share).to_string();
        let on = on(&id, &[]);
        let made = match finish(attempt.tx(), (caller, workspace_id, share), now).await {
            Ok(()) => recorder.record(attempt.tx(), &END, &on).await.map(|_| ()),
            Err(error) => Err(HttpError(error)),
        };
        attempt.end(recorder, &END, &on, made).await
    }
}

fn on<'a>(id: &'a str, details: &'a [(&'a str, &'a str)]) -> Changed<'a> {
    Changed {
        table: RecordTable::Workspace,
        object: Object {
            kind: ResultShareId::KIND.name,
            id: Some(id),
            name: None,
        },
        changes: &[],
        details,
        compute_id: None,
    }
}

/// The share's row, held until the transaction ends. `404` for one the caller may not know of.
async fn held(
    tx: &mut TenantTx,
    (caller, workspace_id, share): (Caller, Uuid, Uuid),
) -> Result<(Row, bool), ApiError> {
    let row: Option<Row> = sqlx::query_as(select_share!("AND r.id = $3 FOR UPDATE OF r"))
        .bind(caller.org_id)
        .bind(workspace_id)
        .bind(share)
        .fetch_optional(&mut **tx)
        .await
        .map_err(sql)?;
    let admin = is_admin(tx, workspace_id, caller.principal_id)
        .await
        .map_err(sql)?;
    let row = row
        .filter(|row| admin || row.names(caller.principal_id))
        .ok_or_else(ApiError::not_found)?;
    Ok((row, admin))
}

async fn apply(
    tx: &mut TenantTx,
    (caller, workspace_id, share): (Caller, Uuid, Uuid),
    request: &ChangeResultShare,
    now: Timestamp,
    diff: &mut Diff,
) -> Result<ResultShare, ApiError> {
    let sharer = caller.principal_id;
    // The workspace before the share: the order of everything that ends shares.
    let open = share_workspace(tx, caller.org_id, workspace_id)
        .await
        .map_err(sql)?;
    let enabled = sharing_enabled(tx).await.map_err(sql)?;
    let (row, admin) = held(tx, (caller, workspace_id, share)).await?;
    if row.sharer != sharer {
        return Err(ApiError::permission_denied(
            "Only the person who shared the result can change the share.",
            serde_json::json!([]),
        ));
    }
    if !open {
        return Err(ApiError::new(
            ErrorCode::Conflict,
            "The workspace is closed.",
        ));
    }
    if !enabled {
        return Err(ApiError::new(
            ErrorCode::Conflict,
            "Sharing results is switched off in this workspace.",
        ));
    }
    if !row.is_live(now) {
        return Err(ended());
    }

    let mut problems = Vec::new();
    let mut problem = |field: &str, problem: &str| {
        problems.push(FieldProblem {
            field: field.to_owned(),
            problem: problem.to_owned(),
        });
    };
    let people = request.people.as_deref().and_then(|sent| {
        if sent.is_empty() {
            return Some(Vec::new());
        }
        people_of(sent, sharer)
            .map_err(|e| problem("people", e))
            .ok()
    });
    let ends_at = request.ends_at.as_deref().and_then(|sent| {
        end_of(sent, row.created_at, now)
            .map_err(|e| problem("ends_at", e))
            .ok()
    });
    if let Some(people) = &people {
        diff.added = without(people, &row.people);
        diff.removed = without(&row.people, people);
        let mut asked = diff.added.clone();
        asked.push(sharer);
        let active = active_members(tx, workspace_id, &asked)
            .await
            .map_err(sql)?;
        if !active.contains(&sharer) {
            return Err(ApiError::permission_denied(
                "Only a person who is a member of the workspace can share a result.",
                serde_json::json!([]),
            ));
        }
        if diff.added.iter().any(|id| !active.contains(id)) {
            // Which one is not said: ids are easy to try.
            problem(
                "people",
                "holds someone who is not an active member of the workspace",
            );
        }
    }
    if !problems.is_empty() {
        return Err(ApiError::invalid_fields(
            "The change is not valid.",
            problems,
        ));
    }

    sqlx::query(
        "DELETE FROM result_share_people WHERE org_id = $1 AND workspace_id = $2 AND share_id = $3 \
           AND principal = ANY($4)",
    )
    .bind(caller.org_id)
    .bind(workspace_id)
    .bind(share)
    .bind(&diff.removed)
    .execute(&mut **tx)
    .await
    .map_err(sql)?;
    sqlx::query(
        "INSERT INTO result_share_people (org_id, workspace_id, share_id, principal, added_at) \
         SELECT $1, $2, $3, p, to_timestamp($5::bigint / 1000000.0) FROM unnest($4::uuid[]) AS p",
    )
    .bind(caller.org_id)
    .bind(workspace_id)
    .bind(share)
    .bind(&diff.added)
    .bind(now.as_microsecond())
    .execute(&mut **tx)
    .await
    .map_err(sql)?;
    if let Some(ends_at) = ends_at {
        sqlx::query(
            "UPDATE result_shares SET ends_at = to_timestamp($4::bigint / 1000000.0) \
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        )
        .bind(caller.org_id)
        .bind(workspace_id)
        .bind(share)
        .bind(ends_at.as_microsecond())
        .execute(&mut **tx)
        .await
        .map_err(sql)?;
    }
    if people.is_some_and(|people| people.is_empty()) {
        // Without the last person nobody is left to read it.
        close(
            tx,
            (caller.org_id, workspace_id, share),
            EndReason::NobodyLeft,
            now,
        )
        .await?;
    }
    let (row, _) = held(tx, (caller, workspace_id, share)).await?;
    row.shown(tx, sharer, admin, now).await
}

async fn finish(
    tx: &mut TenantTx,
    (caller, workspace_id, share): (Caller, Uuid, Uuid),
    now: Timestamp,
) -> Result<(), ApiError> {
    let (row, admin) = held(tx, (caller, workspace_id, share)).await?;
    if !admin && row.sharer != caller.principal_id {
        return Err(ApiError::permission_denied(
            "Only the person who shared the result or an admin of the workspace can end the share.",
            serde_json::json!([]),
        ));
    }
    if !row.is_live(now) {
        return Err(ended());
    }
    close(
        tx,
        (caller.org_id, workspace_id, share),
        EndReason::Ended,
        now,
    )
    .await
}

/// Ends the share's row, held by the caller.
async fn close(
    tx: &mut TenantTx,
    (org_id, workspace_id, share): (Uuid, Uuid, Uuid),
    reason: EndReason,
    now: Timestamp,
) -> Result<(), ApiError> {
    sqlx::query(
        "UPDATE result_shares SET state = 'ended', end_reason = $4, \
           ended_at = to_timestamp($5::bigint / 1000000.0) \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
    )
    .bind(org_id)
    .bind(workspace_id)
    .bind(share)
    .bind(reason.word())
    .bind(now.as_microsecond())
    .execute(&mut **tx)
    .await
    .map_err(sql)?;
    Ok(())
}

/// The ids of `ids` that `others` does not hold.
fn without(ids: &[Uuid], others: &[Uuid]) -> Vec<Uuid> {
    ids.iter()
        .filter(|id| !others.contains(id))
        .copied()
        .collect()
}

/// A share's new end: its longest life counts from when it was made, so changes cannot keep it alive for ever.
fn end_of(sent: &str, created_at: i64, now: Timestamp) -> Result<Timestamp, &'static str> {
    const LIFE: &str =
        "must be at least 1 hour from now and at most 30 days after the share was made";
    let end: Timestamp = sent.parse().map_err(|_| "is not a time")?;
    let created = Timestamp::from_microsecond(created_at).map_err(|_| LIFE)?;
    if end.duration_since(now) < MIN_LIFE || end.duration_since(created) > MAX_LIFE {
        return Err(LIFE);
    }
    Ok(end)
}

#[cfg(test)]
mod tests {
    #![expect(clippy::unwrap_used, reason = "tests")]

    use super::*;

    #[test]
    fn a_new_end_counts_from_when_the_share_was_made() {
        let made: Timestamp = "2026-01-01T00:00:00Z".parse().unwrap();
        let now: Timestamp = "2026-01-20T00:00:00Z".parse().unwrap();
        let end = |text| end_of(text, made.as_microsecond(), now);
        assert!(end("2026-01-31T00:00:00Z").is_ok());
        assert!(end("2026-01-31T00:00:01Z").is_err());
        assert!(end("2026-01-20T01:00:00Z").is_ok());
        assert!(end("2026-01-20T00:59:59Z").is_err());
        assert_eq!(end("soon"), Err("is not a time"));
    }
}
