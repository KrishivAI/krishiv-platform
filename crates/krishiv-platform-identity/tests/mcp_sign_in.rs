// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! An MCP client's sign-in, store side: a consent, its code and its refresh tokens, each good once, and the ways a
//! consent ends with every token it gave. Needs `KRISHIV_PLATFORM_TEST_DATABASE_URL`.

use std::error::Error;
use std::time::Duration;

use krishiv_platform_identity::mcp_sign_in::{
    self, CODE_PREFIX, Consent, Grant, REFRESH_PREFIX, Spent, issue_code, org_of, redeem_code,
    refresh, register,
};
use krishiv_platform_identity::person;
use krishiv_platform_identity::session::{self, Origin, Stage};
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_store::queue::housekeeping::{ExpiredSignIns, Step, Work as _};
use krishiv_platform_testkit::TestDb;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;
type SendResult<T> = Result<T, Box<dyn Error + Send + Sync>>;

const REDIRECT: &str = "http://127.0.0.1:50123/callback";
// RFC 7636, appendix B.
const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";

/// An organization with a workspace, a person in a full session, and a registered client.
struct World {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    person: Uuid,
    session: Uuid,
    client: Uuid,
}

impl World {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let mut tx = db.store.cross_organization().await?;
        let org = init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None)
            .await?
            .org_id;
        let link = mint_link(&mut tx, org, LinkKind::Setup).await?;
        tx.commit().await?;
        let mut made = redeem(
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
        let person = made.principal_id;
        let origin = Origin {
            client: None,
            address: None,
        };
        session::open(&mut made.tx, org, person, Stage::Full, &origin).await?;
        made.tx.commit().await?;

        let ws = Uuid::new_v4();
        let mut admin = db.connect_admin().await?;
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('eu-1', 'sales-1')")
            .execute(&mut admin)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region, state) \
             VALUES ($1, $2, 'sales', 'sales', 'sales-1', 'eu-1', 'active')",
        )
        .bind(org)
        .bind(ws)
        .execute(&mut admin)
        .await?;
        let mut tx = db.store.organization(org).await?;
        let session: Uuid = sqlx::query_scalar("SELECT id FROM sessions WHERE principal_id = $1")
            .bind(person)
            .fetch_one(&mut *tx)
            .await?;
        let client = register(&mut tx, org, "Editor", &[REDIRECT.to_owned()], None)
            .await?
            .ok_or("the client is registered")?
            .id;
        tx.commit().await?;
        Ok(Self {
            db,
            org,
            ws,
            person,
            session,
            client,
        })
    }

    fn consent(&self) -> Consent<'static> {
        Consent {
            client: self.client,
            redirect_uri: REDIRECT,
            challenge: CHALLENGE,
            workspace: self.ws,
            principal: self.person,
            session: self.session,
        }
    }

    /// The code of a new consent.
    async fn code(&self) -> Result<String, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let code = issue_code(&mut tx, self.org, &self.consent())
            .await?
            .ok_or("the consent makes a code")?;
        tx.commit().await?;
        Ok(code.expose().to_owned())
    }

    /// Spends `code` as the world's client would, with `redirect` and `verifier`.
    async fn spend(
        &self,
        code: &str,
        redirect: &str,
        verifier: &str,
    ) -> Result<Spent, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let spent = redeem_code(
            &mut tx,
            self.org,
            self.ws,
            self.client,
            code,
            redirect,
            verifier,
        )
        .await?;
        tx.commit().await?;
        Ok(spent)
    }

    async fn refresh(&self, text: &str) -> Result<Spent, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let spent = refresh(&mut tx, self.org, self.ws, self.client, text).await?;
        tx.commit().await?;
        Ok(spent)
    }

    /// A redeemed consent with one live access token `jti`: its grant and its refresh token.
    async fn signed_in(&self, jti: &str) -> Result<(Grant, String), Box<dyn Error>> {
        let code = self.code().await?;
        let (grant, text) = good(self.spend(&code, REDIRECT, VERIFIER).await?)?;
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO mcp_token_ids (org_id, workspace_id, jti, principal_id, client_id, expires_at, consent_id) \
             VALUES ($1, $2, $3, $4, $5, now() + interval '15 minutes', $6)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(jti)
        .bind(self.person)
        .bind(self.client.to_string())
        .bind(grant.consent_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok((grant, text))
    }

    /// How many consents, refresh tokens and access tokens there are, read past the row policies.
    async fn left(&self) -> Result<(i64, i64, i64), Box<dyn Error>> {
        let mut admin = self.db.connect_admin().await?;
        Ok(sqlx::query_as(
            "SELECT (SELECT count(*) FROM oauth_consents), (SELECT count(*) FROM oauth_refresh_tokens), \
                    (SELECT count(*) FROM mcp_token_ids)",
        )
        .fetch_one(&mut admin)
        .await?)
    }

    async fn admin(&self, sql: &'static str) -> TestResult {
        let mut admin = self.db.connect_admin().await?;
        sqlx::query(sql).execute(&mut admin).await?;
        Ok(())
    }

    /// Waits, for at most 10 s, until the backend `pid` waits on a lock.
    async fn blocked_on_a_lock(&self, pid: i32) -> TestResult {
        let mut admin = self.db.connect_admin().await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let waiting: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE pid = $1 AND wait_event_type = 'Lock')",
            )
            .bind(pid)
            .fetch_one(&mut admin)
            .await?;
            if waiting {
                return Ok(());
            }
            if tokio::time::Instant::now() > deadline {
                return Err(format!("backend {pid} never waited on a lock within 10 s").into());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

fn good(spent: Spent) -> Result<(Grant, String), Box<dyn Error>> {
    match spent {
        Spent::Good { grant, refresh } => Ok((grant, refresh.expose().to_owned())),
        other => Err(format!("not good: {other:?}").into()),
    }
}

#[tokio::test]
async fn a_code_is_good_once_and_its_second_use_ends_the_consent() -> TestResult {
    let w = World::new().await?;
    let code = w.code().await?;
    assert_eq!(org_of(CODE_PREFIX, &code), Some(w.org));
    assert_eq!(org_of(REFRESH_PREFIX, &code), None);
    let (grant, text) = good(w.spend(&code, REDIRECT, VERIFIER).await?)?;
    assert_eq!(
        (grant.workspace_id, grant.principal_id, grant.client_id),
        (w.ws, w.person, w.client)
    );
    assert_eq!(org_of(REFRESH_PREFIX, &text), Some(w.org));
    assert_eq!(w.left().await?, (1, 1, 0));

    assert!(matches!(
        w.spend(&code, REDIRECT, VERIFIER).await?,
        Spent::Reused(_)
    ));
    assert_eq!(w.left().await?, (0, 0, 0));
    assert!(matches!(w.refresh(&text).await?, Spent::Refused));
    Ok(())
}

#[tokio::test]
async fn a_code_with_a_wrong_proof_or_address_or_past_its_end_is_spent() -> TestResult {
    let w = World::new().await?;
    let wrong = "a".repeat(43);
    for (redirect, verifier) in [
        (REDIRECT, wrong.as_str()),
        (REDIRECT, CHALLENGE),
        ("http://127.0.0.1:50124/callback", VERIFIER),
    ] {
        let code = w.code().await?;
        assert!(matches!(
            w.spend(&code, redirect, verifier).await?,
            Spent::Refused
        ));
        assert!(
            matches!(w.spend(&code, REDIRECT, VERIFIER).await?, Spent::Refused),
            "a second try after {redirect} {verifier}"
        );
    }
    let code = w.code().await?;
    w.admin("UPDATE oauth_consents SET expires_at = clock_timestamp() - interval '1 second'")
        .await?;
    assert!(matches!(
        w.spend(&code, REDIRECT, VERIFIER).await?,
        Spent::Refused
    ));
    assert_eq!(w.left().await?, (0, 0, 0));
    Ok(())
}

#[tokio::test]
async fn another_client_or_workspace_spends_nothing() -> TestResult {
    let w = World::new().await?;
    let code = w.code().await?;
    let other = Uuid::new_v4();
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    for (ws, client) in [(w.ws, other), (other, w.client)] {
        let spent = redeem_code(&mut tx, w.org, ws, client, &code, REDIRECT, VERIFIER).await?;
        assert!(matches!(spent, Spent::Refused));
    }
    tx.commit().await?;
    let (_, text) = good(w.spend(&code, REDIRECT, VERIFIER).await?)?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    for (ws, client) in [(w.ws, other), (other, w.client)] {
        let spent = refresh(&mut tx, w.org, ws, client, &text).await?;
        assert!(matches!(spent, Spent::Refused));
    }
    tx.commit().await?;
    good(w.refresh(&text).await?)?;
    Ok(())
}

#[tokio::test]
async fn a_refresh_token_is_good_once_and_its_second_use_ends_every_token() -> TestResult {
    let w = World::new().await?;
    let (first, one) = w.signed_in("j1").await?;
    let (second, two) = good(w.refresh(&one).await?)?;
    assert_eq!(first, second);
    let (_, three) = good(w.refresh(&two).await?)?;
    assert_eq!(w.left().await?, (1, 3, 1));
    assert!(matches!(w.refresh(&one).await?, Spent::Reused(_)));
    assert_eq!(w.left().await?, (0, 0, 0));
    assert!(matches!(w.refresh(&three).await?, Spent::Refused));
    Ok(())
}

#[tokio::test]
async fn no_refresh_moves_the_consents_end_or_outlives_it() -> TestResult {
    let w = World::new().await?;
    let (_, one) = w.signed_in("j1").await?;
    w.admin("UPDATE oauth_consents SET expires_at = date_trunc('day', now()) + interval '2 days'")
        .await?;
    let (_, two) = good(w.refresh(&one).await?)?;
    let mut admin = w.db.connect_admin().await?;
    let same: bool = sqlx::query_scalar(
        "SELECT expires_at = date_trunc('second', expires_at) AND expires_at < now() + interval '3 days' \
         FROM oauth_consents",
    )
    .fetch_one(&mut admin)
    .await?;
    assert!(same, "the refresh moved the consent's end");
    w.admin("UPDATE oauth_consents SET expires_at = clock_timestamp() - interval '1 second'")
        .await?;
    assert!(matches!(w.refresh(&two).await?, Spent::Refused));
    Ok(())
}

#[tokio::test]
async fn a_person_who_is_not_active_spends_nothing() -> TestResult {
    let w = World::new().await?;
    let (_, text) = w.signed_in("j1").await?;
    let code = w.code().await?;
    w.admin("UPDATE principals SET state = 'deactivated'")
        .await?;
    assert!(matches!(w.refresh(&text).await?, Spent::Refused));
    assert!(matches!(
        w.spend(&code, REDIRECT, VERIFIER).await?,
        Spent::Refused
    ));
    Ok(())
}

/// The second use of a refresh token waits for the first, and ends the token that the first one made.
#[tokio::test]
async fn a_reuse_racing_a_refresh_ends_the_new_token_too() -> TestResult {
    let w = World::new().await?;
    let (_, one) = w.signed_in("j1").await?;
    let mut held = w.db.store.workspace(w.org, w.ws).await?;
    let (_, two) = good(refresh(&mut held, w.org, w.ws, w.client, &one).await?)?;

    let (store, org, ws, client) = (w.db.store.clone(), w.org, w.ws, w.client);
    let (pid_tx, pid_rx) = tokio::sync::oneshot::channel();
    let again = tokio::spawn(async move {
        let mut tx = store.workspace(org, ws).await?;
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await?;
        let _ = pid_tx.send(pid);
        let spent = refresh(&mut tx, org, ws, client, &one)
            .await
            .map_err(|e| e.to_string())?;
        tx.commit().await?;
        SendResult::Ok(matches!(spent, Spent::Reused(_)))
    });
    w.blocked_on_a_lock(pid_rx.await?).await?;
    held.commit().await?;
    assert!(
        again.await?.map_err(|e| e.to_string())?,
        "the second use was not seen as one"
    );
    assert_eq!(w.left().await?, (0, 0, 0));
    assert!(matches!(w.refresh(&two).await?, Spent::Refused));
    Ok(())
}

#[tokio::test]
async fn signing_out_everywhere_ends_every_consent_and_its_tokens() -> TestResult {
    let w = World::new().await?;
    let (_, text) = w.signed_in("j1").await?;
    w.signed_in("j2").await?;
    let code = w.code().await?;
    assert_eq!(w.left().await?, (3, 2, 2));
    // An organization transaction, which the workspace policy of `mcp_token_ids` shows no row: the cascade ends them.
    let mut tx = w.db.store.organization(w.org).await?;
    session::end_all(&mut tx, w.org, w.person).await?;
    tx.commit().await?;
    assert_eq!(w.left().await?, (0, 0, 0));
    assert!(matches!(w.refresh(&text).await?, Spent::Refused));
    assert!(matches!(
        w.spend(&code, REDIRECT, VERIFIER).await?,
        Spent::Refused
    ));
    // The ended session consents to nothing more.
    let mut tx = w.db.store.organization(w.org).await?;
    assert!(issue_code(&mut tx, w.org, &w.consent()).await?.is_none());
    Ok(())
}

#[tokio::test]
async fn an_admins_reset_ends_every_consent_and_its_tokens() -> TestResult {
    let w = World::new().await?;
    let (_, text) = w.signed_in("j1").await?;
    let code = w.code().await?;
    assert_eq!(w.left().await?, (2, 1, 1));
    let mut tx = w.db.store.organization(w.org).await?;
    person::reset(&mut tx, w.org, w.person).await?;
    tx.commit().await?;
    assert_eq!(w.left().await?, (0, 0, 0));
    assert!(matches!(w.refresh(&text).await?, Spent::Refused));
    assert!(matches!(
        w.spend(&code, REDIRECT, VERIFIER).await?,
        Spent::Refused
    ));
    Ok(())
}

#[tokio::test]
async fn a_reactivated_person_gets_no_consent_back() -> TestResult {
    let w = World::new().await?;
    let (_, text) = w.signed_in("j1").await?;
    let code = w.code().await?;
    // The last admin cannot be deactivated.
    w.admin("DELETE FROM org_role_bindings WHERE role = 'org_admin'")
        .await?;
    let mut tx = w.db.store.organization(w.org).await?;
    let done = person::deactivate(&mut tx, &[], w.org, w.person, w.person, None).await?;
    assert!(done.is_ok_and(|d| d.changed));
    tx.commit().await?;
    assert_eq!(w.left().await?, (0, 0, 0));
    let mut tx = w.db.store.organization(w.org).await?;
    let back = person::reactivate(&mut tx, w.org, w.person, w.person).await?;
    assert!(back.is_ok_and(|(_, changed)| changed));
    tx.commit().await?;
    assert!(matches!(w.refresh(&text).await?, Spent::Refused));
    assert!(matches!(
        w.spend(&code, REDIRECT, VERIFIER).await?,
        Spent::Refused
    ));
    Ok(())
}

#[tokio::test]
async fn signing_out_everywhere_ends_the_tokens_of_every_workspace() -> TestResult {
    let mut w = World::new().await?;
    let (first, _) = w.signed_in("j1").await?;
    let other = Uuid::new_v4();
    let mut admin = w.db.connect_admin().await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('eu-1', 'stock-1')")
        .execute(&mut admin)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region, state) \
         VALUES ($1, $2, 'stock', 'stock', 'stock-1', 'eu-1', 'active')",
    )
    .bind(w.org)
    .bind(other)
    .execute(&mut admin)
    .await?;
    w.ws = other;
    w.signed_in("j2").await?;
    assert_eq!(w.left().await?, (2, 2, 2));
    // No policy holds a foreign key's check, so the key itself names the workspace: a token of this one cannot hang
    // from the other one's consent.
    let crossed = sqlx::query("UPDATE mcp_token_ids SET consent_id = $1 WHERE jti = 'j2'")
        .bind(first.consent_id)
        .execute(&mut admin)
        .await;
    assert!(
        crossed.as_ref().is_err_and(|e| e
            .as_database_error()
            .is_some_and(|d| d.is_foreign_key_violation())),
        "{crossed:?}"
    );
    let mut tx = w.db.store.organization(w.org).await?;
    session::end_all(&mut tx, w.org, w.person).await?;
    tx.commit().await?;
    assert_eq!(w.left().await?, (0, 0, 0));
    Ok(())
}

#[tokio::test]
async fn a_consent_waiting_on_a_sign_out_everywhere_makes_no_code() -> TestResult {
    let w = World::new().await?;
    let mut out = w.db.store.organization(w.org).await?;
    session::end_all(&mut out, w.org, w.person).await?;
    let (store, org, consent) = (w.db.store.clone(), w.org, w.consent());
    let (pid_tx, pid_rx) = tokio::sync::oneshot::channel();
    let made = tokio::spawn(async move {
        let mut tx = store.organization(org).await?;
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await?;
        let _ = pid_tx.send(pid);
        let code = issue_code(&mut tx, org, &consent)
            .await
            .map_err(|e| e.to_string())?;
        tx.commit().await?;
        SendResult::Ok(code.is_some())
    });
    w.blocked_on_a_lock(pid_rx.await?).await?;
    out.commit().await?;
    assert!(
        !made.await?.map_err(|e| e.to_string())?,
        "a consent after the sign-out was made"
    );
    assert_eq!(w.left().await?, (0, 0, 0));
    Ok(())
}

#[tokio::test]
async fn a_sign_out_everywhere_waiting_on_a_consent_ends_it() -> TestResult {
    let w = World::new().await?;
    let mut held = w.db.store.organization(w.org).await?;
    let code = issue_code(&mut held, w.org, &w.consent())
        .await?
        .ok_or("the consent makes a code")?;
    let (store, org, person) = (w.db.store.clone(), w.org, w.person);
    let (pid_tx, pid_rx) = tokio::sync::oneshot::channel();
    let out = tokio::spawn(async move {
        let mut tx = store.organization(org).await?;
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await?;
        let _ = pid_tx.send(pid);
        session::end_all(&mut tx, org, person)
            .await
            .map_err(|e| e.to_string())?;
        tx.commit().await?;
        SendResult::Ok(())
    });
    w.blocked_on_a_lock(pid_rx.await?).await?;
    held.commit().await?;
    out.await?.map_err(|e| e.to_string())?;
    assert_eq!(w.left().await?, (0, 0, 0));
    assert!(matches!(
        w.spend(code.expose(), REDIRECT, VERIFIER).await?,
        Spent::Refused
    ));
    Ok(())
}

#[tokio::test]
async fn the_sweep_deletes_ended_consents_with_their_tokens_only() -> TestResult {
    let w = World::new().await?;
    w.signed_in("ended-1").await?;
    w.signed_in("ended-2").await?;
    w.admin("UPDATE oauth_consents SET expires_at = clock_timestamp() - interval '1 second'")
        .await?;
    let (_, live) = w.signed_in("live").await?;

    let sweep = ExpiredSignIns::with_batch(1);
    let now = jiff::Timestamp::now();
    let mut steps = 0;
    loop {
        let mut tx = w.db.store.cross_organization().await?;
        let step = sweep.run(&mut tx, now).await?;
        tx.commit().await?;
        steps += 1;
        if step == Step::Done {
            break;
        }
        assert!(steps < 10, "the sweep ends");
    }
    assert!(steps >= 2, "a batch of one takes more than one step");
    assert_eq!(w.left().await?, (1, 1, 1));
    good(w.refresh(&live).await?)?;
    Ok(())
}

#[tokio::test]
async fn a_registration_removes_clients_unused_for_a_day_only() -> TestResult {
    let w = World::new().await?;
    let mut tx = w.db.store.organization(w.org).await?;
    let unused = register(&mut tx, w.org, "Unused", &[REDIRECT.to_owned()], None)
        .await?
        .ok_or("registered")?;
    tx.commit().await?;
    // The world's client is as old, but a person consented to it.
    w.code().await?;
    w.admin("UPDATE oauth_clients SET registered_at = now() - interval '25 hours'")
        .await?;
    let mut tx = w.db.store.organization(w.org).await?;
    let new = register(&mut tx, w.org, "New", &[REDIRECT.to_owned()], None)
        .await?
        .ok_or("registered")?;
    let mut known = Vec::new();
    for id in [unused.id, w.client, new.id] {
        known.push(mcp_sign_in::client(&mut tx, w.org, id).await?.is_some());
    }
    assert_eq!(known, [false, true, true]);
    for (name, uris) in [
        ("", vec![REDIRECT.to_owned()]),
        ("Editor", vec![]),
        ("Editor", vec!["https://example.com/cb".to_owned()]),
        ("Editor", vec![REDIRECT.to_owned(); 9]),
    ] {
        assert!(register(&mut tx, w.org, name, &uris, None).await?.is_none());
    }
    Ok(())
}
