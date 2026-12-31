// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Secrets as their callers use them: written, read, rotated, refused, and never logged.

mod common;

use std::fmt::{Debug, Write as _};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use common::{Fixture, SHARED, TestResult, id, read_with, value};
use krishiv_platform_secrets::{
    Binding, MAX_VALUE_LEN, Purpose, SecretError, SecretValue, insert_waiting_version,
};
use tracing::field::{Field, Visit};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt as _};
use uuid::Uuid;

const G: &Binding = &Binding::Generic;

#[tokio::test]
async fn a_secret_reads_back_its_newest_value() -> TestResult {
    let f = Fixture::new().await?;
    let at = f.place(None).await?;
    let secret = f.create(at, G, "one").await?;
    assert_eq!(f.read(at, secret).await?, "one");
    assert_eq!(f.rotate(at, secret, G, "two").await?, 2);
    assert_eq!(f.rotate(at, secret, G, "three").await?, 3);
    assert_eq!(f.read(at, secret).await?, "three");
    let (state, wraps, seals, has_key) = f.org_key(at.org, 1).await?;
    assert_eq!(
        (state.as_str(), wraps, seals, has_key),
        ("active", 3, 0, true)
    );
    Ok(())
}

#[tokio::test]
async fn a_secret_is_found_in_its_own_workspace_only() -> TestResult {
    let f = Fixture::new().await?;
    let at = f.place(None).await?;
    let secret = f.create(at, G, "v").await?;
    for other in [f.place(Some(at.org)).await?, f.place(None).await?] {
        assert!(matches!(
            f.read(other, secret).await,
            Err(SecretError::NotFound(id)) if id == secret
        ));
    }
    let none = Uuid::new_v4();
    assert!(matches!(f.read(at, none).await, Err(SecretError::NotFound(id)) if id == none));
    Ok(())
}

#[tokio::test]
async fn values_have_a_length() -> TestResult {
    let f = Fixture::new().await?;
    let at = f.place(None).await?;
    let longest = "x".repeat(MAX_VALUE_LEN);
    let secret = f.create(at, G, &longest).await?;
    assert_eq!(f.read(at, secret).await?, longest);
    for text in [String::new(), "x".repeat(MAX_VALUE_LEN + 1)] {
        let refused = f.create(at, G, &text).await;
        assert!(refused.is_err(), "{} bytes", text.len());
    }
    Ok(())
}

#[tokio::test]
async fn the_first_writers_of_an_organization_share_one_key() -> TestResult {
    let f = Fixture::new().await?;
    let at = f.place(None).await?;
    let (one, two) = (f.fresh(), f.fresh());
    let (a, b) = tokio::join!(one.ensure_active(at.org), two.ensure_active(at.org));
    let (a, b) = (a?, b?);
    let of_a = f.create_under(at, &a, G, "a").await?.ok_or("replaced")?;
    let of_b = f.create_under(at, &b, G, "b").await?.ok_or("replaced")?;
    assert_eq!(f.read(at, of_a).await?, "a");
    assert_eq!(f.read(at, of_b).await?, "b");
    assert_eq!(f.org_key(at.org, 1).await?.1, 2);
    Ok(())
}

#[tokio::test]
async fn one_organizations_refused_root_leaves_the_others() -> TestResult {
    let f = Fixture::new().await?;
    let (a, b) = (f.place(None).await?, f.place(None).await?);
    f.root.set_current(a.org, "double:rk_of_a");
    let of_a = f.create(a, G, "a").await?;
    let of_b = f.create(b, G, "b").await?;
    f.root.refuse("double:rk_of_a");
    let refused = read_with(&f.fresh(), a, of_a).await;
    assert!(matches!(&refused, Err(SecretError::KeyRefused(org)) if *org == a.org));
    if let Err(e) = refused {
        assert!(
            e.to_string().starts_with("KRISHIV_SECRET_KEY_REFUSED"),
            "{e}"
        );
    }
    assert_eq!(read_with(&f.fresh(), b, of_b).await?, "b");
    Ok(())
}

#[tokio::test]
async fn a_root_switched_off_stops_reads_when_the_cache_ends() -> TestResult {
    let f = Fixture::new().await?;
    let at = f.place(None).await?;
    let secret = f.create(at, G, "v").await?;
    let kept = f.fresh();
    let short = f.fresh().with_cache_ttl(Duration::from_millis(50));
    assert_eq!(read_with(&kept, at, secret).await?, "v");
    assert_eq!(read_with(&short, at, secret).await?, "v");
    f.root.refuse(SHARED);
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(read_with(&kept, at, secret).await?, "v", "still in memory");
    let off = read_with(&short, at, secret).await;
    assert!(matches!(off, Err(SecretError::KeyRefused(org)) if org == at.org));
    f.root.restore(SHARED);
    assert_eq!(read_with(&short, at, secret).await?, "v");
    f.root.take_down(SHARED);
    tokio::time::sleep(Duration::from_millis(80)).await;
    let down = read_with(&short, at, secret).await;
    assert!(matches!(down, Err(SecretError::KeyUnavailable(org)) if org == at.org));
    Ok(())
}

/// Every field of every event and span, as text.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<String>>);

impl Visit for Log {
    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        let mut text = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let _written = writeln!(text, "{field}={value:?}");
    }
}

impl<S: tracing::Subscriber> Layer<S> for Log {
    fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
        event.record(&mut self.clone());
    }

    fn on_new_span(
        &self,
        attributes: &tracing::span::Attributes<'_>,
        _: &tracing::span::Id,
        _: Context<'_, S>,
    ) {
        attributes.record(&mut self.clone());
    }
}

#[tokio::test]
async fn no_value_is_logged_or_shown_in_an_error() -> TestResult {
    const MARK: &str = "hunter2-do-not-print";
    let log = Log::default();
    let _on = tracing::subscriber::set_default(tracing_subscriber::registry().with(log.clone()));
    let f = Fixture::new().await?;
    let at = f.place(None).await?;
    let secret = f.create(at, G, MARK).await?;
    f.rotate(at, secret, G, MARK).await?;
    f.read(at, secret).await?;
    let one = Uuid::new_v4();
    let fields: [&[u8]; 3] = [one.as_bytes(), one.as_bytes(), b"totp"];
    let totp = Purpose::IdentityTotp;
    let sealed = f.secrets.seal(at.org, totp, &fields, &value(MARK)).await?;
    f.secrets.open(at.org, totp, &fields, &sealed).await?;

    let mut shown = String::new();
    let mut fail = |what: &str, got: Result<SecretValue, SecretError>| {
        assert!(got.is_err(), "{what} opened");
        if let Err(e) = got {
            let _written = writeln!(shown, "{e} {e:?}");
        }
    };
    let elsewhere: [&[u8]; 3] = [one.as_bytes(), at.org.as_bytes(), b"totp"];
    fail(
        "sealed",
        f.secrets.open(at.org, totp, &elsewhere, &sealed).await,
    );
    sqlx::query("UPDATE secret_versions SET ct = set_byte(ct, 0, get_byte(ct, 0) # 1)")
        .execute(&mut f.admin().await?)
        .await?;
    fail("edited", f.secrets.resolve(at.org, at.ws, secret, G).await);
    f.root.refuse(SHARED);
    fail("refused", f.fresh().resolve(at.org, at.ws, secret, G).await);

    let logged = log.0.lock().unwrap_or_else(PoisonError::into_inner).clone();
    assert!(
        logged.contains("KRISHIV_SECRET_UNREADABLE"),
        "the log was caught"
    );
    let bytes = format!("{:?}", MARK.as_bytes());
    for text in [&logged, &shown] {
        assert!(!text.contains(MARK), "{text}");
        assert!(!text.contains(bytes.trim_matches(['[', ']'])), "{text}");
    }
    Ok(())
}

#[tokio::test]
async fn a_version_reads_back_only_while_it_is_the_newest() -> TestResult {
    let f = Fixture::new().await?;
    let at = f.place(None).await?;
    let secret = f.create(at, G, "one").await?;
    let read = async |org, ws, version| {
        let value = f
            .secrets
            .resolve_version(org, ws, secret, version, G)
            .await?;
        Ok::<_, SecretError>(String::from_utf8_lossy(value.expose()).into_owned())
    };
    assert_eq!(read(at.org, at.ws, 1).await?, "one");
    assert_eq!(f.rotate(at, secret, G, "two").await?, 2);
    for version in [0, 1, 3] {
        assert!(
            matches!(
                read(at.org, at.ws, version).await,
                Err(SecretError::NotFound(_))
            ),
            "{version}"
        );
    }
    assert_eq!(read(at.org, at.ws, 2).await?, "two");
    let elsewhere = read(at.org, Uuid::new_v4(), 2).await;
    assert!(matches!(elsewhere, Err(SecretError::NotFound(_))));
    Ok(())
}

#[tokio::test]
async fn a_waiting_version_changes_no_read_and_a_rotation_removes_it() -> TestResult {
    let f = Fixture::new().await?;
    let at = f.place(None).await?;
    let secret = f.create(at, G, "one").await?;
    let wait = async |text| {
        let active = f.secrets.ensure_active(at.org).await?;
        let mut tx = f.db.store.workspace(at.org, at.ws).await?;
        let version =
            insert_waiting_version(&mut tx, &active, id(at, secret), G, &value(text)).await?;
        tx.commit().await?;
        version.ok_or_else(|| Box::<dyn std::error::Error>::from("the key was replaced"))
    };
    let read = async |version| {
        let value = f
            .secrets
            .resolve_version(at.org, at.ws, secret, version, G)
            .await?;
        Ok::<_, SecretError>(String::from_utf8_lossy(value.expose()).into_owned())
    };
    assert_eq!(wait("two").await?, 2);
    assert_eq!(f.read(at, secret).await?, "one");
    assert_eq!(read(1).await?, "one");
    assert_eq!(read(2).await?, "two");
    // Its data key counts as any other's.
    assert_eq!(f.org_key(at.org, 1).await?.1, 2);

    // The rotation has a number of its own, so work with the waiting version cannot get its value.
    assert_eq!(f.rotate(at, secret, G, "three").await?, 3);
    assert_eq!(f.read(at, secret).await?, "three");
    for gone in [1, 2] {
        assert!(matches!(read(gone).await, Err(SecretError::NotFound(_))));
    }
    assert_eq!(wait("four").await?, 4);
    assert_eq!(f.read(at, secret).await?, "three");
    // One that is deleted unused leaves its number taken: the next value is not what the first reader asked for.
    let mut admin = f.db.connect_admin().await?;
    sqlx::query("DELETE FROM secret_versions WHERE secret_id = $1 AND version = 4")
        .bind(secret)
        .execute(&mut admin)
        .await?;
    assert_eq!(wait("five").await?, 5);
    assert!(matches!(read(4).await, Err(SecretError::NotFound(_))));
    Ok(())
}

#[tokio::test]
async fn a_waiting_version_needs_its_secret_and_a_value() -> TestResult {
    let f = Fixture::new().await?;
    let at = f.place(None).await?;
    let secret = f.create(at, G, "one").await?;
    let active = f.secrets.ensure_active(at.org).await?;
    let mut tx = f.db.store.workspace(at.org, at.ws).await?;
    let none = Uuid::new_v4();
    let gone = insert_waiting_version(&mut tx, &active, id(at, none), G, &value("two")).await;
    assert!(matches!(gone, Err(SecretError::NotFound(id)) if id == none));
    let empty = insert_waiting_version(&mut tx, &active, id(at, secret), G, &value("")).await;
    assert!(matches!(empty, Err(SecretError::EmptyValue)));
    Ok(())
}
