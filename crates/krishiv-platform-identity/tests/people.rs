// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The people list against a migrated database (the `GET /api/v1/org/people` rows row): last sign-in, teams,
//! direct workspace memberships with the strongest role, "needs a reset" by the organization's
//! `sign_in.methods`, and pages in name order. Needs `KRISHIV_PLATFORM_TEST_DATABASE_URL`.

use std::error::Error;

use krishiv_platform_identity::org::{Person, PersonState};
use krishiv_platform_identity::people::{self, After};
use krishiv_platform_identity::session::{self, Origin, Stage};
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::PlatformId as _;
use sqlx::PgConnection;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// The organization of a setup link, its first person Asha (an organization admin and admin of `default`, inside
/// the enrolment window) and the `default` workspace's id.
async fn organization(db: &TestDb) -> Result<(Uuid, Uuid), Box<dyn Error>> {
    let mut tx = db.store.cross_organization().await?;
    let identity = init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
    let link = mint_link(&mut tx, identity.org_id, LinkKind::Setup).await?;
    tx.commit().await?;
    let made = redeem(
        &db.store,
        &SetupRequest {
            code: &link.secret,
            organization: Some("Acme"),
            name: "Asha Rao",
            email: "asha@example.com",
            password: "a long enough password",
        },
    )
    .await?;
    let ids = (made.org_id, made.principal_id);
    made.tx.commit().await?;
    Ok(ids)
}

/// A principal of `kind` (`person` or `team`) in `state`, with the credentials of `kinds`.
async fn principal(
    admin: &mut PgConnection,
    org: Uuid,
    kind: &str,
    name: &str,
    state: &str,
    kinds: &[&str],
) -> Result<Uuid, Box<dyn Error>> {
    let id = Uuid::new_v4();
    let email = (kind == "person").then(|| format!("{}@example.com", name.to_lowercase()));
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key, state) \
         VALUES ($1, $2, $3, $4, lower($4), $5, lower($5), $6)",
    )
    .bind(org)
    .bind(id)
    .bind(kind)
    .bind(name)
    .bind(email)
    .bind(state)
    .execute(&mut *admin)
    .await?;
    for credential in kinds {
        sqlx::query(
            "INSERT INTO credentials (org_id, id, principal_id, kind, secret, credential_id) \
             VALUES ($1, $2, $3, $4, '\\x00', CASE WHEN $4 = 'passkey' THEN '\\x01'::bytea END)",
        )
        .bind(org)
        .bind(Uuid::new_v4())
        .bind(id)
        .bind(credential)
        .execute(&mut *admin)
        .await?;
    }
    Ok(id)
}

async fn workspace(
    admin: &mut PgConnection,
    org: Uuid,
    name: &str,
) -> Result<Uuid, Box<dyn Error>> {
    let id = Uuid::new_v4();
    let label = format!("w{}", id.simple());
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('eu-1', $1)")
        .bind(&label)
        .execute(&mut *admin)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region, state) \
         VALUES ($1, $2, $3, lower($3), $4, 'eu-1', 'active')",
    )
    .bind(org)
    .bind(id)
    .bind(name)
    .bind(&label)
    .execute(&mut *admin)
    .await?;
    Ok(id)
}

async fn member(
    admin: &mut PgConnection,
    org: Uuid,
    ws: Uuid,
    who: Uuid,
    roles: &[&str],
) -> Result<(), Box<dyn Error>> {
    sqlx::query(
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $3)",
    )
    .bind(org)
    .bind(ws)
    .bind(who)
    .execute(&mut *admin)
    .await?;
    for role in roles {
        sqlx::query(
            "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
             VALUES ($1, $2, $3, $4, $3)",
        )
        .bind(org)
        .bind(ws)
        .bind(who)
        .bind(role)
        .execute(&mut *admin)
        .await?;
    }
    Ok(())
}

async fn team_member(
    admin: &mut PgConnection,
    org: Uuid,
    team: Uuid,
    who: Uuid,
) -> Result<(), Box<dyn Error>> {
    sqlx::query("INSERT INTO team_members (org_id, team_id, principal_id) VALUES ($1, $2, $3)")
        .bind(org)
        .bind(team)
        .bind(who)
        .execute(&mut *admin)
        .await?;
    Ok(())
}

fn names(people: &[Person]) -> Vec<&str> {
    people.iter().map(|p| p.name.as_str()).collect()
}

/// The organization of [`organization`] with Bo (password and one-time code), Cy (`pending`), Di (a password
/// only, outside any window), the team `Data` (Asha, Bo), the workspace `analytics` (Bo as viewer and operator,
/// Cy with no role, Di through the team only: not listed) and a deleted workspace Bo is still a member of.
struct World {
    org: Uuid,
    asha: Uuid,
    bo: Uuid,
    team: Uuid,
}

async fn world(db: &TestDb) -> Result<World, Box<dyn Error>> {
    let (org, asha) = organization(db).await?;
    let mut admin = db.connect_admin().await?;
    let bo = principal(
        &mut admin,
        org,
        "person",
        "Bo",
        "active",
        &["password", "totp"],
    )
    .await?;
    let cy = principal(&mut admin, org, "person", "Cy", "pending", &[]).await?;
    let di = principal(&mut admin, org, "person", "Di", "active", &["password"]).await?;
    let team = principal(&mut admin, org, "team", "Data", "active", &[]).await?;
    team_member(&mut admin, org, team, asha).await?;
    team_member(&mut admin, org, team, bo).await?;
    let analytics = workspace(&mut admin, org, "analytics").await?;
    member(&mut admin, org, analytics, bo, &["viewer", "operator"]).await?;
    member(&mut admin, org, analytics, cy, &[]).await?;
    member(&mut admin, org, analytics, team, &["admin"]).await?;
    let gone = workspace(&mut admin, org, "gone").await?;
    member(&mut admin, org, gone, bo, &["admin"]).await?;
    sqlx::query("UPDATE workspaces SET deleted_at = now(), state = 'deleting' WHERE id = $1")
        .bind(gone)
        .execute(&mut admin)
        .await?;
    let _ = di;
    Ok(World {
        org,
        asha,
        bo,
        team,
    })
}

#[tokio::test]
async fn the_list_carries_teams_direct_workspaces_and_the_last_sign_in() -> TestResult {
    let db = TestDb::new().await?;
    let w = world(&db).await?;

    let before = people::list(&db.store, w.org, None, 50).await?;
    assert_eq!(names(&before.people), ["Asha Rao", "Bo", "Cy", "Di"]);
    assert_eq!(before.next, None);
    assert!(before.people.iter().all(|p| p.last_sign_in_at.is_none()));

    let mut tx = db.store.organization(w.org).await?;
    let origin = Origin {
        client: Some("test"),
        address: None,
    };
    session::open(&mut tx, w.org, w.asha, Stage::Full, &origin).await?;
    tx.commit().await?;

    let page = people::list(&db.store, w.org, None, 50).await?;
    let [asha, bo, cy, di] = page.people.as_slice() else {
        return Err("four people".into());
    };
    let signed_in = asha.last_sign_in_at.as_deref().ok_or("Asha signed in")?;
    assert!(
        signed_in.ends_with('Z') && signed_in.contains('T'),
        "{signed_in}"
    );
    assert!(asha.created_at.ends_with('Z'), "{}", asha.created_at);
    assert_eq!(bo.last_sign_in_at, None);

    assert_eq!(
        asha.teams
            .iter()
            .map(|t| t.name.as_str())
            .collect::<Vec<_>>(),
        ["Data"]
    );
    assert_eq!(asha.teams[0].id.as_uuid(), w.team);
    assert_eq!(bo.teams.len(), 1);
    assert!(cy.teams.is_empty() && di.teams.is_empty());

    let roles = |p: &Person| {
        p.workspaces
            .iter()
            .map(|ws| (ws.name.clone(), ws.role.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(roles(asha), [("default".to_owned(), "admin".to_owned())]);
    // The strongest of two roles; the deleted workspace is left out.
    assert_eq!(roles(bo), [("analytics".to_owned(), "operator".to_owned())]);
    // A member with no role bound.
    assert_eq!(roles(cy), [("analytics".to_owned(), "member".to_owned())]);
    // Di is in no workspace in their own right, and the team's own membership is not a person's.
    assert!(roles(di).is_empty());

    assert_eq!(cy.state, PersonState::Pending);
    assert_eq!(bo.state, PersonState::Active);
    Ok(())
}

#[tokio::test]
async fn needs_a_reset_follows_the_sign_in_methods() -> TestResult {
    let db = TestDb::new().await?;
    let w = world(&db).await?;
    let flags = |page: &people::PeoplePage| {
        page.people
            .iter()
            .map(|p| p.needs_reset)
            .collect::<Vec<_>>()
    };

    // Default `password_and_second_step`: Asha is inside her window, Bo has both, Cy is pending; Di has a
    // password alone.
    let page = people::list(&db.store, w.org, None, 50).await?;
    assert_eq!(flags(&page), [false, false, false, true]);

    let mut admin = db.connect_admin().await?;
    let set = |value: &'static str| {
        sqlx::query(
            "INSERT INTO org_settings (org_id, key, value) VALUES ($1, 'sign_in.methods', to_jsonb($2::text)::text) \
             ON CONFLICT (org_id, key) DO UPDATE SET value = EXCLUDED.value",
        )
        .bind(w.org)
        .bind(value)
    };
    set("passkey_only").execute(&mut admin).await?;
    let page = people::list(&db.store, w.org, None, 50).await?;
    assert_eq!(flags(&page), [false, true, false, true]);

    // Asha's window closes: under `passkey_only` her password is no way in.
    sqlx::query("UPDATE principals SET enrol_until = now() - interval '1 second' WHERE id = $1")
        .bind(w.asha)
        .execute(&mut admin)
        .await?;
    let page = people::list(&db.store, w.org, None, 50).await?;
    assert_eq!(flags(&page), [true, true, false, true]);

    set("oidc_only").execute(&mut admin).await?;
    sqlx::query("INSERT INTO oidc_subjects (org_id, issuer, subject, principal_id) VALUES ($1, 'https://idp', 'b', $2)")
        .bind(w.org)
        .bind(w.bo)
        .execute(&mut admin)
        .await?;
    // A subject counts only through an enabled provider of its issuer: none yet, then a disabled one, then on.
    let page = people::list(&db.store, w.org, None, 50).await?;
    assert_eq!(flags(&page), [true, true, false, true]);
    sqlx::query(
        "INSERT INTO oidc_providers (org_id, id, name, issuer, client_id, client_secret_ref, enabled) \
         VALUES ($1, $2, 'IdP', 'https://idp', 'c', 'r', false)",
    )
    .bind(w.org)
    .bind(Uuid::new_v4())
    .execute(&mut admin)
    .await?;
    let page = people::list(&db.store, w.org, None, 50).await?;
    assert_eq!(flags(&page), [true, true, false, true]);
    sqlx::query("UPDATE oidc_providers SET enabled = true WHERE org_id = $1")
        .bind(w.org)
        .execute(&mut admin)
        .await?;
    let page = people::list(&db.store, w.org, None, 50).await?;
    assert_eq!(flags(&page), [true, false, false, true]);
    Ok(())
}

#[tokio::test]
async fn pages_resume_after_the_last_name_and_get_reads_one_person() -> TestResult {
    let db = TestDb::new().await?;
    let w = world(&db).await?;

    let first = people::list(&db.store, w.org, None, 2).await?;
    assert_eq!(names(&first.people), ["Asha Rao", "Bo"]);
    let after = first.next.ok_or("a next page")?;
    assert_eq!(
        after,
        After {
            name_key: "bo".to_owned(),
            id: w.bo
        }
    );
    let second = people::list(&db.store, w.org, Some(&after), 2).await?;
    assert_eq!(names(&second.people), ["Cy", "Di"]);
    assert_eq!(second.next, None);
    let past = people::list(
        &db.store,
        w.org,
        Some(&After {
            name_key: "zz".to_owned(),
            id: Uuid::nil(),
        }),
        2,
    )
    .await?;
    assert!(past.people.is_empty() && past.next.is_none());

    let bo = people::get(&db.store, w.org, w.bo).await?.ok_or("Bo")?;
    assert_eq!(bo.id.as_uuid(), w.bo);
    assert_eq!(bo.workspaces.len(), 1);
    // A team is no person; an unknown id is none; another organization's person is none.
    assert_eq!(people::get(&db.store, w.org, w.team).await?, None);
    assert_eq!(people::get(&db.store, w.org, Uuid::new_v4()).await?, None);
    assert_eq!(people::get(&db.store, Uuid::new_v4(), w.bo).await?, None);
    Ok(())
}
