// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The store side of the token exchange against a migrated database: a trust rule belongs to one service principal,
//! an `exchange` token names its rule and goes with it, acts as the service principal and is not in its list of
//! tokens; deactivation deletes the tokens and keeps the rules, reactivation records its time, deletion of the
//! service principal takes its rules; the housekeeping sweep deletes ended API tokens only. Needs
//! `KRISHIV_PLATFORM_TEST_DATABASE_URL`.

use std::error::Error;

use krishiv_platform_identity::org::Named;
use krishiv_platform_identity::service_principal;
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::token::{self, Expiry, NewRow};
use krishiv_platform_identity::{TokenKind, TokenScope};
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_store::queue::housekeeping::{ExpiredSignIns, Step, Work as _};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{PlatformId as _, ServicePrincipalId, TokenId};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

struct World {
    db: TestDb,
    org: Uuid,
    asha: Uuid,
    sp: ServicePrincipalId,
}

impl World {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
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
        let (org, asha) = (made.org_id, made.principal_id);
        made.tx.commit().await?;
        let mut tx = db.store.organization(org).await?;
        let sp = service_principal::create(
            &mut tx,
            org,
            &Named {
                name: "deployer".to_owned(),
            },
        )
        .await?
        .map_err(|r| format!("made: {r:?}"))?;
        tx.commit().await?;
        Ok(Self {
            db,
            org,
            asha,
            sp: sp.id,
        })
    }

    /// A trust rule of the service principal, made in the organization's transaction; its id.
    async fn rule(&self) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::new_v4();
        let mut tx = self.db.store.organization(self.org).await?;
        sqlx::query(
            "INSERT INTO trust_rules (org_id, id, principal_id, provider, issuer, claims, created_by) \
             VALUES ($1, $2, $3, 'github', 'https://token.actions.githubusercontent.com', \
                     '{\"repository\": \"acme/app\"}', $4)",
        )
        .bind(self.org)
        .bind(id)
        .bind(self.sp.as_uuid())
        .bind(self.asha)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// A token of `principal` of `kind` with `expiry`; for `rule`, turned into an exchange token of that rule (its
    /// text, hash and prefix those of an exchange token). Its id and text.
    async fn token(
        &self,
        principal: Uuid,
        kind: TokenKind,
        expiry: Expiry<'_>,
        rule: Option<Uuid>,
    ) -> Result<(TokenId, String), Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let made = token::create(
            &mut tx,
            self.org,
            &NewRow {
                kind,
                principal_id: principal,
                name: "ci",
                scope: TokenScope::Write,
                expiry,
                workspaces: &[],
            },
        )
        .await?
        .map_err(|r| format!("made: {r:?}"))?;
        let mut text = made.text.expose().to_owned();
        if let Some(rule) = rule {
            let rest = text.split_once('_').ok_or("a prefix")?.1;
            text = format!("kxat_{rest}");
            sqlx::query(
                "UPDATE api_tokens SET kind = 'exchange', rule_id = $2, hash = $3, \
                 prefix = 'kxat_' || substr(prefix, 6) WHERE org_id = $4 AND id = $1",
            )
            .bind(made.id.as_uuid())
            .bind(rule)
            .bind(token::hash(&text).as_slice())
            .bind(self.org)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok((made.id, text))
    }

    async fn find(&self, text: &str) -> Result<Option<token::Live>, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let live = token::find(&mut tx, text, None).await?;
        tx.commit().await?;
        Ok(live)
    }

    /// Counts the rows `sql` selects for the organization (`$1`) and the service principal (`$2`), as a superuser.
    async fn count(&self, sql: &'static str) -> Result<i64, Box<dyn Error>> {
        let mut admin = self.db.connect_admin().await?;
        Ok(sqlx::query_scalar(sql)
            .bind(self.org)
            .bind(self.sp.as_uuid())
            .fetch_one(&mut admin)
            .await?)
    }

    /// Runs `sql` for the organization (`$1`) as a superuser.
    async fn admin(&self, sql: &'static str) -> TestResult {
        let mut admin = self.db.connect_admin().await?;
        sqlx::query(sql).bind(self.org).execute(&mut admin).await?;
        Ok(())
    }
}

const TOKENS: &str = "SELECT count(*) FROM api_tokens WHERE org_id = $1 AND principal_id = $2";
const RULES: &str = "SELECT count(*) FROM trust_rules WHERE org_id = $1 AND principal_id = $2";

#[tokio::test]
async fn an_exchange_token_acts_as_its_service_principal_and_is_not_listed() -> TestResult {
    let w = World::new().await?;
    let rule = w.rule().await?;
    let sp = w.sp.as_uuid();
    let (_, exchanged) = w
        .token(sp, TokenKind::Service, Expiry::Longest, Some(rule))
        .await?;
    let (service, _) = w.token(sp, TokenKind::Service, Expiry::Never, None).await?;

    let live = w.find(&exchanged).await?.ok_or("found")?;
    assert_eq!(live.kind, TokenKind::Exchange);
    assert_eq!(live.principal_id, sp);
    assert!(live.kind.is_service());

    let mut tx = w.db.store.organization(w.org).await?;
    let page = token::list(&mut tx, w.org, sp, None, 10).await?;
    tx.commit().await?;
    let listed: Vec<_> = page.tokens.iter().map(|t| t.id).collect();
    assert_eq!(listed, [service], "only the service token is listed");
    Ok(())
}

#[tokio::test]
async fn an_exchange_token_names_its_rule_and_goes_with_it() -> TestResult {
    let w = World::new().await?;
    let sp = w.sp.as_uuid();
    let rule = w.rule().await?;
    let (_, text) = w
        .token(sp, TokenKind::Service, Expiry::Longest, Some(rule))
        .await?;

    // An exchange token without a rule, or another kind with one, is refused by the table.
    let (other, _) = w
        .token(sp, TokenKind::Service, Expiry::Longest, None)
        .await?;
    let mut tx = w.db.store.organization(w.org).await?;
    let no_rule =
        sqlx::query("UPDATE api_tokens SET kind = 'exchange' WHERE org_id = $2 AND id = $1")
            .bind(other.as_uuid())
            .bind(w.org)
            .execute(&mut *tx)
            .await;
    assert!(no_rule.is_err(), "an exchange token names its rule");
    tx.rollback().await?;
    let mut tx = w.db.store.organization(w.org).await?;
    let with_rule = sqlx::query("UPDATE api_tokens SET rule_id = $2 WHERE org_id = $3 AND id = $1")
        .bind(other.as_uuid())
        .bind(rule)
        .bind(w.org)
        .execute(&mut *tx)
        .await;
    assert!(with_rule.is_err(), "only an exchange token names a rule");
    tx.rollback().await?;
    // A rule of another principal is refused too.
    let (asha_token, _) = w
        .token(w.asha, TokenKind::Personal, Expiry::Longest, None)
        .await?;
    let mut tx = w.db.store.organization(w.org).await?;
    let foreign = sqlx::query(
        "UPDATE api_tokens SET kind = 'exchange', rule_id = $2 WHERE org_id = $3 AND id = $1",
    )
    .bind(asha_token.as_uuid())
    .bind(rule)
    .bind(w.org)
    .execute(&mut *tx)
    .await;
    assert!(foreign.is_err(), "the rule is the token holder's");
    tx.rollback().await?;

    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query("DELETE FROM trust_rules WHERE org_id = $2 AND id = $1")
        .bind(rule)
        .bind(w.org)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    assert!(w.find(&text).await?.is_none(), "the rule took its token");
    assert_eq!(w.count(TOKENS).await?, 1, "the service token stays");
    Ok(())
}

#[tokio::test]
async fn deactivation_keeps_the_rules_and_reactivation_records_its_time() -> TestResult {
    let w = World::new().await?;
    let sp = w.sp.as_uuid();
    let rule = w.rule().await?;
    w.token(sp, TokenKind::Service, Expiry::Longest, Some(rule))
        .await?;
    let reactivated = "SELECT count(*) FROM principals WHERE org_id = $1 AND id = $2 AND reactivated_at IS NOT NULL";

    let mut tx = w.db.store.organization(w.org).await?;
    let (off, wrote) = service_principal::deactivate(&mut tx, w.org, w.sp, w.asha)
        .await?
        .map_err(|r| format!("deactivated: {r:?}"))?;
    tx.commit().await?;
    assert!(off.deactivated && wrote);
    assert_eq!(w.count(TOKENS).await?, 0);
    assert_eq!(w.count(RULES).await?, 1);
    assert_eq!(w.count(reactivated).await?, 0);

    let mut tx = w.db.store.organization(w.org).await?;
    let (on, wrote) = service_principal::reactivate(&mut tx, w.org, w.sp, w.asha)
        .await?
        .map_err(|r| format!("reactivated: {r:?}"))?;
    tx.commit().await?;
    assert!(!on.deactivated && wrote);
    assert_eq!(w.count(RULES).await?, 1);
    assert_eq!(w.count(reactivated).await?, 1);

    // A person has no reactivation time.
    let person = w
        .admin("UPDATE principals SET reactivated_at = now() WHERE org_id = $1 AND kind = 'person'")
        .await;
    assert!(person.is_err(), "only a service principal is reactivated");
    Ok(())
}

#[tokio::test]
async fn deleting_the_service_principal_deletes_its_rules_and_their_tokens() -> TestResult {
    let w = World::new().await?;
    let sp = w.sp.as_uuid();
    let rule = w.rule().await?;
    w.rule().await?;
    w.token(sp, TokenKind::Service, Expiry::Longest, Some(rule))
        .await?;
    w.token(sp, TokenKind::Service, Expiry::Never, None).await?;

    let mut tx = w.db.store.organization(w.org).await?;
    let current = service_principal::get(&mut tx, w.org, w.sp)
        .await?
        .ok_or("found")?;
    let if_match = krishiv_platform_api::IfMatch::parse(Some(&axum::http::HeaderValue::from_str(
        &format!("\"{}\"", current.version),
    )?))?;
    service_principal::delete(&mut tx, w.org, w.sp, &if_match, w.asha, &[])
        .await?
        .map_err(|r| format!("deleted: {r:?}"))?;
    tx.commit().await?;
    assert_eq!(w.count(TOKENS).await?, 0);
    assert_eq!(w.count(RULES).await?, 0);
    Ok(())
}

#[tokio::test]
async fn the_sweep_deletes_ended_api_tokens_only() -> TestResult {
    let w = World::new().await?;
    let sp = w.sp.as_uuid();
    let rule = w.rule().await?;
    for _ in 0..2 {
        w.token(sp, TokenKind::Service, Expiry::Longest, Some(rule))
            .await?;
    }
    w.token(w.asha, TokenKind::Personal, Expiry::Longest, None)
        .await?;
    w.admin("UPDATE api_tokens SET expires_at = clock_timestamp() - interval '1 second' WHERE org_id = $1")
        .await?;
    let (live, _) = w
        .token(sp, TokenKind::Service, Expiry::Longest, Some(rule))
        .await?;
    let (endless, _) = w.token(sp, TokenKind::Service, Expiry::Never, None).await?;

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
    let mut admin = w.db.connect_admin().await?;
    let mut left: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM api_tokens ORDER BY id")
        .fetch_all(&mut admin)
        .await?;
    let mut kept = vec![live.as_uuid(), endless.as_uuid()];
    left.sort();
    kept.sort();
    assert_eq!(left, kept);
    assert_eq!(w.count(RULES).await?, 1, "the rule stays");
    Ok(())
}

#[tokio::test]
async fn an_exchange_is_made_only_for_the_reactivation_it_read() -> TestResult {
    let w = World::new().await?;
    let sp = w.sp.as_uuid();
    let rule = w.rule().await?;
    let world = &w;
    let exchange = |reactivated_us: Option<i64>| async move {
        let w = world;
        let mut tx = w.db.store.organization(w.org).await?;
        let made =
            token::create_exchange(&mut tx, w.org, rule, sp, TokenScope::Read, reactivated_us)
                .await?;
        tx.commit().await?;
        Ok::<_, Box<dyn Error>>(made.is_some())
    };
    assert!(exchange(None).await?, "never reactivated");

    w.admin(
        "UPDATE principals SET reactivated_at = '2026-12-01T00:00:00.123456Z' \
         WHERE org_id = $1 AND kind = 'service'",
    )
    .await?;
    assert!(!exchange(None).await?, "reactivated after the read");
    assert!(
        !exchange(Some(1_796_083_200_123_000)).await?,
        "the time is compared to the microsecond"
    );
    assert!(
        exchange(Some(1_796_083_200_123_456)).await?,
        "the read reactivation"
    );
    assert_eq!(w.count(TOKENS).await?, 2);
    Ok(())
}
