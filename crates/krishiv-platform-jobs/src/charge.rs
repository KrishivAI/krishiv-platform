// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a job's cost is charged to: its owner team and its cost tags, as a request sets them.
//!
//! Both are fields of the job beside `run_as`, not of its definition: a change of them makes no new version, and a run
//! copies them when it is made ([`crate::new_run`]). Who may see the job sees both.
//!
//! - **The team** is checked where a request names it, and at a create ([`owner_team`] has the rules). A change to the
//!   team that the job has is none, so a client may send back what it read.
//! - **The tags** merge by key; `null` takes one away. Only a declared key is set, but one that is no longer declared
//!   can still be taken away. A value that is set on a job always counts in the usage tables.

use std::collections::BTreeMap;

use krishiv_platform_api::{Caller, store_error};
use krishiv_platform_store::cost_tags::{self, MAX_VALUE_CHARS, Problem, TagChanges, Tags};
use krishiv_platform_store::owner_team::{self, Giver, Refused};
use krishiv_platform_store::{TenantTx, cost_tag_values};
use krishiv_platform_types::{
    ApiError, ErrorCode, FieldProblem, PlatformId as _, TeamId, WorkspaceId,
};
use uuid::Uuid;

use crate::jobs::{Jobs, bad_field, sql_error};

/// `KRISHIV_OWNER_TEAM_REQUIRED`: the workspace wants an owner team, the request leaves none and there is no default.
pub const KRISHIV_OWNER_TEAM_REQUIRED: &str = "KRISHIV_OWNER_TEAM_REQUIRED";

/// The team that a request names.
pub(crate) fn team_id(text: &str) -> Result<Uuid, ApiError> {
    text.parse::<TeamId>()
        .map(|team| team.as_uuid())
        .map_err(|_| bad_field("owner_team_id", "is not a team's id (`team_…`)"))
}

fn refused(why: Refused) -> ApiError {
    match why {
        Refused::NotATeam => bad_field("owner_team_id", "names no team of this organization"),
        Refused::NotAMember => ApiError::new(
            ErrorCode::PermissionDenied,
            "Only a member of a team or an admin of the workspace gives a job to that team.",
        )
        .with_hint("Name a team you are in, or ask an admin of the workspace."),
        Refused::Required => ApiError::invalid_fields(
            "A job of this workspace needs an owner team.",
            vec![FieldProblem {
                field: "owner_team_id".to_owned(),
                problem: "is required in this workspace".to_owned(),
            }],
        )
        .with_class(KRISHIV_OWNER_TEAM_REQUIRED, None)
        .with_hint("Send `owner_team_id`, or ask an admin of the workspace to set a default team."),
    }
}

impl Jobs {
    /// Who gives a team in workspace `ws`.
    async fn giver(&self, caller: &Caller, ws: Uuid, names_one: bool) -> Result<Giver, ApiError> {
        // Being an admin only matters where a team is named.
        let admin = names_one && self.manages(caller, WorkspaceId::from_uuid(ws)).await?;
        Ok(Giver {
            org: caller.org_id,
            principal: caller.principal_id,
            admin,
        })
    }

    /// The team of a job that `caller` creates.
    pub(crate) async fn team_at_create(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        ws: Uuid,
        asked: Option<Uuid>,
    ) -> Result<Option<Uuid>, ApiError> {
        let giver = self.giver(caller, ws, asked.is_some()).await?;
        owner_team::for_create(tx, giver, asked)
            .await
            .map_err(sql_error)?
            .map_err(refused)
    }

    /// The new team of a job that has `now`, when the request changes it.
    pub(crate) async fn team_change(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        ws: Uuid,
        now: Option<Uuid>,
        asked: Option<Option<Uuid>>,
    ) -> Result<Option<Option<Uuid>>, ApiError> {
        let Some(asked) = asked else {
            return Ok(None);
        };
        if asked.is_some() && asked == now {
            return Ok(None);
        }
        let giver = self.giver(caller, ws, asked.is_some()).await?;
        let team = owner_team::for_change(tx, giver, asked)
            .await
            .map_err(sql_error)?
            .map_err(refused)?;
        Ok((team != now).then_some(team))
    }
}

/// The tags after `changes`, when they are others than `now`. They are admitted to the usage tables.
pub(crate) async fn tag_change(
    tx: &mut TenantTx,
    org: Uuid,
    ws: Uuid,
    now: &Tags,
    changes: &TagChanges,
) -> Result<Option<Tags>, ApiError> {
    if changes.is_empty() {
        return Ok(None);
    }
    let declared = cost_tags::declared(tx, org).await.map_err(store_error)?;
    let tags = cost_tags::merge(now, changes, &declared).map_err(|p| bad_tags(&p))?;
    if tags == *now {
        return Ok(None);
    }
    let set: Tags = tags
        .iter()
        .filter(|(key, value)| now.get(*key) != Some(*value))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    cost_tag_values::admit_object(tx, org, ws, &set)
        .await
        .map_err(store_error)?;
    Ok(Some(tags))
}

fn bad_tags(problems: &[Problem]) -> ApiError {
    let details = problems
        .iter()
        .map(|p| match p {
            Problem::Value(key) => FieldProblem {
                field: format!("cost_tags.{key}"),
                problem: format!(
                    "is 1 to {MAX_VALUE_CHARS} characters, no control or text direction characters"
                ),
            },
            Problem::NotDeclared(key) => FieldProblem {
                field: format!("cost_tags.{key}"),
                problem: "is not a cost tag of this organization".to_owned(),
            },
            // The others are of a declared list, not of an object's tags.
            _ => FieldProblem {
                field: "cost_tags".to_owned(),
                problem: "is not valid".to_owned(),
            },
        })
        .collect();
    ApiError::invalid_fields("These cost tags cannot be set.", details).with_hint(
        "`GET /api/v1/org/cost-tags` lists the keys that an organization admin declared.",
    )
}

/// The tags as the column holds them.
pub(crate) fn stored(tags: &Tags) -> Result<String, ApiError> {
    serde_json::to_string(tags).map_err(|_| crate::jobs::internal("cost tags do not serialize"))
}

/// The tags of a column's text.
pub(crate) fn read(text: &str) -> Result<BTreeMap<String, String>, ApiError> {
    serde_json::from_str(text).map_err(|_| crate::jobs::internal("stored cost tags do not read"))
}
