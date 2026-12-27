// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Rows and sealed values that somebody with the database moved or edited: none opens, none gives a value.

mod common;

use common::{Fixture, INSTALL, OPAQUE_LEN, Place, Root, TestResult, value};
use krishiv_platform_secrets::error::Level;
use krishiv_platform_secrets::{Binding, Purpose, Sealed, SecretError, Secrets};
use uuid::Uuid;

/// What a version keeps of its value: the data key's nonce and wrap, the value's nonce and ciphertext.
type Parts = (Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>);

async fn parts(f: &Fixture, secret: Uuid) -> Result<Parts, Box<dyn std::error::Error>> {
    Ok(sqlx::query_as(
        "SELECT dk_nonce, dk, value_nonce, ct FROM secret_versions WHERE secret_id = $1 ORDER BY version DESC LIMIT 1",
    )
    .bind(secret)
    .fetch_one(&mut f.admin().await?)
    .await?)
}

async fn plant(f: &Fixture, secret: Uuid, parts: &Parts) -> TestResult {
    let done = sqlx::query(
        "UPDATE secret_versions SET dk_nonce = $2, dk = $3, value_nonce = $4, ct = $5 WHERE secret_id = $1",
    )
    .bind(secret)
    .bind(&parts.0)
    .bind(&parts.1)
    .bind(&parts.2)
    .bind(&parts.3)
    .execute(&mut f.admin().await?)
    .await?;
    assert_eq!(done.rows_affected(), 1);
    Ok(())
}

#[track_caller]
fn assert_unreadable<T>(what: &str, got: Result<T, SecretError>, at: Level) {
    match got {
        Ok(_) => assert!(false_(), "{what}: a value came back"),
        Err(e @ SecretError::Unreadable { .. }) => {
            assert!(
                e.to_string().starts_with("KRISHIV_SECRET_UNREADABLE"),
                "{what}: {e}"
            );
            let SecretError::Unreadable { level, .. } = e else {
                return;
            };
            assert_eq!(level.to_string(), at.to_string(), "{what}");
        }
        Err(e) => assert!(false_(), "{what}: {e}"),
    }
}

/// A `false` the compiler does not see as a constant.
fn false_() -> bool {
    std::hint::black_box(false)
}

#[tokio::test]
async fn a_value_moved_to_another_place_does_not_open() -> TestResult {
    let f = Fixture::new().await?;
    let here = f.place(None).await?;
    let beside = f.place(Some(here.org)).await?;
    let away = f.place(None).await?;
    let from = f.create(here, &Binding::Generic, "the value").await?;
    let taken = parts(&f, from).await?;
    for (what, at) in [
        ("another secret", here),
        ("another workspace", beside),
        ("another organization", away),
    ] {
        let to = f.create(at, &Binding::Generic, "its own").await?;
        let own = parts(&f, to).await?;
        let value_only = (own.0, own.1, taken.2.clone(), taken.3.clone());
        plant(&f, to, &value_only).await?;
        assert_unreadable(what, f.read(at, to).await, Level::Value);
        plant(&f, to, &taken).await?;
        assert_unreadable(what, f.read(at, to).await, Level::DataKey);
    }
    assert_eq!(f.read(here, from).await?, "the value");

    f.rotate(here, from, &Binding::Generic, "the next").await?;
    let own = parts(&f, from).await?;
    plant(&f, from, &(own.0, own.1, taken.2.clone(), taken.3.clone())).await?;
    assert_unreadable("another version", f.read(here, from).await, Level::Value);
    plant(&f, from, &taken).await?;
    assert_unreadable("another version", f.read(here, from).await, Level::DataKey);
    Ok(())
}

#[tokio::test]
async fn swapped_data_keys_do_not_open() -> TestResult {
    let f = Fixture::new().await?;
    let at = f.place(None).await?;
    let a = f.create(at, &Binding::Generic, "a").await?;
    let b = f.create(at, &Binding::Generic, "b").await?;
    let (of_a, of_b) = (parts(&f, a).await?, parts(&f, b).await?);
    plant(
        &f,
        a,
        &(
            of_b.0.clone(),
            of_b.1.clone(),
            of_a.2.clone(),
            of_a.3.clone(),
        ),
    )
    .await?;
    plant(
        &f,
        b,
        &(
            of_a.0.clone(),
            of_a.1.clone(),
            of_b.2.clone(),
            of_b.3.clone(),
        ),
    )
    .await?;
    assert_unreadable("a", f.read(at, a).await, Level::DataKey);
    assert_unreadable("b", f.read(at, b).await, Level::DataKey);
    Ok(())
}

#[tokio::test]
async fn a_data_key_said_to_be_under_another_organization_key_does_not_open() -> TestResult {
    let f = Fixture::new().await?;
    let at = f.place(None).await?;
    let secret = f.create(at, &Binding::Generic, "v").await?;
    assert!(f.secrets.rotate_from(at.org, 1).await?);
    sqlx::query("UPDATE secret_versions SET org_key_version = 2 WHERE secret_id = $1")
        .bind(secret)
        .execute(&mut f.admin().await?)
        .await?;
    assert_unreadable("version 2", f.read(at, secret).await, Level::DataKey);
    Ok(())
}

#[tokio::test]
async fn an_edited_host_or_kind_does_not_open() -> TestResult {
    let f = Fixture::new().await?;
    let at = f.place(None).await?;
    let git = |host: &str| Binding::GitCredential { host: host.into() };
    let secret = f.create(at, &git("git.example.com"), "token").await?;
    let read = async |binding: Binding| {
        f.fresh()
            .resolve(at.org, at.ws, secret, &binding)
            .await
            .map(drop)
    };
    read(git("git.example.com")).await?;
    assert!(matches!(
        read(git("evil.example.com")).await,
        Err(SecretError::HostMismatch(id)) if id == secret
    ));
    assert!(matches!(
        read(Binding::Generic).await,
        Err(SecretError::KindMismatch(id)) if id == secret
    ));

    sqlx::query("UPDATE secret_versions SET host = 'evil.example.com' WHERE secret_id = $1")
        .bind(secret)
        .execute(&mut f.admin().await?)
        .await?;
    assert_unreadable("host", read(git("evil.example.com")).await, Level::Value);
    sqlx::query("UPDATE secret_versions SET kind = 'generic', host = NULL WHERE secret_id = $1")
        .bind(secret)
        .execute(&mut f.admin().await?)
        .await?;
    assert_unreadable("kind", read(Binding::Generic).await, Level::Value);
    Ok(())
}

#[tokio::test]
async fn an_organization_key_moved_to_another_row_does_not_open() -> TestResult {
    let f = Fixture::new().await?;
    let (a, b) = (f.place(None).await?, f.place(None).await?);
    let of_a = f.create(a, &Binding::Generic, "a").await?;
    let of_b = f.create(b, &Binding::Generic, "b").await?;
    let mut admin = f.admin().await?;
    let wrapped: Vec<u8> =
        sqlx::query_scalar("SELECT wrapped FROM org_keys WHERE org_id = $1 AND version = 1")
            .bind(a.org)
            .fetch_one(&mut admin)
            .await?;
    assert_eq!(wrapped.len(), OPAQUE_LEN, "stored as the root gave it");

    sqlx::query("UPDATE org_keys SET wrapped = $2 WHERE org_id = $1")
        .bind(b.org)
        .bind(&wrapped)
        .execute(&mut admin)
        .await?;
    assert_unreadable(
        "another organization",
        f.read(b, of_b).await,
        Level::OrganizationKey,
    );

    assert!(f.secrets.rotate_from(a.org, 1).await?);
    let second = f.create(a, &Binding::Generic, "a2").await?;
    sqlx::query("UPDATE org_keys SET wrapped = $2 WHERE org_id = $1 AND version = 2")
        .bind(a.org)
        .bind(&wrapped)
        .execute(&mut admin)
        .await?;
    assert_unreadable(
        "another version",
        f.read(a, second).await,
        Level::OrganizationKey,
    );
    assert_eq!(f.read(a, of_a).await?, "a");
    Ok(())
}

#[tokio::test]
async fn another_install_opens_nothing() -> TestResult {
    let f = Fixture::new().await?;
    let at = f.place(None).await?;
    let secret = f.create(at, &Binding::Generic, "v").await?;
    let other = Secrets::new(f.root.clone(), Uuid::from_u128(7), f.db.store.clone());
    let got = common::read_with(&other, at, secret).await;
    assert_unreadable("install", got, Level::OrganizationKey);
    Ok(())
}

/// The fields of a sealed TOTP seed.
struct Seed {
    principal: Uuid,
    credential: Uuid,
    kind: &'static [u8],
}

impl Seed {
    fn new() -> Self {
        Self {
            principal: Uuid::new_v4(),
            credential: Uuid::new_v4(),
            kind: b"totp",
        }
    }

    async fn seal(&self, s: &Secrets<Root>, at: Place, text: &str) -> Result<Sealed, SecretError> {
        let fields = [
            self.principal.as_bytes().as_slice(),
            self.credential.as_bytes().as_slice(),
            self.kind,
        ];
        s.seal(at.org, Purpose::IdentityTotp, &fields, &value(text))
            .await
    }

    async fn open(&self, s: &Secrets<Root>, at: Place, sealed: &Sealed) -> Result<(), SecretError> {
        self.open_as(s, at, Purpose::IdentityTotp, sealed).await
    }

    async fn open_as(
        &self,
        s: &Secrets<Root>,
        at: Place,
        purpose: Purpose,
        sealed: &Sealed,
    ) -> Result<(), SecretError> {
        let fields = [
            self.principal.as_bytes().as_slice(),
            self.credential.as_bytes().as_slice(),
            self.kind,
        ];
        s.open(at.org, purpose, &fields, sealed).await.map(drop)
    }
}

#[track_caller]
fn assert_sealed_shut(what: &str, got: &Result<(), SecretError>) {
    assert!(
        matches!(got, Err(SecretError::Unreadable { .. })),
        "{what}: {got:?}"
    );
}

#[tokio::test]
async fn a_sealed_value_opens_for_its_own_fields_only() -> TestResult {
    let f = Fixture::new().await?;
    let (here, away) = (f.place(None).await?, f.place(None).await?);
    f.secrets.ensure_active(away.org).await?;
    let s = &f.secrets;
    let seed = Seed::new();
    let sealed = seed.seal(s, here, "seed").await?;
    seed.open(s, here, &sealed).await?;

    let other = Seed {
        principal: Uuid::new_v4(),
        ..seed
    };
    assert_sealed_shut("principal", &other.open(s, here, &sealed).await);
    let other = Seed {
        credential: Uuid::new_v4(),
        ..seed
    };
    assert_sealed_shut("credential", &other.open(s, here, &sealed).await);
    assert_sealed_shut("organization", &seed.open(s, away, &sealed).await);
    let as_webhook = seed
        .open_as(s, here, Purpose::WebhookSigning, &sealed)
        .await;
    assert_sealed_shut("purpose", &as_webhook);
    Ok(())
}

#[tokio::test]
async fn edited_sealed_bytes_do_not_open() -> TestResult {
    let f = Fixture::new().await?;
    let at = f.place(None).await?;
    let s = &f.secrets;
    let seed = Seed::new();
    let first = seed.seal(s, at, "seed one").await?;
    assert!(s.rotate_from(at.org, 1).await?);
    assert_eq!(first.org_key_version(), 1);

    // The key version is bytes 1 to 4, the wrapped data key with its nonce 5 to 64.
    let mut bytes = first.as_bytes().to_vec();
    bytes.splice(1..5, 2_i32.to_be_bytes());
    assert_sealed_shut(
        "key version",
        &seed.open(s, at, &Sealed::parse(bytes)?).await,
    );

    let second = seed.seal(s, at, "seed two").await?;
    let third = Seed::new().seal(s, at, "seed three").await?;
    let mut bytes = second.as_bytes().to_vec();
    bytes.splice(5..65, third.as_bytes().iter().skip(5).take(60).copied());
    assert_sealed_shut(
        "wrapped key",
        &seed.open(s, at, &Sealed::parse(bytes)?).await,
    );

    for i in 5..second.as_bytes().len() {
        let mut bytes = second.as_bytes().to_vec();
        if let Some(b) = bytes.get_mut(i) {
            *b ^= 1;
        }
        assert_sealed_shut(
            &format!("byte {i}"),
            &seed.open(s, at, &Sealed::parse(bytes)?).await,
        );
    }
    for len in 0..second.as_bytes().len() {
        let cut: Vec<u8> = second.as_bytes().iter().take(len).copied().collect();
        // Long enough to parse, it still does not open.
        if let Ok(cut) = Sealed::parse(cut) {
            assert_sealed_shut(&format!("cut at {len}"), &seed.open(s, at, &cut).await);
        }
    }
    let mut bytes = second.as_bytes().to_vec();
    if let Some(b) = bytes.first_mut() {
        *b = 9;
    }
    assert!(Sealed::parse(bytes).is_err(), "an unknown format");
    seed.open(s, at, &second).await?;
    Ok(())
}

#[tokio::test]
async fn the_start_check_refuses_another_root() -> TestResult {
    let f = Fixture::new().await?;
    let shared = common::root_ref(common::SHARED);
    f.secrets.check_roots(std::slice::from_ref(&shared)).await?;
    f.secrets.check_roots(std::slice::from_ref(&shared)).await?;

    // A service that never saw the first one's keys, under the same ref.
    let wrong = Secrets::new(Root::default(), INSTALL, f.db.store.clone());
    assert!(matches!(
        wrong.check_roots(std::slice::from_ref(&shared)).await,
        Err(SecretError::RootKeyMismatch(r)) if r == common::SHARED
    ));
    f.root.take_down(common::SHARED);
    assert!(matches!(
        f.secrets.check_roots(&[]).await,
        Err(SecretError::RootKeyUnavailable(r)) if r == common::SHARED
    ));
    f.root.restore(common::SHARED);
    f.secrets.check_roots(&[]).await?;
    Ok(())
}

#[tokio::test]
async fn of_two_first_starts_with_other_roots_only_one_passes() -> TestResult {
    let f = Fixture::new().await?;
    // Two processes, each with a key file of its own: no ref in common, and neither service has the other's.
    let one = Secrets::new(Root::default(), INSTALL, f.db.store.clone());
    let two = Secrets::new(Root::default(), INSTALL, f.db.store.clone());
    let (a, b) = (
        common::root_ref("double:rk_a"),
        common::root_ref("double:rk_b"),
    );
    let both = tokio::join!(
        one.check_roots(std::slice::from_ref(&a)),
        two.check_roots(std::slice::from_ref(&b)),
    );
    assert!(
        matches!(
            both,
            (Ok(()), Err(SecretError::RootKeyMismatch(_)))
                | (Err(SecretError::RootKeyMismatch(_)), Ok(()))
        ),
        "{both:?}"
    );
    // The one refused wrote nothing: the other starts again.
    if both.0.is_ok() {
        one.check_roots(std::slice::from_ref(&a)).await?;
    } else {
        two.check_roots(std::slice::from_ref(&b)).await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_secret_whose_version_row_is_gone_is_unreadable_and_not_missing() -> TestResult {
    let f = Fixture::new().await?;
    let at = f.place(None).await?;
    let secret = f.create(at, &Binding::Generic, "the value").await?;
    let done = sqlx::query("DELETE FROM secret_versions WHERE secret_id = $1")
        .bind(secret)
        .execute(&mut f.admin().await?)
        .await?;
    assert_eq!(done.rows_affected(), 1);
    assert_unreadable("no version row", f.read(at, secret).await, Level::Value);
    // A secret that never was is still not found.
    assert!(matches!(
        f.read(at, Uuid::now_v7()).await,
        Err(SecretError::NotFound(_))
    ));
    Ok(())
}
