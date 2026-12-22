// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Console sessions against a migrated database (`tenancy.md` section 4 rule 7): stored by hash, found under the
//! organization the text names, ended by idleness, age, deactivation, sign-out and sign out everywhere. Needs
//! `KRISHIV_PLATFORM_TEST_DATABASE_URL`.

use std::error::Error;

use krishiv_platform_identity::session::{self, Origin, Stage};
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::PlatformId as _;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// An organization and its first person, made by the setup link, and the `enrol` session the setup opens in the
/// link's transaction.
async fn person(db: &TestDb) -> Result<(Uuid, Uuid, session::Opened), Box<dyn Error>> {
    let mut tx = db.store.cross_organization().await?;
    let identity = init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
    let link = mint_link(&mut tx, identity.org_id, LinkKind::Setup).await?;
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
    let origin = Origin {
        client: Some("test"),
        address: Some("192.0.2.7"),
    };
    let opened = session::open(
        &mut made.tx,
        made.org_id,
        made.principal_id,
        Stage::Enrol,
        &origin,
    )
    .await?;
    let ids = (made.org_id, made.principal_id);
    made.tx.commit().await?;
    Ok((ids.0, ids.1, opened))
}

async fn find(db: &TestDb, text: &str) -> Result<Option<session::Live>, Box<dyn Error>> {
    let Some(org) = session::org_of(text) else {
        return Ok(None);
    };
    let mut tx = db.store.organization(org).await?;
    let live = session::find(&mut tx, text).await?;
    tx.commit().await?;
    Ok(live)
}

#[tokio::test]
async fn a_session_is_found_by_its_text_only() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha, opened) = person(&db).await?;
    let text = opened.text.expose();

    let live = find(&db, text).await?.ok_or("no session")?;
    assert_eq!(live.org_id, org);
    assert_eq!(live.principal_id, asha);
    assert_eq!(live.id, opened.id);
    assert_eq!(live.stage, Stage::Enrol);

    // Stored by hash: no row holds the text, and the row has its origin and, restricted, a 15-minute end; a full
    // session's is 7 days.
    let full = {
        let mut tx = db.store.organization(org).await?;
        let full = session::open(&mut tx, org, asha, Stage::Full, &Origin::default()).await?;
        tx.commit().await?;
        full
    };
    let life = "SELECT (SELECT count(*) FROM sessions WHERE position(convert_to($1, 'UTF8') in hash) > 0), \
                (extract(epoch FROM expires_at - created_at) / 60)::float8, client \
         FROM sessions WHERE id = $2";
    let mut tx = db.store.organization(org).await?;
    let (clear, minutes, client): (i64, f64, Option<String>) = sqlx::query_as(life)
        .bind(text)
        .bind(opened.id.as_uuid())
        .fetch_one(&mut *tx)
        .await?;
    let (_, full_minutes, _): (i64, f64, Option<String>) = sqlx::query_as(life)
        .bind(full.text.expose())
        .bind(full.id.as_uuid())
        .fetch_one(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM sessions WHERE id = $1")
        .bind(full.id.as_uuid())
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    assert_eq!(clear, 0);
    assert!((minutes - 15.0).abs() < 0.001, "{minutes}");
    assert!(
        (full_minutes - 7.0 * 24.0 * 60.0).abs() < 0.001,
        "{full_minutes}"
    );
    assert_eq!(client.as_deref(), Some("test"));

    // One changed character of the random part is no session.
    let mut wrong = text.to_owned();
    let last = if wrong.ends_with('0') { "1" } else { "0" };
    wrong.replace_range(wrong.len() - 1.., last);
    assert_eq!(find(&db, &wrong).await?, None);
    assert_eq!(find(&db, "kses_nonsense").await?, None);
    Ok(())
}

#[tokio::test]
async fn another_organizations_marker_finds_nothing() -> TestResult {
    let db = TestDb::new().await?;
    let (org, _, opened) = person(&db).await?;
    let text = opened.text.expose();
    // The same random part under another organization's id: the hash is not under that organization, and
    // the row is not visible from it.
    let other = Uuid::new_v4();
    db.store.organization(other).await?.commit().await?;
    let org_body = krishiv_platform_types::OrgId::from_uuid(org).to_string()[4..].to_owned();
    let other_body = krishiv_platform_types::OrgId::from_uuid(other).to_string()[4..].to_owned();
    let moved = text.replacen(&org_body, &other_body, 1);
    assert_eq!(session::org_of(&moved), Some(other));
    assert_eq!(find(&db, &moved).await?, None);

    // A transaction of another organization cannot find the real text either (row-level security).
    let mut tx = db.store.organization(other).await?;
    let seen: i64 = sqlx::query_scalar("SELECT count(*) FROM sessions")
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    assert_eq!(seen, 0);
    Ok(())
}

/// Runs one statement under the organization (to move a session's times).
async fn set(db: &TestDb, org: Uuid, sql: &'static str) -> TestResult {
    let mut tx = db.store.organization(org).await?;
    sqlx::query(sql).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn idle_old_and_deactivated_sessions_are_no_session() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha, opened) = person(&db).await?;
    let text = opened.text.expose();

    // Idle 11 hours: still live, and the use moves last_seen_at.
    set(
        &db,
        org,
        "UPDATE sessions SET last_seen_at = clock_timestamp() - interval '11 hours'",
    )
    .await?;
    assert!(find(&db, text).await?.is_some());
    let mut tx = db.store.organization(org).await?;
    let lag: f64 = sqlx::query_scalar(
        "SELECT extract(epoch FROM clock_timestamp() - last_seen_at)::float8 FROM sessions",
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    assert!(lag < 60.0, "touched: {lag}");

    // Idle 12 hours and a second: ended.
    set(
        &db,
        org,
        "UPDATE sessions SET last_seen_at = clock_timestamp() - interval '12 hours 1 second'",
    )
    .await?;
    assert_eq!(find(&db, text).await?, None);

    // Used a moment ago but past its 7 days: ended.
    set(
        &db,
        org,
        "UPDATE sessions SET last_seen_at = clock_timestamp(), \
         expires_at = clock_timestamp() - interval '1 second'",
    )
    .await?;
    assert_eq!(find(&db, text).await?, None);

    // Live again, then the person is deactivated: ended.
    set(
        &db,
        org,
        "UPDATE sessions SET expires_at = clock_timestamp() + interval '1 day'",
    )
    .await?;
    assert!(find(&db, text).await?.is_some());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("UPDATE principals SET state = 'deactivated' WHERE id = $1")
        .bind(asha)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    assert_eq!(find(&db, text).await?, None);
    Ok(())
}

#[tokio::test]
async fn sign_out_ends_one_and_everywhere_ends_all() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha, first) = person(&db).await?;

    let mut tx = db.store.organization(org).await?;
    let second = session::open(&mut tx, org, asha, Stage::Full, &Origin::default()).await?;
    let third = session::open(&mut tx, org, asha, Stage::Full, &Origin::default()).await?;
    tx.commit().await?;
    assert_eq!(
        find(&db, second.text.expose()).await?.map(|l| l.stage),
        Some(Stage::Full)
    );

    let mut tx = db.store.organization(org).await?;
    assert!(session::end(&mut tx, org, asha, first.id).await?);
    assert!(!session::end(&mut tx, org, asha, first.id).await?, "once");
    assert!(
        !session::end(&mut tx, org, Uuid::new_v4(), second.id).await?,
        "another person's"
    );
    tx.commit().await?;
    assert_eq!(find(&db, first.text.expose()).await?, None);
    assert!(find(&db, second.text.expose()).await?.is_some());

    let mut tx = db.store.organization(org).await?;
    assert_eq!(session::end_all(&mut tx, org, asha).await?, 2);
    tx.commit().await?;
    assert_eq!(find(&db, second.text.expose()).await?, None);
    assert_eq!(find(&db, third.text.expose()).await?, None);
    Ok(())
}

#[tokio::test]
async fn a_rolled_back_setup_leaves_no_session() -> TestResult {
    let db = TestDb::new().await?;
    let mut tx = db.store.cross_organization().await?;
    let identity = init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
    let link = mint_link(&mut tx, identity.org_id, LinkKind::Setup).await?;
    tx.commit().await?;
    let request = SetupRequest {
        code: &link.secret,
        organization: Some("Acme"),
        name: "Asha Rao",
        email: "asha@example.com",
        password: "a long enough password",
    };
    let mut made = redeem(&db.store, &request).await?;
    let opened = session::open(
        &mut made.tx,
        made.org_id,
        made.principal_id,
        Stage::Enrol,
        &Origin::default(),
    )
    .await?;
    made.tx.rollback().await?;
    assert_eq!(find(&db, opened.text.expose()).await?, None);
    // The link is still unused: the setup can run again.
    let again = redeem(&db.store, &request).await?;
    again.tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn opening_a_full_session_moves_the_persons_last_sign_in() -> TestResult {
    let db = TestDb::new().await?;
    // The setup's restricted session is no sign-in yet (identity section 6a, `last_sign_in_at`).
    let (org, asha, _enrol) = person(&db).await?;
    let mut tx = db.store.organization(org).await?;
    let (before,): (Option<f64>,) = sqlx::query_as(
        "SELECT extract(epoch FROM last_sign_in_at)::float8 FROM principals WHERE org_id = $1 AND id = $2",
    )
    .bind(org)
    .bind(asha)
    .fetch_one(&mut *tx)
    .await?;
    assert_eq!(before, None, "an enrol session moved it");

    let opened = session::open(&mut tx, org, asha, Stage::Full, &Origin::default()).await?;
    let (first, session_start): (Option<f64>, f64) = sqlx::query_as(
        "SELECT extract(epoch FROM p.last_sign_in_at)::float8, extract(epoch FROM s.created_at)::float8 \
         FROM principals p JOIN sessions s ON s.org_id = p.org_id AND s.principal_id = p.id \
         WHERE p.org_id = $1 AND p.id = $2 AND s.id = $3",
    )
    .bind(org)
    .bind(asha)
    .bind(opened.id.as_uuid())
    .fetch_one(&mut *tx)
    .await?;
    let first = first.ok_or("no last_sign_in_at after the first session")?;
    assert!(
        (first - session_start).abs() < 1.0,
        "set with the session it opened"
    );

    let _second = session::open(&mut tx, org, asha, Stage::Full, &Origin::default()).await?;
    let (second,): (Option<f64>,) = sqlx::query_as(
        "SELECT extract(epoch FROM last_sign_in_at)::float8 FROM principals WHERE org_id = $1 AND id = $2",
    )
    .bind(org)
    .bind(asha)
    .fetch_one(&mut *tx)
    .await?;
    assert!(
        second.ok_or("cleared")? >= first,
        "a later session moves it on"
    );
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn the_list_pages_live_sessions_and_marks_the_current() -> TestResult {
    let db = TestDb::new().await?;
    let (org, asha, first) = person(&db).await?;
    let mut tx = db.store.organization(org).await?;
    let second = session::open(&mut tx, org, asha, Stage::Full, &Origin::default()).await?;
    let third = session::open(&mut tx, org, asha, Stage::Full, &Origin::default()).await?;
    let ended = session::open(&mut tx, org, asha, Stage::Full, &Origin::default()).await?;
    sqlx::query(
        "UPDATE sessions SET expires_at = clock_timestamp() - interval '1 second' WHERE id = $1",
    )
    .bind(ended.id.as_uuid())
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE sessions SET last_seen_at = clock_timestamp() - interval '12 hours 1 second' \
         WHERE id = $1",
    )
    .bind(third.id.as_uuid())
    .execute(&mut *tx)
    .await?;
    let fourth = session::open(&mut tx, org, asha, Stage::Full, &Origin::default()).await?;

    let page = session::list(&mut tx, org, asha, second.id, None, 2).await?;
    let ids: Vec<_> = page.sessions.iter().map(|s| s.id).collect();
    assert_eq!(ids, vec![first.id, second.id]);
    let mine = &page.sessions[0];
    assert!(!mine.current);
    assert_eq!(
        (mine.client.as_str(), mine.address.as_str()),
        ("test", "192.0.2.7")
    );
    assert!(mine.created_at.ends_with('Z') && mine.expires_at > mine.created_at);
    assert!(page.sessions[1].current);
    assert_eq!(page.sessions[1].client, "");
    let next = page.next.ok_or("a second page")?;

    let rest = session::list(&mut tx, org, asha, second.id, Some(&next), 2).await?;
    let ids: Vec<_> = rest.sessions.iter().map(|s| s.id).collect();
    assert_eq!(
        ids,
        vec![fourth.id],
        "idle and ended sessions are not listed"
    );
    assert_eq!(rest.next, None);

    // Another person's list is theirs only.
    let other = session::list(&mut tx, org, Uuid::new_v4(), second.id, None, 10).await?;
    assert!(other.sessions.is_empty());
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn the_organizations_idle_minutes_end_a_session_sooner() -> TestResult {
    let db = TestDb::new().await?;
    let (org, _asha, opened) = person(&db).await?;
    let text = opened.text.expose();
    set(
        &db,
        org,
        "INSERT INTO org_settings (org_id, key, value) \
         VALUES (current_setting('krishiv.org_id')::uuid, 'session.idle_minutes', '30')",
    )
    .await?;
    set(
        &db,
        org,
        "UPDATE sessions SET expires_at = clock_timestamp() + interval '1 day'",
    )
    .await?;

    // Idle 29 minutes: still live.
    set(
        &db,
        org,
        "UPDATE sessions SET last_seen_at = clock_timestamp() - interval '29 minutes'",
    )
    .await?;
    assert!(find(&db, text).await?.is_some());

    // Idle 31 minutes, well inside the 12 hours of the default: ended under the organization's 30.
    set(
        &db,
        org,
        "UPDATE sessions SET last_seen_at = clock_timestamp() - interval '31 minutes'",
    )
    .await?;
    assert_eq!(find(&db, text).await?, None);
    Ok(())
}
