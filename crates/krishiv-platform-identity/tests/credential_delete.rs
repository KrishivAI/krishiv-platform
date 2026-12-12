// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! Deleting one's own credential against a migrated database: never the last way in that the organization's
//! `sign_in.methods` accepts (`409 last_second_step`), recovery codes as one set that never counts, another
//! person's credential not found. Needs `KRISHIV_PLATFORM_TEST_DATABASE_URL`.

use std::error::Error;

use krishiv_platform_identity::Presented;
use krishiv_platform_identity::credential::{self, DeleteRefused};
use krishiv_platform_identity::me::CredentialKind;
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{CredentialId, PlatformId as _, SessionId, TokenId};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// An organization and its first person (a password, inside the enrolment window).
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
            email: "asha@example.com",
            password: "a long enough password",
        },
    )
    .await?;
    let ids = (made.org_id, made.principal_id);
    made.tx.commit().await?;
    Ok(ids)
}

/// Adds a credential of `kind` to the person and answers its id.
async fn add(db: &TestDb, org: Uuid, who: Uuid, kind: &str) -> Result<Uuid, Box<dyn Error>> {
    let id = Uuid::new_v4();
    let mut conn = db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO credentials (org_id, id, principal_id, kind, secret, credential_id) \
         VALUES ($1, $2, $3, $4, '\\x00', CASE WHEN $4 = 'passkey' THEN uuid_send($2) END)",
    )
    .bind(org)
    .bind(id)
    .bind(who)
    .bind(kind)
    .execute(&mut conn)
    .await?;
    Ok(id)
}

async fn password_id(db: &TestDb, org: Uuid) -> Result<Uuid, Box<dyn Error>> {
    let mut tx = db.store.organization(org).await?;
    let id: Uuid = sqlx::query_scalar("SELECT id FROM credentials WHERE kind = 'password'")
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(id)
}

async fn delete(
    db: &TestDb,
    org: Uuid,
    who: Uuid,
    id: Uuid,
) -> Result<Result<CredentialKind, DeleteRefused>, Box<dyn Error>> {
    let mut tx = db.store.organization(org).await?;
    let session = Presented::Session(SessionId::from_uuid(Uuid::new_v4()));
    let done = credential::delete(&mut tx, org, who, session, CredentialId::from_uuid(id)).await?;
    tx.commit().await?;
    Ok(done)
}

async fn kinds(db: &TestDb, org: Uuid) -> Result<Vec<String>, Box<dyn Error>> {
    let mut tx = db.store.organization(org).await?;
    let kinds: Vec<String> = sqlx::query_scalar("SELECT kind FROM credentials ORDER BY kind, id")
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(kinds)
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
async fn the_last_second_step_stays_and_a_spare_one_goes() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha) = person(&db).await?;
    let password = password_id(&db, org).await?;
    let totp = add(&db, org, asha, "totp").await?;

    // Password + one-time code: each is needed.
    assert_eq!(
        delete(&db, org, asha, totp).await?,
        Err(DeleteRefused::LastSecondStep)
    );
    assert_eq!(
        delete(&db, org, asha, password).await?,
        Err(DeleteRefused::LastSecondStep)
    );

    // A passkey is a way in by itself: then the code, and the password, may go.
    let passkey = add(&db, org, asha, "passkey").await?;
    assert_eq!(
        delete(&db, org, asha, totp).await?,
        Ok(CredentialKind::Totp)
    );
    assert_eq!(
        delete(&db, org, asha, password).await?,
        Ok(CredentialKind::Password)
    );
    // The passkey is now the last.
    assert_eq!(
        delete(&db, org, asha, passkey).await?,
        Err(DeleteRefused::LastSecondStep)
    );
    assert_eq!(kinds(&db, org).await?, vec!["passkey".to_owned()]);
    Ok(())
}

#[tokio::test]
async fn a_password_alone_inside_the_window_stays() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha) = person(&db).await?;
    let password = password_id(&db, org).await?;
    assert_eq!(
        delete(&db, org, asha, password).await?,
        Err(DeleteRefused::LastSecondStep)
    );
    assert_eq!(kinds(&db, org).await?, vec!["password".to_owned()]);
    Ok(())
}

#[tokio::test]
async fn recovery_codes_go_as_one_set_and_never_count() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha) = person(&db).await?;
    let first = add(&db, org, asha, "recovery").await?;
    add(&db, org, asha, "recovery").await?;
    add(&db, org, asha, "recovery").await?;
    // No way in besides the password, yet the codes may go: they are never a way in.
    assert_eq!(
        delete(&db, org, asha, first).await?,
        Ok(CredentialKind::Recovery)
    );
    assert_eq!(kinds(&db, org).await?, vec!["password".to_owned()]);
    Ok(())
}

#[tokio::test]
async fn the_setting_decides_what_is_needed() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha) = person(&db).await?;
    let password = password_id(&db, org).await?;
    let totp = add(&db, org, asha, "totp").await?;
    let passkey = add(&db, org, asha, "passkey").await?;

    set_methods(&db, org, "passkey_only").await?;
    assert_eq!(
        delete(&db, org, asha, passkey).await?,
        Err(DeleteRefused::LastSecondStep),
        "the last passkey under passkey_only"
    );
    assert_eq!(
        delete(&db, org, asha, totp).await?,
        Ok(CredentialKind::Totp)
    );

    set_methods(&db, org, "oidc_only").await?;
    assert_eq!(
        delete(&db, org, asha, passkey).await?,
        Ok(CredentialKind::Passkey)
    );
    assert_eq!(
        delete(&db, org, asha, password).await?,
        Ok(CredentialKind::Password)
    );
    assert!(kinds(&db, org).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_token_deletes_no_credential() -> TestResult {
    // making or removing a credential takes a console session.
    let db = TestDb::new().await?;
    let (org, asha) = person(&db).await?;
    let spare = add(&db, org, asha, "passkey").await?;
    add(&db, org, asha, "passkey").await?;
    let mut tx = db.store.organization(org).await?;
    let refused = credential::delete(
        &mut tx,
        org,
        asha,
        Presented::Token(TokenId::from_uuid(Uuid::new_v4())),
        CredentialId::from_uuid(spare),
    )
    .await?;
    tx.commit().await?;
    assert_eq!(refused, Err(DeleteRefused::SessionRequired));
    assert_eq!(kinds(&db, org).await?.len(), 3, "nothing deleted");
    Ok(())
}

#[tokio::test]
async fn another_persons_or_an_unknown_credential_is_not_found() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha) = person(&db).await?;
    // Bo owns none of Asha's credentials.
    let bo = Uuid::new_v4();
    let password = password_id(&db, org).await?;
    add(&db, org, asha, "passkey").await?;
    assert_eq!(
        delete(&db, org, bo, password).await?,
        Err(DeleteRefused::NotFound),
        "not Bo's"
    );
    assert_eq!(
        delete(&db, org, asha, Uuid::new_v4()).await?,
        Err(DeleteRefused::NotFound)
    );
    assert_eq!(kinds(&db, org).await?.len(), 2);
    Ok(())
}
