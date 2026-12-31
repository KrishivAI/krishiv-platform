// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The providers of added sign-in methods against a migrated database: add, read, change and delete; one provider per
//! issuer of a method; `If-Match`; and the rule that an admin keeps a way in, counted over these and the OIDC
//! providers together, and only for the methods the program has. Needs `KRISHIV_PLATFORM_TEST_DATABASE_URL`.

use std::error::Error;

use axum::http::HeaderValue;
use krishiv_platform_api::IfMatch;
use krishiv_platform_identity::oidc_provider::{self, AdminRef, Refused};
use krishiv_platform_identity::org::{NewOidcProvider, OidcProvider, OidcProviderPatch};
use krishiv_platform_identity::people;
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::sign_in_provider::{
    self, NewSignInProvider, SignInProvider, SignInProviderPatch, subject_issuer,
};
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_store::{Store, ways_in};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{OidcProviderId, PersonId, PlatformId as _, SignInProviderId};
use sqlx::PgConnection;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const DISABLE: SignInProviderPatch<'static> = SignInProviderPatch {
    name: None,
    owns_email_domains: None,
    enabled: Some(false),
};

const DISABLE_OIDC: OidcProviderPatch = OidcProviderPatch {
    name: None,
    client_secret_ref: None,
    owns_email_domains: None,
    enabled: Some(false),
};

/// The organization of a setup link and its first person, Asha, an organization admin.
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

fn new<'a>(method: &'a str, issuer: &'a str) -> NewSignInProvider<'a> {
    NewSignInProvider {
        method,
        issuer,
        name: "Directory",
        owns_email_domains: false,
    }
}

fn any() -> IfMatch {
    IfMatch::default()
}

fn version(v: i64) -> Result<IfMatch, Box<dyn Error>> {
    Ok(IfMatch::parse(Some(&HeaderValue::from_str(&format!(
        "\"{v}\""
    ))?))?)
}

async fn add(store: &Store, org: Uuid, issuer: &str) -> Result<SignInProvider, Box<dyn Error>> {
    let mut tx = store.organization(org).await?;
    let made = sign_in_provider::create(&mut tx, org, &new("ldap", issuer)).await??;
    tx.commit().await?;
    Ok(made)
}

async fn add_oidc(store: &Store, org: Uuid) -> Result<OidcProvider, Box<dyn Error>> {
    let new = NewOidcProvider {
        name: "Okta".to_owned(),
        issuer: "https://acme.example.com".to_owned(),
        client_id: "krishiv".to_owned(),
        client_secret_ref: "env:OIDC".to_owned(),
        owns_email_domains: false,
    };
    let mut tx = store.organization(org).await?;
    let made = oidc_provider::create(&mut tx, org, &new).await??;
    tx.commit().await?;
    Ok(made)
}

async fn bind(admin: &mut PgConnection, org: Uuid, issuer: &str, person: Uuid) -> TestResult {
    sqlx::query(
        "INSERT INTO oidc_subjects (org_id, issuer, subject, principal_id) VALUES ($1, $2, $3, $4)",
    )
    .bind(org)
    .bind(issuer)
    .bind(Uuid::new_v4().to_string())
    .bind(person)
    .execute(admin)
    .await?;
    Ok(())
}

async fn oidc_only(admin: &mut PgConnection, org: Uuid) -> TestResult {
    sqlx::query(
        "INSERT INTO org_settings (org_id, key, value) \
         VALUES ($1, 'sign_in.methods', to_jsonb('oidc_only'::text)::text)",
    )
    .bind(org)
    .execute(admin)
    .await?;
    Ok(())
}

fn locks_out(asha: Uuid) -> Refused {
    Refused::AdminsWouldLoseAccess(vec![AdminRef {
        id: PersonId::from_uuid(asha),
        name: "Asha Rao".to_owned(),
    }])
}

#[tokio::test]
async fn providers_are_added_read_changed_and_deleted() -> TestResult {
    let db = TestDb::new().await?;
    let (org, _) = organization(&db).await?;
    let made = add(&db.store, org, "urn:acme").await?;
    assert_eq!(
        (made.method.as_str(), made.issuer.as_str(), made.version),
        ("ldap", "urn:acme", 1)
    );
    assert!(made.enabled && !made.owns_email_domains);

    let mut tx = db.store.organization(org).await?;
    // One provider per issuer of a method; another method may have the same issuer.
    assert_eq!(
        sign_in_provider::create(&mut tx, org, &new("ldap", "urn:acme")).await?,
        Err(Refused::IssuerTaken)
    );
    let other = sign_in_provider::create(&mut tx, org, &new("other", "urn:acme")).await??;
    for (method, issuer, name, refused) in [
        ("oidc", "urn:b", "B", "method"),
        ("https", "urn:b", "B", "method"),
        ("a,b", "urn:b", "B", "method"),
        ("ldap", "", "B", "issuer"),
        ("ldap", "urn: b", "B", "issuer"),
        ("ldap", "urn:b", " ", "name"),
    ] {
        let bad = NewSignInProvider {
            name,
            ..new(method, issuer)
        };
        let answer = sign_in_provider::create(&mut tx, org, &bad).await?;
        assert!(
            matches!(&answer, Err(Refused::Invalid { field, .. }) if *field == refused),
            "{method} {issuer}: {answer:?}"
        );
    }
    assert_eq!(
        sign_in_provider::list(&mut tx, org, "ldap").await?,
        std::slice::from_ref(&made)
    );
    assert_eq!(
        sign_in_provider::get(&mut tx, org, other.id).await?,
        Some(other)
    );

    // A change raises the version; a patch of no change keeps it; a stale `If-Match` and an unknown id refuse.
    let change = SignInProviderPatch {
        name: Some(" Acme "),
        owns_email_domains: Some(true),
        enabled: None,
    };
    let (changed, wrote) =
        sign_in_provider::update(&mut tx, org, made.id, &version(1)?, &change).await??;
    assert!(wrote && changed.owns_email_domains && changed.enabled);
    assert_eq!((changed.name.as_str(), changed.version), ("Acme", 2));
    assert_eq!(
        sign_in_provider::update(&mut tx, org, made.id, &any(), &change).await?,
        Ok((changed.clone(), false))
    );
    assert_eq!(
        sign_in_provider::update(&mut tx, org, made.id, &version(1)?, &DISABLE).await?,
        Err(Refused::StaleVersion)
    );
    let unknown = SignInProviderId::from_uuid(Uuid::new_v4());
    assert_eq!(
        sign_in_provider::update(&mut tx, org, unknown, &any(), &DISABLE).await?,
        Err(Refused::NotFound)
    );
    assert_eq!(
        sign_in_provider::delete(&mut tx, org, made.id, &version(1)?).await?,
        Err(Refused::StaleVersion)
    );
    tx.commit().await?;

    // Another organization neither reads nor changes it.
    let stranger = Uuid::new_v4();
    let mut tx = db.store.organization(stranger).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'Other', 'other')")
        .bind(stranger)
        .execute(&mut *tx)
        .await?;
    for asked in [stranger, org] {
        assert_eq!(
            sign_in_provider::list(&mut tx, asked, "ldap").await?,
            [],
            "{asked}"
        );
        assert_eq!(
            sign_in_provider::delete(&mut tx, asked, made.id, &any()).await?,
            Err(Refused::NotFound),
            "{asked}"
        );
    }
    tx.rollback().await?;

    let mut tx = db.store.organization(org).await?;
    assert_eq!(
        sign_in_provider::delete(&mut tx, org, made.id, &version(2)?).await?,
        Ok(changed)
    );
    assert_eq!(sign_in_provider::get(&mut tx, org, made.id).await?, None);
    Ok(())
}

#[tokio::test]
async fn an_admin_keeps_a_way_in_over_both_kinds_of_provider() -> TestResult {
    let db = TestDb::new().await?;
    let store = db.store.clone().with_sign_in_methods(&["other", "ldap"])?;
    let (org, asha) = organization(&db).await?;
    let ldap = add(&store, org, "urn:acme").await?;
    let oidc = add_oidc(&store, org).await?;
    let mut admin = db.connect_admin().await?;
    bind(&mut admin, org, &subject_issuer("ldap", "urn:acme"), asha).await?;
    oidc_only(&mut admin, org).await?;

    // The people page counts it as the rule does: a way in where the program has the method. (Nobody needs a reset
    // while they may still enrol, so that time ends first.)
    sqlx::query("UPDATE principals SET enrol_until = now() - interval '1 second' WHERE id = $1")
        .bind(asha)
        .execute(&mut admin)
        .await?;
    for (store, needs_reset) in [(&store, false), (&db.store, true)] {
        let person = people::get(store, org, asha).await?.ok_or("no Asha")?;
        assert_eq!(person.needs_reset, needs_reset);
    }

    // Asha's only way in is the added provider: it stays, and the OIDC one may go.
    let mut tx = store.organization(org).await?;
    assert_eq!(ways_in::without(&mut tx, org, "oidc_only", None).await?, []);
    assert_eq!(
        sign_in_provider::update(&mut tx, org, ldap.id, &any(), &DISABLE).await?,
        Err(locks_out(asha))
    );
    assert_eq!(
        sign_in_provider::delete(&mut tx, org, ldap.id, &any()).await?,
        Err(locks_out(asha))
    );
    oidc_provider::delete(&mut tx, org, oidc.id, &any()).await??;
    tx.rollback().await?;

    // With a subject of each, either may go, and then the other stays.
    bind(&mut admin, org, &oidc.issuer, asha).await?;
    let mut tx = store.organization(org).await?;
    sign_in_provider::update(&mut tx, org, ldap.id, &any(), &DISABLE).await??;
    assert_eq!(
        oidc_provider::delete(&mut tx, org, oidc.id, &any()).await?,
        Err(locks_out(asha))
    );
    tx.rollback().await?;
    let mut tx = store.organization(org).await?;
    oidc_provider::delete(&mut tx, org, oidc.id, &any()).await??;
    assert_eq!(
        sign_in_provider::delete(&mut tx, org, ldap.id, &any()).await?,
        Err(locks_out(asha))
    );
    Ok(())
}

#[tokio::test]
async fn a_provider_of_a_method_the_program_lacks_is_no_way_in() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha) = organization(&db).await?;
    let ldap = add(&db.store, org, "urn:acme").await?;
    let oidc = add_oidc(&db.store, org).await?;
    let mut admin = db.connect_admin().await?;
    bind(&mut admin, org, &subject_issuer("ldap", "urn:acme"), asha).await?;
    let without = vec![(asha, "Asha Rao".to_owned())];
    for methods in [&[][..], &["other"], &["ldap2"]] {
        let store = db.store.clone().with_sign_in_methods(methods)?;
        let mut tx = store.organization(org).await?;
        assert_eq!(
            ways_in::without(&mut tx, org, "oidc_only", None).await?,
            without,
            "{methods:?}"
        );
    }

    // So it does not stand in for the OIDC provider, and can itself be deleted.
    bind(&mut admin, org, &oidc.issuer, asha).await?;
    oidc_only(&mut admin, org).await?;
    let mut tx = db.store.organization(org).await?;
    assert_eq!(
        oidc_provider::update(&mut tx, org, oidc.id, &any(), &DISABLE_OIDC).await?,
        Err(locks_out(asha))
    );
    sign_in_provider::delete(&mut tx, org, ldap.id, &any()).await??;
    Ok(())
}

/// Returns once a transaction of the test's database waits for a lock.
async fn someone_waits(admin: &mut PgConnection) -> TestResult {
    for _ in 0..200 {
        let waits: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
             WHERE datname = current_database() AND wait_event_type = 'Lock')",
        )
        .fetch_one(&mut *admin)
        .await?;
        if waits {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    Err("the second change does not wait for the first".into())
}

/// The provider rows' locks alone would miss a provider made again after they were taken.
#[tokio::test]
async fn a_disable_waits_for_a_setting_that_began_before_the_provider_was_there() -> TestResult {
    let db = TestDb::new().await?;
    let store = db.store.clone().with_sign_in_methods(&["ldap"])?;
    let (org, asha) = organization(&db).await?;
    let mut admin = db.connect_admin().await?;
    // What a deleted provider leaves.
    bind(&mut admin, org, &subject_issuer("ldap", "urn:acme"), asha).await?;
    bind(&mut admin, org, "https://acme.example.com", asha).await?;

    for added in [true, false] {
        let mut setting = store.organization(org).await?;
        ways_in::lock_admins(&mut setting, org).await?;
        let id = if added {
            *add(&store, org, "urn:acme").await?.id.as_uuid()
        } else {
            *add_oidc(&store, org).await?.id.as_uuid()
        };
        assert_eq!(
            ways_in::without(&mut setting, org, "oidc_only", None).await?,
            []
        );
        oidc_only(&mut setting, org).await?;
        let mut second = store.organization(org).await?;
        let waiting = tokio::spawn(async move {
            if added {
                let id = SignInProviderId::from_uuid(id);
                let done = sign_in_provider::update(&mut second, org, id, &any(), &DISABLE).await?;
                Ok::<_, sqlx::Error>(done.map(|_| ()))
            } else {
                let id = OidcProviderId::from_uuid(id);
                let done =
                    oidc_provider::update(&mut second, org, id, &any(), &DISABLE_OIDC).await?;
                Ok(done.map(|_| ()))
            }
        });
        someone_waits(&mut admin).await?;
        setting.commit().await?;
        assert_eq!(waiting.await??, Err(locks_out(asha)));
        for undo in [
            "DELETE FROM org_settings WHERE org_id = $1 AND key = 'sign_in.methods'",
            "DELETE FROM sign_in_providers WHERE org_id = $1",
            "DELETE FROM oidc_providers WHERE org_id = $1",
        ] {
            sqlx::query(undo).bind(org).execute(&mut admin).await?;
        }
    }
    Ok(())
}

#[tokio::test]
async fn two_disables_of_both_kinds_cannot_each_leave_the_other_the_last() -> TestResult {
    let db = TestDb::new().await?;
    let store = db.store.clone().with_sign_in_methods(&["ldap"])?;
    let (org, asha) = organization(&db).await?;
    let ldap = add(&store, org, "urn:acme").await?;
    let oidc = add_oidc(&store, org).await?;
    let mut admin = db.connect_admin().await?;
    bind(&mut admin, org, &subject_issuer("ldap", "urn:acme"), asha).await?;
    bind(&mut admin, org, &oidc.issuer, asha).await?;
    oidc_only(&mut admin, org).await?;

    // The first change holds its locks while the second starts; the second then sees the first one's commit.
    let mut first = store.organization(org).await?;
    sign_in_provider::update(&mut first, org, ldap.id, &any(), &DISABLE).await??;
    let mut second = store.organization(org).await?;
    let waiting = tokio::spawn(async move {
        oidc_provider::update(&mut second, org, oidc.id, &any(), &DISABLE_OIDC).await
    });
    someone_waits(&mut admin).await?;
    first.commit().await?;
    assert_eq!(waiting.await??, Err(locks_out(asha)));
    Ok(())
}

#[tokio::test]
async fn a_method_name_is_valid_and_given_once() -> TestResult {
    let db = TestDb::new().await?;
    for bad in [&["oidc"][..], &["a,b"], &["ldap", "ldap"]] {
        assert!(
            db.store.clone().with_sign_in_methods(bad).is_err(),
            "{bad:?}"
        );
    }
    Ok(())
}
