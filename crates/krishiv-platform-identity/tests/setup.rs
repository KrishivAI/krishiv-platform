// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The setup and recover links' redemption (D 7) against a migrated database. Needs
//! `KRISHIV_PLATFORM_TEST_DATABASE_URL`.

use std::error::Error;

use krishiv_platform_identity::auth::SetupLinkKind;
use krishiv_platform_identity::credential::password;
use krishiv_platform_identity::setup::{
    DEFAULT_WORKSPACE, Redemption, SetupError, SetupRequest, peek, redeem,
};
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_testkit::TestDb;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// What `platformd init` does: the install identity and one link.
async fn init(db: &TestDb, kind: LinkKind) -> Result<(Uuid, String), Box<dyn Error>> {
    let mut tx = db.store.cross_organization().await?;
    let identity = init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
    let link = mint_link(&mut tx, identity.org_id, kind).await?;
    tx.commit().await?;
    Ok((identity.org_id, link.secret))
}

fn request<'a>(code: &'a str, organization: Option<&'a str>, email: &'a str) -> SetupRequest<'a> {
    SetupRequest {
        code,
        organization,
        name: "Asha Rao",
        email,
        password: "a long enough password",
    }
}

async fn count(db: &TestDb, org: Uuid, sql: &'static str) -> Result<i64, Box<dyn Error>> {
    let mut tx = db.store.organization(org).await?;
    let n: i64 = sqlx::query_scalar(sql).fetch_one(&mut *tx).await?;
    tx.rollback().await?;
    Ok(n)
}

#[tokio::test]
async fn the_setup_link_makes_the_organization_default_and_its_first_admin_once() -> TestResult {
    let db = TestDb::new().await?;
    let (org, code) = init(&db, LinkKind::Setup).await?;

    let made = redeem(&db.store, &request(&code, Some("Acme"), "Asha@Example.com")).await?;
    assert_eq!(made.kind, Redemption::Setup);
    assert_eq!(made.org_id, org);
    let ws = made.workspace_id.ok_or("no default workspace")?;
    let person = made.principal_id;
    made.tx.commit().await?;

    let mut tx = db.store.workspace(org, ws).await?;
    let (name, key, cell): (String, String, String) =
        sqlx::query_as("SELECT name, name_key, cell FROM organizations WHERE id = $1")
            .bind(org)
            .fetch_one(&mut *tx)
            .await?;
    assert_eq!(
        (name.as_str(), key.as_str(), cell.as_str()),
        ("Acme", "acme", "local")
    );
    let (ws_name, region, state, label): (String, String, String, String) =
        sqlx::query_as("SELECT name, region, state, endpoint_label FROM workspaces WHERE id = $1")
            .bind(ws)
            .fetch_one(&mut *tx)
            .await?;
    assert_eq!(
        (ws_name.as_str(), region.as_str(), state.as_str()),
        (DEFAULT_WORKSPACE, "eu-1", "active")
    );
    assert!(
        label.len() == 26
            && label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b)),
        "{label}"
    );
    let (email, email_key, window): (String, String, bool) = sqlx::query_as(
        "SELECT email, email_key, enrol_until BETWEEN now() + interval '23 hours' AND now() + interval '25 hours' \
         FROM principals WHERE id = $1 AND kind = 'person' AND state = 'active'",
    )
    .bind(person)
    .fetch_one(&mut *tx)
    .await?;
    assert_eq!(
        (email.as_str(), email_key.as_str()),
        ("Asha@Example.com", "asha@example.com")
    );
    assert!(window, "the enrolment window is 24 hours");
    let phc: Vec<u8> = sqlx::query_scalar(
        "SELECT secret FROM credentials WHERE principal_id = $1 AND kind = 'password'",
    )
    .bind(person)
    .fetch_one(&mut *tx)
    .await?;
    assert!(password::verify(
        "a long enough password",
        std::str::from_utf8(&phc)?
    ));
    let bindings: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM org_role_bindings WHERE principal_id = $1 AND role = 'org_admin'), \
                (SELECT count(*) FROM role_bindings WHERE principal_id = $1 AND role = 'admin'), \
                (SELECT count(*) FROM workspace_members WHERE principal_id = $1)",
    )
    .bind(person)
    .fetch_one(&mut *tx)
    .await?;
    assert_eq!(bindings, (1, 1, 1));
    tx.rollback().await?;

    // The link is dead.
    let again = redeem(
        &db.store,
        &request(&code, Some("Acme"), "other@example.com"),
    )
    .await;
    assert!(matches!(again, Err(SetupError::LinkInvalid)), "{again:?}");
    Ok(())
}

#[tokio::test]
async fn a_refused_setup_leaves_the_link_unused() -> TestResult {
    let db = TestDb::new().await?;
    let (org, code) = init(&db, LinkKind::Setup).await?;

    let missing = redeem(&db.store, &request(&code, None, "asha@example.com")).await;
    assert!(
        matches!(missing, Err(SetupError::OrganizationNameMissing)),
        "{missing:?}"
    );
    assert_eq!(
        count(&db, org, "SELECT count(*) FROM organizations").await?,
        0
    );

    let made = redeem(&db.store, &request(&code, Some("Acme"), "asha@example.com")).await?;
    made.tx.commit().await?;
    assert_eq!(
        count(&db, org, "SELECT count(*) FROM organizations").await?,
        1
    );
    Ok(())
}

#[tokio::test]
async fn no_init_and_a_wrong_code_answer_alike() -> TestResult {
    let db = TestDb::new().await?;
    let before = redeem(&db.store, &request("x", Some("Acme"), "asha@example.com")).await;
    assert!(matches!(before, Err(SetupError::LinkInvalid)), "{before:?}");
    init(&db, LinkKind::Setup).await?;
    let wrong = redeem(
        &db.store,
        &request("not-the-code", Some("Acme"), "asha@example.com"),
    )
    .await;
    assert!(matches!(wrong, Err(SetupError::LinkInvalid)), "{wrong:?}");
    Ok(())
}

#[tokio::test]
async fn the_recover_link_adds_one_admin_of_the_organization_and_default() -> TestResult {
    let db = TestDb::new().await?;
    let (org, code) = init(&db, LinkKind::Setup).await?;
    let first = redeem(&db.store, &request(&code, Some("Acme"), "asha@example.com")).await?;
    let ws = first.workspace_id.ok_or("no default workspace")?;
    first.tx.commit().await?;
    let (_, recover) = init(&db, LinkKind::Recover).await?;

    // The admin still active: their address is taken (D 6), and the link stays unused.
    let taken = redeem(&db.store, &request(&recover, None, "ASHA@example.com")).await;
    assert!(matches!(taken, Err(SetupError::AddressTaken)), "{taken:?}");
    let named = redeem(
        &db.store,
        &request(&recover, Some("Other"), "ravi@example.com"),
    )
    .await;
    assert!(
        matches!(named, Err(SetupError::OrganizationNameNotExpected)),
        "{named:?}"
    );

    let second = redeem(&db.store, &request(&recover, None, "ravi@example.com")).await?;
    assert_eq!(second.kind, Redemption::Recover);
    assert_eq!(second.workspace_id, Some(ws));
    second.tx.commit().await?;
    assert_eq!(
        count(&db, org, "SELECT count(*) FROM organizations").await?,
        1
    );
    assert_eq!(
        count(
            &db,
            org,
            "SELECT count(*) FROM org_role_bindings WHERE role = 'org_admin'"
        )
        .await?,
        2
    );
    let mut tx = db.store.workspace(org, ws).await?;
    let admins: i64 = sqlx::query_scalar("SELECT count(*) FROM role_bindings WHERE role = 'admin'")
        .fetch_one(&mut *tx)
        .await?;
    assert_eq!(admins, 2);
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn names_and_addresses_are_checked_before_the_link_is_touched() -> TestResult {
    let db = TestDb::new().await?;
    let (org, code) = init(&db, LinkKind::Setup).await?;
    for bad in [
        request(&code, Some(" "), "asha@example.com"),
        request(&code, Some("Acme"), "no-at-sign"),
        request(&code, Some("Acme"), "@example.com"),
        SetupRequest {
            name: "",
            ..request(&code, Some("Acme"), "asha@example.com")
        },
    ] {
        let refused = redeem(&db.store, &bad).await;
        assert!(
            matches!(refused, Err(SetupError::Invalid { .. })),
            "{refused:?}"
        );
    }
    // A password under eight characters: inside the enrolment window it is the whole credential.
    for short in ["", "x", "seven77"] {
        let refused = redeem(
            &db.store,
            &SetupRequest {
                password: short,
                ..request(&code, Some("Acme"), "asha@example.com")
            },
        )
        .await;
        assert!(
            matches!(refused, Err(SetupError::Password(_))),
            "{short:?}: {refused:?}"
        );
    }
    let made = redeem(&db.store, &request(&code, Some("Acme"), "asha@example.com")).await?;
    made.tx.commit().await?;
    assert_eq!(count(&db, org, "SELECT count(*) FROM principals").await?, 1);
    Ok(())
}

#[tokio::test]
async fn a_peek_shows_a_live_link_without_using_it_and_nothing_once_used() -> TestResult {
    let db = TestDb::new().await?;
    assert_eq!(
        peek(&db.store, "anything", "h", "v").await?,
        None,
        "before init"
    );
    let (_, code) = init(&db, LinkKind::Setup).await?;

    let seen = peek(&db.store, &code, "krishiv.example.com", "0.1.0")
        .await?
        .ok_or("a live link was not seen")?;
    assert_eq!(seen.kind, SetupLinkKind::Setup);
    assert_eq!(
        (seen.host.as_str(), seen.version.as_str()),
        ("krishiv.example.com", "0.1.0")
    );
    let mut admin = db.connect_admin().await?;
    let (stored, left): (String, f64) = sqlx::query_as(
        "SELECT to_char(expires_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'), \
         extract(epoch FROM expires_at - now())::float8 FROM setup_links",
    )
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(seen.expires_at, stored);
    assert!((3_500.0..=3_600.0).contains(&left), "{left} s left");
    assert_eq!(peek(&db.store, "not-the-code", "h", "v").await?, None);

    // The peek left the link unused: it still redeems, and is gone afterwards.
    let made = redeem(&db.store, &request(&code, Some("Acme"), "asha@example.com")).await?;
    made.tx.commit().await?;
    assert_eq!(peek(&db.store, &code, "h", "v").await?, None, "used");
    Ok(())
}

#[tokio::test]
async fn a_peek_of_a_recover_link_says_recover_and_an_expired_link_is_nothing() -> TestResult {
    let db = TestDb::new().await?;
    let (org, code) = init(&db, LinkKind::Setup).await?;
    redeem(&db.store, &request(&code, Some("Acme"), "asha@example.com"))
        .await?
        .tx
        .commit()
        .await?;
    let mut tx = db.store.cross_organization().await?;
    let recover = mint_link(&mut tx, org, LinkKind::Recover).await?;
    tx.commit().await?;
    let seen = peek(&db.store, &recover.secret, "h", "v")
        .await?
        .ok_or("a live recover link was not seen")?;
    assert_eq!(seen.kind, SetupLinkKind::Recover);

    sqlx::query("UPDATE setup_links SET expires_at = now() - interval '1 second'")
        .execute(&mut db.connect_admin().await?)
        .await?;
    assert_eq!(
        peek(&db.store, &recover.secret, "h", "v").await?,
        None,
        "expired"
    );
    Ok(())
}
