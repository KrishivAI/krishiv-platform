// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! `install::mint_link`: the one live link of `platformd init`.

use std::error::Error;

use krishiv_platform_store::install::{LinkKind, init_identity, link_hash, mint_link};
use krishiv_platform_store::roles::Role;
use krishiv_platform_store::{CrossOrgTx, StoreError};
use krishiv_platform_testkit::TestDb;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

async fn redeem(db: &TestDb, secret: &str) -> Result<Option<String>, Box<dyn Error>> {
    // The setup request is public and runs as the application role, the one role the function is granted to.
    let mut app = db.connect(Role::App).await?;
    Ok(sqlx::query_scalar("SELECT setup_link_redeem($1)")
        .bind(link_hash(secret))
        .fetch_one(&mut app)
        .await?)
}

async fn live_links(tx: &mut CrossOrgTx) -> Result<i64, Box<dyn Error>> {
    // The cross-organization role reads `expires_at` only, which is enough to count the rows.
    Ok(
        sqlx::query_scalar("SELECT count(expires_at) FROM setup_links")
            .fetch_one(&mut **tx)
            .await?,
    )
}

#[tokio::test]
async fn a_second_init_voids_the_first_link_and_leaves_one() -> TestResult {
    let db = TestDb::new().await?;
    let mut tx = db.store.cross_organization().await?;
    let org = init_identity(&mut tx, Uuid::new_v4(), None, None)
        .await?
        .org_id;
    let first = mint_link(&mut tx, org, LinkKind::Setup).await?;
    tx.commit().await?;

    let mut tx = db.store.cross_organization().await?;
    let again = init_identity(&mut tx, Uuid::new_v4(), None, None)
        .await?
        .org_id;
    assert_eq!(again, org, "a second init keeps the organization id");
    let second = mint_link(&mut tx, again, LinkKind::Setup).await?;
    assert_eq!(live_links(&mut tx).await?, 1);
    tx.commit().await?;

    assert_ne!(first.secret, second.secret);
    assert_eq!(second.secret.len(), 43, "32 bytes in unpadded base64url");
    let lifetime = second.expires_at.as_second() - jiff::Timestamp::now().as_second();
    // A minute either side: the container's clock and this one may differ a little.
    assert!(
        (3_540..=3_660).contains(&lifetime),
        "expires in an hour, got {lifetime} s"
    );

    assert_eq!(
        redeem(&db, &first.secret).await?,
        None,
        "the voided link is dead"
    );
    assert_eq!(redeem(&db, &second.secret).await?.as_deref(), Some("setup"));
    assert_eq!(
        redeem(&db, &second.secret).await?,
        None,
        "a link works once"
    );
    Ok(())
}

#[tokio::test]
async fn setup_is_refused_once_the_organization_exists_and_recover_before() -> TestResult {
    let db = TestDb::new().await?;
    let mut tx = db.store.cross_organization().await?;
    let org = init_identity(&mut tx, Uuid::new_v4(), None, None)
        .await?
        .org_id;
    let kept = mint_link(&mut tx, org, LinkKind::Setup).await?;
    let early = mint_link(&mut tx, org, LinkKind::Recover).await;
    assert!(
        matches!(&early, Err(StoreError::Refused(m)) if m.contains("run it again without `--recover`")),
        "{early:?}"
    );
    drop(tx);

    let mut tx = db.store.cross_organization().await?;
    let kept_again = mint_link(&mut tx, org, LinkKind::Setup).await?;
    tx.commit().await?;
    // The organization's own transaction makes its row (the cross-organization role inserts nothing, XO1-2).
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'Acme', 'acme')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    let mut tx = db.store.cross_organization().await?;
    let late = mint_link(&mut tx, org, LinkKind::Setup).await;
    assert!(
        matches!(&late, Err(StoreError::Refused(m)) if m.contains("run it again with `--recover`")),
        "{late:?}"
    );
    drop(tx);
    assert_eq!(
        redeem(&db, &kept.secret).await?,
        None,
        "voided by the second run"
    );

    let mut tx = db.store.cross_organization().await?;
    assert_eq!(
        live_links(&mut tx).await?,
        1,
        "the refused run deleted nothing"
    );
    let recover = mint_link(&mut tx, org, LinkKind::Recover).await?;
    tx.commit().await?;
    assert_eq!(
        redeem(&db, &kept_again.secret).await?,
        None,
        "the recover run voided the setup link"
    );
    assert_eq!(
        redeem(&db, &recover.secret).await?.as_deref(),
        Some("recover")
    );
    Ok(())
}
