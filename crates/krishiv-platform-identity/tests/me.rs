// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The caller's own `GET` and `PATCH /api/v1/me` against a migrated database: admin flag, `token.max_days`, theme,
//! name, time zone, `If-Match`, and who may rename themselves. Needs `KRISHIV_PLATFORM_TEST_DATABASE_URL`.

use std::error::Error;

use axum::http::HeaderValue;
use krishiv_platform_api::IfMatch;
use krishiv_platform_identity::me::{Me, MePatch, Theme};
use krishiv_platform_identity::profile::{self, MeError};
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_store::Store;
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{PersonId, PlatformId as _, ServicePrincipalId};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// The organization of a setup link and its first person Asha, an organization admin.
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

/// A principal of `kind` in `state` (a person gets an address).
async fn principal(
    db: &TestDb,
    org: Uuid,
    kind: &str,
    name: &str,
    state: &str,
) -> Result<Uuid, Box<dyn Error>> {
    let mut admin = db.connect_admin().await?;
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
    .execute(&mut admin)
    .await?;
    Ok(id)
}

fn patch(json: &str) -> Result<MePatch, serde_json::Error> {
    serde_json::from_str(json)
}

fn if_match(value: &'static str) -> Result<IfMatch, Box<dyn Error>> {
    IfMatch::parse(Some(&HeaderValue::from_static(value))).map_err(|e| format!("{e:?}").into())
}

/// [`profile::update`] in a transaction of its own, committed when it is not refused.
async fn update(
    store: &Store,
    org: Uuid,
    principal: Uuid,
    if_match: &IfMatch,
    patch: &MePatch,
) -> Result<Option<Me>, MeError> {
    let mut tx = store.organization(org).await?;
    let changed = profile::update(&mut tx, org, principal, if_match, patch).await?;
    tx.commit().await?;
    Ok(changed.map(|(me, _)| me))
}

#[tokio::test]
async fn get_answers_the_admin_flag_and_the_longest_token_lifetime() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha) = organization(&db).await?;
    let bo = principal(&db, org, "person", "Bo", "active").await?;
    let robot = principal(&db, org, "service", "Robot", "active").await?;
    let team = principal(&db, org, "team", "Ops", "active").await?;
    let gone = principal(&db, org, "person", "Gone", "deactivated").await?;

    let me = profile::get(&db.store, org, asha)
        .await?
        .ok_or("Asha reads herself")?;
    assert_eq!(me.id, PersonId::from_uuid(asha).to_string());
    assert_eq!(me.name, "Asha Rao");
    assert_eq!(me.email.as_deref(), Some("asha@example.com"));
    assert_eq!(me.theme, Theme::System);
    assert_eq!(me.time_zone, None);
    assert!(me.organization_admin);
    assert_eq!(me.max_token_lifetime_days, 365);

    let mut admin = db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO org_settings (org_id, key, value) VALUES ($1, 'token.max_days', '30')",
    )
    .bind(org)
    .execute(&mut admin)
    .await?;
    let bo_me = profile::get(&db.store, org, bo).await?.ok_or("Bo")?;
    assert!(!bo_me.organization_admin);
    assert_eq!(bo_me.max_token_lifetime_days, 30);

    let robot_me = profile::get(&db.store, org, robot).await?.ok_or("Robot")?;
    assert_eq!(
        robot_me.id,
        ServicePrincipalId::from_uuid(robot).to_string()
    );
    assert_eq!(robot_me.email, None);

    assert_eq!(profile::get(&db.store, org, team).await?, None);
    assert_eq!(profile::get(&db.store, org, gone).await?, None);
    assert_eq!(profile::get(&db.store, org, Uuid::new_v4()).await?, None);
    assert_eq!(profile::get(&db.store, Uuid::new_v4(), asha).await?, None);
    Ok(())
}

#[tokio::test]
async fn a_patch_sets_theme_name_and_time_zone_and_raises_the_version() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha) = organization(&db).await?;
    let before = profile::get(&db.store, org, asha).await?.ok_or("Asha")?;

    let none = IfMatch::default();
    let after = update(
        &db.store,
        org,
        asha,
        &none,
        &patch(r#"{"theme":"dark","name":"  Asha R  ","time_zone":"Asia/Kolkata"}"#)?,
    )
    .await?
    .ok_or("Asha")?;
    assert_eq!(after.theme, Theme::Dark);
    assert_eq!(after.name, "Asha R");
    assert_eq!(after.time_zone.as_deref(), Some("Asia/Kolkata"));
    assert_eq!(after.version, before.version + 1);
    let mut admin = db.connect_admin().await?;
    let key: String =
        sqlx::query_scalar("SELECT name_key FROM principals WHERE org_id = $1 AND id = $2")
            .bind(org)
            .bind(asha)
            .fetch_one(&mut admin)
            .await?;
    assert_eq!(key, "asha r");

    // Absent fields stay; `null` clears the zone.
    let cleared = update(
        &db.store,
        org,
        asha,
        &none,
        &patch(r#"{"time_zone":null}"#)?,
    )
    .await?
    .ok_or("Asha")?;
    assert_eq!(cleared.time_zone, None);
    assert_eq!(cleared.theme, Theme::Dark);
    assert_eq!(cleared.name, "Asha R");
    assert_eq!(cleared.version, after.version + 1);

    // An empty patch changes nothing, not even the version.
    let same = update(&db.store, org, asha, &none, &patch("{}")?)
        .await?
        .ok_or("Asha")?;
    assert_eq!(same, cleared);
    Ok(())
}

#[tokio::test]
async fn a_patch_refuses_a_stale_version_a_bad_zone_or_name_and_a_service_rename() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha) = organization(&db).await?;
    let robot = principal(&db, org, "service", "Robot", "active").await?;
    let version = profile::get(&db.store, org, asha)
        .await?
        .ok_or("Asha")?
        .version;
    assert_eq!(version, 1);

    let stale = update(
        &db.store,
        org,
        asha,
        &if_match("\"7\"")?,
        &patch(r#"{"theme":"light"}"#)?,
    )
    .await;
    assert!(matches!(stale, Err(MeError::StaleVersion)), "{stale:?}");
    let current = update(
        &db.store,
        org,
        asha,
        &if_match("\"1\"")?,
        &patch(r#"{"theme":"light"}"#)?,
    )
    .await?
    .ok_or("Asha")?;
    assert_eq!(current.theme, Theme::Light);

    let none = IfMatch::default();
    for zone in ["Mars/Olympus", "", "\\u0000", "UTC\\u0000"] {
        let json = format!(r#"{{"time_zone":"{zone}"}}"#);
        let refused = update(&db.store, org, asha, &none, &patch(&json)?).await;
        assert!(matches!(refused, Err(MeError::TimeZone(_))), "{refused:?}");
    }
    let long = format!(r#"{{"name":"{}"}}"#, "a".repeat(256));
    for json in [r#"{"name":"   "}"#, long.as_str()] {
        let refused = update(&db.store, org, asha, &none, &patch(json)?).await;
        assert!(
            matches!(refused, Err(MeError::Invalid { .. })),
            "{refused:?}"
        );
    }

    let renamed = update(&db.store, org, robot, &none, &patch(r#"{"name":"R2"}"#)?).await;
    assert!(
        matches!(renamed, Err(MeError::NameAdminOnly)),
        "{renamed:?}"
    );
    let zoned = update(
        &db.store,
        org,
        robot,
        &none,
        &patch(r#"{"time_zone":"UTC"}"#)?,
    )
    .await;
    assert!(matches!(zoned, Err(MeError::Invalid { .. })), "{zoned:?}");
    let themed = update(&db.store, org, robot, &none, &patch(r#"{"theme":"dark"}"#)?)
        .await?
        .ok_or("Robot")?;
    assert_eq!(themed.theme, Theme::Dark);
    assert_eq!(themed.name, "Robot");

    // Nothing of the refused patches landed.
    let after = profile::get(&db.store, org, asha).await?.ok_or("Asha")?;
    assert_eq!(after.version, 2);
    assert_eq!(after.name, "Asha Rao");
    assert_eq!(after.time_zone, None);
    assert_eq!(
        update(&db.store, org, Uuid::new_v4(), &none, &patch("{}")?).await?,
        None
    );

    // Every name the schema lists is taken (the release's API scan sends them), whatever Postgres's tzdata holds.
    for zone in krishiv_platform_identity::time_zone_names::TIME_ZONE_NAMES {
        let json = format!(r#"{{"time_zone":"{zone}"}}"#);
        let set = update(&db.store, org, asha, &none, &patch(&json)?)
            .await?
            .ok_or("Asha")?;
        assert_eq!(set.time_zone.as_deref(), Some(*zone));
    }
    // A name only Postgres knows is still taken (Debian 13's postgres:16 keeps the link `Asia/Istanbul`).
    let known = update(
        &db.store,
        org,
        asha,
        &none,
        &patch(r#"{"time_zone":"Asia/Istanbul"}"#)?,
    )
    .await?
    .ok_or("Asha")?;
    assert_eq!(known.time_zone.as_deref(), Some("Asia/Istanbul"));
    Ok(())
}
