// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! Changing one's own password against a migrated database (the `password:change` row): the new password signs
//! in and the old one no longer does; the other sessions, CLI tokens and pending second steps end while this
//! session and personal tokens stay; a wrong `current`, a person without a password and an organization without
//! passwords change nothing. Needs `KRISHIV_PLATFORM_TEST_DATABASE_URL`.

use std::error::Error;

use krishiv_platform_identity::TokenKind;
use krishiv_platform_identity::TokenScope;
use krishiv_platform_identity::password_change::{ChangeError, Changed, change};
use krishiv_platform_identity::session::{self, Opened, Origin, Stage};
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::sign_in::{self, Attempt, Outcome};
use krishiv_platform_identity::token::{self, Expiry, NewRow};
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::PlatformId as _;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const PASSWORD: &str = "a long enough password";
const NEW: &str = "another long enough password";
const EMAIL: &str = "asha@example.com";

/// An organization and its first person, made by the setup link (inside the enrolment window, no second step).
async fn person(db: &TestDb) -> Result<(Uuid, Uuid), Box<dyn Error>> {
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
            email: EMAIL,
            password: PASSWORD,
        },
    )
    .await?;
    let ids = (made.org_id, made.principal_id);
    made.tx.commit().await?;
    Ok(ids)
}

async fn open(db: &TestDb, org: Uuid, who: Uuid) -> Result<Opened, Box<dyn Error>> {
    let mut tx = db.store.organization(org).await?;
    let opened = session::open(&mut tx, org, who, Stage::Full, &Origin::default()).await?;
    tx.commit().await?;
    Ok(opened)
}

async fn make_token(db: &TestDb, org: Uuid, who: Uuid, kind: TokenKind) -> TestResult {
    let mut tx = db.store.organization(org).await?;
    let row = NewRow {
        kind,
        principal_id: who,
        name: "laptop",
        scope: TokenScope::Read,
        expiry: Expiry::Longest,
        workspaces: &[],
    };
    token::create(&mut tx, org, &row)
        .await?
        .map_err(|r| format!("{r:?}"))?;
    tx.commit().await?;
    Ok(())
}

/// Whether the password signs in (anything but a failed sign-in); the attempt is rolled back.
async fn signs_in(db: &TestDb, org: Uuid, password: &str) -> Result<bool, Box<dyn Error>> {
    let Attempt { tx, outcome } =
        sign_in::password(&db.store, org, EMAIL, password, &Origin::default()).await?;
    tx.rollback().await?;
    Ok(!matches!(outcome, Outcome::Failed { .. }))
}

async fn rows(db: &TestDb, org: Uuid, sql: &str) -> Result<Vec<String>, Box<dyn Error>> {
    let mut tx = db.store.organization(org).await?;
    let found: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(found)
}

async fn set_methods(db: &TestDb, org: Uuid, methods: &str) -> TestResult {
    let mut conn = db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO org_settings (org_id, key, value) VALUES ($1, 'sign_in.methods', to_jsonb($2::text)::text) \
         ON CONFLICT (org_id, key) DO UPDATE SET value = EXCLUDED.value",
    )
    .bind(org)
    .bind(methods)
    .execute(&mut conn)
    .await?;
    Ok(())
}

#[tokio::test]
async fn the_new_password_signs_in_and_only_this_session_stays() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha) = person(&db).await?;
    let this = open(&db, org, asha).await?;
    let other = open(&db, org, asha).await?;
    make_token(&db, org, asha, TokenKind::Cli).await?;
    make_token(&db, org, asha, TokenKind::Personal).await?;
    // A pending second step: a step row the sign-in would leave for a person with a one-time code.
    let mut conn = db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO sign_in_steps (org_id, hash, principal_id, expires_at) \
         VALUES ($1, sha256('step'::bytea), $2, now() + interval '5 minutes')",
    )
    .bind(org)
    .bind(asha)
    .execute(&mut conn)
    .await?;

    let Changed {
        tx,
        credential_id,
        ended,
    } = change(&db.store, org, asha, this.id, PASSWORD, NEW).await?;
    tx.commit().await?;
    assert_eq!(ended, 2, "the other session and the CLI token");

    let sessions = rows(&db, org, "SELECT id::text FROM sessions").await?;
    assert_eq!(sessions, vec![this.id.as_uuid().to_string()]);
    assert_ne!(this.id, other.id);
    let tokens = rows(&db, org, "SELECT kind FROM api_tokens").await?;
    assert_eq!(tokens, vec!["personal".to_owned()]);
    assert!(
        rows(&db, org, "SELECT principal_id::text FROM sign_in_steps")
            .await?
            .is_empty()
    );
    let password = rows(
        &db,
        org,
        "SELECT id::text FROM credentials WHERE kind = 'password'",
    )
    .await?;
    assert_eq!(
        password,
        vec![credential_id.to_string()],
        "the same row, changed in place"
    );

    assert!(signs_in(&db, org, NEW).await?);
    assert!(!signs_in(&db, org, PASSWORD).await?);
    Ok(())
}

#[tokio::test]
async fn a_wrong_current_password_changes_nothing() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha) = person(&db).await?;
    let this = open(&db, org, asha).await?;
    open(&db, org, asha).await?;
    let refused = change(&db.store, org, asha, this.id, "not it", NEW).await;
    assert!(
        matches!(refused, Err(ChangeError::WrongPassword)),
        "{refused:?}"
    );
    assert_eq!(
        rows(&db, org, "SELECT id::text FROM sessions").await?.len(),
        2
    );
    assert!(signs_in(&db, org, PASSWORD).await?);
    assert!(!signs_in(&db, org, NEW).await?);
    Ok(())
}

#[tokio::test]
async fn a_person_without_a_password_gets_the_same_answer() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha) = person(&db).await?;
    let this = open(&db, org, asha).await?;
    let mut conn = db.connect_admin().await?;
    sqlx::query("DELETE FROM credentials WHERE org_id = $1 AND kind = 'password'")
        .bind(org)
        .execute(&mut conn)
        .await?;
    let refused = change(&db.store, org, asha, this.id, PASSWORD, NEW).await;
    assert!(
        matches!(refused, Err(ChangeError::WrongPassword)),
        "{refused:?}"
    );
    let password = rows(
        &db,
        org,
        "SELECT id::text FROM credentials WHERE kind = 'password'",
    )
    .await?;
    assert!(password.is_empty(), "no password is made by a change");
    Ok(())
}

#[tokio::test]
async fn an_organization_without_passwords_refuses_before_the_check() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha) = person(&db).await?;
    let this = open(&db, org, asha).await?;
    for methods in ["passkey_only", "oidc_only"] {
        set_methods(&db, org, methods).await?;
        // Even the right password: the refusal comes before it is read.
        let refused = change(&db.store, org, asha, this.id, PASSWORD, NEW).await;
        assert!(
            matches!(refused, Err(ChangeError::PasswordSignInOff)),
            "{methods}: {refused:?}"
        );
    }
    set_methods(&db, org, "password_and_second_step").await?;
    assert!(signs_in(&db, org, PASSWORD).await?);
    Ok(())
}

#[tokio::test]
async fn a_new_password_past_the_bound_is_refused() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha) = person(&db).await?;
    let this = open(&db, org, asha).await?;
    let long = "x".repeat(krishiv_platform_identity::credential::password::MAX_PASSWORD_BYTES + 1);
    let refused = change(&db.store, org, asha, this.id, PASSWORD, &long).await;
    assert!(
        matches!(refused, Err(ChangeError::Credential(_))),
        "{refused:?}"
    );
    assert!(signs_in(&db, org, PASSWORD).await?);
    Ok(())
}

#[tokio::test]
async fn a_new_password_under_eight_characters_is_refused() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha) = person(&db).await?;
    let this = open(&db, org, asha).await?;
    let refused = change(&db.store, org, asha, this.id, PASSWORD, "seven77").await;
    assert!(
        matches!(
            refused,
            Err(ChangeError::Credential(
                krishiv_platform_identity::credential::CredentialError::PasswordTooShort
            ))
        ),
        "{refused:?}"
    );
    assert!(signs_in(&db, org, PASSWORD).await?);
    Ok(())
}
