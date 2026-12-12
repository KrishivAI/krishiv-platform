// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The organization's OIDC providers against a migrated database (section 8 "An admin keeps a way in"): add, read,
//! page, change and delete; one provider per issuer; `If-Match`; and under `oidc_only` the refusal that names the
//! admins a delete or a disable would leave without a way in. Needs `KRISHIV_PLATFORM_TEST_DATABASE_URL`.

use std::error::Error;

use axum::http::HeaderValue;
use krishiv_platform_api::IfMatch;
use krishiv_platform_identity::oidc_provider::{self, AdminRef, Refused};
use krishiv_platform_identity::org::{NewOidcProvider, OidcProvider, OidcProviderPatch};
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{OidcProviderId, PersonId, PlatformId as _};
use sqlx::PgConnection;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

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

fn new(name: &str, issuer: &str) -> NewOidcProvider {
    NewOidcProvider {
        name: name.to_owned(),
        issuer: issuer.to_owned(),
        client_id: "krishiv".to_owned(),
        client_secret_ref: "env:OIDC".to_owned(),
        owns_email_domains: false,
    }
}

fn patch() -> OidcProviderPatch {
    OidcProviderPatch {
        name: None,
        client_secret_ref: None,
        owns_email_domains: None,
        enabled: None,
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

async fn add(
    db: &TestDb,
    org: Uuid,
    name: &str,
    issuer: &str,
) -> Result<OidcProvider, Box<dyn Error>> {
    let mut tx = db.store.organization(org).await?;
    let made = oidc_provider::create(&mut tx, org, &new(name, issuer)).await?;
    tx.commit().await?;
    Ok(made.map_err(|r| format!("{r:?}"))?)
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
        "INSERT INTO org_settings (org_id, key, value) VALUES ($1, 'sign_in.methods', to_jsonb('oidc_only'::text)::text) \
         ON CONFLICT (org_id, key) DO UPDATE SET value = EXCLUDED.value",
    )
    .bind(org)
    .execute(admin)
    .await?;
    Ok(())
}

#[tokio::test]
async fn providers_are_added_read_paged_changed_and_deleted() -> TestResult {
    let db = TestDb::new().await?;
    let (org, _) = organization(&db).await?;
    let okta = add(&db, org, "  Okta ", "https://acme.okta.com").await?;
    assert_eq!(okta.name, "Okta");
    assert!(okta.enabled && !okta.owns_email_domains);
    assert_eq!(okta.version, 1);
    let google = add(&db, org, "Google", "https://accounts.google.com").await?;
    let entra = add(
        &db,
        org,
        "Entra",
        "https://login.microsoftonline.com/t/v2.0",
    )
    .await?;

    let mut tx = db.store.organization(org).await?;
    // One provider per issuer, and the field checks.
    assert_eq!(
        oidc_provider::create(&mut tx, org, &new("Again", "https://acme.okta.com")).await?,
        Err(Refused::IssuerTaken)
    );
    assert!(matches!(
        oidc_provider::create(&mut tx, org, &new("Plain", "http://acme.okta.com")).await?,
        Err(Refused::Invalid {
            field: "issuer",
            ..
        })
    ));
    assert!(matches!(
        oidc_provider::create(&mut tx, org, &new(" ", "https://x.example.com")).await?,
        Err(Refused::Invalid { field: "name", .. })
    ));
    // A reference names a secret in the organization's own namespace, never a path or another variable.
    for reference in [
        "a b",
        "s3cret",
        "file:/etc/passwd",
        "file:../x",
        "env:A-B",
        "vault:x",
    ] {
        let mut bad = new("Bad ref", "https://y.example.com");
        bad.client_secret_ref = reference.to_owned();
        assert!(
            matches!(
                oidc_provider::create(&mut tx, org, &bad).await?,
                Err(Refused::Invalid {
                    field: "client_secret_ref",
                    ..
                })
            ),
            "{reference}"
        );
    }

    // Pages by name, then id.
    let (first, more) = oidc_provider::list(&mut tx, org, None, 2).await?;
    assert_eq!(first, [entra.clone(), google.clone()]);
    assert!(more);
    let (rest, more) =
        oidc_provider::list(&mut tx, org, Some((&google.name, google.id.as_uuid())), 2).await?;
    assert_eq!(rest, std::slice::from_ref(&okta));
    assert!(!more);
    assert_eq!(
        oidc_provider::get(&mut tx, org, okta.id).await?,
        Some(okta.clone())
    );
    let unknown = OidcProviderId::from_uuid(Uuid::new_v4());
    assert_eq!(oidc_provider::get(&mut tx, org, unknown).await?, None);

    // A change raises the version; a patch of no change keeps it; a stale `If-Match` and an unknown id refuse.
    let mut change = patch();
    change.name = Some("Okta SSO".to_owned());
    change.owns_email_domains = Some(true);
    change.client_secret_ref = Some("file:okta".to_owned());
    let changed = oidc_provider::update(&mut tx, org, okta.id, &version(1)?, &change).await??;
    assert_eq!(
        (
            changed.name.as_str(),
            changed.owns_email_domains,
            changed.client_secret_ref.as_str(),
            changed.version
        ),
        ("Okta SSO", true, "file:okta", 2)
    );
    assert_eq!(
        oidc_provider::update(&mut tx, org, okta.id, &any(), &change)
            .await??
            .version,
        2
    );
    let mut outside = patch();
    outside.client_secret_ref = Some("file:/proc/self/environ".to_owned());
    assert!(matches!(
        oidc_provider::update(&mut tx, org, okta.id, &any(), &outside).await?,
        Err(Refused::Invalid {
            field: "client_secret_ref",
            ..
        })
    ));
    assert_eq!(
        oidc_provider::update(&mut tx, org, okta.id, &version(1)?, &patch()).await?,
        Err(Refused::StaleVersion)
    );
    assert_eq!(
        oidc_provider::update(&mut tx, org, unknown, &any(), &patch()).await?,
        Err(Refused::NotFound)
    );
    let mut bad = patch();
    bad.name = Some(String::new());
    assert!(matches!(
        oidc_provider::update(&mut tx, org, okta.id, &any(), &bad).await?,
        Err(Refused::Invalid { field: "name", .. })
    ));

    // A delete answers the provider as it was; a stale version and a second delete refuse.
    assert_eq!(
        oidc_provider::delete(&mut tx, org, google.id, &version(9)?).await?,
        Err(Refused::StaleVersion)
    );
    assert_eq!(
        oidc_provider::delete(&mut tx, org, google.id, &version(1)?).await??,
        google
    );
    assert_eq!(
        oidc_provider::delete(&mut tx, org, google.id, &any()).await?,
        Err(Refused::NotFound)
    );
    // The issuer is free again.
    let again = oidc_provider::create(&mut tx, org, &new("Google", "https://accounts.google.com"))
        .await??;
    assert_ne!(again.id, google.id);
    tx.commit().await?;

    // Another organization sees none of them (`init` makes one organization an install, so it is made here).
    let other = Uuid::new_v4();
    let mut tx = db.store.organization(other).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'Other', 'other')")
        .bind(other)
        .execute(&mut *tx)
        .await?;
    assert_eq!(oidc_provider::list(&mut tx, other, None, 50).await?.0, []);
    assert_eq!(oidc_provider::get(&mut tx, other, okta.id).await?, None);
    Ok(())
}

#[tokio::test]
async fn under_oidc_only_an_admin_keeps_a_way_in() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha) = organization(&db).await?;
    let a = add(&db, org, "A", "https://a.example.com").await?;
    let b = add(&db, org, "B", "https://b.example.com").await?;
    let mut admin = db.connect_admin().await?;
    bind(&mut admin, org, &a.issuer, asha).await?;
    let disable = OidcProviderPatch {
        enabled: Some(false),
        ..patch()
    };
    let asha_ref = vec![AdminRef {
        id: PersonId::from_uuid(asha),
        name: "Asha Rao".to_owned(),
    }];

    // Under the default setting nothing refuses.
    let mut tx = db.store.organization(org).await?;
    assert!(
        oidc_provider::update(&mut tx, org, a.id, &any(), &disable)
            .await?
            .is_ok()
    );
    assert!(
        oidc_provider::delete(&mut tx, org, a.id, &any())
            .await?
            .is_ok()
    );
    tx.rollback().await?;

    oidc_only(&mut admin, org).await?;
    let mut tx = db.store.organization(org).await?;
    // Asha signs in only through A: deleting or disabling it names her, and changes nothing.
    assert_eq!(
        oidc_provider::update(&mut tx, org, a.id, &any(), &disable).await?,
        Err(Refused::AdminsWouldLoseAccess(asha_ref.clone()))
    );
    assert_eq!(
        oidc_provider::delete(&mut tx, org, a.id, &any()).await?,
        Err(Refused::AdminsWouldLoseAccess(asha_ref.clone()))
    );
    assert_eq!(
        oidc_provider::get(&mut tx, org, a.id).await?,
        Some(a.clone())
    );
    // B is no way of hers: it goes. Other changes to A go too.
    assert!(
        oidc_provider::update(&mut tx, org, b.id, &any(), &disable)
            .await?
            .is_ok()
    );
    let rename = OidcProviderPatch {
        name: Some("A2".to_owned()),
        ..patch()
    };
    assert!(
        oidc_provider::update(&mut tx, org, a.id, &any(), &rename)
            .await?
            .is_ok()
    );
    tx.commit().await?;

    // A subject of B, which is disabled, is still no way in.
    bind(&mut admin, org, &b.issuer, asha).await?;
    let mut tx = db.store.organization(org).await?;
    assert_eq!(
        oidc_provider::delete(&mut tx, org, a.id, &any()).await?,
        Err(Refused::AdminsWouldLoseAccess(asha_ref.clone()))
    );
    // Once B is enabled again, A can go.
    let enable = OidcProviderPatch {
        enabled: Some(true),
        ..patch()
    };
    assert!(
        oidc_provider::update(&mut tx, org, b.id, &any(), &enable)
            .await?
            .is_ok()
    );
    assert!(
        oidc_provider::delete(&mut tx, org, a.id, &any())
            .await?
            .is_ok()
    );
    tx.rollback().await?;

    // A provider already disabled is deleted freely: it takes no way in away.
    let mut tx = db.store.organization(org).await?;
    oidc_provider::update(&mut tx, org, b.id, &any(), &disable).await??;
    tx.commit().await?;
    let mut tx = db.store.organization(org).await?;
    assert!(
        oidc_provider::delete(&mut tx, org, b.id, &any())
            .await?
            .is_ok()
    );
    tx.rollback().await?;

    // A second admin with no subject at all refuses nothing: the change takes no way in from them.
    let ravi = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key, state) \
         VALUES ($1, $2, 'person', 'Ravi', 'ravi', 'ravi@example.com', 'ravi@example.com', 'active')",
    )
    .bind(org)
    .bind(ravi)
    .execute(&mut admin)
    .await?;
    sqlx::query("INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) VALUES ($1, $2, 'org_admin', $3)")
        .bind(org)
        .bind(ravi)
        .bind(asha)
        .execute(&mut admin)
        .await?;
    let mut tx = db.store.organization(org).await?;
    // Asha still refuses A's delete (B is disabled again); Ravi is not named.
    assert_eq!(
        oidc_provider::delete(&mut tx, org, a.id, &any()).await?,
        Err(Refused::AdminsWouldLoseAccess(asha_ref.clone()))
    );
    tx.rollback().await?;

    // A deactivated admin refuses nothing.
    sqlx::query("UPDATE principals SET state = 'deactivated' WHERE org_id = $1 AND id = $2")
        .bind(org)
        .bind(asha)
        .execute(&mut admin)
        .await?;
    let mut tx = db.store.organization(org).await?;
    assert!(
        oidc_provider::delete(&mut tx, org, a.id, &any())
            .await?
            .is_ok()
    );
    tx.rollback().await?;
    Ok(())
}

/// Two transactions, each disabling one of an admin's two providers: the second waits on the first's lock, reads
/// its commit and is refused. Without the lock both would see the other provider enabled and both go through.
#[tokio::test]
async fn two_disables_cannot_each_leave_the_other_provider_the_last() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha) = organization(&db).await?;
    let a = add(&db, org, "A", "https://a.example.com").await?;
    let b = add(&db, org, "B", "https://b.example.com").await?;
    let mut admin = db.connect_admin().await?;
    bind(&mut admin, org, &a.issuer, asha).await?;
    bind(&mut admin, org, &b.issuer, asha).await?;
    oidc_only(&mut admin, org).await?;
    let disable = OidcProviderPatch {
        enabled: Some(false),
        ..patch()
    };

    let mut first = db.store.organization(org).await?;
    oidc_provider::update(&mut first, org, a.id, &any(), &disable).await??;
    let store = db.store.clone();
    let second = tokio::spawn(async move {
        let mut tx = store.organization(org).await?;
        let answer = oidc_provider::update(&mut tx, org, b.id, &any(), &disable).await?;
        tx.rollback().await?;
        Ok::<_, Box<dyn Error + Send + Sync>>(answer)
    });
    // On a host so slow that the second task has not reached its lock statement within 300 ms,
    // this passes without having waited on the lock: never a false failure, and a longer wait is
    // not worth the time on every run.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(
        !second.is_finished(),
        "the second change waits on the first's lock"
    );
    first.commit().await?;
    let answer = second.await?.map_err(|e| e.to_string())?;
    assert_eq!(
        answer,
        Err(Refused::AdminsWouldLoseAccess(vec![AdminRef {
            id: PersonId::from_uuid(asha),
            name: "Asha Rao".to_owned(),
        }]))
    );
    Ok(())
}
