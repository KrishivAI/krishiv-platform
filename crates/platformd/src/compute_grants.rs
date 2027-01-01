// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Grants on computes. The rows are the compute manager's and the grants are access's, two modules that do not
//! depend on each other, so this program joins them: [`ComputeObject`] lets the grants routes name a compute, and
//! [`Held`] tells the compute routes what a caller's grants add to their roles.
//!
//! The compute of a job's run is not an object here: it lives as long as the run and belongs to its job, which is
//! what is shared.

use std::collections::HashMap;

use krishiv_platform_access::decision::{Kind, Node, Outcome, Verb};
use krishiv_platform_access::grant_routes::{Listed, ListedFuture, ObjectPath, PathFuture};
use krishiv_platform_access::read::{Read, read_workspace_in};
use krishiv_platform_api::Caller;
use krishiv_platform_computes::compute_api::Privilege;
use krishiv_platform_computes::statements::compute_named;
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_types::{ComputeId, PlatformId as _, names};
use uuid::Uuid;

use crate::statement_access::compute_path;

/// The computes of a workspace, as objects of the grants routes.
pub(crate) struct ComputeObject;

/// The live computes among `ids` that a grant can name: each one's name and owner.
async fn computes_by_id(
    store: &Store,
    org: Uuid,
    workspace: Uuid,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, (String, Uuid)>, StoreError> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let mut tx = store.workspace(org, workspace).await?;
    let rows: Vec<(Uuid, String, Uuid)> = sqlx::query_as(
        "SELECT id, name, owner_principal FROM computes WHERE org_id = $1 AND workspace_id = $2 \
         AND id = ANY($3) AND kind <> 'job' AND deleted_at IS NULL",
    )
    .bind(org)
    .bind(workspace)
    .bind(ids)
    .fetch_all(&mut *tx)
    .await
    .map_err(StoreError::Database)?;
    tx.rollback().await?;
    Ok(rows
        .into_iter()
        .map(|(id, name, owner)| (id, (name, owner)))
        .collect())
}

impl ObjectPath for ComputeObject {
    fn is_id(&self, id: &str) -> bool {
        id.parse::<ComputeId>().is_ok()
    }

    fn path<'a>(
        &'a self,
        store: &'a Store,
        org: Uuid,
        workspace: Uuid,
        id: &'a str,
    ) -> PathFuture<'a> {
        Box::pin(async move {
            let id = match id.parse::<ComputeId>() {
                Ok(id) => id.as_uuid(),
                // The database takes no U+0000, and no name has one.
                Err(_) if id.contains('\0') => return Ok(None),
                Err(_) => compute_named(store, org, workspace, &names::name_key(id))
                    .await?
                    .map_or_else(Uuid::nil, |(id, _)| id),
            };
            let found = computes_by_id(store, org, workspace, &[id]).await?;
            Ok(found
                .get(&id)
                .map(|(_, owner)| compute_path(workspace, id, *owner)))
        })
    }

    fn listed<'a>(
        &'a self,
        store: &'a Store,
        org: Uuid,
        workspace: Uuid,
        ids: &'a [String],
    ) -> ListedFuture<'a> {
        Box::pin(async move {
            let ids: Vec<Option<Uuid>> = ids.iter().map(|id| Uuid::parse_str(id).ok()).collect();
            let asked: Vec<Uuid> = ids.iter().copied().flatten().collect();
            let found = computes_by_id(store, org, workspace, &asked).await?;
            Ok(ids
                .iter()
                .map(|id| {
                    let id = (*id)?;
                    let (name, owner) = found.get(&id)?;
                    Some(Listed {
                        path: compute_path(workspace, id, *owner),
                        name: name.clone(),
                    })
                })
                .collect())
        })
    }
}

/// What a caller holds on the computes of one workspace by grants, their teams' included: read once, asked for each.
pub(crate) struct Held {
    read: Read,
    workspace: Uuid,
}

impl Held {
    /// The grants of `caller` in `workspace`.
    ///
    /// # Errors
    /// The store failed.
    pub(crate) async fn read(
        store: &Store,
        caller: &Caller,
        workspace: Uuid,
    ) -> Result<Self, StoreError> {
        let mut tx = store.workspace(caller.org_id, workspace).await?;
        let read = read_workspace_in(&mut tx, workspace, caller.principal_id).await?;
        tx.rollback().await?;
        Ok(Self::over(read, workspace))
    }

    fn over(mut read: Read, workspace: Uuid) -> Self {
        // What an organization's administrator may do by that role is the role decision's to say.
        read.subject.org_admin = false;
        Self { read, workspace }
    }

    /// `by_role`, the rights the roles give on every compute, with those the grants add on `compute`.
    pub(crate) fn with(&self, by_role: &[Privilege], compute: Uuid) -> Vec<Privilege> {
        let node = |kind, id: Uuid| Node {
            kind,
            id: id.to_string(),
            owner: None,
        };
        let path = [
            node(Kind::Workspace, self.workspace),
            node(Kind::Compute, compute),
        ];
        let mut held = by_role.to_vec();
        for (privilege, verb) in [
            (Privilege::Run, Verb::Run),
            (Privilege::Manage, Verb::Manage),
        ] {
            if !held.contains(&privilege)
                && self.read.decide(self.workspace, &path, verb).outcome == Outcome::Allowed
            {
                held.push(privilege);
            }
        }
        held
    }
}

#[cfg(test)]
mod tests {
    use krishiv_platform_access::decision::{State, Subject};
    use krishiv_platform_access::read::{HeldGrant, Stamp};

    use super::*;

    const WS: Uuid = Uuid::from_u128(9);

    /// What an organization's administrator without a role in the workspace holds, with these grants.
    fn held(grants: &[(Kind, Uuid, Verb)]) -> Held {
        let me = Uuid::from_u128(1);
        let read = Read {
            subject: Subject {
                id: me,
                state: State::Active,
                teams: Vec::new(),
                org_admin: true,
                member: true,
                own_member: true,
                roles: Vec::new(),
                agent: false,
                person: true,
            },
            live: true,
            rows: grants
                .iter()
                .map(|(kind, id, verb)| HeldGrant {
                    kind: *kind,
                    id: id.to_string(),
                    verb: *verb,
                    grantee: me,
                    expires_at: None,
                    tag: None,
                })
                .collect(),
            holds_for: None,
            stamp: Stamp {
                permissions: 0,
                principal: 0,
                principal_version: 0,
            },
        };
        Held::over(read, WS)
    }

    #[test]
    fn a_grant_adds_its_right_on_its_compute() {
        use Privilege::{Manage, Run, Use};
        let (a, b) = (Uuid::from_u128(2), Uuid::from_u128(3));
        let run = held(&[(Kind::Compute, a, Verb::Run)]);
        assert_eq!(run.with(&[Use], a), [Use, Run]);
        assert_eq!(run.with(&[Use], b), [Use], "another compute");
        assert_eq!(
            run.with(&[Use, Run, Manage], a),
            [Use, Run, Manage],
            "what the roles give is kept, once"
        );
        let manage = held(&[(Kind::Compute, a, Verb::Manage)]);
        assert!(manage.with(&[Use], a).contains(&Manage));
        let everywhere = held(&[(Kind::Workspace, WS, Verb::Run)]);
        assert_eq!(
            everywhere.with(&[Use], b),
            [Use, Run],
            "a workspace's grant"
        );
        assert_eq!(held(&[]).with(&[Use], a), [Use]);
    }
}
