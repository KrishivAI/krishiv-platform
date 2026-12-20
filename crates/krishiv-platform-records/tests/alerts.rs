// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Alert rules on a real Postgres (OP-1 piece 5; `KRISHIV_PLATFORM_TEST_DATABASE_URL`): a create is version 1 with an
//! armed state row; a workspace holds at most 100 rules; a stale `If-Match` changes nothing; a rule's kind cannot
//! change; a disable closes the rule's open events and no chart alert's; an enable again or a `params` change arms the
//! rule again and a name change does not; a delete takes the rule's events and state but not a chart alert's events.

use std::error::Error;

use axum::http::HeaderValue;
use krishiv_platform_api::IfMatch;
use krishiv_platform_records::alerts::{self, Kind, MAX_RULES, RuleChange, RuleError, RuleInput};
use krishiv_platform_testkit::TestDb;
use serde_json::{Map, Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

async fn workspace(db: &TestDb) -> Result<(Uuid, Uuid), Box<dyn Error>> {
    let (org, ws) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    // Endpoint labels are unique across organizations.
    let label = format!("l{}", &ws.simple().to_string()[..12]);
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(&label)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'w', 'w', $3, 'local')",
    )
    .bind(org)
    .bind(ws)
    .bind(&label)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((org, ws))
}

fn input(name: &str, params: Value) -> RuleInput {
    let params: Map<String, Value> = params.as_object().cloned().unwrap_or_default();
    RuleInput {
        name: name.to_owned(),
        kind: "query_long".to_owned(),
        params,
        for_seconds: 0,
        enabled: true,
        destinations: Vec::new(),
    }
}

/// A change of the name and the parameters.
fn change(name: &str, params: Value) -> RuleChange {
    RuleChange {
        name: Some(name.to_owned()),
        params: params.as_object().cloned(),
        ..RuleChange::default()
    }
}

fn version(v: u64) -> Result<IfMatch, Box<dyn Error>> {
    let header = HeaderValue::from_str(&format!("\"{v}\""))?;
    Ok(IfMatch::parse(Some(&header)).map_err(|e| format!("{e:?}"))?)
}

/// Puts the rule's `armed_at` a day back, so a new arming shows.
async fn age(conn: &mut PgConnection, key: (Uuid, Uuid), id: &str) -> TestResult {
    sqlx::query(
        "UPDATE alert_rule_state SET armed_at = now() - interval '1 day' \
         WHERE org_id = $1 AND workspace_id = $2 AND rule_id = $3",
    )
    .bind(key.0)
    .bind(key.1)
    .bind(id)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Whether `armed_at` is within the last hour.
async fn armed_now(
    conn: &mut PgConnection,
    key: (Uuid, Uuid),
    id: &str,
) -> Result<bool, Box<dyn Error>> {
    Ok(sqlx::query_scalar(
        "SELECT armed_at > now() - interval '1 hour' FROM alert_rule_state \
         WHERE org_id = $1 AND workspace_id = $2 AND rule_id = $3",
    )
    .bind(key.0)
    .bind(key.1)
    .bind(id)
    .fetch_one(&mut *conn)
    .await?)
}

/// Writes an event of `kind` for `rule_id`, open or closed.
async fn event(
    conn: &mut PgConnection,
    key: (Uuid, Uuid),
    (kind, rule_id, subject): (&str, &str, &str),
    open: bool,
) -> TestResult {
    sqlx::query(
        "INSERT INTO alert_events (org_id, workspace_id, rule_id, rule_name, kind, fired_at, resolved_at, \
         subject_kind, subject_id, figures) VALUES ($1, $2, $3, 'r', $4, now() - interval '1 minute', \
         CASE WHEN $5 THEN NULL ELSE now() END, CASE WHEN $4 = 'chart' THEN 'alert' ELSE 'workspace' END, $6, '{}')",
    )
    .bind(key.0)
    .bind(key.1)
    .bind(rule_id)
    .bind(kind)
    .bind(open)
    .bind(subject)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// `(kind, open)` of the workspace's events, sorted.
async fn events(
    conn: &mut PgConnection,
    key: (Uuid, Uuid),
) -> Result<Vec<(String, bool)>, Box<dyn Error>> {
    Ok(sqlx::query_as(
        "SELECT kind, resolved_at IS NULL FROM alert_events WHERE org_id = $1 AND workspace_id = $2 \
         ORDER BY kind, subject_id",
    )
    .bind(key.0)
    .bind(key.1)
    .fetch_all(&mut *conn)
    .await?)
}

#[tokio::test]
async fn create_reads_back_and_counts_to_the_limit() -> TestResult {
    let db = TestDb::new().await?;
    let key = workspace(&db).await?;
    let mut tx = db.store.workspace(key.0, key.1).await?;
    let rule = alerts::create(
        &mut tx,
        key,
        &input("slow", json!({"seconds": 600})),
        "usr_1",
    )
    .await?;
    assert_eq!(rule.version, 1);
    assert_eq!(rule.kind, Kind::QueryLong);
    assert_eq!(rule.created_by, "usr_1");
    assert!(rule.id.starts_with("alr_"));
    assert!(armed_now(&mut tx, key, &rule.id).await?);
    assert_eq!(
        alerts::get(&mut tx, key, &rule.id).await?,
        Some(rule.clone())
    );
    assert_eq!(
        alerts::get(&mut tx, key, "alr_00000000000000000000000000").await?,
        None
    );
    for n in 1..MAX_RULES {
        alerts::create(
            &mut tx,
            key,
            &input(&format!("r{n}"), json!({"seconds": 60})),
            "usr_1",
        )
        .await?;
    }
    let refused = alerts::create(
        &mut tx,
        key,
        &input("one more", json!({"seconds": 60})),
        "usr_1",
    )
    .await;
    assert!(matches!(refused, Err(RuleError::Full)), "{refused:?}");
    let all = alerts::list(&mut tx, key).await?;
    assert_eq!(all.len(), usize::try_from(MAX_RULES)?);
    assert!(all.windows(2).all(|w| w[0].id < w[1].id));
    tx.commit().await?;

    // Another workspace counts its own.
    let other = workspace(&db).await?;
    let mut tx = db.store.workspace(other.0, other.1).await?;
    alerts::create(
        &mut tx,
        other,
        &input("slow", json!({"seconds": 600})),
        "usr_1",
    )
    .await?;
    assert_eq!(alerts::list(&mut tx, other).await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_stale_version_or_a_new_kind_changes_nothing() -> TestResult {
    let db = TestDb::new().await?;
    let key = workspace(&db).await?;
    let mut tx = db.store.workspace(key.0, key.1).await?;
    let rule = alerts::create(
        &mut tx,
        key,
        &input("slow", json!({"seconds": 600})),
        "usr_1",
    )
    .await?;

    let stale = alerts::update(
        &mut tx,
        key,
        &rule.id,
        &version(7)?,
        &change("renamed", json!({"seconds": 600})),
    )
    .await;
    assert!(matches!(stale, Err(RuleError::Stale)), "{stale:?}");
    let stale = alerts::delete(&mut tx, key, &rule.id, &version(7)?).await;
    assert!(matches!(stale, Err(RuleError::Stale)), "{stale:?}");

    // A change the checks refuse writes nothing.
    let bad = RuleChange {
        for_seconds: Some(60),
        ..RuleChange::default()
    };
    let refused = alerts::update(&mut tx, key, &rule.id, &version(1)?, &bad).await;
    assert!(
        matches!(refused, Err(RuleError::ForSeconds("query_long"))),
        "{refused:?}"
    );
    // A change that changes nothing keeps the version.
    let same = alerts::update(
        &mut tx,
        key,
        &rule.id,
        &version(1)?,
        &change("slow", json!({"seconds": 600})),
    )
    .await?;
    assert_eq!(same, Some(rule.clone()));
    assert_eq!(
        alerts::get(&mut tx, key, &rule.id).await?,
        Some(rule.clone())
    );

    let changed = alerts::update(
        &mut tx,
        key,
        &rule.id,
        &version(1)?,
        &change("renamed", json!({"seconds": 600})),
    )
    .await?
    .ok_or("rule gone")?;
    assert_eq!((changed.name.as_str(), changed.version), ("renamed", 2));
    // Absent `If-Match` takes any version.
    let any = alerts::update(
        &mut tx,
        key,
        &rule.id,
        &IfMatch::default(),
        &change("again", json!({"seconds": 600})),
    )
    .await?
    .ok_or("rule gone")?;
    assert_eq!(any.version, 3);

    let unknown = "alr_00000000000000000000000000";
    assert_eq!(
        alerts::update(
            &mut tx,
            key,
            unknown,
            &IfMatch::default(),
            &change("x", json!({"seconds": 60}))
        )
        .await?,
        None
    );
    assert!(!alerts::delete(&mut tx, key, unknown, &IfMatch::default()).await?);
    Ok(())
}

#[tokio::test]
async fn disable_closes_the_rules_events_and_arming_follows_enable_and_params() -> TestResult {
    let db = TestDb::new().await?;
    let key = workspace(&db).await?;
    let mut tx = db.store.workspace(key.0, key.1).await?;
    let rule = alerts::create(
        &mut tx,
        key,
        &input("slow", json!({"seconds": 600})),
        "usr_1",
    )
    .await?;
    event(&mut tx, key, ("query_long", &rule.id, "q1"), true).await?;
    event(&mut tx, key, ("query_long", &rule.id, "q2"), false).await?;
    // A chart alert's id is never an `alr_` id, but the rule's writes must not rely on that.
    event(&mut tx, key, ("chart", &rule.id, "c1"), true).await?;

    // A name change does not arm the rule.
    age(&mut tx, key, &rule.id).await?;
    let v2 = alerts::update(
        &mut tx,
        key,
        &rule.id,
        &version(1)?,
        &change("renamed", json!({"seconds": 600})),
    )
    .await?
    .ok_or("rule gone")?;
    assert!(!armed_now(&mut tx, key, &rule.id).await?);

    let off = RuleChange {
        enabled: Some(false),
        ..RuleChange::default()
    };
    let v3 = alerts::update(&mut tx, key, &rule.id, &version(v2.version)?, &off)
        .await?
        .ok_or("rule gone")?;
    assert!(!v3.enabled);
    assert_eq!(
        events(&mut tx, key).await?,
        [
            ("chart".to_owned(), true),
            ("query_long".to_owned(), false),
            ("query_long".to_owned(), false)
        ]
    );
    // Disabled, a `params` change does not arm.
    let off_params = change("renamed", json!({"seconds": 900}));
    let v4 = alerts::update(&mut tx, key, &rule.id, &version(v3.version)?, &off_params)
        .await?
        .ok_or("rule gone")?;
    assert!(!armed_now(&mut tx, key, &rule.id).await?);

    // Enabled again: armed.
    let v5 = alerts::update(
        &mut tx,
        key,
        &rule.id,
        &version(v4.version)?,
        &RuleChange {
            enabled: Some(true),
            ..RuleChange::default()
        },
    )
    .await?
    .ok_or("rule gone")?;
    assert!(armed_now(&mut tx, key, &rule.id).await?);

    // A `params` change while enabled: armed.
    age(&mut tx, key, &rule.id).await?;
    alerts::update(
        &mut tx,
        key,
        &rule.id,
        &version(v5.version)?,
        &change("renamed", json!({"seconds": 30})),
    )
    .await?
    .ok_or("rule gone")?;
    assert!(armed_now(&mut tx, key, &rule.id).await?);
    Ok(())
}

#[tokio::test]
async fn delete_takes_the_rules_events_and_state_but_no_chart_events() -> TestResult {
    let db = TestDb::new().await?;
    let key = workspace(&db).await?;
    let mut tx = db.store.workspace(key.0, key.1).await?;
    let rule = alerts::create(
        &mut tx,
        key,
        &input("slow", json!({"seconds": 600})),
        "usr_1",
    )
    .await?;
    let kept = alerts::create(
        &mut tx,
        key,
        &input("kept", json!({"seconds": 600})),
        "usr_1",
    )
    .await?;
    event(&mut tx, key, ("query_long", &rule.id, "q1"), true).await?;
    event(&mut tx, key, ("query_long", &rule.id, "q2"), false).await?;
    event(&mut tx, key, ("query_long", &kept.id, "q3"), true).await?;
    event(&mut tx, key, ("chart", &rule.id, "c1"), false).await?;

    assert!(alerts::delete(&mut tx, key, &rule.id, &version(1)?).await?);
    assert_eq!(alerts::get(&mut tx, key, &rule.id).await?, None);
    let states: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM alert_rule_state WHERE org_id = $1 AND workspace_id = $2 AND rule_id = $3",
    )
    .bind(key.0)
    .bind(key.1)
    .bind(&rule.id)
    .fetch_one(&mut *tx)
    .await?;
    assert_eq!(states, 0);
    assert_eq!(
        events(&mut tx, key).await?,
        [("chart".to_owned(), false), ("query_long".to_owned(), true)]
    );
    assert_eq!(alerts::list(&mut tx, key).await?, [kept]);
    Ok(())
}
