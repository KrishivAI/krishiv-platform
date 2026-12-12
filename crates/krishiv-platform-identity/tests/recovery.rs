// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The ten recovery codes against a migrated database: stored one row each by hash, each works once, a new set
//! voids the old; and the security page's list of a person's credentials (`GET /api/v1/me/credentials`), where the
//! set is one item. Needs `KRISHIV_PLATFORM_TEST_DATABASE_URL`.

use std::error::Error;

use krishiv_platform_identity::credential;
use krishiv_platform_identity::credential::recovery::{self, COUNT};
use krishiv_platform_identity::me::CredentialKind;
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_testkit::TestDb;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// An organization and its first person, made by the setup link.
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

#[tokio::test]
async fn each_code_works_once_for_its_person_only() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha) = person(&db).await?;

    let mut tx = db.store.organization(org).await?;
    let codes = recovery::replace(&mut tx, org, asha).await?;
    assert_eq!(codes.len(), COUNT);
    assert_eq!(recovery::remaining(&mut tx, org, asha).await?, 10);
    // Stored by hash: no row holds a code's text.
    let clear: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM credentials WHERE kind = 'recovery' AND position(convert_to($1, 'UTF8') in secret) > 0",
    )
    .bind(codes[0].expose())
    .fetch_one(&mut *tx)
    .await?;
    assert_eq!(clear, 0);
    tx.commit().await?;

    let mut tx = db.store.organization(org).await?;
    let other = Uuid::new_v4();
    assert!(!recovery::redeem(&mut tx, org, other, codes[0].expose()).await?);
    assert!(!recovery::redeem(&mut tx, org, asha, "123456").await?);
    assert!(!recovery::redeem(&mut tx, org, asha, "aaaa-aaaa-aaaa-aaaa").await?);
    let typed = codes[0].expose().to_uppercase().replace('-', " ");
    assert!(recovery::redeem(&mut tx, org, asha, &typed).await?);
    assert!(!recovery::redeem(&mut tx, org, asha, codes[0].expose()).await?);
    assert_eq!(recovery::remaining(&mut tx, org, asha).await?, 9);
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn a_new_set_voids_the_old_one() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha) = person(&db).await?;

    let mut tx = db.store.organization(org).await?;
    let old = recovery::replace(&mut tx, org, asha).await?;
    assert!(recovery::redeem(&mut tx, org, asha, old[1].expose()).await?);
    let new = recovery::replace(&mut tx, org, asha).await?;
    assert_eq!(recovery::remaining(&mut tx, org, asha).await?, 10);
    assert!(!recovery::redeem(&mut tx, org, asha, old[2].expose()).await?);
    assert!(recovery::redeem(&mut tx, org, asha, new[2].expose()).await?);
    // The password row is untouched.
    let passwords: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM credentials WHERE principal_id = $1 AND kind = 'password'",
    )
    .bind(asha)
    .fetch_one(&mut *tx)
    .await?;
    assert_eq!(passwords, 1);
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn the_security_page_lists_each_kind_once_and_no_secret() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha) = person(&db).await?;

    // Before any recovery code: the setup's password only.
    let mut tx = db.store.organization(org).await?;
    let listed = credential::list(&mut tx, org, asha).await?;
    let kinds: Vec<CredentialKind> = listed.items.iter().map(|c| c.kind).collect();
    assert_eq!(kinds, [CredentialKind::Password]);
    assert_eq!(listed.items[0].remaining, None);
    assert_eq!(listed.items[0].last_used_at, None);

    // Inserted in the reverse of the list's order, to show the order is the kind's.
    let codes = recovery::replace(&mut tx, org, asha).await?;
    sqlx::query(
        "INSERT INTO credentials (org_id, id, principal_id, kind, secret, last_used_at) \
         VALUES ($1, gen_random_uuid(), $2, 'totp', '\\x00', '2026-12-01 10:00:00+00')",
    )
    .bind(org)
    .bind(asha)
    .execute(&mut *tx)
    .await?;
    for (name, credential_id, later) in [
        ("Laptop", b"\x01".as_slice(), 1.0_f64),
        ("Phone", b"\x02".as_slice(), 2.0),
    ] {
        sqlx::query(
            "INSERT INTO credentials (org_id, id, principal_id, kind, secret, credential_id, name, created_at) \
             VALUES ($1, gen_random_uuid(), $2, 'passkey', '\\x00', $3, $4, now() + make_interval(secs => $5))",
        )
        .bind(org)
        .bind(asha)
        .bind(credential_id)
        .bind(name)
        .bind(later)
        .execute(&mut *tx)
        .await?;
    }
    assert!(recovery::redeem(&mut tx, org, asha, codes[0].expose()).await?);
    tx.commit().await?;

    // Another person's credentials are not listed.
    let mut tx = db.store.organization(org).await?;
    let ravi = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key, state) \
         VALUES ($1, $2, 'person', 'Ravi', 'ravi', 'ravi@example.com', 'ravi@example.com', 'active')",
    )
    .bind(org)
    .bind(ravi)
    .execute(&mut *tx)
    .await?;
    recovery::replace(&mut tx, org, ravi).await?;

    let listed = credential::list(&mut tx, org, asha).await?;
    let kinds: Vec<CredentialKind> = listed.items.iter().map(|c| c.kind).collect();
    assert_eq!(
        kinds,
        [
            CredentialKind::Password,
            CredentialKind::Passkey,
            CredentialKind::Passkey,
            CredentialKind::Totp,
            CredentialKind::Recovery,
        ]
    );
    let names: Vec<Option<&str>> = listed.items.iter().map(|c| c.name.as_deref()).collect();
    assert_eq!(names, [None, Some("Laptop"), Some("Phone"), None, None]);
    let recovery_item = &listed.items[4];
    assert_eq!(recovery_item.remaining, Some(9));
    assert!(recovery_item.id.to_string().starts_with("cred_"));
    assert_eq!(
        listed.items[3].last_used_at.as_deref(),
        Some("2026-12-01T10:00:00.000000Z")
    );
    // Nothing secret in the answer.
    let json = serde_json::to_string(&listed)?;
    assert!(!json.contains("secret") && !json.contains("argon2"));

    // Every code used: no recovery item.
    for code in &codes[1..] {
        assert!(recovery::redeem(&mut tx, org, asha, code.expose()).await?);
    }
    let listed = credential::list(&mut tx, org, asha).await?;
    assert!(
        listed
            .items
            .iter()
            .all(|c| c.kind != CredentialKind::Recovery)
    );
    tx.commit().await?;
    Ok(())
}
