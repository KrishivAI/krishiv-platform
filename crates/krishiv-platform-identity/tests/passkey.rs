// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Passkeys against a migrated database and a software authenticator (section 6a rules 3 to 5): register from a
//! restricted session, which becomes full; the passkey as the second step after a password; a passkey alone; one
//! answer per challenge; a counter gone back (also since a second step's begin); another person's ceremony;
//! `oidc_only`; user verification required and a discoverable credential asked for (and required under
//! `passkey_only`); a ceremony past its end, and the sweep of ended rows; two registrations at once; a passkey's
//! name, given at registration or by `:rename`. Needs `KRISHIV_PLATFORM_TEST_DATABASE_URL`.
//!
//! The authenticator is P-256 with attestation `none`, written here from WebAuthn's byte layouts (authenticator
//! data, COSE key, CBOR): a dependency with a software authenticator pulls OpenSSL.

use std::error::Error;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use krishiv_platform_identity::Presented;
use krishiv_platform_identity::auth::{PasskeyChallenge, PasskeyResponse};
use krishiv_platform_identity::credential::passkey::{
    self, Failure, Party, PasskeyError, Registered, SignInOutcome,
};
use krishiv_platform_identity::credential::{self, RenameRefused};
use krishiv_platform_identity::me::{CredentialKind, NewPasskey};
use krishiv_platform_identity::session::{self, Live, Origin, Stage};
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::sign_in::{self, Attempt, Outcome};
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::PlatformId as _;
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature, SigningKey};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const PASSWORD: &str = "a long enough password";
const RP_ID: &str = "krishiv.example";
const ORIGIN: &str = "https://krishiv.example";

fn party() -> Result<Party, PasskeyError> {
    Party::new(RP_ID, ORIGIN, "Krishiv")
}

/// A software authenticator holding one P-256 key.
struct Authenticator {
    key: SigningKey,
    credential_id: Vec<u8>,
    counter: u32,
    user_handle: Vec<u8>,
    /// Whether the authenticator says it verified the user (else user presence only).
    verified: bool,
    /// The browser's `clientExtensionResults` with a registration's answer.
    extensions: Value,
}

impl Authenticator {
    fn new(seed: u8) -> Result<Self, Box<dyn Error>> {
        let mut scalar = [0x11_u8; 32];
        scalar[31] = seed;
        Ok(Self {
            key: SigningKey::from_slice(&scalar)?,
            credential_id: vec![seed; 16],
            counter: 0,
            user_handle: Vec::new(),
            verified: true,
            extensions: json!({}),
        })
    }

    fn client_data(kind: &str, options: &Value) -> Result<Vec<u8>, Box<dyn Error>> {
        let challenge = options["publicKey"]["challenge"]
            .as_str()
            .ok_or("no challenge")?;
        Ok(serde_json::to_vec(&json!({
            "type": kind,
            "challenge": challenge,
            "origin": ORIGIN,
            "crossOrigin": false,
        }))?)
    }

    /// The authenticator data: RP id hash, flags (user present, user verified unless `verified` is off, and
    /// attested data when registering), the counter.
    fn auth_data(&self, attested: bool) -> Vec<u8> {
        let mut data = Sha256::digest(RP_ID.as_bytes()).to_vec();
        let mut flags = 0x01;
        if self.verified {
            flags |= 0x04;
        }
        if attested {
            flags |= 0x40;
        }
        data.push(flags);
        data.extend_from_slice(&self.counter.to_be_bytes());
        if attested {
            data.extend_from_slice(&[0; 16]); // AAGUID
            let len = u16::try_from(self.credential_id.len()).unwrap_or(u16::MAX);
            data.extend_from_slice(&len.to_be_bytes());
            data.extend_from_slice(&self.credential_id);
            data.extend_from_slice(&self.cose_key());
        }
        data
    }

    /// The public key as COSE (EC2, ES256, P-256), in CBOR.
    fn cose_key(&self) -> Vec<u8> {
        let point = self.key.verifying_key().to_sec1_bytes();
        let mut key = vec![0xa5, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01, 0x21, 0x58, 0x20];
        key.extend_from_slice(&point[1..33]);
        key.extend_from_slice(&[0x22, 0x58, 0x20]);
        key.extend_from_slice(&point[33..65]);
        key
    }

    /// `navigator.credentials.create`'s answer, as WebAuthn's JSON form.
    fn register(&mut self, challenge: &PasskeyChallenge) -> Result<Value, Box<dyn Error>> {
        let options = &challenge.options;
        self.user_handle = B64
            .decode(
                options["publicKey"]["user"]["id"]
                    .as_str()
                    .ok_or("no user id")?,
            )
            .map_err(|e| e.to_string())?;
        self.counter = 1;
        let auth_data = self.auth_data(true);
        let mut attestation = vec![0xa3];
        attestation.extend_from_slice(b"\x63fmt\x64none\x67attStmt\xa0\x68authData");
        attestation.push(0x58);
        attestation.push(u8::try_from(auth_data.len())?);
        attestation.extend_from_slice(&auth_data);
        let id = B64.encode(&self.credential_id);
        Ok(json!({
            "id": id,
            "rawId": id,
            "type": "public-key",
            "response": {
                "attestationObject": B64.encode(attestation),
                "clientDataJSON": B64.encode(Self::client_data("webauthn.create", options)?),
            },
            "clientExtensionResults": self.extensions,
        }))
    }

    /// `navigator.credentials.get`'s answer; the counter moves first unless `same_counter`.
    fn assert(
        &mut self,
        challenge: &PasskeyChallenge,
        same_counter: bool,
    ) -> Result<Value, Box<dyn Error>> {
        if !same_counter {
            self.counter += 1;
        }
        let auth_data = self.auth_data(false);
        let client_data = Self::client_data("webauthn.get", &challenge.options)?;
        let mut signed = auth_data.clone();
        signed.extend_from_slice(&Sha256::digest(&client_data));
        let signature: Signature = self.key.sign(&signed);
        let id = B64.encode(&self.credential_id);
        Ok(json!({
            "id": id,
            "rawId": id,
            "type": "public-key",
            "response": {
                "authenticatorData": B64.encode(auth_data),
                "clientDataJSON": B64.encode(client_data),
                "signature": B64.encode(signature.to_der().as_bytes()),
                "userHandle": B64.encode(&self.user_handle),
            },
        }))
    }
}

fn response(challenge: &PasskeyChallenge, credential: Value) -> PasskeyResponse {
    PasskeyResponse {
        challenge_id: challenge.challenge_id.clone(),
        credential,
    }
}

/// A registration's answer, with the passkey's name.
fn named(answer: PasskeyResponse, name: Option<&str>) -> NewPasskey {
    NewPasskey {
        challenge_id: answer.challenge_id,
        credential: answer.credential,
        name: name.map(str::to_owned),
    }
}

/// An organization and its first person, made by the setup link, and their restricted session from a password
/// sign-in inside the enrolment window.
async fn enrolling(db: &TestDb) -> Result<(Uuid, Uuid, Live), Box<dyn Error>> {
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
            password: PASSWORD,
        },
    )
    .await?;
    let (org, asha) = (made.org_id, made.principal_id);
    made.tx.commit().await?;
    let Attempt { tx, outcome } = sign_in::password(
        &db.store,
        org,
        "asha@example.com",
        PASSWORD,
        &Origin::default(),
    )
    .await?;
    tx.commit().await?;
    let Outcome::Enrol { session, .. } = outcome else {
        return Err(format!("{outcome:?}").into());
    };
    let live = live(db, org, session.text.expose())
        .await?
        .ok_or("no session")?;
    Ok((org, asha, live))
}

async fn live(db: &TestDb, org: Uuid, text: &str) -> Result<Option<Live>, Box<dyn Error>> {
    let mut tx = db.store.organization(org).await?;
    let live = session::find(&mut tx, text).await?;
    tx.commit().await?;
    Ok(live)
}

async fn register(
    db: &TestDb,
    caller: &Live,
    authenticator: &mut Authenticator,
) -> Result<Result<Registered, PasskeyError>, Box<dyn Error>> {
    register_named(db, caller, authenticator, None).await
}

async fn register_named(
    db: &TestDb,
    caller: &Live,
    authenticator: &mut Authenticator,
    name: Option<&str>,
) -> Result<Result<Registered, PasskeyError>, Box<dyn Error>> {
    let party = party()?;
    let mut tx = db.store.organization(caller.org_id).await?;
    let challenge =
        passkey::register_begin(&mut tx, &party, caller.org_id, caller.principal_id).await?;
    tx.commit().await?;
    let answer = authenticator.register(&challenge)?;
    let mut tx = db.store.organization(caller.org_id).await?;
    let registered = passkey::register_finish(
        &mut tx,
        &party,
        caller,
        &named(response(&challenge, answer), name),
        &Origin::default(),
    )
    .await;
    tx.commit().await?;
    Ok(registered)
}

async fn begin(
    db: &TestDb,
    org: Uuid,
    step: Option<&str>,
) -> Result<Result<PasskeyChallenge, PasskeyError>, Box<dyn Error>> {
    let mut tx = db.store.organization(org).await?;
    let challenge = passkey::sign_in_begin(&mut tx, &party()?, org, step).await;
    tx.commit().await?;
    Ok(challenge)
}

async fn finish(
    db: &TestDb,
    org: Uuid,
    step: Option<&str>,
    answer: &PasskeyResponse,
) -> Result<Result<SignInOutcome, PasskeyError>, Box<dyn Error>> {
    let mut tx = db.store.organization(org).await?;
    let outcome =
        passkey::sign_in_finish(&mut tx, &party()?, org, step, answer, &Origin::default()).await;
    tx.commit().await?;
    Ok(outcome)
}

async fn scalar(db: &TestDb, org: Uuid, sql: &'static str) -> Result<i64, Box<dyn Error>> {
    let mut tx = db.store.organization(org).await?;
    let n: i64 = sqlx::query_scalar(sql).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(n)
}

fn failure(outcome: &SignInOutcome) -> Option<Failure> {
    match outcome {
        SignInOutcome::Failed { failure, .. } => Some(*failure),
        SignInOutcome::SignedIn { .. } => None,
    }
}

#[tokio::test]
async fn registering_from_a_restricted_session_makes_it_full() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha, enrol) = enrolling(&db).await?;
    assert_eq!(enrol.stage, Stage::Enrol);
    let mut key = Authenticator::new(1)?;

    let registered = register(&db, &enrol, &mut key).await??;
    assert_eq!(registered.recovery_codes.len(), 10, "the first second step");
    let full = registered.session.ok_or("no new session")?;
    assert_eq!(full.stage, Stage::Full);
    assert_eq!(
        live(&db, org, full.text.expose()).await?.map(|l| l.stage),
        Some(Stage::Full)
    );
    assert_eq!(enrol.org_id, org);
    let (window, kind, signed_in): (bool, String, bool) = {
        let mut tx = db.store.organization(org).await?;
        let row = sqlx::query_as(
            "SELECT p.enrol_until IS NULL, c.kind, p.last_sign_in_at IS NOT NULL FROM principals p \
             JOIN credentials c ON c.org_id = p.org_id AND c.principal_id = p.id AND c.id = $2 \
             WHERE p.org_id = $1 AND p.id = $3",
        )
        .bind(org)
        .bind(uuid_of(&registered.credential.id)?)
        .bind(asha)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        row
    };
    assert!(window, "enrol_until is cleared");
    assert_eq!(kind, "passkey");
    assert!(signed_in, "a full session is a sign-in");
    assert_eq!(
        scalar(&db, org, "SELECT count(*) FROM passkey_ceremonies").await?,
        0,
        "the finish took its ceremony"
    );

    // A second passkey from the full session answers no codes and no session. The same authenticator again is on
    // the person's exclude list, which webauthn-rs refuses itself; one whose id another person of the organization
    // holds is refused by the unique index.
    let full_live = live(&db, org, full.text.expose())
        .await?
        .ok_or("no session")?;
    let second = register(&db, &full_live, &mut Authenticator::new(2)?).await??;
    assert!(second.recovery_codes.is_empty());
    assert!(second.session.is_none());
    let again = register(&db, &full_live, &mut key).await?;
    assert!(matches!(again, Err(PasskeyError::Refused(_))), "{again:?}");
    let mut conn = db.connect_admin().await?;
    let bo = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
         VALUES ($1, $2, 'person', 'Bo', 'bo', 'bo@example.com', 'bo@example.com')",
    )
    .bind(org)
    .bind(bo)
    .execute(&mut conn)
    .await?;
    sqlx::query(
        "INSERT INTO credentials (org_id, id, principal_id, kind, secret, credential_id) \
         VALUES ($1, gen_random_uuid(), $2, 'passkey', '\\x00', $3)",
    )
    .bind(org)
    .bind(bo)
    .bind(vec![3_u8; 16])
    .execute(&mut conn)
    .await?;
    let taken = register(&db, &full_live, &mut Authenticator::new(3)?).await?;
    assert!(
        matches!(taken, Err(PasskeyError::AlreadyRegistered)),
        "{taken:?}"
    );
    Ok(())
}

fn uuid_of(id: &krishiv_platform_types::CredentialId) -> Result<Uuid, Box<dyn Error>> {
    Ok(id.as_uuid())
}

#[tokio::test]
async fn the_restricted_session_ends_when_the_passkey_is_registered() -> TestResult {
    let db = TestDb::new().await?;
    let (org, _, enrol) = enrolling(&db).await?;
    register(&db, &enrol, &mut Authenticator::new(1)?).await??;
    let mut tx = db.store.organization(org).await?;
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM sessions WHERE id = $1")
        .bind(krishiv_platform_types::PlatformId::as_uuid(&enrol.id))
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    assert_eq!(left, 0);
    Ok(())
}

#[tokio::test]
async fn a_ceremony_answers_once_and_only_its_person() -> TestResult {
    let db = TestDb::new().await?;
    let (org, _, enrol) = enrolling(&db).await?;
    let party = party()?;
    let mut tx = db.store.organization(org).await?;
    let challenge = passkey::register_begin(&mut tx, &party, org, enrol.principal_id).await?;
    tx.commit().await?;
    let answer = named(
        response(&challenge, Authenticator::new(1)?.register(&challenge)?),
        None,
    );

    // Another person's session cannot finish it, and the try spends it.
    let stranger = Live {
        principal_id: Uuid::new_v4(),
        ..enrol.clone()
    };
    let mut tx = db.store.organization(org).await?;
    let refused =
        passkey::register_finish(&mut tx, &party, &stranger, &answer, &Origin::default()).await;
    tx.commit().await?;
    assert!(
        matches!(refused, Err(PasskeyError::UnknownCeremony)),
        "{refused:?}"
    );
    let mut tx = db.store.organization(org).await?;
    let spent =
        passkey::register_finish(&mut tx, &party, &enrol, &answer, &Origin::default()).await;
    tx.commit().await?;
    assert!(
        matches!(spent, Err(PasskeyError::UnknownCeremony)),
        "{spent:?}"
    );

    // An answer to another challenge does not verify; a challenge id that is no UUID is unknown.
    let mut tx = db.store.organization(org).await?;
    let first = passkey::register_begin(&mut tx, &party, org, enrol.principal_id).await?;
    let second = passkey::register_begin(&mut tx, &party, org, enrol.principal_id).await?;
    tx.commit().await?;
    let crossed = named(
        response(&first, Authenticator::new(3)?.register(&second)?),
        None,
    );
    let mut tx = db.store.organization(org).await?;
    let wrong =
        passkey::register_finish(&mut tx, &party, &enrol, &crossed, &Origin::default()).await;
    let garbled = passkey::register_finish(
        &mut tx,
        &party,
        &enrol,
        &NewPasskey {
            challenge_id: "nope".into(),
            credential: json!({}),
            name: None,
        },
        &Origin::default(),
    )
    .await;
    tx.commit().await?;
    assert!(matches!(wrong, Err(PasskeyError::Refused(_))), "{wrong:?}");
    assert!(
        matches!(garbled, Err(PasskeyError::UnknownCeremony)),
        "{garbled:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_passkey_is_the_second_step_after_a_password() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha, enrol) = enrolling(&db).await?;
    let mut key = Authenticator::new(1)?;
    register(&db, &enrol, &mut key).await??;

    // The password now leaves a step, not a session.
    let Attempt { tx, outcome } = sign_in::password(
        &db.store,
        org,
        "asha@example.com",
        PASSWORD,
        &Origin::default(),
    )
    .await?;
    tx.commit().await?;
    let Outcome::SecondStep { step, .. } = outcome else {
        return Err(format!("{outcome:?}").into());
    };
    let step = step.text.expose().to_owned();

    // A wrong assertion counts against the step; a right one ends it and signs in.
    let challenge = begin(&db, org, Some(&step)).await??;
    let mut other = Authenticator::new(9)?;
    other.credential_id.clone_from(&key.credential_id);
    other.user_handle.clone_from(&key.user_handle);
    let forged = finish(
        &db,
        org,
        Some(&step),
        &response(&challenge, other.assert(&challenge, false)?),
    )
    .await??;
    assert_eq!(failure(&forged), Some(Failure::Refused));
    let tries: i64 = scalar(&db, org, "SELECT sum(tries)::bigint FROM sign_in_steps").await?;
    assert_eq!(tries, 1);

    let challenge = begin(&db, org, Some(&step)).await??;
    let answer = response(&challenge, key.assert(&challenge, false)?);
    // Without the step, the ceremony is not this one's.
    let stepless = finish(&db, org, None, &answer).await??;
    assert_eq!(failure(&stepless), Some(Failure::UnknownCeremony));

    let challenge = begin(&db, org, Some(&step)).await??;
    let answer = response(&challenge, key.assert(&challenge, false)?);
    let outcome = finish(&db, org, Some(&step), &answer).await??;
    let SignInOutcome::SignedIn {
        principal_id,
        session,
        ..
    } = outcome
    else {
        return Err(format!("{outcome:?}").into());
    };
    assert_eq!(principal_id, asha);
    assert_eq!(session.stage, Stage::Full);
    assert_eq!(
        scalar(&db, org, "SELECT count(*) FROM sign_in_steps").await?,
        0,
        "the step is used"
    );
    // The same answer again: its ceremony is gone.
    let replay = finish(&db, org, Some(&step), &answer).await??;
    assert_eq!(failure(&replay), Some(Failure::UnknownCeremony));
    // The step is gone, so a new begin with it is refused.
    let ended = begin(&db, org, Some(&step)).await?;
    assert!(matches!(ended, Err(PasskeyError::StepEnded)), "{ended:?}");
    Ok(())
}

#[tokio::test]
async fn a_passkey_alone_signs_in_and_its_counter_moves() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha, enrol) = enrolling(&db).await?;
    let mut key = Authenticator::new(1)?;
    register(&db, &enrol, &mut key).await??;

    let challenge = begin(&db, org, None).await??;
    assert_eq!(challenge.options["mediation"], "conditional");
    let outcome = finish(
        &db,
        org,
        None,
        &response(&challenge, key.assert(&challenge, false)?),
    )
    .await??;
    assert!(
        matches!(outcome, SignInOutcome::SignedIn { principal_id, .. } if principal_id == asha),
        "{outcome:?}"
    );
    let used = scalar(
        &db,
        org,
        "SELECT count(*) FROM credentials WHERE kind = 'passkey' AND last_used_at IS NOT NULL",
    )
    .await?;
    assert_eq!(used, 1);

    // A counter that did not move is a cloned authenticator: refused.
    let challenge = begin(&db, org, None).await??;
    let cloned = finish(
        &db,
        org,
        None,
        &response(&challenge, key.assert(&challenge, true)?),
    )
    .await??;
    assert_eq!(failure(&cloned), Some(Failure::Refused));

    // A handle that is not the passkey's person: refused before any verification.
    let challenge = begin(&db, org, None).await??;
    key.user_handle = Uuid::new_v4().as_bytes().to_vec();
    let stranger = finish(
        &db,
        org,
        None,
        &response(&challenge, key.assert(&challenge, false)?),
    )
    .await??;
    assert_eq!(failure(&stranger), Some(Failure::UnknownPasskey));
    Ok(())
}

#[tokio::test]
async fn oidc_only_takes_no_passkey() -> TestResult {
    let db = TestDb::new().await?;
    let (org, _, _) = enrolling(&db).await?;
    let mut conn = db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO org_settings (org_id, key, value) VALUES ($1, 'sign_in.methods', '\"oidc_only\"')",
    )
    .bind(org)
    .execute(&mut conn)
    .await?;
    let refused = begin(&db, org, None).await?;
    assert!(
        matches!(refused, Err(PasskeyError::PasskeySignInOff)),
        "{refused:?}"
    );
    let refused = finish(
        &db,
        org,
        None,
        &PasskeyResponse {
            challenge_id: Uuid::new_v4().to_string(),
            credential: json!({}),
        },
    )
    .await?;
    assert!(
        matches!(refused, Err(PasskeyError::PasskeySignInOff)),
        "{refused:?}"
    );
    Ok(())
}

#[tokio::test]
async fn second_steps_without_passkeys_take_none() -> TestResult {
    let db = TestDb::new().await?;
    let (org, _, _) = enrolling(&db).await?;
    let mut conn = db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO org_settings (org_id, key, value) VALUES ($1, 'sign_in.second_steps', '[\"totp\"]')",
    )
    .bind(org)
    .execute(&mut conn)
    .await?;
    let refused = begin(&db, org, None).await?;
    assert!(
        matches!(refused, Err(PasskeyError::PasskeyNotAllowed)),
        "{refused:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_passkey_is_named_at_registration_and_renamed_from_a_session() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha, enrol) = enrolling(&db).await?;

    // A name that breaks setup's rule is `400 name`, and the try spends the ceremony; a good one is trimmed.
    let bad = register_named(&db, &enrol, &mut Authenticator::new(1)?, Some(" \t ")).await?;
    assert!(matches!(bad, Err(PasskeyError::Name(_))), "{bad:?}");
    assert_eq!(
        scalar(&db, org, "SELECT count(*) FROM passkey_ceremonies").await?,
        0
    );
    let first =
        register_named(&db, &enrol, &mut Authenticator::new(1)?, Some("  Laptop ")).await??;
    assert_eq!(first.credential.name.as_deref(), Some("Laptop"));
    let full = first.session.ok_or("no new session")?;
    let caller = live(&db, org, full.text.expose())
        .await?
        .ok_or("no session")?;
    let second = register(&db, &caller, &mut Authenticator::new(2)?).await??;
    assert_eq!(second.credential.name, None);

    let session = Presented::Session(caller.id);
    let rename = |presented, id, name: &'static str| {
        let db = &db;
        async move {
            let mut tx = db.store.organization(org).await?;
            let renamed = credential::rename(&mut tx, org, asha, presented, id, name).await?;
            tx.commit().await?;
            Ok::<_, Box<dyn Error>>(renamed)
        }
    };
    let renamed = rename(session, second.credential.id, " Phone ").await?;
    let renamed = renamed.map_err(|r| format!("{r:?}"))?;
    assert_eq!(renamed.name.as_deref(), Some("Phone"));
    assert_eq!(renamed.kind, CredentialKind::Passkey);
    assert_eq!(renamed.created_at, second.credential.created_at);
    let mut tx = db.store.organization(org).await?;
    let listed = credential::list(&mut tx, org, asha).await?;
    tx.commit().await?;
    let names: Vec<_> = listed
        .items
        .iter()
        .filter(|c| c.kind == CredentialKind::Passkey)
        .map(|c| c.name.as_deref())
        .collect();
    assert_eq!(names, [Some("Laptop"), Some("Phone")]);

    // A token renames nothing; nor does a bad name; a password and the recovery codes carry no name; another
    // person's id, or one that is no credential, is not found.
    let token = Presented::Token(krishiv_platform_types::TokenId::from_uuid(Uuid::new_v4()));
    assert_eq!(
        rename(token, second.credential.id, "Stolen").await?,
        Err(RenameRefused::SessionRequired)
    );
    assert!(matches!(
        rename(session, second.credential.id, "a\u{7}b").await?,
        Err(RenameRefused::Name(_))
    ));
    let kinds = |kind: CredentialKind| {
        listed
            .items
            .iter()
            .find(|c| c.kind == kind)
            .map(|c| c.id)
            .ok_or("no such credential")
    };
    assert_eq!(
        rename(session, kinds(CredentialKind::Password)?, "x").await?,
        Err(RenameRefused::NotRenamable)
    );
    assert_eq!(
        rename(session, kinds(CredentialKind::Recovery)?, "x").await?,
        Err(RenameRefused::NotRenamable)
    );
    let mut tx = db.store.organization(org).await?;
    let stranger = credential::rename(
        &mut tx,
        org,
        Uuid::new_v4(),
        session,
        second.credential.id,
        "x",
    )
    .await?;
    tx.commit().await?;
    assert_eq!(stranger, Err(RenameRefused::NotFound));
    let mut tx = db.store.organization(org).await?;
    let name: Option<String> = sqlx::query_scalar("SELECT name FROM credentials WHERE id = $1")
        .bind(uuid_of(&second.credential.id)?)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    assert_eq!(name.as_deref(), Some("Phone"));
    Ok(())
}

/// Sets the organization's `sign_in.methods`.
async fn methods(db: &TestDb, org: Uuid, value: &str) -> TestResult {
    let mut conn = db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO org_settings (org_id, key, value) VALUES ($1, 'sign_in.methods', to_jsonb($2::text)) \
         ON CONFLICT (org_id, key) DO UPDATE SET value = excluded.value",
    )
    .bind(org)
    .bind(value)
    .execute(&mut conn)
    .await?;
    Ok(())
}

/// A password sign-in of Asha that leaves a step; its cookie's text.
async fn step(db: &TestDb, org: Uuid) -> Result<String, Box<dyn Error>> {
    let Attempt { tx, outcome } = sign_in::password(
        &db.store,
        org,
        "asha@example.com",
        PASSWORD,
        &Origin::default(),
    )
    .await?;
    tx.commit().await?;
    let Outcome::SecondStep { step, .. } = outcome else {
        return Err(format!("{outcome:?}").into());
    };
    Ok(step.text.expose().to_owned())
}

#[tokio::test]
async fn the_options_ask_for_a_discoverable_credential_and_user_verification() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha, enrol) = enrolling(&db).await?;
    let party = party()?;
    let mut tx = db.store.organization(org).await?;
    let challenge = passkey::register_begin(&mut tx, &party, org, asha).await?;
    tx.commit().await?;
    let selection = &challenge.options["publicKey"]["authenticatorSelection"];
    assert_eq!(selection["residentKey"], "required");
    assert_eq!(selection["requireResidentKey"], true);
    assert_eq!(selection["userVerification"], "required");

    let mut key = Authenticator::new(1)?;
    register(&db, &enrol, &mut key).await??;
    let alone = begin(&db, org, None).await??;
    assert_eq!(alone.options["publicKey"]["userVerification"], "required");
    let step = step(&db, org).await?;
    let second = begin(&db, org, Some(&step)).await??;
    assert_eq!(second.options["publicKey"]["userVerification"], "required");
    Ok(())
}

#[tokio::test]
async fn presence_without_verification_is_refused_at_every_ceremony() -> TestResult {
    let db = TestDb::new().await?;
    let (org, _, enrol) = enrolling(&db).await?;
    let mut lax = Authenticator::new(2)?;
    lax.verified = false;
    let refused = register(&db, &enrol, &mut lax).await?;
    assert!(
        matches!(refused, Err(PasskeyError::Refused(_))),
        "{refused:?}"
    );

    let mut key = Authenticator::new(1)?;
    register(&db, &enrol, &mut key).await??;
    key.verified = false;
    let challenge = begin(&db, org, None).await??;
    let alone = finish(
        &db,
        org,
        None,
        &response(&challenge, key.assert(&challenge, false)?),
    )
    .await??;
    assert_eq!(failure(&alone), Some(Failure::Refused));

    let step = step(&db, org).await?;
    let challenge = begin(&db, org, Some(&step)).await??;
    let second = finish(
        &db,
        org,
        Some(&step),
        &response(&challenge, key.assert(&challenge, false)?),
    )
    .await??;
    assert_eq!(failure(&second), Some(Failure::Refused));
    let tries: i64 = scalar(&db, org, "SELECT sum(tries)::bigint FROM sign_in_steps").await?;
    assert_eq!(tries, 1, "the refusal counts against the step");
    Ok(())
}

#[tokio::test]
async fn passkey_only_refuses_a_credential_that_is_not_discoverable() -> TestResult {
    let db = TestDb::new().await?;
    let (org, _, enrol) = enrolling(&db).await?;
    methods(&db, org, "passkey_only").await?;
    let mut key = Authenticator::new(1)?;
    key.extensions = json!({ "credProps": { "rk": false } });
    let refused = register(&db, &enrol, &mut key).await?;
    assert!(
        matches!(refused, Err(PasskeyError::Refused(_))),
        "{refused:?}"
    );
    assert!(refused.as_ref().err().is_some_and(PasskeyError::commits));
    assert_eq!(
        scalar(
            &db,
            org,
            "SELECT count(*) FROM credentials WHERE kind = 'passkey'"
        )
        .await?,
        0
    );
    key.extensions = json!({ "credProps": { "rk": true } });
    register(&db, &enrol, &mut key).await??;
    Ok(())
}

#[tokio::test]
async fn the_default_methods_take_a_credential_that_is_not_discoverable() -> TestResult {
    // Such a key is still a second step.
    let db = TestDb::new().await?;
    let (_, _, enrol) = enrolling(&db).await?;
    let mut key = Authenticator::new(1)?;
    key.extensions = json!({ "credProps": { "rk": false } });
    register(&db, &enrol, &mut key).await??;
    Ok(())
}

#[tokio::test]
async fn a_second_step_checks_the_counter_against_the_row_not_the_begin() -> TestResult {
    let db = TestDb::new().await?;
    let (org, _, enrol) = enrolling(&db).await?;
    let mut key = Authenticator::new(1)?;
    register(&db, &enrol, &mut key).await??;

    // The step's ceremony begins with the stored counter at 1.
    let step = step(&db, org).await?;
    let pending = begin(&db, org, Some(&step)).await??;
    // The real authenticator signs in alone meanwhile: the row's counter goes to 5.
    key.counter = 4;
    let challenge = begin(&db, org, None).await??;
    let outcome = finish(
        &db,
        org,
        None,
        &response(&challenge, key.assert(&challenge, false)?),
    )
    .await??;
    assert!(
        matches!(outcome, SignInOutcome::SignedIn { .. }),
        "{outcome:?}"
    );
    // A clone answers the pending ceremony with 2: above the begin's copy, below the row.
    key.counter = 1;
    let cloned = finish(
        &db,
        org,
        Some(&step),
        &response(&pending, key.assert(&pending, false)?),
    )
    .await??;
    assert_eq!(failure(&cloned), Some(Failure::Refused));
    let tries: i64 = scalar(&db, org, "SELECT sum(tries)::bigint FROM sign_in_steps").await?;
    assert_eq!(tries, 1, "the clone counts against the step");
    Ok(())
}

#[tokio::test]
async fn a_malformed_answer_spends_its_ceremony() -> TestResult {
    let db = TestDb::new().await?;
    let (org, _, _) = enrolling(&db).await?;
    let challenge = begin(&db, org, None).await??;
    let malformed = finish(&db, org, None, &response(&challenge, json!({ "id": 7 }))).await?;
    assert!(
        matches!(malformed, Err(PasskeyError::Malformed(_))),
        "{malformed:?}"
    );
    assert!(malformed.as_ref().err().is_some_and(PasskeyError::commits));
    assert_eq!(
        scalar(&db, org, "SELECT count(*) FROM passkey_ceremonies").await?,
        0
    );
    Ok(())
}

/// Moves every ceremony of the organization past its end.
async fn expire(db: &TestDb) -> TestResult {
    let mut conn = db.connect_admin().await?;
    sqlx::query(
        "UPDATE passkey_ceremonies SET expires_at = clock_timestamp() - interval '1 second'",
    )
    .execute(&mut conn)
    .await?;
    Ok(())
}

#[tokio::test]
async fn a_ceremony_past_its_end_answers_nothing() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha, enrol) = enrolling(&db).await?;
    let party = party()?;

    // Registration.
    let mut key = Authenticator::new(1)?;
    let mut tx = db.store.organization(org).await?;
    let challenge = passkey::register_begin(&mut tx, &party, org, asha).await?;
    tx.commit().await?;
    let answer = named(response(&challenge, key.register(&challenge)?), None);
    expire(&db).await?;
    let mut tx = db.store.organization(org).await?;
    let late = passkey::register_finish(&mut tx, &party, &enrol, &answer, &Origin::default()).await;
    tx.commit().await?;
    assert!(
        matches!(late, Err(PasskeyError::UnknownCeremony)),
        "{late:?}"
    );
    register(&db, &enrol, &mut key).await??;

    // A passkey alone.
    let challenge = begin(&db, org, None).await??;
    let answer = response(&challenge, key.assert(&challenge, false)?);
    expire(&db).await?;
    let late = finish(&db, org, None, &answer).await??;
    assert_eq!(failure(&late), Some(Failure::UnknownCeremony));

    // A second step.
    let step = step(&db, org).await?;
    let challenge = begin(&db, org, Some(&step)).await??;
    let answer = response(&challenge, key.assert(&challenge, false)?);
    expire(&db).await?;
    let late = finish(&db, org, Some(&step), &answer).await??;
    assert_eq!(failure(&late), Some(Failure::UnknownCeremony));
    Ok(())
}

#[tokio::test]
async fn the_sweep_deletes_ended_ceremonies_and_steps_only() -> TestResult {
    use krishiv_platform_store::queue::housekeeping::{ExpiredSignIns, Step, Work as _};

    let db = TestDb::new().await?;
    let (org, _, enrol) = enrolling(&db).await?;
    let mut key = Authenticator::new(1)?;
    register(&db, &enrol, &mut key).await??;
    let _ended_step = step(&db, org).await?;
    begin(&db, org, None).await??;
    begin(&db, org, None).await??;
    expire(&db).await?;
    let mut conn = db.connect_admin().await?;
    sqlx::query("UPDATE sign_in_steps SET expires_at = clock_timestamp() - interval '1 second'")
        .execute(&mut conn)
        .await?;
    // Live rows: one ceremony, one step.
    let live_step = step(&db, org).await?;
    begin(&db, org, Some(&live_step)).await??;

    // A batch of one: the first steps leave more, the last finds nothing.
    let sweep = ExpiredSignIns::with_batch(1);
    let now = jiff::Timestamp::now();
    let mut steps = 0;
    loop {
        let mut tx = db.store.cross_organization().await?;
        let step = sweep.run(&mut tx, now).await?;
        tx.commit().await?;
        steps += 1;
        if step == Step::Done {
            break;
        }
        assert!(steps < 10, "the sweep ends");
    }
    assert!(steps >= 2, "a batch of one takes more than one step");
    assert_eq!(
        scalar(&db, org, "SELECT count(*) FROM passkey_ceremonies").await?,
        1
    );
    assert_eq!(
        scalar(&db, org, "SELECT count(*) FROM sign_in_steps").await?,
        1
    );
    Ok(())
}

#[tokio::test]
async fn two_registrations_at_once_answer_one_set_of_codes() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha, enrol) = enrolling(&db).await?;
    let party = party()?;
    let full = Live {
        stage: Stage::Full,
        ..enrol.clone()
    };
    let mut answers = Vec::new();
    for seed in [1, 2] {
        let mut tx = db.store.organization(org).await?;
        let challenge = passkey::register_begin(&mut tx, &party, org, asha).await?;
        tx.commit().await?;
        let answer = Authenticator::new(seed)?.register(&challenge)?;
        answers.push(named(response(&challenge, answer), None));
    }
    // The first finish runs and holds its transaction open; the second runs meanwhile, and the first commits a
    // moment later. Without the person's lock the second would read "first" before the first's passkey commits.
    let mut first_tx = db.store.organization(org).await?;
    let first = passkey::register_finish(
        &mut first_tx,
        &party,
        &full,
        &answers[0],
        &Origin::default(),
    )
    .await?;
    let mut second_tx = db.store.organization(org).await?;
    let origin = Origin::default();
    let (second, committed) = tokio::join!(
        passkey::register_finish(&mut second_tx, &party, &full, &answers[1], &origin),
        async move {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            first_tx.commit().await
        }
    );
    committed?;
    let second = second?;
    second_tx.commit().await?;
    assert_eq!(first.recovery_codes.len(), 10);
    assert!(
        second.recovery_codes.is_empty(),
        "the second saw the first's passkey"
    );
    assert_eq!(
        scalar(
            &db,
            org,
            "SELECT count(*) FROM credentials WHERE kind = 'recovery'"
        )
        .await?,
        10,
        "one set of codes"
    );
    Ok(())
}

/// A session ended between the request's check and the finish (a new code, a reset) registers nothing.
#[tokio::test]
async fn a_session_that_ended_registers_no_passkey() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha, enrol) = enrolling(&db).await?;
    let full = Live {
        stage: Stage::Full,
        ..enrol.clone()
    };
    let mut tx = db.store.organization(org).await?;
    sqlx::query("DELETE FROM sessions WHERE org_id = $1 AND principal_id = $2")
        .bind(org)
        .bind(asha)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    for (seed, caller) in [(1, &enrol), (2, &full)] {
        let refused = register(&db, caller, &mut Authenticator::new(seed)?).await?;
        assert!(
            matches!(refused, Err(PasskeyError::SessionEnded)),
            "{refused:?}"
        );
    }
    let kept = "SELECT count(*) FROM credentials WHERE kind IN ('passkey', 'recovery')";
    assert_eq!(scalar(&db, org, kept).await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_refused_registration_leaves_the_enrolment_window() -> TestResult {
    let db = TestDb::new().await?;
    let (org, _, enrol) = enrolling(&db).await?;
    let open = "SELECT count(*) FROM principals WHERE enrol_until IS NOT NULL AND kind = 'person'";
    let before = scalar(&db, org, open).await?;
    assert!(before > 0, "the person is inside the enrolment window");
    // Another person of the organization already holds the authenticator's credential id.
    let mut conn = db.connect_admin().await?;
    let bo = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
         VALUES ($1, $2, 'person', 'Bo', 'bo', 'bo@example.com', 'bo@example.com')",
    )
    .bind(org)
    .bind(bo)
    .execute(&mut conn)
    .await?;
    sqlx::query(
        "INSERT INTO credentials (org_id, id, principal_id, kind, secret, credential_id) \
         VALUES ($1, gen_random_uuid(), $2, 'passkey', '\\x00', $3)",
    )
    .bind(org)
    .bind(bo)
    .bind(vec![3_u8; 16])
    .execute(&mut conn)
    .await?;
    let taken = register(&db, &enrol, &mut Authenticator::new(3)?).await?;
    assert!(
        matches!(taken, Err(PasskeyError::AlreadyRegistered)),
        "{taken:?}"
    );
    assert!(taken.as_ref().err().is_some_and(PasskeyError::commits));
    assert_eq!(
        scalar(&db, org, open).await?,
        before,
        "the refusal leaves enrol_until as it was"
    );
    Ok(())
}
