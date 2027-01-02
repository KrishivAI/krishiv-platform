// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A change of a job: `PATCH`, from the body to the audit record. What may be changed and by whom is in [`super`].

use krishiv_platform_api::audited::Attempt;
use krishiv_platform_api::{Caller, HttpError, IfMatch, store_error};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::records::audit::Change;
use krishiv_platform_types::{ApiError, ErrorCode, JobId, PlatformId};
use uuid::Uuid;

use super::checks::{checked_definition, name_key, object_body};
use super::{
    Jobs, Named, PATCH_JOB, Row, Target, job_of, names_caller, principal, run_as_not_allowed,
    taken, team_text,
};
use crate::api::{Job, PatchJob};
use crate::charge;
use crate::errors::{internal, sql_error};
use crate::record::By;

/// A checked change: the patch, its name's key, the owner team it asks for
/// (`Some(None)` clears it), and what the new definition watches and runs.
type CheckedPatch<'a> = (&'a PatchJob, Option<&'a str>, Option<Option<Uuid>>, Named);

impl Jobs {
    pub(super) async fn patch(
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
        let team = match &patch.owner_team_id {
            Some(Some(text)) => Some(Some(charge::team_id(text)?)),
            Some(None) => Some(None),
            None => None,
        };
        let named = match &patch.definition {
            Some(definition) => {
                // Asked before the task's files are read, and again in the change's own transaction.
                let mut tx = self
                    .store
                    .workspace(caller.org_id, ws)
                    .await
                    .map_err(store_error)?;
                let target = Target::read(&mut tx, job).await?;
                let mut attempt = Attempt::begin(tx).await.map_err(|HttpError(e)| e)?;
                let may = self
                    .changeable(attempt.tx(), &caller, ws, job, if_match, &patch)
                    .await;
                if let Err(refused) = may {
                    return by
                        .end(attempt, &PATCH_JOB, target.object(), Err(refused))
                        .await;
                }
                drop(attempt);
                self.named(&caller, ws, Some(job), definition).await?
            }
            None => Named::default(),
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
                (&patch, key.as_deref(), team, named),
            )
            .await;
        by.end(attempt, &PATCH_JOB, target.object(), made).await
    }

    /// The job `job`, locked, when `caller` may make the change `patch` to the version they name.
    async fn changeable(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        ws: Uuid,
        job: &str,
        if_match: &IfMatch,
        patch: &PatchJob,
    ) -> Result<Row, ApiError> {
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
        if_match
            .check(
                u64::try_from(row.version)
                    .map_err(|_| internal("a stored number is out of range"))?,
            )
            .map_err(|HttpError(e)| e)?;
        Ok(row)
    }

    /// The change, in its transaction; a patch that changes nothing writes nothing.
    async fn patch_in(
        &self,
        tx: &mut TenantTx,
        by: &By,
        ws: Uuid,
        job: &str,
        if_match: &IfMatch,
        (patch, key, team, named): CheckedPatch<'_>,
    ) -> Result<Job, ApiError> {
        let caller = &by.caller;
        let row = self
            .changeable(tx, caller, ws, job, if_match, patch)
            .await?;
        let new_run_as = patch.run_as.is_some() && row.run_as != caller.principal_id;
        // The name it has already is no change.
        let new_name = patch.name.as_ref().filter(|name| **name != row.name);
        let team = self
            .team_change(tx, caller, ws, row.owner_team, team)
            .await?;
        let tags = charge::tag_change(
            tx,
            caller.org_id,
            ws,
            &charge::read(&row.cost_tags)?,
            &patch.cost_tags,
        )
        .await?;
        if new_name.is_none()
            && patch.definition.is_none()
            && !new_run_as
            && team.is_none()
            && tags.is_none()
        {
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
        if let Some(team) = team {
            sqlx::query("UPDATE jobs SET owner_team_id = $2 WHERE id = $1 AND org_id = $3 AND workspace_id = $4")
                .bind(row.id)
                .bind(team)
                .bind(caller.org_id)
                .bind(ws)
                .execute(&mut **tx)
                .await
                .map_err(sql_error)?;
        }
        if let Some(tags) = &tags {
            sqlx::query("UPDATE jobs SET cost_tags = $2::jsonb WHERE id = $1 AND org_id = $3 AND workspace_id = $4")
                .bind(row.id)
                .bind(charge::stored(tags)?)
                .bind(caller.org_id)
                .bind(ws)
                .execute(&mut **tx)
                .await
                .map_err(sql_error)?;
        }
        if let Some(definition) = &patch.definition {
            let number = row.number + 1;
            let version = Uuid::now_v7();
            let of = (row.id, version, number);
            Self::insert_version(tx, caller, ws, of, definition, &named.files).await?;
            sqlx::query("UPDATE jobs SET current_version_id = $2 WHERE id = $1")
                .bind(row.id)
                .bind(version)
                .execute(&mut **tx)
                .await
                .map_err(sql_error)?;
            self.set_triggers(
                tx,
                caller,
                ws,
                row.id,
                (definition, named.watched),
                row.paused,
            )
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
        let team_was = before.owner_team.map(team_text);
        let team_is = row.owner_team.map(team_text);
        if team_was != team_is {
            changes.push(Change {
                field: "owner_team_id",
                before: team_was.as_deref(),
                after: team_is.as_deref(),
                secret: false,
            });
        }
        if before.cost_tags != row.cost_tags {
            changes.push(Change {
                field: "cost_tags",
                before: Some(&before.cost_tags),
                after: Some(&row.cost_tags),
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
}
