// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Organization keys that change while values are written and read, and root keys that change under them.

mod common;

use std::time::Duration;

use common::{Fixture, INSTALL, SHARED, TestResult, id, read_with, root_ref, value};
use krishiv_platform_secrets::{Batch, Binding, Purpose, SecretError, Secrets, insert_secret};
use krishiv_platform_store::roles::Role;
use krishiv_platform_store::{Store, StoreConfig, StoreError};
use uuid::Uuid;

/// Where a key is replaced before it wraps again.
const CEILING: i64 = 1 << 30;
const G: &Binding = &Binding::Generic;

async fn set_wraps(f: &Fixture, org: Uuid, wraps: i64) -> TestResult {
    sqlx::query("UPDATE org_keys SET wraps = $2 WHERE org_id = $1 AND state = 'active'")
        .bind(org)
        .bind(wraps)
        .execute(&mut f.admin().await?)
        .await?;
    Ok(())
}

async fn versions(f: &Fixture, org: Uuid) -> Result<i64, Box<dyn std::error::Error>> {
    Ok(
        sqlx::query_scalar("SELECT count(*) FROM org_keys WHERE org_id = $1")
            .bind(org)
            .fetch_one(&mut f.admin().await?)
            .await?,
    )
}

#[tokio::test]
async fn a_key_retires_once_every_workspace_is_moved() -> TestResult {
    let f = Fixture::new().await?;
    let one = f.place(None).await?;
    let two = f.place(Some(one.org)).await?;
    let mut made = Vec::new();
    for (at, text) in [(one, "a"), (one, "b"), (one, "c"), (two, "d")] {
        made.push((at, f.create(at, G, text).await?, text));
    }
    let s = &f.secrets;
    assert!(s.rotate_from(one.org, 1).await?);
    assert!(!s.rotate_from(one.org, 1).await?, "replaced already");
    assert!(!s.retire_key(one.org, 1).await?, "values are under it");
    assert!(!s.retire_key(one.org, 2).await?, "the active key");
    for (at, secret, text) in &made {
        assert_eq!(f.read(*at, *secret).await?, *text, "before the rewrap");
    }

    let mut both = vec![one.ws, two.ws];
    both.sort();
    assert_eq!(s.workspaces_under(one.org, 1).await?, both);
    let first = s.rewrap_batch(one.org, one.ws, 1, None, 2).await?;
    assert_eq!(first.moved, 2);
    let rest = s.rewrap_batch(one.org, one.ws, 1, first.last, 2).await?;
    assert_eq!(rest.moved, 1);
    let none = s.rewrap_batch(one.org, one.ws, 1, rest.last, 2).await?;
    assert_eq!(none, Batch::default());
    let (_, wraps, ..) = f.org_key(one.org, 2).await?;
    assert_eq!(wraps, 3, "one for each data key");
    assert_eq!(s.workspaces_under(one.org, 1).await?, [two.ws]);
    assert!(!s.retire_key(one.org, 1).await?, "the other workspace");
    assert_eq!(
        s.rewrap_batch(one.org, two.ws, 1, None, 100).await?.moved,
        1
    );
    assert_eq!(
        s.rewrap_batch(one.org, two.ws, 2, None, 100).await?,
        Batch::default(),
        "from the active key"
    );
    assert!(s.retire_key(one.org, 1).await?);
    let (state, _, _, has_key) = f.org_key(one.org, 1).await?;
    assert_eq!((state.as_str(), has_key), ("retired", false));
    for (at, secret, text) in &made {
        assert_eq!(f.read(*at, *secret).await?, *text, "after the rewrap");
        assert_eq!(read_with(&f.fresh(), *at, *secret).await?, *text);
        assert_eq!(f.wrapped_under(*secret).await?, 2);
    }
    Ok(())
}

#[tokio::test]
async fn a_write_under_a_replaced_key_starts_again() -> TestResult {
    let f = Fixture::new().await?;
    let at = f.place(None).await?;
    let before = f.secrets.ensure_active(at.org).await?;
    assert!(f.secrets.rotate_from(at.org, 1).await?);
    assert!(f.secrets.retire_key(at.org, 1).await?);
    assert!(f.create_under(at, &before, G, "late").await?.is_none());
    let secret = f.create(at, G, "again").await?;
    assert_eq!(f.wrapped_under(secret).await?, 2);
    assert_eq!(f.read(at, secret).await?, "again");
    Ok(())
}

#[tokio::test]
async fn a_rotation_waits_for_a_write_that_counted() -> TestResult {
    let f = Fixture::new().await?;
    let at = f.place(None).await?;
    let active = f.secrets.ensure_active(at.org).await?;
    let secret = Uuid::new_v4();
    let mut tx = f.db.store.workspace(at.org, at.ws).await?;
    f.object(&mut tx, at, secret).await?;
    assert!(insert_secret(&mut tx, &active, id(at, secret), G, &value("held")).await?);

    let mut rotating = Box::pin(f.secrets.rotate_from(at.org, 1));
    let early = tokio::time::timeout(Duration::from_millis(400), &mut rotating).await;
    assert!(early.is_err(), "the rotation did not wait");
    tx.commit().await?;
    assert!(rotating.await?);
    assert!(!f.secrets.retire_key(at.org, 1).await?, "the write's row");
    assert_eq!(f.read(at, secret).await?, "held");
    Ok(())
}

#[tokio::test]
async fn a_key_at_its_ceiling_is_replaced_once() -> TestResult {
    let f = Fixture::new().await?;
    let at = f.place(None).await?;
    f.secrets.ensure_active(at.org).await?;
    set_wraps(&f, at.org, CEILING - 1).await?;
    let last = f.create(at, G, "last").await?;
    assert_eq!(f.wrapped_under(last).await?, 1);
    let (a, b) = tokio::join!(f.create(at, G, "a"), f.create(at, G, "b"));
    for (secret, text) in [(a?, "a"), (b?, "b")] {
        assert_eq!(f.wrapped_under(secret).await?, 2);
        assert_eq!(f.read(at, secret).await?, text);
    }
    assert_eq!(versions(&f, at.org).await?, 2, "one rotation");

    // A rewrap counts as well: the key at its ceiling makes way first.
    set_wraps(&f, at.org, CEILING).await?;
    assert_eq!(
        f.secrets
            .rewrap_batch(at.org, at.ws, 1, None, 10)
            .await?
            .moved,
        1
    );
    assert_eq!(f.wrapped_under(last).await?, 3);
    Ok(())
}

#[tokio::test]
async fn a_rewrap_across_a_second_rotation_ends_under_the_newest_key() -> TestResult {
    let f = Fixture::new().await?;
    let at = f.place(None).await?;
    let secret = f.create(at, G, "v").await?;
    assert!(f.secrets.rotate_from(at.org, 1).await?);
    let worker = f.fresh();
    // The first unwrap is the active key's; the old one's comes after the rows are read.
    let gate = f.root.pause_after(1);
    let (moved, rotated) = tokio::join!(worker.rewrap_batch(at.org, at.ws, 1, None, 10), async {
        gate.reached.notified().await;
        let rotated = f.secrets.rotate_from(at.org, 2).await;
        gate.go.notify_one();
        rotated
    });
    assert!(rotated?);
    assert_eq!(moved?.moved, 1);
    assert_eq!(f.wrapped_under(secret).await?, 3);
    assert_eq!(f.org_key(at.org, 2).await?.1, 0, "the dropped wraps");
    assert_eq!(f.read(at, secret).await?, "v");
    Ok(())
}

#[tokio::test]
async fn a_row_deleted_during_a_rewrap_changes_nothing() -> TestResult {
    let f = Fixture::new().await?;
    let at = f.place(None).await?;
    let kept = f.create(at, G, "kept").await?;
    let gone = f.create(at, G, "gone").await?;
    assert!(f.secrets.rotate_from(at.org, 1).await?);
    let mut admin = f.admin().await?;
    let worker = f.fresh();
    let gate = f.root.pause_after(1);
    let (moved, deleted) = tokio::join!(worker.rewrap_batch(at.org, at.ws, 1, None, 10), async {
        gate.reached.notified().await;
        let deleted = sqlx::query("DELETE FROM secret_versions WHERE secret_id = $1")
            .bind(gone)
            .execute(&mut admin)
            .await;
        gate.go.notify_one();
        deleted
    });
    assert_eq!(deleted?.rows_affected(), 1);
    assert!(matches!(
        moved,
        Err(SecretError::RewrapMismatch { organization, read: 2, changed: 1 }) if organization == at.org
    ));
    assert_eq!(f.org_key(at.org, 2).await?.1, 0, "the count went back");
    assert_eq!(f.wrapped_under(kept).await?, 1);
    assert!(!f.secrets.retire_key(at.org, 1).await?);
    assert_eq!(
        worker.rewrap_batch(at.org, at.ws, 1, None, 10).await?.moved,
        1,
        "the next pass"
    );
    assert!(f.secrets.retire_key(at.org, 1).await?);
    assert_eq!(f.read(at, kept).await?, "kept");
    Ok(())
}

#[tokio::test]
async fn a_key_that_sealed_never_retires() -> TestResult {
    let f = Fixture::new().await?;
    let at = f.place(None).await?;
    let (one, two) = (Uuid::new_v4(), Uuid::new_v4());
    let fields: [&[u8]; 3] = [one.as_bytes(), two.as_bytes(), b"totp"];
    let purpose = Purpose::IdentityTotp;
    let sealed = f
        .secrets
        .seal(at.org, purpose, &fields, &value("seed"))
        .await?;
    let (_, wraps, seals, _) = f.org_key(at.org, 1).await?;
    assert_eq!((wraps, seals), (1, 1));
    assert!(f.secrets.rotate_from(at.org, 1).await?);
    assert!(
        !f.secrets.retire_key(at.org, 1).await?,
        "a sealed value names it"
    );
    assert_eq!(f.org_key(at.org, 1).await?.0, "retiring");

    // Its root can change under it.
    f.root.set_current(at.org, "double:rk_next");
    assert_eq!(f.secrets.rewrap_organization_keys(at.org).await?.moved, 2);
    let opened = f.fresh().open(at.org, purpose, &fields, &sealed).await?;
    assert_eq!(opened.expose(), b"seed");
    Ok(())
}

#[tokio::test]
async fn a_seal_whose_key_is_replaced_goes_under_the_next() -> TestResult {
    let f = Fixture::new().await?;
    let at = f.place(None).await?;
    f.secrets.ensure_active(at.org).await?;
    let sealer = f.fresh();
    let one = Uuid::new_v4();
    let fields: [&[u8]; 3] = [one.as_bytes(), one.as_bytes(), b"totp"];
    let text = value("seed");
    let gate = f.root.pause_after(0);
    let (sealed, rotated) = tokio::join!(
        sealer.seal(at.org, Purpose::IdentityTotp, &fields, &text),
        async {
            gate.reached.notified().await;
            let rotated = f.secrets.rotate_from(at.org, 1).await;
            gate.go.notify_one();
            rotated
        }
    );
    assert!(rotated?);
    assert_eq!(sealed?.org_key_version(), 2);
    assert_eq!(f.org_key(at.org, 1).await?.2, 0, "nothing sealed under it");
    assert_eq!(f.org_key(at.org, 2).await?.2, 1);
    assert!(f.secrets.retire_key(at.org, 1).await?);
    Ok(())
}

#[tokio::test]
async fn a_root_goes_once_no_key_is_under_it() -> TestResult {
    let f = Fixture::new().await?;
    let (a, b) = (f.place(None).await?, f.place(None).await?);
    let of_a = f.create(a, G, "a").await?;
    let of_b = f.create(b, G, "b").await?;
    let (old, next) = (root_ref(SHARED), root_ref("double:rk_next"));
    let s = &f.secrets;
    s.check_roots(&[old.clone(), next.clone()]).await?;
    let mut both = vec![a.org, b.org];
    both.sort();
    assert_eq!(s.organizations_under(&old).await?, both);
    f.root.set_current(a.org, "double:rk_next");
    f.root.set_current(b.org, "double:rk_next");
    assert_eq!(s.rewrap_organization_keys(a.org).await?.moved, 1);
    assert_eq!(s.rewrap_organization_keys(a.org).await?.moved, 0);
    assert!(!s.forget_root(&old).await?, "the other organization's key");
    assert_eq!(s.rewrap_organization_keys(b.org).await?.moved, 1);
    assert!(s.organizations_under(&old).await?.is_empty());
    assert!(s.forget_root(&old).await?);
    assert!(!s.forget_root(&old).await?);

    f.root.take_down(SHARED);
    s.check_roots(std::slice::from_ref(&next)).await?;
    assert_eq!(read_with(&f.fresh(), a, of_a).await?, "a");
    assert_eq!(read_with(&f.fresh(), b, of_b).await?, "b");
    Ok(())
}

#[tokio::test]
async fn a_sealed_value_outlives_the_rollback_of_its_caller() -> TestResult {
    let f = Fixture::new().await?;
    let at = f.place(None).await?;
    let one = Uuid::new_v4();
    let fields: [&[u8]; 3] = [one.as_bytes(), one.as_bytes(), b"totp"];
    let purpose = Purpose::IdentityTotp;
    let sealed = f
        .secrets
        .seal(at.org, purpose, &fields, &value("seed"))
        .await?;
    let mut tx = f.db.store.workspace(at.org, at.ws).await?;
    f.object(&mut tx, at, Uuid::new_v4()).await?;
    tx.rollback().await?;
    // The caller still holds the bytes and may store them later: their key stays counted.
    assert_eq!(f.org_key(at.org, 1).await?.2, 1);
    assert!(f.secrets.rotate_from(at.org, 1).await?);
    assert!(!f.secrets.retire_key(at.org, 1).await?);
    let opened = f.fresh().open(at.org, purpose, &fields, &sealed).await?;
    assert_eq!(opened.expose(), b"seed");
    Ok(())
}

#[tokio::test]
async fn a_seal_takes_one_connection_of_its_own() -> TestResult {
    let f = Fixture::new().await?;
    let at = f.place(None).await?;
    let store = Store::connect_lazy(&StoreConfig {
        app: f.db.options(Role::App),
        cross_org: f.db.options(Role::CrossOrg),
        position: f.db.options(Role::Position),
        housekeeping: f.db.options(Role::Housekeeping),
        app_max_connections: 1,
        cross_org_max_connections: 1,
        acquire_timeout: Duration::from_secs(1),
    });
    let secrets = Secrets::new(f.root.clone(), INSTALL, store.clone());
    let one = Uuid::new_v4();
    let fields: [&[u8]; 3] = [one.as_bytes(), one.as_bytes(), b"totp"];
    let text = value("seed");
    let purpose = Purpose::IdentityTotp;
    secrets.seal(at.org, purpose, &fields, &text).await?;

    // Inside a caller's transaction it would need a second one: it fails in the timeout and does not hang.
    let tx = store.workspace(at.org, at.ws).await?;
    let inside = secrets.seal(at.org, purpose, &fields, &text).await;
    assert!(matches!(
        inside,
        Err(SecretError::Store(StoreError::Database(
            sqlx::Error::PoolTimedOut
        )))
    ));
    tx.rollback().await?;
    secrets.seal(at.org, purpose, &fields, &text).await?;
    assert_eq!(f.org_key(at.org, 1).await?.2, 2);
    Ok(())
}
