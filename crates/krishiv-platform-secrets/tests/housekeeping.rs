// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A pass of the rotations: what moves, what waits, and which failures somebody has to see.

mod common;

use common::{Fixture, SHARED, TestResult, read_with, root_ref};
use krishiv_platform_secrets::error::Level;
use krishiv_platform_secrets::housekeeping::Rotations;
use krishiv_platform_secrets::{Binding, SecretError, checked_roots, install_id};
use uuid::Uuid;

const G: &Binding = &Binding::Generic;
const NEXT: &str = "double:rk_next";

async fn age(f: &Fixture, org: Uuid, days: i32) -> TestResult {
    sqlx::query(
        "UPDATE org_keys SET created_at = now() - make_interval(days => $2) \
         WHERE org_id = $1 AND state = 'active'",
    )
    .bind(org)
    .bind(days)
    .execute(&mut f.admin().await?)
    .await?;
    Ok(())
}

#[tokio::test]
async fn a_key_past_its_age_is_replaced_emptied_and_retired_in_one_pass() -> TestResult {
    let f = Fixture::new().await?;
    let (old, young) = (f.place(None).await?, f.place(None).await?);
    // Two workspaces of one organization: each is its own batch.
    let second = f.place(Some(old.org)).await?;
    let one = f.create(old, G, "one").await?;
    let two = f.create(second, G, "two").await?;
    f.create(young, G, "young").await?;
    age(&f, old.org, 91).await?;
    age(&f, young.org, 89).await?;

    let mut rotations = Rotations::default();
    let pass = rotations.pass(&f.secrets, &[]).await;
    assert!(pass.failures.is_empty(), "{:?}", pass.failures);
    assert_eq!(
        (pass.replaced, pass.data_keys_moved, pass.retired),
        (1, 2, 1)
    );
    assert_eq!(f.org_key(old.org, 1).await?.0, "retired");
    assert_eq!(f.org_key(old.org, 2).await?.0, "active");
    assert_eq!(f.org_key(young.org, 1).await?.0, "active");
    assert_eq!(read_with(&f.fresh(), old, one).await?, "one");
    assert_eq!(read_with(&f.fresh(), second, two).await?, "two");

    let again = rotations.pass(&f.secrets, &[]).await;
    assert!(again.failures.is_empty(), "{:?}", again.failures);
    assert_eq!(
        (again.replaced, again.data_keys_moved, again.retired),
        (0, 0, 0)
    );
    Ok(())
}

#[tokio::test]
async fn an_old_root_is_done_once_every_organization_left_it() -> TestResult {
    let f = Fixture::new().await?;
    let (a, b) = (f.place(None).await?, f.place(None).await?);
    let of_a = f.create(a, G, "a").await?;
    f.create(b, G, "b").await?;
    let (old, next) = (root_ref(SHARED), root_ref(NEXT));
    f.secrets.check_roots(&[old.clone(), next]).await?;
    assert_eq!(checked_roots(&f.db.store).await?, [SHARED, NEXT]);
    f.root.set_current(a.org, NEXT);
    f.root.set_current(b.org, "double:rk_down");
    f.root.take_down("double:rk_down");

    // One organization's root does not answer: the other still moves, and the old root stays.
    let mut rotations = Rotations::default();
    let pass = rotations.pass(&f.secrets, std::slice::from_ref(&old)).await;
    assert_eq!(pass.root_moved, 1);
    assert!(pass.roots_done.is_empty());
    let failed: Vec<_> = pass.failures.iter().map(|f| f.organization).collect();
    assert_eq!(failed, [Some(b.org)]);
    assert!(pass.failures.iter().all(|f| f.is_alert()));

    f.root.set_current(b.org, NEXT);
    let pass = rotations.pass(&f.secrets, std::slice::from_ref(&old)).await;
    assert!(pass.failures.is_empty(), "{:?}", pass.failures);
    assert_eq!((pass.root_moved, &pass.roots_done), (1, &vec![old.clone()]));
    assert_eq!(checked_roots(&f.db.store).await?, [NEXT]);
    f.root.take_down(SHARED);
    assert_eq!(read_with(&f.fresh(), a, of_a).await?, "a");

    // Said once, not every hour.
    let pass = rotations.pass(&f.secrets, &[old]).await;
    assert!(pass.roots_done.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_workspace_that_mismatches_twice_in_a_row_is_an_alert() -> TestResult {
    let f = Fixture::new().await?;
    let (stuck, fine) = (f.place(None).await?, f.place(None).await?);
    let held = f.create(stuck, G, "held").await?;
    f.create(fine, G, "fine").await?;
    for at in [stuck, fine] {
        assert!(f.secrets.rotate_from(at.org, 1).await?);
    }
    // The update of this one row is lost, as when a policy or a trigger hides it.
    let mut admin = f.admin().await?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "CREATE FUNCTION lose() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NULL; END'; \
         CREATE TRIGGER lose BEFORE UPDATE ON secret_versions FOR EACH ROW \
         WHEN (OLD.secret_id = '{held}') EXECUTE FUNCTION lose()"
    )))
    .execute(&mut admin)
    .await?;

    let mut rotations = Rotations::default();
    for alert in [false, true] {
        let pass = rotations.pass(&f.secrets, &[]).await;
        let [failure] = pass.failures.as_slice() else {
            return Err(format!("{:?}", pass.failures).into());
        };
        assert_eq!(
            (failure.organization, failure.workspace),
            (Some(stuck.org), Some(stuck.ws))
        );
        assert_eq!((failure.from, failure.to), (Some(1), Some(2)));
        assert!(matches!(
            failure.error,
            SecretError::RewrapMismatch {
                read: 1,
                changed: 0,
                ..
            }
        ));
        assert_eq!((failure.repeated, failure.is_alert()), (alert, alert));
    }
    assert_eq!(f.org_key(fine.org, 1).await?.0, "retired");
    assert_eq!(f.org_key(stuck.org, 1).await?.0, "retiring");

    sqlx::raw_sql("DROP TRIGGER lose ON secret_versions")
        .execute(&mut admin)
        .await?;
    let pass = rotations.pass(&f.secrets, &[]).await;
    assert!(pass.failures.is_empty(), "{:?}", pass.failures);
    assert_eq!(f.org_key(stuck.org, 1).await?.0, "retired");
    Ok(())
}

#[tokio::test]
async fn a_data_key_that_does_not_open_is_left_behind_and_said_once() -> TestResult {
    let f = Fixture::new().await?;
    let at = f.place(None).await?;
    let mut secrets = Vec::new();
    for text in ["one", "two", "three"] {
        secrets.push((f.create(at, G, text).await?, text));
    }
    // The pass reads the versions in the order of their secrets: the broken one is in the middle.
    secrets.sort();
    let broken = secrets.remove(1).0;
    let mut admin = f.admin().await?;
    sqlx::query(
        "UPDATE secret_versions SET dk = set_byte(dk, 0, get_byte(dk, 0) # 1) WHERE secret_id = $1",
    )
    .bind(broken)
    .execute(&mut admin)
    .await?;
    assert!(f.secrets.rotate_from(at.org, 1).await?);

    let mut rotations = Rotations::default();
    let pass = rotations.pass(&f.secrets, &[]).await;
    assert_eq!(
        (pass.data_keys_moved, pass.left_behind, pass.retired),
        (2, 1, 0)
    );
    let [failure] = pass.failures.as_slice() else {
        return Err(format!("{:?}", pass.failures).into());
    };
    assert_eq!(
        (failure.organization, failure.workspace, failure.left),
        (Some(at.org), Some(at.ws), 1)
    );
    assert_eq!((failure.from, failure.to), (Some(1), Some(2)));
    assert!(failure.is_alert());
    assert!(matches!(
        failure.error,
        SecretError::Unreadable { subject, level: Level::DataKey, .. } if subject == broken
    ));
    for (secret, text) in &secrets {
        assert_eq!(f.wrapped_under(*secret).await?, 2);
        assert_eq!(read_with(&f.fresh(), at, *secret).await?, *text);
    }

    // The key stays for the row that needs it, and the row is not said again.
    let pass = rotations.pass(&f.secrets, &[]).await;
    assert!(pass.failures.is_empty(), "{:?}", pass.failures);
    assert_eq!((pass.data_keys_moved, pass.left_behind), (0, 1));
    assert_eq!(f.org_key(at.org, 1).await?.0, "retiring");
    assert_eq!(f.wrapped_under(broken).await?, 1);

    // Its owner writes a new value, or deletes it: nothing is left, and the key goes.
    sqlx::query("DELETE FROM secret_versions WHERE secret_id = $1")
        .bind(broken)
        .execute(&mut admin)
        .await?;
    let pass = rotations.pass(&f.secrets, &[]).await;
    assert!(pass.failures.is_empty(), "{:?}", pass.failures);
    assert_eq!((pass.left_behind, pass.retired), (0, 1));
    Ok(())
}

#[tokio::test]
async fn an_organization_key_that_does_not_open_does_not_hold_back_the_others() -> TestResult {
    let f = Fixture::new().await?;
    let at = f.place(None).await?;
    // Two workspaces under the key: it is one failure, not one for each.
    let second = f.place(Some(at.org)).await?;
    f.create(at, G, "under the first").await?;
    f.create(second, G, "under the first too").await?;
    assert!(f.secrets.rotate_from(at.org, 1).await?);
    let kept = f.create(at, G, "under the second").await?;
    sqlx::query(
        "UPDATE org_keys SET wrapped = set_byte(wrapped, octet_length(wrapped) - 1, \
         get_byte(wrapped, octet_length(wrapped) - 1) # 1) WHERE org_id = $1 AND version = 1",
    )
    .bind(at.org)
    .execute(&mut f.admin().await?)
    .await?;
    let old = root_ref(SHARED);
    f.secrets
        .check_roots(&[old.clone(), root_ref(NEXT)])
        .await?;
    f.root.set_current(at.org, NEXT);

    // A process that has not opened the first key before.
    let fresh = f.fresh();
    let mut rotations = Rotations::default();
    // Moving it to the new root is said once. That the secrets under it cannot move is said in every pass.
    for (moved, said) in [(1, 2), (0, 1)] {
        let pass = rotations.pass(&fresh, std::slice::from_ref(&old)).await;
        assert_eq!(pass.root_moved, moved);
        assert_eq!(pass.failures.len(), said, "{:?}", pass.failures);
        assert!(pass.failures.iter().all(|f| {
            (f.organization, f.workspace, f.from) == (Some(at.org), None, Some(1))
                && matches!(
                    f.error,
                    SecretError::Unreadable {
                        level: Level::OrganizationKey,
                        ..
                    }
                )
        }));
        assert!(
            pass.roots_done.is_empty(),
            "the old root is still needed to look into the key"
        );
    }
    f.root.take_down(SHARED);
    assert_eq!(read_with(&f.fresh(), at, kept).await?, "under the second");
    Ok(())
}

#[tokio::test]
async fn a_root_that_is_done_is_said_again_after_a_restart() -> TestResult {
    let f = Fixture::new().await?;
    let at = f.place(None).await?;
    f.create(at, G, "a").await?;
    let old = root_ref(SHARED);
    f.secrets
        .check_roots(&[old.clone(), root_ref(NEXT)])
        .await?;
    f.root.set_current(at.org, NEXT);
    // Each `Rotations` is one run of the process: the second starts with the old root's check already gone.
    for run in ["first", "second"] {
        let mut rotations = Rotations::default();
        let pass = rotations.pass(&f.secrets, std::slice::from_ref(&old)).await;
        assert_eq!(pass.roots_done, std::slice::from_ref(&old), "{run}");
        let pass = rotations.pass(&f.secrets, std::slice::from_ref(&old)).await;
        assert!(pass.roots_done.is_empty(), "{run}: said once");
    }
    Ok(())
}

#[tokio::test]
async fn the_install_id_is_there_before_the_install_has_an_organization() -> TestResult {
    let f = Fixture::new().await?;
    let id = install_id(&f.db.store).await?;
    assert_eq!(install_id(&f.db.store).await?, id);
    assert!(!id.is_nil());
    assert!(checked_roots(&f.db.store).await?.is_empty());
    Ok(())
}
