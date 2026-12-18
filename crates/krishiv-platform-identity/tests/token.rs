// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Personal, service and CLI tokens against a migrated database (section 5 `api_tokens`): stored by hash,
//! capped by `token.max_days`, found under the organization the text names, ended by their end, deletion,
//! deactivation and (CLI only) sign out everywhere. Needs `KRISHIV_PLATFORM_TEST_DATABASE_URL`.

use std::error::Error;

use krishiv_platform_identity::session;
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::token::{self, Expiry, NewRow, Refused};
use krishiv_platform_identity::{Presented, TokenKind, TokenScope};
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::PlatformId as _;
use krishiv_platform_types::names::ResourceNameError;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// An organization and its first person, made by the setup link.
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
            email: "asha@example.com",
            password: "a long enough password",
        },
    )
    .await?;
    let ids = (made.org_id, made.principal_id);
    made.tx.commit().await?;
    Ok(ids)
}

fn row(kind: TokenKind, principal_id: Uuid, expiry: Expiry<'_>) -> NewRow<'_> {
    NewRow {
        kind,
        principal_id,
        name: "airflow",
        scope: TokenScope::Read,
        expiry,
        workspaces: &[],
    }
}

async fn make(
    db: &TestDb,
    org: Uuid,
    new: &NewRow<'_>,
) -> Result<Result<token::Made, Refused>, Box<dyn Error>> {
    let mut tx = db.store.organization(org).await?;
    let made = token::create(&mut tx, org, new).await?;
    tx.commit().await?;
    Ok(made)
}

async fn find(
    db: &TestDb,
    text: &str,
    client: Option<&str>,
) -> Result<Option<token::Live>, Box<dyn Error>> {
    let Some((_, org)) = token::parse(text) else {
        return Ok(None);
    };
    let mut tx = db.store.organization(org).await?;
    let live = token::find(&mut tx, text, client).await?;
    tx.commit().await?;
    Ok(live)
}

/// Runs one statement under the organization and reads one value.
async fn one<T>(db: &TestDb, org: Uuid, sql: &'static str, id: Uuid) -> Result<T, Box<dyn Error>>
where
    T: Send + Unpin + for<'r> sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres>,
{
    let mut tx = db.store.organization(org).await?;
    let (value,): (T,) = sqlx::query_as(sql).bind(id).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(value)
}

#[tokio::test]
async fn a_token_is_found_by_its_text_and_stored_by_hash() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha) = person(&db).await?;
    let mut new = row(TokenKind::Personal, asha, Expiry::Longest);
    new.scope = TokenScope::Run;
    let made = make(&db, org, &new).await?.map_err(|r| format!("{r:?}"))?;
    let text = made.text.expose();
    assert!(text.starts_with("kpat_"), "{text:.5}");

    let long_agent = "a".repeat(300);
    let live = find(&db, text, Some(&long_agent))
        .await?
        .ok_or("no token")?;
    assert_eq!(live.org_id, org);
    assert_eq!(live.id, made.id);
    assert_eq!(live.kind, TokenKind::Personal);
    assert_eq!(live.principal_id, asha);
    assert_eq!(live.scope, TokenScope::Run);
    assert!(live.workspaces.is_empty());

    let id = made.id.as_uuid();
    let stored: Vec<u8> = one(&db, org, "SELECT hash FROM api_tokens WHERE id = $1", id).await?;
    assert_eq!(stored, token::hash(text), "only the tagged hash is kept");
    let prefix: String = one(&db, org, "SELECT prefix FROM api_tokens WHERE id = $1", id).await?;
    assert_eq!(prefix.len(), "kpat_".len() + 6);
    assert!(text.starts_with(&prefix[..5]) && text.contains(&prefix[5..]));
    let days: f64 = one(
        &db,
        org,
        "SELECT (extract(epoch FROM expires_at - created_at) / 86400)::float8 FROM api_tokens WHERE id = $1",
        id,
    )
    .await?;
    assert!((days - 365.0).abs() < 0.01, "{days}");
    let client: Option<String> = one(
        &db,
        org,
        "SELECT last_used_client FROM api_tokens WHERE id = $1",
        id,
    )
    .await?;
    assert_eq!(client.map(|c| c.len()), Some(200));

    // A text one character off, and another kind's prefix on the same random part, find nothing.
    let mut off = text.to_owned();
    off.pop();
    off.push(if text.ends_with('0') { '1' } else { '0' });
    assert!(find(&db, &off, None).await?.is_none());
    assert!(
        find(&db, &text.replacen("kpat", "kcli", 1), None)
            .await?
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn the_organizations_longest_lifetime_caps_the_end() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha) = person(&db).await?;
    let mut tx = db.store.organization(org).await?;
    sqlx::query(
        "INSERT INTO org_settings (org_id, key, value) VALUES ($1, 'token.max_days', '30')",
    )
    .bind(org)
    .execute(&mut *tx)
    .await?;
    let (later, sooner, past): (String, String, String) = sqlx::query_as(
        "SELECT to_char((now() + interval '40 days') AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'), \
                to_char((now() + interval '7 days') AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'), \
                to_char((now() - interval '1 minute') AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')",
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;

    let made = make(&db, org, &row(TokenKind::Personal, asha, Expiry::Longest)).await?;
    let made = made.map_err(|r| format!("{r:?}"))?;
    let days: f64 = one(
        &db,
        org,
        "SELECT (extract(epoch FROM expires_at - created_at) / 86400)::float8 FROM api_tokens WHERE id = $1",
        made.id.as_uuid(),
    )
    .await?;
    assert!((days - 30.0).abs() < 0.01, "{days}");

    let sooner = make(&db, org, &row(TokenKind::Cli, asha, Expiry::At(&sooner))).await?;
    assert!(sooner.is_ok());
    for (expiry, kind, refused) in [
        (
            Expiry::At(&later),
            TokenKind::Personal,
            Refused::PastLongest { max_days: 30 },
        ),
        (
            Expiry::At(&past),
            TokenKind::Personal,
            Refused::EndsInThePast,
        ),
        (
            Expiry::Never,
            TokenKind::Personal,
            Refused::NoEndForThisKind,
        ),
        (Expiry::Never, TokenKind::Cli, Refused::NoEndForThisKind),
        // Not RFC 3339 with an offset: refused before Postgres reads it.
        (
            Expiry::At("tuesday"),
            TokenKind::Personal,
            Refused::NotATime,
        ),
        (
            Expiry::At("tomorrow"),
            TokenKind::Personal,
            Refused::NotATime,
        ),
        (Expiry::At("epoch"), TokenKind::Personal, Refused::NotATime),
        (
            Expiry::At("2030-01-01T00:00:00"),
            TokenKind::Personal,
            Refused::NotATime,
        ),
    ] {
        let answer = make(&db, org, &row(kind, asha, expiry)).await?;
        assert_eq!(answer.err(), Some(refused), "{expiry:?}");
    }
    let count: i64 = one(
        &db,
        org,
        "SELECT count(*) FROM api_tokens WHERE principal_id = $1",
        asha,
    )
    .await?;
    assert_eq!(count, 2, "a refused token leaves no row");
    Ok(())
}

#[tokio::test]
async fn a_service_token_may_have_no_end_and_keeps_its_workspaces() -> TestResult {
    let db = TestDb::new().await?;
    let (org, _) = person(&db).await?;
    let service = Uuid::new_v4();
    let space = Uuid::new_v4();
    let mut tx = db.store.organization(org).await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES ($1, $2, 'service', 'etl', 'etl')",
    )
    .bind(org)
    .bind(service)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let spaces = [space];
    let mut new = row(TokenKind::Service, service, Expiry::Never);
    new.workspaces = &spaces;
    new.scope = TokenScope::Write;
    let made = make(&db, org, &new).await?.map_err(|r| format!("{r:?}"))?;
    assert!(made.text.expose().starts_with("ksat_"));
    let live = find(&db, made.text.expose(), None)
        .await?
        .ok_or("no token")?;
    assert_eq!(live.kind, TokenKind::Service);
    assert_eq!(live.scope, TokenScope::Write);
    assert_eq!(live.workspaces, vec![space]);
    let ends: Option<String> = one(
        &db,
        org,
        "SELECT expires_at::text FROM api_tokens WHERE id = $1",
        made.id.as_uuid(),
    )
    .await?;
    assert_eq!(ends, None);
    Ok(())
}

#[tokio::test]
async fn ended_deleted_and_deactivated_tokens_are_not_found() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha) = person(&db).await?;
    let ended = make(&db, org, &row(TokenKind::Personal, asha, Expiry::Longest)).await?;
    let ended = ended.map_err(|r| format!("{r:?}"))?;
    let deleted = make(&db, org, &row(TokenKind::Personal, asha, Expiry::Longest)).await?;
    let deleted = deleted.map_err(|r| format!("{r:?}"))?;
    let kept = make(&db, org, &row(TokenKind::Personal, asha, Expiry::Longest)).await?;
    let kept = kept.map_err(|r| format!("{r:?}"))?;

    let mut tx = db.store.organization(org).await?;
    sqlx::query(
        "UPDATE api_tokens SET expires_at = created_at - interval '1 second' WHERE id = $1",
    )
    .bind(ended.id.as_uuid())
    .execute(&mut *tx)
    .await?;
    assert_eq!(
        token::delete(&mut tx, org, asha, deleted.id)
            .await?
            .as_deref(),
        Some("airflow")
    );
    assert!(
        token::delete(&mut tx, org, Uuid::new_v4(), kept.id)
            .await?
            .is_none(),
        "not the holder's"
    );
    tx.commit().await?;
    assert!(find(&db, ended.text.expose(), None).await?.is_none());
    assert!(find(&db, deleted.text.expose(), None).await?.is_none());
    assert!(find(&db, kept.text.expose(), None).await?.is_some());

    let mut tx = db.store.organization(org).await?;
    sqlx::query("UPDATE principals SET state = 'deactivated' WHERE id = $1")
        .bind(asha)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    assert!(find(&db, kept.text.expose(), None).await?.is_none());
    Ok(())
}

#[tokio::test]
async fn signing_out_everywhere_ends_cli_tokens_only() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha) = person(&db).await?;
    let cli = make(&db, org, &row(TokenKind::Cli, asha, Expiry::Longest)).await?;
    let cli = cli.map_err(|r| format!("{r:?}"))?;
    let personal = make(&db, org, &row(TokenKind::Personal, asha, Expiry::Longest)).await?;
    let personal = personal.map_err(|r| format!("{r:?}"))?;
    let mut tx = db.store.organization(org).await?;
    let ended = session::end_all(&mut tx, org, asha).await?;
    tx.commit().await?;
    assert_eq!(ended, 1, "the CLI token; setup opened no session here");
    assert!(find(&db, cli.text.expose(), None).await?.is_none());
    assert!(find(&db, personal.text.expose(), None).await?.is_some());
    Ok(())
}

#[tokio::test]
async fn the_list_pages_live_tokens_oldest_first() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha) = person(&db).await?;
    let mut ids = Vec::new();
    for kind in [TokenKind::Personal, TokenKind::Cli, TokenKind::Personal] {
        let made = make(&db, org, &row(kind, asha, Expiry::Longest))
            .await?
            .map_err(|e| format!("{e:?}"))?;
        ids.push(made.id);
    }
    let ended = make(&db, org, &row(TokenKind::Personal, asha, Expiry::Longest))
        .await?
        .map_err(|e| format!("{e:?}"))?;
    let mut tx = db.store.organization(org).await?;
    sqlx::query(
        "UPDATE api_tokens SET expires_at = clock_timestamp() - interval '1 second' WHERE id = $1",
    )
    .bind(ended.id.as_uuid())
    .execute(&mut *tx)
    .await?;

    let page = token::list(&mut tx, org, asha, None, 2).await?;
    let got: Vec<_> = page.tokens.iter().map(|t| t.id).collect();
    assert_eq!(got, ids[..2]);
    let first = &page.tokens[0];
    assert_eq!(
        (first.kind, first.scope),
        (TokenKind::Personal, TokenScope::Read)
    );
    assert_eq!(first.name, "airflow");
    assert!(first.prefix.starts_with("kpat_") && first.workspaces.is_empty());
    assert!(first.expires_at.is_some() && first.last_used_at.is_none());
    assert_eq!(page.tokens[1].kind, TokenKind::Cli);
    let next = page.next.ok_or("a second page")?;

    let rest = token::list(&mut tx, org, asha, Some(&next), 2).await?;
    let got: Vec<_> = rest.tokens.iter().map(|t| t.id).collect();
    assert_eq!(got, ids[2..], "the ended token is not listed");
    assert_eq!(rest.next, None);
    assert!(
        token::list(&mut tx, org, Uuid::new_v4(), None, 10)
            .await?
            .tokens
            .is_empty()
    );
    tx.commit().await?;
    Ok(())
}

async fn mine(
    db: &TestDb,
    org: Uuid,
    who: Uuid,
    body: serde_json::Value,
) -> Result<Result<krishiv_platform_identity::CreatedToken, Refused>, Box<dyn Error>> {
    mine_as(db, org, who, session(), body).await
}

fn session() -> Presented {
    Presented::Session(krishiv_platform_types::SessionId::from_uuid(Uuid::new_v4()))
}

async fn mine_as(
    db: &TestDb,
    org: Uuid,
    who: Uuid,
    presented: Presented,
    body: serde_json::Value,
) -> Result<Result<krishiv_platform_identity::CreatedToken, Refused>, Box<dyn Error>> {
    let new: krishiv_platform_identity::NewToken = serde_json::from_value(body)?;
    let mut tx = db.store.organization(org).await?;
    let made = token::create_mine(&mut tx, org, who, presented, &new).await?;
    tx.commit().await?;
    Ok(made)
}

fn wid(id: Uuid) -> krishiv_platform_types::WorkspaceId {
    krishiv_platform_types::WorkspaceId::from_uuid(id)
}

async fn default_workspace(db: &TestDb, org: Uuid) -> Result<Uuid, Box<dyn Error>> {
    let mut tx = db.store.organization(org).await?;
    let id: Uuid = sqlx::query_scalar("SELECT id FROM workspaces WHERE org_id = $1")
        .bind(org)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(id)
}

#[tokio::test]
async fn my_token_is_personal_answered_as_listed_and_found_by_its_secret() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha) = person(&db).await?;
    let ws = default_workspace(&db, org).await?;
    let made = mine(
        &db,
        org,
        asha,
        serde_json::json!({"name": "Notebook-1", "scope": "run", "workspaces": [wid(ws), wid(ws)]}),
    )
    .await?
    .map_err(|r| format!("{r:?}"))?;
    let token = &made.token;
    assert_eq!(token.kind, TokenKind::Personal);
    assert_eq!(token.name, "Notebook-1", "as asked");
    assert_eq!(token.scope, TokenScope::Run);
    assert_eq!(
        token
            .workspaces
            .iter()
            .map(|w| w.as_uuid())
            .collect::<Vec<_>>(),
        vec![ws],
        "deduplicated"
    );
    assert!(token.expires_at.is_some(), "the longest lifetime");
    let random = made.secret.expose().rsplit('_').next().unwrap_or_default();
    assert!(token.prefix.starts_with("kpat_"), "{}", token.prefix);
    assert!(
        random.starts_with(&token.prefix[5..]),
        "the shown characters"
    );
    // Listed before the token is used: a use moves `last_used_at`.
    let mut tx = db.store.organization(org).await?;
    let page = token::list(&mut tx, org, asha, None, 10).await?;
    tx.commit().await?;
    assert_eq!(
        page.tokens,
        vec![made.token.clone()],
        "the answer is the listed token"
    );
    let live = find(&db, made.secret.expose(), None)
        .await?
        .ok_or("the new token is found")?;
    assert_eq!(live.principal_id, asha);

    let plain = mine(&db, org, asha, serde_json::json!({"name": "ci"}))
        .await?
        .map_err(|r| format!("{r:?}"))?;
    assert_eq!(plain.token.scope, TokenScope::Read, "read by default");
    assert!(plain.token.workspaces.is_empty(), "every workspace");
    Ok(())
}

#[tokio::test]
async fn a_token_makes_no_token() -> TestResult {
    // a `write` token limited to one workspace must not mint one with no limit and the longest life. Only a
    // console session makes a personal token.
    let db = TestDb::new().await?;
    let (org, asha) = person(&db).await?;
    let ws = default_workspace(&db, org).await?;
    let made = mine(
        &db,
        org,
        asha,
        serde_json::json!({"name": "ci", "scope": "write", "workspaces": [wid(ws)]}),
    )
    .await?
    .map_err(|r| format!("{r:?}"))?;
    let by_token = Presented::Token(made.token.id);
    let refused = mine_as(
        &db,
        org,
        asha,
        by_token,
        serde_json::json!({"name": "wider", "scope": "write"}),
    )
    .await?;
    assert_eq!(refused.err(), Some(Refused::SessionRequired));
    let mut tx = db.store.organization(org).await?;
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM api_tokens")
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    assert_eq!(n, 1, "nothing written");
    Ok(())
}

#[tokio::test]
async fn my_token_refuses_a_bad_name_an_unknown_workspace_and_a_past_end() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha) = person(&db).await?;
    let ws = default_workspace(&db, org).await?;
    let long = "x".repeat(64);
    let id_form = "tok_01arz3ndektsv4rrffq69g5fav";
    for (name, why) in [
        ("", ResourceNameError::Malformed),
        ("two words", ResourceNameError::Malformed),
        ("a\u{7}b", ResourceNameError::Malformed),
        ("1st", ResourceNameError::Malformed),
        (long.as_str(), ResourceNameError::Malformed),
        (id_form, ResourceNameError::IdForm),
        ("Default", ResourceNameError::Reserved),
    ] {
        let refused = mine(&db, org, asha, serde_json::json!({"name": name})).await?;
        let expected = Refused::Name {
            name: name.to_owned(),
            why,
        };
        assert_eq!(refused.err(), Some(expected), "{name:?}");
    }

    let stranger = Uuid::new_v4();
    let refused = mine(
        &db,
        org,
        asha,
        serde_json::json!({"name": "x", "workspaces": [wid(ws), wid(stranger)]}),
    )
    .await?;
    assert_eq!(
        refused.err(),
        Some(Refused::UnknownWorkspace { id: stranger })
    );

    let refused = mine(
        &db,
        org,
        asha,
        serde_json::json!({"name": "x", "expires_at": "2001-01-01T00:00:00Z"}),
    )
    .await?;
    assert_eq!(refused.err(), Some(Refused::EndsInThePast));

    let mut conn = db.connect_admin().await?;
    sqlx::query("UPDATE workspaces SET state = 'deleting' WHERE org_id = $1 AND id = $2")
        .bind(org)
        .bind(ws)
        .execute(&mut conn)
        .await?;
    let refused = mine(
        &db,
        org,
        asha,
        serde_json::json!({"name": "x", "workspaces": [wid(ws)]}),
    )
    .await?;
    assert_eq!(
        refused.err(),
        Some(Refused::UnknownWorkspace { id: ws }),
        "a workspace being deleted"
    );

    let mut tx = db.store.organization(org).await?;
    let page = token::list(&mut tx, org, asha, None, 10).await?;
    tx.commit().await?;
    assert!(page.tokens.is_empty(), "no refusal made a token");
    Ok(())
}
