// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Grants on jobs. The rows are the jobs module's and the grants are access's, two modules that do not depend on each
//! other, so this program joins them: [`JobObject`] lets the grants routes name a job, and [`HeldOnJobs`] tells the
//! job routes which jobs a caller reaches by a grant.

use krishiv_platform_access::decision::{Kind, Node, Outcome, Verb};
use krishiv_platform_access::grant_read::Named;
use krishiv_platform_access::grant_routes::{
    Listed, ListedFuture, ObjectPath, PathFuture, workspace_named,
};
use krishiv_platform_access::purge::purge_grants;
use krishiv_platform_access::read::{Read, read_workspace_in};
use krishiv_platform_api::{Caller, store_error};
use krishiv_platform_jobs::granted::{
    ForgetFuture, Granted, GrantedFuture, GrantedJob, JobGrants, job_named, jobs_by_id,
};
use krishiv_platform_store::{Store, TenantTx};
use krishiv_platform_types::{JobId, PlatformId as _};
use uuid::Uuid;

/// The jobs of a workspace, as objects of the grants routes.
pub(crate) struct JobObject;

/// The path of job `id` from its workspace down.
fn named(workspace: Uuid, id: Uuid, job: &GrantedJob) -> Vec<Named> {
    vec![
        workspace_named(workspace),
        Named {
            node: Node {
                kind: Kind::Job,
                id: id.to_string(),
                owner: Some(job.owner),
            },
            wire: JobId::from_uuid(id).to_string(),
        },
    ]
}

impl ObjectPath for JobObject {
    fn is_id(&self, id: &str) -> bool {
        id.parse::<JobId>().is_ok()
    }

    fn path<'a>(
        &'a self,
        store: &'a Store,
        org: Uuid,
        workspace: Uuid,
        id: &'a str,
    ) -> PathFuture<'a> {
        Box::pin(async move {
            let id = match id.parse::<JobId>() {
                Ok(id) => id.as_uuid(),
                Err(_) => job_named(store, org, workspace, id)
                    .await?
                    .unwrap_or_default(),
            };
            let found = jobs_by_id(store, org, workspace, &[id]).await?;
            Ok(found.get(&id).map(|job| named(workspace, id, job)))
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
            let found = jobs_by_id(store, org, workspace, &asked).await?;
            Ok(ids
                .iter()
                .map(|id| {
                    let id = (*id)?;
                    let job = found.get(&id)?;
                    Some(Listed {
                        path: named(workspace, id, job),
                        name: job.name.clone(),
                    })
                })
                .collect())
        })
    }
}

/// What a caller holds on jobs by grants, their teams' included.
pub(crate) struct HeldOnJobs(pub(crate) Store);

/// The verb the job routes name `verb`.
fn verb_of(verb: &str) -> Option<Verb> {
    Some(match verb {
        "read" => Verb::Read,
        "run" => Verb::Run,
        "write" => Verb::Write,
        "manage" => Verb::Manage,
        _ => return None,
    })
}

/// The jobs on which `read` gives `verb`. An owner is not looked at here: the job routes know a job's owner.
fn granted_in(mut read: Read, workspace: Uuid, verb: Verb) -> Granted {
    // The organization's administrator manages every workspace and has no right to its data.
    read.subject.org_admin = false;
    let allowed = |read: &Read, job: &str| {
        let node = |kind, id: String| Node {
            kind,
            id,
            owner: None,
        };
        let path = [
            node(Kind::Workspace, workspace.to_string()),
            node(Kind::Job, job.to_owned()),
        ];
        read.decide(workspace, &path, verb).outcome == Outcome::Allowed
    };
    // A job without an id has no grant of its own, so what it is allowed comes from the workspace.
    if allowed(&read, "") {
        return Granted::All;
    }
    let mut jobs: Vec<Uuid> = read
        .rows
        .iter()
        .filter(|row| row.kind == Kind::Job && allowed(&read, &row.id))
        .filter_map(|row| Uuid::parse_str(&row.id).ok())
        .collect();
    jobs.sort_unstable();
    jobs.dedup();
    Granted::Only(jobs)
}

impl JobGrants for HeldOnJobs {
    fn granted<'a>(
        &'a self,
        caller: &'a Caller,
        verb: &'static str,
        workspace: Uuid,
    ) -> GrantedFuture<'a> {
        Box::pin(async move {
            let Some(verb) = verb_of(verb) else {
                return Ok(Granted::Only(Vec::new()));
            };
            let mut tx = self
                .0
                .workspace(caller.org_id, workspace)
                .await
                .map_err(store_error)?;
            let read = read_workspace_in(&mut tx, workspace, caller.principal_id)
                .await
                .map_err(store_error)?;
            tx.rollback().await.map_err(store_error)?;
            Ok(granted_in(read, workspace, verb))
        })
    }

    fn forget<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        org: Uuid,
        workspace: Uuid,
        job: Uuid,
    ) -> ForgetFuture<'a> {
        Box::pin(async move {
            purge_grants(&mut *tx, org, workspace, job)
                .await
                .map_err(store_error)
        })
    }
}

#[cfg(test)]
mod tests {
    use krishiv_platform_access::decision::{Role, State, Subject};
    use krishiv_platform_access::read::{HeldGrant, Stamp};

    use super::*;

    /// What a member who holds `roles` reads, with a `verb` grant on each of `jobs`.
    fn read(roles: &[Role], verb: Verb, jobs: &[Uuid]) -> Read {
        let me = Uuid::from_u128(1);
        Read {
            subject: Subject {
                id: me,
                state: State::Active,
                teams: Vec::new(),
                org_admin: true,
                member: true,
                own_member: true,
                roles: roles.iter().map(|role| (*role, me)).collect(),
                agent: false,
                person: true,
            },
            live: true,
            rows: jobs
                .iter()
                .map(|job| HeldGrant {
                    kind: Kind::Job,
                    id: job.to_string(),
                    verb,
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
        }
    }

    #[test]
    fn a_grant_gives_its_job_and_its_verb() {
        let (ws, a, b) = (Uuid::from_u128(9), Uuid::from_u128(2), Uuid::from_u128(3));
        let only = |read, verb| match granted_in(read, ws, verb) {
            Granted::All => None,
            Granted::Only(jobs) => Some(jobs),
        };
        assert_eq!(
            only(read(&[], Verb::Read, &[b, a, a]), Verb::Read),
            Some(vec![a, b])
        );
        assert_eq!(
            only(read(&[], Verb::Read, &[a]), Verb::Write),
            Some(Vec::new())
        );
        // An organization's administrator without a role in the workspace has only their grants.
        assert_eq!(
            only(read(&[], Verb::Read, &[]), Verb::Read),
            Some(Vec::new())
        );
        assert_eq!(
            only(read(&[Role::Admin], Verb::Read, &[]), Verb::Read),
            None
        );
    }
}
