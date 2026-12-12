// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The principal picker against a migrated database (the `GET /api/v1/w/{ws}/principals` row): the workspace scope
//! offers active members only (people directly or through a team, service principals, teams with an active person),
//! the organization scope every active principal; a prefix of the name or a person's address; exact names first; at
//! most 20. Needs `KRISHIV_PLATFORM_TEST_DATABASE_URL`.

use std::error::Error;

use krishiv_platform_identity::picker::{self, LIMIT, Scope};
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::workspace::PrincipalChoice;
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{PersonId, PlatformId as _, PrincipalKind, ServicePrincipalId};
use sqlx::PgConnection;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// The organization of a setup link (its first person Asha).
async fn organization(db: &TestDb) -> Result<Uuid, Box<dyn Error>> {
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
    let org = made.org_id;
    made.tx.commit().await?;
    Ok(org)
}

/// A principal of the DB `kind` in `state`; a person's address is `email` or `<name>@example.com`.
async fn principal(
    admin: &mut PgConnection,
    org: Uuid,
    kind: &str,
    name: &str,
    state: &str,
    email: Option<&str>,
) -> Result<Uuid, Box<dyn Error>> {
    let id = Uuid::new_v4();
    let email = (kind == "person").then(|| {
        email.map_or_else(
            || format!("{}@example.com", name.to_lowercase()),
            str::to_owned,
        )
    });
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
) -> Result<(), Box<dyn Error>> {
    sqlx::query(
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $3)",
    )
    .bind(org)
    .bind(ws)
    .bind(who)
    .execute(&mut *admin)
    .await?;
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

fn names(found: &[PrincipalChoice]) -> Vec<&str> {
    found.iter().map(|p| p.name.as_str()).collect()
}

/// The workspace `analytics` of an organization: members Bo (active), Cy (`pending`), the team `Data` (Di active,
/// Ed `deactivated`), the team `Empty` (Ed only), the service principal `Feed` and Al (address `bo.al@...`). Not
/// members: Fay (active), the team `Faraway` (Fay), the service principal `Fable`, the agent `Fern`, Gus
/// (`deactivated`).
struct World {
    org: Uuid,
    ws: Uuid,
    al: Uuid,
    feed: Uuid,
}

async fn world(db: &TestDb) -> Result<World, Box<dyn Error>> {
    let org = organization(db).await?;
    let mut admin = db.connect_admin().await?;
    let ws = workspace(&mut admin, org, "analytics").await?;
    let bo = principal(&mut admin, org, "person", "Bo", "active", None).await?;
    let cy = principal(&mut admin, org, "person", "Cy", "pending", None).await?;
    let di = principal(&mut admin, org, "person", "Di", "active", None).await?;
    let ed = principal(&mut admin, org, "person", "Ed", "deactivated", None).await?;
    let al = principal(
        &mut admin,
        org,
        "person",
        "Al",
        "active",
        Some("bo.al@example.com"),
    )
    .await?;
    let fay = principal(&mut admin, org, "person", "Fay", "active", None).await?;
    principal(&mut admin, org, "person", "Gus", "deactivated", None).await?;
    let data = principal(&mut admin, org, "team", "Data", "active", None).await?;
    let empty = principal(&mut admin, org, "team", "Empty", "active", None).await?;
    let faraway = principal(&mut admin, org, "team", "Faraway", "active", None).await?;
    let feed = principal(&mut admin, org, "service", "Feed", "active", None).await?;
    principal(&mut admin, org, "service", "Fable", "active", None).await?;
    principal(&mut admin, org, "agent", "Fern", "active", None).await?;
    team_member(&mut admin, org, data, di).await?;
    team_member(&mut admin, org, data, ed).await?;
    team_member(&mut admin, org, empty, ed).await?;
    team_member(&mut admin, org, faraway, fay).await?;
    for who in [bo, cy, data, empty, feed, al] {
        member(&mut admin, org, ws, who).await?;
    }
    Ok(World { org, ws, al, feed })
}

#[tokio::test]
async fn the_workspace_scope_offers_active_members_only() -> TestResult {
    let db = TestDb::new().await?;
    let w = world(&db).await?;
    let find =
        |q: &'static str, kind| picker::find(&db.store, w.org, w.ws, q, kind, Scope::Workspace);

    assert_eq!(
        find("", None).await?,
        Vec::new(),
        "an empty q matches nothing"
    );
    assert_eq!(
        names(&find("c", None).await?),
        Vec::<&str>::new(),
        "Cy is pending"
    );
    // Di through the team; Data has an active person (Di); Ed is deactivated and Empty has no active person.
    assert_eq!(names(&find("d", None).await?), ["Data", "Di"]);
    assert_eq!(names(&find("e", None).await?), Vec::<&str>::new());
    // Fay, Faraway, Fable and Fern are not members.
    let f = find("F", None).await?;
    assert_eq!(names(&f), ["Feed"]);
    assert_eq!(f[0].kind, PrincipalKind::ServicePrincipal);
    assert_eq!(f[0].id, ServicePrincipalId::from_uuid(w.feed).to_string());
    assert_eq!(f[0].email, None, "a service principal has no address");
    assert_eq!(
        names(&find("d", Some(PrincipalKind::Team)).await?),
        ["Data"]
    );
    assert_eq!(
        names(&find("d", Some(PrincipalKind::Person)).await?),
        ["Di"]
    );
    Ok(())
}

#[tokio::test]
async fn exact_names_come_first_and_an_address_prefix_matches_a_person() -> TestResult {
    let db = TestDb::new().await?;
    let w = world(&db).await?;
    let found = picker::find(&db.store, w.org, w.ws, "BO", None, Scope::Workspace).await?;
    // Al's address starts with `bo`, and Al sorts before Bo by name, but Bo's name is the exact match.
    assert_eq!(names(&found), ["Bo", "Al"]);
    let al = &found[1];
    assert_eq!(al.id, PersonId::from_uuid(w.al).to_string());
    assert_eq!(al.kind, PrincipalKind::Person);
    assert_eq!(al.email.as_deref(), Some("bo.al@example.com"));
    Ok(())
}

#[tokio::test]
async fn the_organization_scope_offers_every_active_principal() -> TestResult {
    let db = TestDb::new().await?;
    let w = world(&db).await?;
    let find =
        |q: &'static str, kind| picker::find(&db.store, w.org, w.ws, q, kind, Scope::Organization);

    // The agent Fern is a service principal; Gus and Cy stay out.
    let f = find("f", None).await?;
    assert_eq!(names(&f), ["Fable", "Faraway", "Fay", "Feed", "Fern"]);
    assert_eq!(f[4].kind, PrincipalKind::ServicePrincipal);
    assert_eq!(names(&find("g", None).await?), Vec::<&str>::new());
    assert_eq!(names(&find("c", None).await?), Vec::<&str>::new());
    assert_eq!(
        names(&find("e", None).await?),
        Vec::<&str>::new(),
        "Ed deactivated, Empty has no active person"
    );
    assert_eq!(
        names(&find("f", Some(PrincipalKind::ServicePrincipal)).await?),
        ["Fable", "Feed", "Fern"]
    );
    assert_eq!(names(&find("fay@", None).await?), ["Fay"]);
    Ok(())
}

#[tokio::test]
async fn at_most_twenty_and_scope_parses_its_two_words() -> TestResult {
    assert_eq!(Scope::parse("workspace"), Some(Scope::Workspace));
    assert_eq!(Scope::parse("organization"), Some(Scope::Organization));
    assert_eq!(Scope::parse("org"), None);
    assert_eq!(Scope::default(), Scope::Workspace);
    let db = TestDb::new().await?;
    let w = world(&db).await?;
    let mut admin = db.connect_admin().await?;
    for i in 0..25 {
        let who = principal(
            &mut admin,
            w.org,
            "person",
            &format!("Zed{i:02}"),
            "active",
            None,
        )
        .await?;
        member(&mut admin, w.org, w.ws, who).await?;
    }
    let found = picker::find(&db.store, w.org, w.ws, "zed", None, Scope::Workspace).await?;
    assert_eq!(found.len(), usize::try_from(LIMIT)?);
    assert_eq!(found[0].name, "Zed00");
    assert_eq!(found[19].name, "Zed19");
    Ok(())
}

#[tokio::test]
async fn a_deactivated_team_is_neither_offered_nor_a_path_for_its_people() -> TestResult {
    let db = TestDb::new().await?;
    let w = world(&db).await?;
    let mut admin = db.connect_admin().await?;
    let old = principal(&mut admin, w.org, "team", "Oldies", "deactivated", None).await?;
    let ola = principal(&mut admin, w.org, "person", "Ola", "active", None).await?;
    team_member(&mut admin, w.org, old, ola).await?;
    member(&mut admin, w.org, w.ws, old).await?;
    let found = picker::find(&db.store, w.org, w.ws, "o", None, Scope::Workspace).await?;
    assert_eq!(names(&found), Vec::<&str>::new());
    let found = picker::find(&db.store, w.org, w.ws, "o", None, Scope::Organization).await?;
    assert_eq!(names(&found), ["Ola"], "Ola is active; the team is not");
    Ok(())
}
