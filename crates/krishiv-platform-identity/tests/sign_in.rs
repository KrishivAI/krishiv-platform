// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Signing in with a password against a migrated database (3 and 5): one failed answer for every refusal, a
//! restricted session only inside the enrolment window, a pending second step for a person who has one, and that
//! step's life. Needs `KRISHIV_PLATFORM_TEST_DATABASE_URL`.

use std::error::Error;

use argon2::password_hash::PasswordHasher as _;
use argon2::{Algorithm, Argon2, Params, Version};
use krishiv_platform_identity::auth::SecondStepKind;
use krishiv_platform_identity::session::{self, Origin, Stage};
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::sign_in::{self, Attempt, Failure, MAX_TRIES, Outcome, SignInError};
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_testkit::TestDb;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const PASSWORD: &str = "a long enough password";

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
            email: "Asha@Example.com",
            password: PASSWORD,
        },
    )
    .await?;
    let ids = (made.org_id, made.principal_id);
    made.tx.commit().await?;
    Ok(ids)
}

async fn attempt(
    db: &TestDb,
    org: Uuid,
    email: &str,
    password: &str,
) -> Result<Outcome, Box<dyn Error>> {
    let origin = Origin {
        client: Some("test"),
        address: None,
    };
    let Attempt { tx, outcome } =
        sign_in::password(&db.store, org, email, password, &origin).await?;
    tx.commit().await?;
    Ok(outcome)
}

async fn admin(db: &TestDb, sql: &str, org: Uuid, id: Uuid) -> TestResult {
    let mut conn = db.connect_admin().await?;
    sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
        .bind(org)
        .bind(id)
        .execute(&mut conn)
        .await?;
    Ok(())
}

async fn count(db: &TestDb, org: Uuid, table: &str) -> Result<i64, Box<dyn Error>> {
    let mut tx = db.store.organization(org).await?;
    let n: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(n)
}

fn failure(outcome: &Outcome) -> Option<(Option<Uuid>, Failure)> {
    match outcome {
        Outcome::Failed {
            principal_id,
            failure,
        } => Some((*principal_id, *failure)),
        _ => None,
    }
}

#[tokio::test]
async fn refusals_are_failures_and_open_nothing() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha) = person(&db).await?;
    let sessions = count(&db, org, "sessions").await?;

    let unknown = attempt(&db, org, "bo@example.com", PASSWORD).await?;
    assert_eq!(failure(&unknown), Some((None, Failure::UnknownAddress)));
    // A NUL cannot reach Postgres text (it was a 500 in the live scan): the address is unknown.
    let nul = attempt(&db, org, "\0", PASSWORD).await?;
    assert_eq!(failure(&nul), Some((None, Failure::UnknownAddress)));
    let nul_inside = attempt(&db, org, "asha@example.com\0", PASSWORD).await?;
    assert_eq!(failure(&nul_inside), Some((None, Failure::UnknownAddress)));
    let wrong = attempt(&db, org, "asha@example.com", "not the password").await?;
    assert_eq!(failure(&wrong), Some((Some(asha), Failure::WrongPassword)));

    // The window closes: a right password for a person with no second step is the same failure.
    admin(
        &db,
        "UPDATE principals SET enrol_until = now() - interval '1 second' WHERE org_id = $1 AND id = $2",
        org,
        asha,
    )
    .await?;
    let closed = attempt(&db, org, "asha@example.com", PASSWORD).await?;
    assert_eq!(
        failure(&closed),
        Some((Some(asha), Failure::SecondFactorMissing))
    );

    // No password (a passkey person) and a deactivated person.
    admin(
        &db,
        "DELETE FROM credentials WHERE org_id = $1 AND principal_id = $2",
        org,
        asha,
    )
    .await?;
    let none = attempt(&db, org, "asha@example.com", PASSWORD).await?;
    assert_eq!(failure(&none), Some((Some(asha), Failure::NoPassword)));
    admin(
        &db,
        "UPDATE principals SET state = 'deactivated' WHERE org_id = $1 AND id = $2",
        org,
        asha,
    )
    .await?;
    let gone = attempt(&db, org, "asha@example.com", PASSWORD).await?;
    assert_eq!(failure(&gone), Some((None, Failure::UnknownAddress)));

    assert_eq!(count(&db, org, "sessions").await?, sessions);
    assert_eq!(count(&db, org, "sign_in_steps").await?, 0);
    Ok(())
}

#[tokio::test]
async fn inside_the_window_a_password_alone_is_a_restricted_session() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha) = person(&db).await?;

    // The address in another case and with spaces names the same person.
    let outcome = attempt(&db, org, "  ASHA@example.COM ", PASSWORD).await?;
    let Outcome::Enrol {
        principal_id,
        session: opened,
    } = outcome
    else {
        return Err(format!("{outcome:?}").into());
    };
    assert_eq!(principal_id, asha);
    assert_eq!(opened.stage, Stage::Enrol);
    let mut tx = db.store.organization(org).await?;
    let live = session::find(&mut tx, opened.text.expose())
        .await?
        .ok_or("no session")?;
    assert_eq!(live.stage, Stage::Enrol);
    let (signed_in, used): (Option<f64>, bool) = sqlx::query_as(
        "SELECT extract(epoch FROM p.last_sign_in_at)::float8, c.last_used_at IS NOT NULL \
         FROM principals p JOIN credentials c ON c.org_id = p.org_id AND c.principal_id = p.id \
         WHERE p.org_id = $1 AND p.id = $2 AND c.kind = 'password'",
    )
    .bind(org)
    .bind(asha)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    assert_eq!(signed_in, None, "a restricted session is no sign-in");
    assert!(used, "the password's last use is recorded");
    Ok(())
}

#[tokio::test]
async fn a_person_with_a_second_step_gets_a_step_and_no_session() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha) = person(&db).await?;
    admin(
        &db,
        "INSERT INTO credentials (org_id, id, principal_id, kind, secret) \
         VALUES ($1, gen_random_uuid(), $2, 'totp', '\\x00')",
        org,
        asha,
    )
    .await?;
    let sessions = count(&db, org, "sessions").await?;

    let outcome = attempt(&db, org, "asha@example.com", PASSWORD).await?;
    let Outcome::SecondStep {
        principal_id,
        step,
        second_steps,
    } = outcome
    else {
        return Err(format!("{outcome:?}").into());
    };
    assert_eq!(principal_id, asha);
    assert_eq!(second_steps, [SecondStepKind::Totp]);
    assert_eq!(count(&db, org, "sessions").await?, sessions);
    let text = step.text.expose();
    assert!(text.starts_with("kstp_"));
    assert_eq!(sign_in::step_org(text), Some(org));

    let mut tx = db.store.organization(org).await?;
    // Stored by hash, and not a session.
    let clear: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM sign_in_steps WHERE position(convert_to($1, 'UTF8') in hash) > 0",
    )
    .bind(text)
    .fetch_one(&mut *tx)
    .await?;
    assert_eq!(clear, 0);
    assert_eq!(session::find(&mut tx, text).await?, None);
    assert_eq!(sign_in::find(&mut tx, text).await?, Some(asha));
    assert_eq!(sign_in::finish(&mut tx, text).await?, Some(asha));
    assert_eq!(sign_in::finish(&mut tx, text).await?, None, "used once");
    assert_eq!(sign_in::find(&mut tx, text).await?, None);
    tx.commit().await?;

    // A passkey too: both are offered, in order.
    admin(
        &db,
        "INSERT INTO credentials (org_id, id, principal_id, kind, secret, credential_id) \
         VALUES ($1, gen_random_uuid(), $2, 'passkey', '\\x00', '\\x01')",
        org,
        asha,
    )
    .await?;
    let outcome = attempt(&db, org, "asha@example.com", PASSWORD).await?;
    let Outcome::SecondStep { second_steps, .. } = outcome else {
        return Err(format!("{outcome:?}").into());
    };
    assert_eq!(
        second_steps,
        [SecondStepKind::Totp, SecondStepKind::Passkey]
    );
    Ok(())
}

#[tokio::test]
async fn a_step_ends_by_tries_time_sign_out_everywhere_and_deactivation() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha) = person(&db).await?;
    admin(
        &db,
        "INSERT INTO credentials (org_id, id, principal_id, kind, secret) \
         VALUES ($1, gen_random_uuid(), $2, 'totp', '\\x00')",
        org,
        asha,
    )
    .await?;
    let step = || async {
        match attempt(&db, org, "asha@example.com", PASSWORD).await? {
            Outcome::SecondStep { step, .. } => Ok::<_, Box<dyn Error>>(step.text),
            other => Err(format!("{other:?}").into()),
        }
    };

    // Five wrong second steps: the fifth ends it.
    let text = step().await?;
    let mut tx = db.store.organization(org).await?;
    for n in 1..MAX_TRIES {
        assert!(sign_in::fail(&mut tx, text.expose()).await?, "try {n}");
        assert_eq!(sign_in::find(&mut tx, text.expose()).await?, Some(asha));
    }
    assert!(!sign_in::fail(&mut tx, text.expose()).await?);
    assert_eq!(sign_in::find(&mut tx, text.expose()).await?, None);
    assert_eq!(sign_in::finish(&mut tx, text.expose()).await?, None);
    assert!(!sign_in::fail(&mut tx, text.expose()).await?);
    tx.commit().await?;
    assert_eq!(
        count(&db, org, "sign_in_steps").await?,
        0,
        "the row is gone"
    );

    // Past its five minutes.
    let text = step().await?;
    admin(
        &db,
        "UPDATE sign_in_steps SET expires_at = now() - interval '1 second' \
         WHERE org_id = $1 AND principal_id = $2",
        org,
        asha,
    )
    .await?;
    let mut tx = db.store.organization(org).await?;
    assert_eq!(sign_in::find(&mut tx, text.expose()).await?, None);
    assert_eq!(sign_in::finish(&mut tx, text.expose()).await?, None);
    tx.commit().await?;

    // Sign out everywhere ends it.
    let text = step().await?;
    let mut tx = db.store.organization(org).await?;
    session::end_all(&mut tx, org, asha).await?;
    assert_eq!(sign_in::find(&mut tx, text.expose()).await?, None);
    tx.commit().await?;

    // A deactivated person's step answers nothing.
    let text = step().await?;
    admin(
        &db,
        "UPDATE principals SET state = 'deactivated' WHERE org_id = $1 AND id = $2",
        org,
        asha,
    )
    .await?;
    let mut tx = db.store.organization(org).await?;
    assert_eq!(sign_in::find(&mut tx, text.expose()).await?, None);
    assert_eq!(sign_in::finish(&mut tx, text.expose()).await?, None);
    tx.commit().await?;

    // Text of another form or organization is no step.
    let mut tx = db.store.organization(org).await?;
    assert_eq!(sign_in::find(&mut tx, "kses_nothing").await?, None);
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn an_organization_without_passwords_refuses_before_reading_one() -> TestResult {
    let db = TestDb::new().await?;
    let (org, _) = person(&db).await?;
    for methods in ["passkey_only", "oidc_only"] {
        let mut conn = db.connect_admin().await?;
        sqlx::query(
            "INSERT INTO org_settings (org_id, key, value) VALUES ($1, 'sign_in.methods', to_jsonb($2::text)::text) \
             ON CONFLICT (org_id, key) DO UPDATE SET value = EXCLUDED.value",
        )
        .bind(org)
        .bind(methods)
        .execute(&mut conn)
        .await?;
        let refused = sign_in::password(
            &db.store,
            org,
            "asha@example.com",
            PASSWORD,
            &Origin::default(),
        )
        .await;
        assert!(
            matches!(refused, Err(SignInError::PasswordSignInOff)),
            "{methods}: {refused:?}"
        );
    }
    // The default set explicitly, as the settings `PUT` stores it (a JSON string), lets passwords in
    // again.
    let mut conn = db.connect_admin().await?;
    sqlx::query(
        "UPDATE org_settings SET value = '\"password_and_second_step\"' \
         WHERE org_id = $1 AND key = 'sign_in.methods'",
    )
    .bind(org)
    .execute(&mut conn)
    .await?;
    let outcome = attempt(&db, org, "asha@example.com", PASSWORD).await?;
    assert!(matches!(outcome, Outcome::Enrol { .. }), "{outcome:?}");
    Ok(())
}

#[tokio::test]
async fn a_hash_with_older_parameters_is_replaced_at_sign_in() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha) = person(&db).await?;
    let params = Params::new(8_192, 1, 1, None).map_err(|e| e.to_string())?;
    let old = Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_with_salt(PASSWORD.as_bytes(), &[7_u8; 16])?
        .to_string();
    let mut conn = db.connect_admin().await?;
    sqlx::query("UPDATE credentials SET secret = $3 WHERE org_id = $1 AND principal_id = $2 AND kind = 'password'")
        .bind(org)
        .bind(asha)
        .bind(old.as_bytes())
        .execute(&mut conn)
        .await?;

    let outcome = attempt(&db, org, "asha@example.com", PASSWORD).await?;
    assert!(matches!(outcome, Outcome::Enrol { .. }), "{outcome:?}");
    let stored: Vec<u8> = sqlx::query_scalar(
        "SELECT secret FROM credentials WHERE org_id = $1 AND principal_id = $2 AND kind = 'password'",
    )
    .bind(org)
    .bind(asha)
    .fetch_one(&mut conn)
    .await?;
    let stored = String::from_utf8(stored)?;
    assert!(
        stored.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"),
        "{stored}"
    );
    // The new hash still takes the password.
    let again = attempt(&db, org, "asha@example.com", PASSWORD).await?;
    assert!(matches!(again, Outcome::Enrol { .. }), "{again:?}");
    Ok(())
}

#[tokio::test]
async fn an_address_signs_in_whatever_its_composition() -> TestResult {
    let db = TestDb::new().await?;
    let mut tx = db.store.cross_organization().await?;
    let identity = init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
    let link = mint_link(&mut tx, identity.org_id, LinkKind::Setup).await?;
    tx.commit().await?;
    // Stored composed (U+00E9), typed decomposed and in capitals.
    let made = redeem(
        &db.store,
        &SetupRequest {
            code: &link.secret,
            organization: Some("Acme"),
            name: "Ren\u{e9}",
            email: "ren\u{e9}@example.com",
            password: PASSWORD,
        },
    )
    .await?;
    let org = made.org_id;
    made.tx.commit().await?;
    let outcome = attempt(&db, org, " RENE\u{301}@Example.com", PASSWORD).await?;
    assert!(matches!(outcome, Outcome::Enrol { .. }), "{outcome:?}");
    Ok(())
}

#[tokio::test]
async fn a_sign_in_that_opens_nothing_leaves_an_old_hash_as_it_is() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha) = person(&db).await?;
    let params = Params::new(8_192, 1, 1, None).map_err(|e| e.to_string())?;
    let old = Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_with_salt(PASSWORD.as_bytes(), &[7_u8; 16])?
        .to_string();
    let mut conn = db.connect_admin().await?;
    sqlx::query("UPDATE credentials SET secret = $3 WHERE org_id = $1 AND principal_id = $2 AND kind = 'password'")
        .bind(org)
        .bind(asha)
        .bind(old.as_bytes())
        .execute(&mut conn)
        .await?;
    admin(
        &db,
        "UPDATE principals SET enrol_until = clock_timestamp() - interval '1 minute' \
         WHERE org_id = $1 AND id = $2",
        org,
        asha,
    )
    .await?;

    // The right password, no second step, the window closed: the failed answer after one argon2 run, and the
    // stored hash unchanged.
    let outcome = attempt(&db, org, "asha@example.com", PASSWORD).await?;
    assert!(
        matches!(
            outcome,
            Outcome::Failed {
                failure: Failure::SecondFactorMissing,
                ..
            }
        ),
        "{outcome:?}"
    );
    let stored: Vec<u8> = sqlx::query_scalar(
        "SELECT secret FROM credentials WHERE org_id = $1 AND principal_id = $2 AND kind = 'password'",
    )
    .bind(org)
    .bind(asha)
    .fetch_one(&mut conn)
    .await?;
    assert_eq!(String::from_utf8(stored)?, old);
    Ok(())
}
