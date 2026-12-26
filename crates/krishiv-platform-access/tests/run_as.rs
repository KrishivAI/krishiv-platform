// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! May work run as a principal (`run_as::RunAsCheck`) against a real database: at a save, at a dispatch and while the
//! work runs. The compute's owner comes from an in-memory [`ComputeOwner`]; `platformd` tests the stored one.

use std::collections::HashMap;
use std::error::Error;
use std::sync::Arc;

use krishiv_platform_access::run_as::{ComputeOwner, OwnerFuture, RunAsCheck};
use krishiv_platform_api::run_as::{RunAs, RunAsKind, RunAsRefused};
use krishiv_platform_store::TenantTx;
use krishiv_platform_testkit::TestDb;
use sqlx::Connection;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// Owners by compute id.
struct Computes(HashMap<Uuid, Uuid>);

impl ComputeOwner for Computes {
    fn owner<'a>(&'a self, _tx: &'a mut TenantTx, compute: Uuid) -> OwnerFuture<'a> {
        let owner = self.0.get(&compute).copied();
        Box::pin(async move { Ok(owner) })
    }
}

async fn exec(
    db: &TestDb,
    org: Uuid,
    ws: Option<Uuid>,
    sql: &'static str,
    binds: &[Uuid],
) -> TestResult {
    let mut tx = match ws {
        Some(ws) => db.store.workspace(org, ws).await?,
        None => db.store.organization(org).await?,
    };
    let mut query = sqlx::query(sql);
    for b in binds {
        query = query.bind(*b);
    }
    query.execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

/// One organization with one workspace. `ann` and `bob` are members of the workspace and `ann` holds `USE` on the
/// service principal `sp`, which is a `viewer` (so it may `RUN`); `other_sp` is nobody's. `compute` is owned by
/// nobody here, `owned` by `other_sp`.
struct World {
    db: TestDb,
    check: RunAsCheck,
    org: Uuid,
    ws: Uuid,
    ann: Uuid,
    bob: Uuid,
    team: Uuid,
    sp: Uuid,
    other_sp: Uuid,
    agent: Uuid,
    compute: Uuid,
    owned: Uuid,
}

/// Adds an organization with a workspace.
async fn organization(db: &TestDb) -> Result<(Uuid, Uuid), Box<dyn Error>> {
    let (org, ws) = (Uuid::new_v4(), Uuid::new_v4());
    let label = format!("l{}", org.simple());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, $2, $2)")
        .bind(org)
        .bind(&label)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(&label)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'w', 'w', $3, 'local')",
    )
    .bind(org)
    .bind(ws)
    .bind(&label)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((org, ws))
}

async fn world() -> Result<World, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let (org, ws) = organization(&db).await?;
    let ids: Vec<Uuid> = (0..8).map(|_| Uuid::new_v4()).collect();
    let (ann, bob, team, sp, other_sp, agent, compute, owned) = (
        ids[0], ids[1], ids[2], ids[3], ids[4], ids[5], ids[6], ids[7],
    );
    exec(
        &db,
        org,
        None,
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) VALUES \
         ($1, $2, 'person', $2::text, $2::text, $2::text || '@example.com', $2::text || '@example.com'), \
         ($1, $3, 'person', $3::text, $3::text, $3::text || '@example.com', $3::text || '@example.com'), \
         ($1, $4, 'team', $4::text, $4::text, NULL, NULL), ($1, $5, 'service', $5::text, $5::text, NULL, NULL), \
         ($1, $6, 'service', $6::text, $6::text, NULL, NULL), ($1, $7, 'agent', $7::text, $7::text, NULL, NULL)",
        &[org, ann, bob, team, sp, other_sp, agent],
    )
    .await?;
    exec(
        &db,
        org,
        Some(ws),
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES \
         ($1, $2, $3, $3), ($1, $2, $4, $4)",
        &[org, ws, ann, bob],
    )
    .await?;
    let w = World {
        db,
        check: RunAsCheck::new(Arc::new(Computes(HashMap::from([
            (compute, Uuid::new_v4()),
            (owned, other_sp),
        ])))),
        org,
        ws,
        ann,
        bob,
        team,
        sp,
        other_sp,
        agent,
        compute,
        owned,
    };
    w.org_grant(USE, w.sp, w.ann).await?;
    w.role(VIEWER, w.sp).await?;
    Ok(w)
}

const USE: &str = "INSERT INTO org_grants (org_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) \
     VALUES ($1, gen_random_uuid(), 'service_principal', $2::text, 'USE', '', $3, $3)";
const MANAGE: &str = "INSERT INTO org_grants (org_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) \
     VALUES ($1, gen_random_uuid(), 'service_principal', $2::text, 'MANAGE', '', $3, $3)";
const VIEWER: &str = "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
     VALUES ($1, $2, $3, 'viewer', $3)";
const ADMIN: &str = "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
     VALUES ($1, $2, $3, 'admin', $3)";
const DEACTIVATE: &str =
    "UPDATE principals SET state = 'deactivated' WHERE org_id = $1 AND id = $2";

/// `Ok`, or the reason word of the refusal; a store error stays an error.
fn word<T>(asked: Result<T, RunAsRefused>) -> Result<Result<T, &'static str>, Box<dyn Error>> {
    match asked {
        Ok(value) => Ok(Ok(value)),
        Err(RunAsRefused::NotAllowed(reason)) => {
            // Whatever the reason, the caller is told the same.
            assert_eq!(
                RunAsRefused::NotAllowed(reason).to_string(),
                "the work may not run as this principal"
            );
            Ok(Err(reason))
        }
        Err(RunAsRefused::Store(error)) => Err(error.into()),
    }
}

impl World {
    async fn org_grant(&self, sql: &'static str, object: Uuid, grantee: Uuid) -> TestResult {
        exec(&self.db, self.org, None, sql, &[self.org, object, grantee]).await
    }

    async fn role(&self, sql: &'static str, who: Uuid) -> TestResult {
        exec(
            &self.db,
            self.org,
            Some(self.ws),
            sql,
            &[self.org, self.ws, who],
        )
        .await
    }

    async fn deactivate(&self, who: Uuid) -> TestResult {
        exec(&self.db, self.org, None, DEACTIVATE, &[self.org, who]).await
    }

    async fn leave(&self, who: Uuid) -> TestResult {
        exec(
            &self.db,
            self.org,
            Some(self.ws),
            "DELETE FROM workspace_members WHERE workspace_id = $1 AND principal_id = $2",
            &[self.ws, who],
        )
        .await
    }

    async fn save(
        &self,
        caller: Uuid,
        principal: Uuid,
    ) -> Result<Result<RunAsKind, &'static str>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        word(self.check.at_save(&mut tx, caller, principal).await)
    }

    async fn dispatch(
        &self,
        set_by: Uuid,
        principal: Uuid,
        compute: Uuid,
    ) -> Result<Result<(), &'static str>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        word(
            self.check
                .at_dispatch(&mut tx, set_by, principal, compute)
                .await,
        )
    }

    async fn still(
        &self,
        principal: Uuid,
        compute: Option<Uuid>,
    ) -> Result<Result<(), &'static str>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        word(self.check.still(&mut tx, principal, compute).await)
    }
}

/// A caller may name itself, whatever its kind but an agent, and the answer names the principal's kind.
#[tokio::test]
async fn a_caller_names_itself_without_a_grant() -> TestResult {
    let w = world().await?;
    assert_eq!(w.save(w.ann, w.ann).await?, Ok(RunAsKind::Person));
    assert_eq!(
        w.save(w.other_sp, w.other_sp).await?,
        Ok(RunAsKind::ServicePrincipal)
    );
    assert_eq!(w.save(w.agent, w.agent).await?, Err("agent"));
    w.deactivate(w.bob).await?;
    assert_eq!(w.save(w.bob, w.bob).await?, Err("not_active"));
    Ok(())
}

/// `USE` on a service principal, held directly, through a team or as `MANAGE`; not on another service principal.
#[tokio::test]
async fn a_service_principal_needs_use() -> TestResult {
    let w = world().await?;
    assert_eq!(w.save(w.ann, w.sp).await?, Ok(RunAsKind::ServicePrincipal));
    assert_eq!(w.save(w.ann, w.other_sp).await?, Err("no_use"));
    assert_eq!(w.save(w.bob, w.sp).await?, Err("no_use"));
    // A service principal as caller needs it too, when it names another one.
    assert_eq!(w.save(w.other_sp, w.sp).await?, Err("no_use"));

    w.org_grant(USE, w.sp, w.team).await?;
    assert_eq!(w.save(w.bob, w.sp).await?, Err("no_use"));
    exec(
        &w.db,
        w.org,
        None,
        "INSERT INTO team_members (org_id, team_id, principal_id) VALUES ($1, $2, $3)",
        &[w.org, w.team, w.bob],
    )
    .await?;
    assert_eq!(w.save(w.bob, w.sp).await?, Ok(RunAsKind::ServicePrincipal));

    w.org_grant(MANAGE, w.other_sp, w.bob).await?;
    assert_eq!(
        w.save(w.bob, w.other_sp).await?,
        Ok(RunAsKind::ServicePrincipal)
    );
    Ok(())
}

/// No role gives `USE`: not the organization admin's, not the workspace admin's.
#[tokio::test]
async fn an_admin_has_no_implicit_use() -> TestResult {
    let w = world().await?;
    w.role(ADMIN, w.bob).await?;
    exec(
        &w.db,
        w.org,
        None,
        "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) VALUES ($1, $2, 'org_admin', $2)",
        &[w.org, w.bob],
    )
    .await?;
    assert_eq!(w.save(w.bob, w.sp).await?, Err("no_use"));
    w.org_grant(USE, w.sp, w.bob).await?;
    assert_eq!(w.save(w.bob, w.sp).await?, Ok(RunAsKind::ServicePrincipal));
    Ok(())
}

/// Another person, a team, an agent, a deactivated, a hidden and an unknown principal are refused, also with a `USE`
/// row planted past the writer; `word` checks that the text is one for all.
#[tokio::test]
async fn a_principal_that_is_not_a_usable_service_principal_is_refused() -> TestResult {
    let w = world().await?;
    let (far_org, _) = organization(&w.db).await?;
    let hidden = Uuid::new_v4();
    exec(
        &w.db,
        far_org,
        None,
        "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES ($1, $2, 'service', 'h', 'h')",
        &[far_org, hidden],
    )
    .await?;
    let unknown = Uuid::new_v4();
    for named in [w.bob, w.team, w.agent, w.other_sp, hidden, unknown] {
        w.org_grant(USE, named, w.ann).await?;
    }
    w.deactivate(w.other_sp).await?;
    assert_eq!(w.save(w.ann, w.bob).await?, Err("another_person"));
    assert_eq!(w.save(w.ann, w.team).await?, Err("team"));
    assert_eq!(w.save(w.ann, w.agent).await?, Err("agent"));
    assert_eq!(w.save(w.ann, w.other_sp).await?, Err("not_active"));
    assert_eq!(w.save(w.ann, hidden).await?, Err("unknown"));
    assert_eq!(w.save(w.ann, unknown).await?, Err("unknown"));
    Ok(())
}

/// An agent, and a deactivated person, may not have work run as a service principal, whatever rows they hold.
#[tokio::test]
async fn an_agent_or_an_inactive_caller_is_refused() -> TestResult {
    let w = world().await?;
    w.org_grant(USE, w.sp, w.agent).await?;
    assert_eq!(w.save(w.agent, w.sp).await?, Err("agent"));
    w.deactivate(w.ann).await?;
    assert_eq!(w.save(w.ann, w.sp).await?, Err("not_active"));
    Ok(())
}

/// A delete of the service principal waits for a save that asked first, and a save that asks second waits for the
/// delete and is refused.
#[tokio::test]
async fn a_delete_and_a_save_do_not_pass_each_other() -> TestResult {
    let w = world().await?;
    let mut admin = w.db.connect_admin().await?;

    let mut saving = w.db.store.workspace(w.org, w.ws).await?;
    assert_eq!(
        word(w.check.at_save(&mut saving, w.ann, w.sp).await)?,
        Ok(RunAsKind::ServicePrincipal)
    );
    // The role binding refers to the principal, so it goes first; it is not what the delete waits for.
    sqlx::query("DELETE FROM role_bindings WHERE principal_id = $1")
        .bind(w.sp)
        .execute(&mut admin)
        .await?;
    sqlx::query("SET lock_timeout = '300ms'")
        .execute(&mut admin)
        .await?;
    let blocked = sqlx::query("DELETE FROM principals WHERE id = $1")
        .bind(w.sp)
        .execute(&mut admin)
        .await;
    let code = blocked.err().and_then(|e| {
        e.as_database_error()
            .and_then(|d| d.code().map(String::from))
    });
    assert_eq!(code.as_deref(), Some("55P03"), "lock_not_available");
    saving.commit().await?;

    let mut deleting = admin.begin().await?;
    sqlx::query("DELETE FROM principals WHERE id = $1")
        .bind(w.sp)
        .execute(&mut *deleting)
        .await?;
    let (saved, deleted) = tokio::join!(w.save(w.ann, w.sp), async {
        sqlx::query("SELECT pg_sleep(0.3)")
            .execute(&mut *deleting)
            .await?;
        deleting.commit().await
    });
    deleted?;
    assert_eq!(saved?, Err("unknown"));
    Ok(())
}

/// A dispatch asks again for the principal that last set the work: active, a member, still holding `USE`.
#[tokio::test]
async fn a_dispatch_asks_for_the_last_editor_again() -> TestResult {
    let w = world().await?;
    assert_eq!(w.dispatch(w.ann, w.sp, w.compute).await?, Ok(()));
    assert_eq!(w.dispatch(w.bob, w.sp, w.compute).await?, Err("no_use"));
    // A service principal that set its own work needs no `USE`.
    assert_eq!(w.dispatch(w.sp, w.sp, w.compute).await?, Ok(()));

    w.leave(w.ann).await?;
    assert_eq!(
        w.dispatch(w.ann, w.sp, w.compute).await?,
        Err("not_a_member")
    );
    w.org_grant(USE, w.sp, w.bob).await?;
    assert_eq!(w.dispatch(w.bob, w.sp, w.compute).await?, Ok(()));
    exec(
        &w.db,
        w.org,
        None,
        "DELETE FROM org_grants WHERE object_id = $1::text AND grantee_id = $2",
        &[w.sp, w.bob],
    )
    .await?;
    assert_eq!(w.dispatch(w.bob, w.sp, w.compute).await?, Err("no_use"));
    w.org_grant(USE, w.sp, w.bob).await?;
    w.deactivate(w.bob).await?;
    assert_eq!(w.dispatch(w.bob, w.sp, w.compute).await?, Err("not_active"));
    Ok(())
}

/// A person who is in the workspace only through a team is a member of it, for as long as the team is active; so is the
/// `USE` that the team holds on a service principal.
#[tokio::test]
async fn a_member_teams_people_may_be_run_as_while_the_team_is_active() -> TestResult {
    let w = world().await?;
    w.leave(w.ann).await?;
    assert_eq!(w.still(w.ann, None).await?, Err("not_a_member"));
    for person in [w.ann, w.bob] {
        exec(
            &w.db,
            w.org,
            None,
            "INSERT INTO team_members (org_id, team_id, principal_id) VALUES ($1, $2, $3)",
            &[w.org, w.team, person],
        )
        .await?;
    }
    exec(
        &w.db,
        w.org,
        Some(w.ws),
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $3)",
        &[w.org, w.ws, w.team],
    )
    .await?;
    w.org_grant(USE, w.sp, w.team).await?;
    assert_eq!(w.still(w.ann, None).await?, Ok(()));
    assert_eq!(w.dispatch(w.ann, w.sp, w.compute).await?, Ok(()));
    assert_eq!(w.dispatch(w.bob, w.sp, w.compute).await?, Ok(()));

    w.deactivate(w.team).await?;
    assert_eq!(w.still(w.ann, None).await?, Err("not_a_member"));
    assert_eq!(
        w.dispatch(w.ann, w.sp, w.compute).await?,
        Err("not_a_member")
    );
    assert_eq!(w.dispatch(w.bob, w.sp, w.compute).await?, Err("no_use"));
    Ok(())
}

/// The principal itself must be able to `RUN` on the compute: by a role or as its owner.
#[tokio::test]
async fn a_dispatch_needs_run_on_the_compute() -> TestResult {
    let w = world().await?;
    w.org_grant(USE, w.other_sp, w.ann).await?;
    assert_eq!(
        w.dispatch(w.ann, w.other_sp, w.compute).await?,
        Err("no_run")
    );
    assert_eq!(w.dispatch(w.ann, w.ann, w.compute).await?, Err("no_run"));
    assert_eq!(
        w.dispatch(w.ann, w.sp, Uuid::new_v4()).await?,
        Err("no_compute")
    );
    w.role(VIEWER, w.ann).await?;
    assert_eq!(w.dispatch(w.ann, w.ann, w.compute).await?, Ok(()));
    // The owner's right needs the workspace to be visible to it.
    exec(
        &w.db,
        w.org,
        Some(w.ws),
        "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) \
         VALUES ($1, $2, gen_random_uuid(), 'workspace', $2::text, 'USE', '', $3, $3)",
        &[w.org, w.ws, w.other_sp],
    )
    .await?;
    assert_eq!(w.dispatch(w.ann, w.other_sp, w.owned).await?, Ok(()));
    assert_eq!(
        w.dispatch(w.ann, w.other_sp, w.compute).await?,
        Err("no_run")
    );
    Ok(())
}

/// Running work goes on while its principal is active, a member and may `RUN`; work on no compute asks no `RUN`.
#[tokio::test]
async fn running_work_goes_on_while_the_right_lasts() -> TestResult {
    let w = world().await?;
    assert_eq!(w.still(w.sp, Some(w.compute)).await?, Ok(()));
    assert_eq!(
        w.still(w.sp, Some(Uuid::new_v4())).await?,
        Err("no_compute")
    );
    // `ann` has no `RUN`, and work on no compute needs none.
    assert_eq!(w.still(w.ann, Some(w.compute)).await?, Err("no_run"));
    assert_eq!(w.still(w.ann, None).await?, Ok(()));
    w.leave(w.ann).await?;
    assert_eq!(w.still(w.ann, None).await?, Err("not_a_member"));

    exec(
        &w.db,
        w.org,
        Some(w.ws),
        "DELETE FROM role_bindings WHERE workspace_id = $1 AND principal_id = $2",
        &[w.ws, w.sp],
    )
    .await?;
    assert_eq!(w.still(w.sp, Some(w.compute)).await?, Err("no_run"));
    assert_eq!(w.still(w.sp, None).await?, Ok(()));
    w.deactivate(w.sp).await?;
    assert_eq!(w.still(w.sp, None).await?, Err("not_active"));
    assert_eq!(w.still(w.agent, None).await?, Err("agent"));
    Ok(())
}

/// Nothing runs in a deleted workspace, and a question outside a workspace is a fault, not a refusal.
#[tokio::test]
async fn a_deleted_workspace_runs_nothing_and_no_workspace_is_a_fault() -> TestResult {
    let w = world().await?;
    let mut tx = w.db.store.organization(w.org).await?;
    let outside = w.check.still(&mut tx, w.sp, None).await;
    assert!(
        matches!(outside, Err(RunAsRefused::Store(_))),
        "{outside:?}"
    );
    drop(tx);
    exec(
        &w.db,
        w.org,
        None,
        "UPDATE workspaces SET deleted_at = now() WHERE org_id = $1 AND id = $2",
        &[w.org, w.ws],
    )
    .await?;
    assert_eq!(w.still(w.sp, None).await?, Err("no_workspace"));
    assert_eq!(
        w.dispatch(w.ann, w.sp, w.compute).await?,
        Err("no_workspace")
    );
    Ok(())
}
