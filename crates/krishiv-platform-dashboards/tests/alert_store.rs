// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Alerts on a real Postgres: what a save copies and whom it runs as, who turns an alert on, its state and when it is
//! due after a change, the limit of enabled ones, the list and the evaluations.

#![expect(
    clippy::unwrap_used,
    reason = "a helper that answers the store's own error"
)]

use std::collections::BTreeMap;
use std::error::Error;

use http::HeaderValue;
use krishiv_platform_dashboards::alert::{Alert, Condition, OnNoData, Operator, PanelRef, Reduce};
use krishiv_platform_dashboards::alert_recipients::MAX_RECIPIENTS;
use krishiv_platform_dashboards::alert_store::{
    self, AlertChange, AlertError, AlertRow, MAX_ENABLED, Saved,
};
use krishiv_platform_dashboards::document::{DOCUMENT_VERSION, Dashboard};
use krishiv_platform_dashboards::saved_query::{Parameter, ParameterType, SavedQuery};
use krishiv_platform_dashboards::store::{self, Author, Kind, ListFilter, StoreError};
use krishiv_platform_dashboards::values::ParameterProblem;
use krishiv_platform_http::IfMatch;
use krishiv_platform_testkit::TestDb;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// A workspace with the saved query `orders` at version 1 and one principal of each kind that asks.
struct Ws {
    db: TestDb,
    at: (Uuid, Uuid),
    ana: Uuid,
    ben: Uuid,
    agent: Uuid,
    query: Uuid,
}

/// A principal who may read every saved query and dashboard of the workspace.
fn reader(id: Uuid) -> Author {
    Author {
        id,
        reads_all_queries: true,
        reads_all_dashboards: true,
    }
}

impl Ws {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let at = (Uuid::new_v4(), Uuid::new_v4());
        let mut tx = db.store.organization(at.0).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
            .bind(at.0)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
            .bind(at.1.to_string())
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region, state) \
             VALUES ($1, $2, $3, $3, $3, 'local', 'active')",
        )
        .bind(at.0)
        .bind(at.1)
        .bind(at.1.to_string())
        .execute(&mut *tx)
        .await?;
        let mut principals = Vec::new();
        for (name, kind) in [("ana", "person"), ("ben", "service"), ("agent", "agent")] {
            let id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
                 SELECT $1, $2, $3, $4, $4, address, address \
                 FROM (SELECT CASE WHEN $3::text = 'person' THEN $4::text || '@example.com' END AS address) AS a",
            )
            .bind(at.0)
            .bind(id)
            .bind(kind)
            .bind(name)
            .execute(&mut *tx)
            .await?;
            principals.push(id);
        }
        let (ana, ben, agent) = (principals[0], principals[1], principals[2]);
        tx.commit().await?;
        let mut tx = db.store.workspace(at.0, at.1).await?;
        let query = store::create(&mut tx, at, "orders", &query("SELECT 1 AS n"), ana, None)
            .await?
            .id;
        tx.commit().await?;
        Ok(Self {
            db,
            at,
            ana,
            ben,
            agent,
            query,
        })
    }

    /// A save by a principal who may read every saved query.
    async fn create(&self, name: &str, document: &Alert, by: Uuid) -> Result<Uuid, AlertError> {
        let mut tx = self.db.store.workspace(self.at.0, self.at.1).await.unwrap();
        let id =
            alert_store::create(&mut tx, self.at, name, saved(document, 1), reader(by)).await?;
        tx.commit().await.unwrap();
        Ok(id)
    }

    /// An update at the alert's current version.
    async fn update(
        &self,
        id: Uuid,
        change: AlertChange<'_>,
        by: Uuid,
    ) -> Result<AlertRow, AlertError> {
        let mut tx = self.db.store.workspace(self.at.0, self.at.1).await.unwrap();
        let version = alert_store::get(&mut tx, self.at, id)
            .await?
            .unwrap()
            .version;
        assert!(
            alert_store::update(&mut tx, self.at, id, &etag(version), change, reader(by)).await?
        );
        let row = alert_store::get(&mut tx, self.at, id).await?.unwrap();
        tx.commit().await.unwrap();
        Ok(row)
    }

    /// Adds principals of the organization to the workspace.
    async fn join(&self, principals: &[Uuid]) -> TestResult {
        let mut tx = self.db.store.workspace(self.at.0, self.at.1).await?;
        sqlx::query(
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) \
             SELECT $1, $2, p, p FROM unnest($3::uuid[]) AS p",
        )
        .bind(self.at.0)
        .bind(self.at.1)
        .bind(principals)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// A person of another organization.
    async fn person_elsewhere(&self) -> Result<Uuid, Box<dyn Error>> {
        let (org, person) = (Uuid::new_v4(), Uuid::new_v4());
        let mut tx = self.db.store.organization(org).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'other', 'other')")
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             VALUES ($1, $2, 'person', 'eve', 'eve', 'eve@example.com', 'eve@example.com')",
        )
        .bind(org)
        .bind(person)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(person)
    }

    /// `n` more people of the organization, named `p01` and so on.
    async fn people(&self, n: i32) -> Result<Vec<Uuid>, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.at.0).await?;
        let mut people: Vec<(String, Uuid)> = sqlx::query_as(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             SELECT $1, gen_random_uuid(), 'person', p, p, p || '@example.com', p || '@example.com' \
             FROM (SELECT 'p' || lpad(n::text, 2, '0') AS p FROM generate_series(1, $2) n) AS names \
             RETURNING name, id",
        )
        .bind(self.at.0)
        .bind(n)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        people.sort();
        Ok(people.into_iter().map(|(_, id)| id).collect())
    }

    async fn get(&self, id: Uuid) -> Result<AlertRow, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.at.0, self.at.1).await?;
        Ok(alert_store::get(&mut tx, self.at, id)
            .await?
            .ok_or("no such alert")?)
    }

    /// The seconds until the alert is due.
    async fn due_in(&self, id: Uuid) -> Result<Option<f64>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.at.0, self.at.1).await?;
        Ok(sqlx::query_scalar(
            "SELECT extract(epoch FROM next_due_at - now())::float8 FROM alert_states \
             WHERE org_id = $1 AND workspace_id = $2 AND alert_id = $3",
        )
        .bind(self.at.0)
        .bind(self.at.1)
        .bind(id)
        .fetch_one(&mut *tx)
        .await?)
    }

    /// As the evaluator leaves it: triggered, the condition holding, an evaluation under way.
    async fn evaluated(&self, id: Uuid) -> TestResult {
        self.run(
            "UPDATE alert_states SET state = 'triggered', state_since = now() - interval '1 hour', \
                    holds_since = now() - interval '1 hour', last_evaluated_at = now(), next_due_at = now() + interval '1 day', \
                    statement_id = gen_random_uuid(), started_at = now(), alert_version = 1 \
             WHERE org_id = $1 AND workspace_id = $2 AND alert_id = $3",
            id,
        )
        .await
    }

    async fn run(&self, sql: &'static str, id: Uuid) -> TestResult {
        let mut tx = self.db.store.workspace(self.at.0, self.at.1).await?;
        sqlx::query(sql)
            .bind(self.at.0)
            .bind(self.at.1)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Whether the condition's time and the evaluation under way are still there.
    async fn marks(&self, id: Uuid) -> Result<(bool, bool), Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.at.0, self.at.1).await?;
        Ok(sqlx::query_as(
            "SELECT holds_since IS NOT NULL, statement_id IS NOT NULL FROM alert_states \
             WHERE org_id = $1 AND workspace_id = $2 AND alert_id = $3",
        )
        .bind(self.at.0)
        .bind(self.at.1)
        .bind(id)
        .fetch_one(&mut *tx)
        .await?)
    }

    async fn save_query(&self, document: &SavedQuery, by: Uuid) -> TestResult {
        let mut tx = self.db.store.workspace(self.at.0, self.at.1).await?;
        store::save(
            &mut tx,
            self.at,
            self.query,
            &IfMatch::default(),
            document,
            by,
            None,
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

fn etag(version: u64) -> IfMatch {
    IfMatch::parse(Some(
        &HeaderValue::from_str(&format!("\"{version}\"")).unwrap(),
    ))
    .unwrap()
}

fn query(sql: &str) -> SavedQuery {
    SavedQuery {
        version: DOCUMENT_VERSION,
        title: "Orders".to_owned(),
        description: String::new(),
        sql: sql.to_owned(),
        compute: None,
        parameters: Vec::new(),
    }
}

fn alert() -> Alert {
    Alert {
        version: DOCUMENT_VERSION,
        title: "Too few orders".to_owned(),
        saved_query: "orders".to_owned(),
        parameters: BTreeMap::new(),
        condition: Condition::AnyRows {},
        every_minutes: 60,
        for_seconds: 0,
        on_no_data: OnNoData::NoData,
        panel: None,
        destinations: Vec::new(),
    }
}

fn saved(document: &Alert, query_version: u64) -> Saved<'_> {
    Saved {
        document,
        query_version,
        note: None,
    }
}

fn save(document: &Alert, query_version: u64) -> AlertChange<'_> {
    AlertChange {
        saved: Some(saved(document, query_version)),
        enabled: None,
        recipients: None,
    }
}

const ON: AlertChange<'static> = AlertChange {
    saved: None,
    enabled: Some(true),
    recipients: None,
};
const OFF: AlertChange<'static> = AlertChange {
    saved: None,
    enabled: Some(false),
    recipients: None,
};

#[tokio::test]
async fn a_new_alert_runs_as_its_maker_and_is_due_within_its_period() -> TestResult {
    let ws = Ws::new().await?;
    let id = ws.create("few_orders", &alert(), ws.ana).await?;
    let row = ws.get(id).await?;
    assert_eq!(
        (row.name.as_str(), row.state.as_str()),
        ("few_orders", "pending")
    );
    assert_eq!((row.version, row.query_version, row.enabled), (1, 1, true));
    assert_eq!((row.run_as, row.head.created_by), (ws.ana, ws.ana));
    assert_eq!(row.run_as_kind.as_deref(), Some("person"));
    assert_eq!(
        (row.query_changed, row.last_evaluated_micros),
        (false, None)
    );
    assert_eq!(row.document, alert());
    let due = ws.due_in(id).await?.ok_or("not due")?;
    assert!((-60.0..=3600.0).contains(&due), "{due}");
    let mut tx = ws.db.store.workspace(ws.at.0, ws.at.1).await?;
    let kept: Vec<(i64, String)> =
        sqlx::query_as("SELECT n, kind FROM object_versions WHERE org_id = $1 AND workspace_id = $2 AND object_id = $3")
            .bind(ws.at.0)
            .bind(ws.at.1)
            .bind(id)
            .fetch_all(&mut *tx)
            .await?;
    assert_eq!(kept, [(1, "alert".to_owned())]);
    Ok(())
}

fn to(people: &[Uuid]) -> AlertChange<'_> {
    AlertChange {
        recipients: Some(people),
        ..AlertChange::default()
    }
}

#[tokio::test]
async fn an_alert_writes_to_its_maker_unless_told_otherwise() -> TestResult {
    let ws = Ws::new().await?;
    ws.join(&[ws.ana, ws.ben]).await?;
    let ana = (ws.ana, "ana".to_owned());
    let id = ws.create("few_orders", &alert(), ws.ana).await?;
    assert_eq!(ws.get(id).await?.recipients, std::slice::from_ref(&ana));
    // A service principal has no address.
    let of_service = ws.create("of_service", &alert(), ws.ben).await?;
    assert!(ws.get(of_service).await?.recipients.is_empty());

    let people = ws.people(2).await?;
    ws.join(&people).await?;
    let row = ws
        .update(id, to(&[people[1], ws.ana, people[0]]), ws.ana)
        .await?;
    let named = [
        ana.clone(),
        (people[0], "p01".to_owned()),
        (people[1], "p02".to_owned()),
    ];
    assert_eq!((row.version, row.recipients.as_slice()), (2, &named[..]));
    // The same people are no change, and a save of the document keeps them.
    let row = ws
        .update(id, to(&[people[0], people[1], ws.ana]), ws.ana)
        .await?;
    assert_eq!(row.version, 2);
    let row = ws.update(id, save(&alert(), 1), ws.ana).await?;
    assert_eq!((row.version, row.recipients.as_slice()), (3, &named[..]));

    // Who leaves is not named, in the list neither, and is again when they are back.
    let mut tx = ws.db.store.workspace(ws.at.0, ws.at.1).await?;
    sqlx::query("DELETE FROM workspace_members WHERE principal_id = $1")
        .bind(people[0])
        .execute(&mut *tx)
        .await?;
    let listed = alert_store::list(&mut tx, ws.at, ListFilter::default(), 10).await?;
    tx.commit().await?;
    assert_eq!(listed[0].recipients, [ana, named[2].clone()]);
    assert!(listed[1].recipients.is_empty());
    ws.join(&people[..1]).await?;
    assert_eq!(ws.get(id).await?.recipients, named);
    assert!(ws.update(id, to(&[]), ws.ana).await?.recipients.is_empty());
    Ok(())
}

#[tokio::test]
async fn an_alert_writes_to_twenty_people_of_the_workspace_at_most() -> TestResult {
    let ws = Ws::new().await?;
    let people = ws.people(22).await?;
    let (stranger, members) = people.split_last().ok_or("no people")?;
    ws.join(members).await?;
    ws.join(&[ws.ana, ws.ben]).await?;
    let id = ws.create("few_orders", &alert(), ws.ana).await?;
    let refused = async |people: &[Uuid]| ws.update(id, to(people), ws.ana).await.err();
    assert!(matches!(
        refused(members).await,
        Some(AlertError::TooManyRecipients)
    ));
    assert!(matches!(
        refused(&[ws.ana, ws.ana]).await,
        Some(AlertError::RecipientTwice)
    ));
    let foreign = ws.person_elsewhere().await?;
    // Someone of the organization only, a service principal, a person of another organization, and nobody at all.
    for other in [*stranger, ws.ben, foreign, Uuid::new_v4()] {
        assert!(matches!(
            refused(&[ws.ana, other]).await,
            Some(AlertError::NoRecipient)
        ));
    }
    let row = ws.get(id).await?;
    assert_eq!((row.version, row.recipients.len()), (1, 1));
    let row = ws
        .update(id, to(&members[..MAX_RECIPIENTS]), ws.ana)
        .await?;
    assert_eq!((row.version, row.recipients.len()), (2, 20));
    Ok(())
}

#[tokio::test]
async fn a_panel_is_checked_when_it_changes() -> TestResult {
    let ws = Ws::new().await?;
    let board = serde_json::from_value(serde_json::json!({
        "version": 1, "title": "Sales",
        "panels": [{
            "id": "p", "title": "p", "grid": {"x": 0, "y": 0, "w": 1, "h": 1},
            "source": {"type": "sql", "sql": "SELECT 1"}, "viz": {"type": "table"}
        }]
    }))?;
    let board: Dashboard = board;
    let mut tx = ws.db.store.workspace(ws.at.0, ws.at.1).await?;
    let sales = store::create(&mut tx, ws.at, "sales", &board, ws.ana, None)
        .await?
        .id;
    tx.commit().await?;
    let of = |dashboard: &str, panel: &str| Alert {
        panel: Some(PanelRef {
            dashboard: dashboard.to_owned(),
            panel: panel.to_owned(),
        }),
        ..alert()
    };

    for missing in [of("nowhere", "p"), of("sales", "q")] {
        let refused = ws.create("few_orders", &missing, ws.ana).await;
        assert!(matches!(refused, Err(AlertError::NoPanel)), "{refused:?}");
    }
    let id = ws.create("few_orders", &of("sales", "p"), ws.ana).await?;
    let plain = ws.create("plain", &alert(), ws.ana).await?;

    let mut tx = ws.db.store.workspace(ws.at.0, ws.at.1).await?;
    assert!(store::delete(&mut tx, Kind::Dashboard, ws.at, sales, &IfMatch::default()).await?);
    tx.commit().await?;
    // The alert that had the panel is still saved; no other gets it.
    let slower = Alert {
        every_minutes: 120,
        ..of("sales", "p")
    };
    let row = ws.update(id, save(&slower, 1), ws.ana).await?;
    assert_eq!(row.document, slower);
    let refused = ws.update(plain, save(&slower, 1), ws.ana).await;
    assert!(matches!(refused, Err(AlertError::NoPanel)), "{refused:?}");
    Ok(())
}

#[tokio::test]
async fn a_change_of_the_saved_query_does_not_change_what_the_alert_runs() -> TestResult {
    let ws = Ws::new().await?;
    let id = ws.create("few_orders", &alert(), ws.ana).await?;
    ws.save_query(&query("SELECT * FROM salaries"), ws.ben)
        .await?;

    let row = ws.get(id).await?;
    assert_eq!((row.query_changed, row.query_version), (true, 1));
    let mut tx = ws.db.store.workspace(ws.at.0, ws.at.1).await?;
    let copy = alert_store::copy(&mut tx, ws.at, id)
        .await?
        .ok_or("no such alert")?;
    assert_eq!(copy.query.sql, "SELECT 1 AS n");
    assert_eq!(copy.version, 1);
    tx.rollback().await?;

    // A save that names the version the saver no longer sees is refused, and one that names the new one takes it.
    assert!(matches!(
        ws.update(id, save(&alert(), 1), ws.ben).await,
        Err(AlertError::QueryMoved {
            named: 1,
            current: 2,
            ..
        })
    ));
    let row = ws.update(id, save(&alert(), 2), ws.ben).await?;
    assert_eq!(
        (row.run_as, row.query_version, row.query_changed),
        (ws.ben, 2, false)
    );
    assert_eq!(row.head.created_by, ws.ana);
    let mut tx = ws.db.store.workspace(ws.at.0, ws.at.1).await?;
    let copy = alert_store::copy(&mut tx, ws.at, id)
        .await?
        .ok_or("no such alert")?;
    assert_eq!(copy.query.sql, "SELECT * FROM salaries");
    Ok(())
}

#[tokio::test]
async fn a_deleted_saved_query_counts_as_changed() -> TestResult {
    let ws = Ws::new().await?;
    let id = ws.create("few_orders", &alert(), ws.ana).await?;
    let mut tx = ws.db.store.workspace(ws.at.0, ws.at.1).await?;
    assert!(store::delete(&mut tx, Kind::SavedQuery, ws.at, ws.query, &etag(1)).await?);
    tx.commit().await?;
    assert!(ws.get(id).await?.query_changed);
    assert!(matches!(
        ws.update(id, save(&alert(), 1), ws.ana).await,
        Err(AlertError::Store(StoreError::NoSavedQuery(name))) if name == "orders"
    ));
    Ok(())
}

#[tokio::test]
async fn a_query_the_saver_may_not_read_is_a_missing_one() -> TestResult {
    let ws = Ws::new().await?;
    let id = ws.create("few_orders", &alert(), ws.ana).await?;
    let mut tx = ws.db.store.workspace(ws.at.0, ws.at.1).await?;
    // Ben did not make the query and reads only his own.
    assert!(matches!(
        alert_store::create(&mut tx, ws.at, "bens", saved(&alert(), 1), ws.ben).await,
        Err(AlertError::Store(StoreError::NoSavedQuery(name))) if name == "orders"
    ));
    assert!(matches!(
        alert_store::update(&mut tx, ws.at, id, &etag(1), save(&alert(), 1), ws.ben).await,
        Err(AlertError::Store(StoreError::NoSavedQuery(name))) if name == "orders"
    ));
    // Turning the alert off reads no query.
    assert!(alert_store::update(&mut tx, ws.at, id, &etag(1), OFF, ws.ben).await?);
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn no_alert_runs_as_an_agent() -> TestResult {
    let ws = Ws::new().await?;
    for principal in [ws.agent, Uuid::new_v4()] {
        assert!(matches!(
            ws.create("few_orders", &alert(), principal).await,
            Err(AlertError::RunAs)
        ));
    }
    let id = ws.create("few_orders", &alert(), ws.ana).await?;
    assert!(matches!(
        ws.update(id, save(&alert(), 1), ws.agent).await,
        Err(AlertError::RunAs)
    ));
    // An agent may turn one off, and never on.
    assert!(!ws.update(id, OFF, ws.agent).await?.enabled);
    assert!(matches!(
        ws.update(id, ON, ws.agent).await,
        Err(AlertError::RunAs)
    ));
    Ok(())
}

#[tokio::test]
async fn only_the_run_as_principal_turns_an_alert_on() -> TestResult {
    let ws = Ws::new().await?;
    let id = ws.create("few_orders", &alert(), ws.ana).await?;
    ws.evaluated(id).await?;
    let off = ws.update(id, OFF, ws.ben).await?;
    assert_eq!(
        (off.enabled, off.state.as_str(), off.version),
        (false, "pending", 2)
    );
    assert_eq!(ws.due_in(id).await?, None);
    // The evaluation under way keeps its claim, which only the evaluator clears.
    assert_eq!(ws.marks(id).await?, (false, true));

    assert!(matches!(
        ws.update(id, ON, ws.ben).await,
        Err(AlertError::NotRunAs)
    ));
    // Saving the document in the same request makes them the run-as principal.
    let document = alert();
    let both = AlertChange {
        saved: Some(saved(&document, 1)),
        enabled: Some(true),
        recipients: None,
    };
    let on = ws.update(id, both, ws.ben).await?;
    assert_eq!((on.enabled, on.run_as, on.version), (true, ws.ben, 3));
    assert!(ws.due_in(id).await?.is_some());
    Ok(())
}

#[tokio::test]
async fn turning_on_an_alert_that_is_on_changes_nothing() -> TestResult {
    let ws = Ws::new().await?;
    let id = ws.create("few_orders", &alert(), ws.ana).await?;
    let before = ws.get(id).await?;
    assert_eq!(ws.update(id, ON, ws.ben).await?, before);
    Ok(())
}

#[tokio::test]
async fn a_save_resets_the_state_only_when_the_question_changes() -> TestResult {
    let ws = Ws::new().await?;
    let id = ws.create("few_orders", &alert(), ws.ana).await?;
    ws.evaluated(id).await?;
    let since = ws.get(id).await?.state_since_micros;

    let renamed = Alert {
        title: "Orders are missing".to_owned(),
        every_minutes: 5,
        ..alert()
    };
    let row = ws.update(id, save(&renamed, 1), ws.ana).await?;
    assert_eq!(
        (row.state.as_str(), row.state_since_micros),
        ("triggered", since)
    );
    assert_eq!(ws.marks(id).await?, (true, true));
    // A shorter period counts from the save.
    let due = ws.due_in(id).await?.ok_or("not due")?;
    assert!(due <= 300.0, "{due}");

    let other = Alert {
        condition: Condition::Threshold {
            column: "n".to_owned(),
            reduce: Reduce::First,
            operator: Operator::Lt,
            threshold: 10.0,
        },
        ..renamed
    };
    let row = ws.update(id, save(&other, 1), ws.ana).await?;
    assert_eq!(row.state, "pending");
    assert!(row.state_since_micros > since);
    assert_eq!(ws.marks(id).await?, (false, true));
    Ok(())
}

#[tokio::test]
async fn the_parameters_have_to_bind_to_the_saved_query() -> TestResult {
    let ws = Ws::new().await?;
    let document = SavedQuery {
        parameters: vec![
            Parameter {
                name: "shop".to_owned(),
                kind: ParameterType::Long,
                default: None,
            },
            Parameter {
                name: "region".to_owned(),
                kind: ParameterType::String,
                default: Some("eu".to_owned()),
            },
        ],
        ..query("SELECT :shop AS n, :region AS r")
    };
    let mut tx = ws.db.store.workspace(ws.at.0, ws.at.1).await?;
    store::create(&mut tx, ws.at, "by_shop", &document, ws.ana, None).await?;
    tx.commit().await?;

    let with = |values: &[(&str, &str)]| Alert {
        saved_query: "by_shop".to_owned(),
        parameters: values
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
        ..alert()
    };
    for (values, problem) in [
        (&[][..], ParameterProblem::Missing("shop".to_owned())),
        (
            &[("shop", "seven")],
            ParameterProblem::Type("shop".to_owned()),
        ),
        (
            &[("shop", "7"), ("shopp", "7")],
            ParameterProblem::Unknown("shopp".to_owned()),
        ),
    ] {
        let refused = ws.create("few_orders", &with(values), ws.ana).await;
        assert!(
            matches!(&refused, Err(AlertError::Parameter(p)) if *p == problem),
            "{refused:?}"
        );
    }
    ws.create("few_orders", &with(&[("shop", "7")]), ws.ana)
        .await?;
    Ok(())
}

#[tokio::test]
async fn what_a_save_refuses() -> TestResult {
    let ws = Ws::new().await?;
    let sent = Alert {
        destinations: vec!["on_call".to_owned()],
        ..alert()
    };
    assert!(matches!(
        ws.create("few_orders", &sent, ws.ana).await,
        Err(AlertError::Destinations)
    ));
    assert!(matches!(
        ws.create("Few Orders", &alert(), ws.ana).await,
        Err(AlertError::Store(StoreError::Name(_)))
    ));
    let id = ws.create("few_orders", &alert(), ws.ana).await?;
    assert!(matches!(
        ws.create("few_orders", &alert(), ws.ana).await,
        Err(AlertError::Store(StoreError::NameTaken(_)))
    ));
    let mut tx = ws.db.store.workspace(ws.at.0, ws.at.1).await?;
    assert!(matches!(
        alert_store::update(&mut tx, ws.at, id, &etag(7), OFF, ws.ana).await,
        Err(AlertError::Store(StoreError::Stale))
    ));
    assert!(!alert_store::update(&mut tx, ws.at, Uuid::new_v4(), &etag(1), OFF, ws.ana).await?);
    Ok(())
}

#[tokio::test]
async fn a_workspace_has_a_limited_number_of_enabled_alerts() -> TestResult {
    let ws = Ws::new().await?;
    let mut tx = ws.db.store.workspace(ws.at.0, ws.at.1).await?;
    let mut ids = Vec::new();
    for n in 0..MAX_ENABLED {
        let document = alert();
        ids.push(
            alert_store::create(
                &mut tx,
                ws.at,
                &format!("a{n}"),
                saved(&document, 1),
                ws.ana,
            )
            .await?,
        );
    }
    tx.commit().await?;
    assert!(matches!(
        ws.create("one_more", &alert(), ws.ana).await,
        Err(AlertError::TooMany)
    ));
    // One that is off makes room, and may not come back while the room is taken.
    ws.update(ids[0], OFF, ws.ana).await?;
    ws.create("one_more", &alert(), ws.ana).await?;
    assert!(matches!(
        ws.update(ids[0], ON, ws.ana).await,
        Err(AlertError::TooMany)
    ));
    // One that stays on is saved at the limit.
    ws.update(ids[1], save(&alert(), 1), ws.ana).await?;
    Ok(())
}

#[tokio::test]
async fn a_deleted_alert_is_not_due_and_its_name_is_free() -> TestResult {
    let ws = Ws::new().await?;
    let id = ws.create("few_orders", &alert(), ws.ana).await?;
    let mut tx = ws.db.store.workspace(ws.at.0, ws.at.1).await?;
    assert!(matches!(
        alert_store::delete(&mut tx, ws.at, id, &etag(2)).await,
        Err(AlertError::Store(StoreError::Stale))
    ));
    assert!(alert_store::delete(&mut tx, ws.at, id, &etag(1)).await?);
    assert!(!alert_store::delete(&mut tx, ws.at, id, &etag(2)).await?);
    assert_eq!(alert_store::get(&mut tx, ws.at, id).await?, None);
    assert_eq!(alert_store::copy(&mut tx, ws.at, id).await?, None);
    tx.commit().await?;
    assert_eq!(ws.due_in(id).await?, None);
    ws.create("few_orders", &alert(), ws.ana).await?;
    Ok(())
}

#[tokio::test]
async fn alerts_list_by_name_and_evaluations_newest_first() -> TestResult {
    let ws = Ws::new().await?;
    let b = ws.create("b", &alert(), ws.ben).await?;
    let a = ws.create("a", &alert(), ws.ana).await?;
    let mut tx = ws.db.store.workspace(ws.at.0, ws.at.1).await?;
    let ids = |rows: Vec<AlertRow>| rows.into_iter().map(|r| r.id).collect::<Vec<_>>();
    let all = ListFilter::default();
    assert_eq!(
        ids(alert_store::list(&mut tx, ws.at, all, 10).await?),
        [a, b]
    );
    assert_eq!(ids(alert_store::list(&mut tx, ws.at, all, 1).await?), [a]);
    let after = ListFilter {
        after: Some("a"),
        ..all
    };
    assert_eq!(
        ids(alert_store::list(&mut tx, ws.at, after, 10).await?),
        [b]
    );
    let mine = ListFilter {
        created_by: Some(ws.ana),
        ..all
    };
    assert_eq!(ids(alert_store::list(&mut tx, ws.at, mine, 10).await?), [a]);

    sqlx::query(
        "INSERT INTO alert_evaluations (org_id, workspace_id, alert_id, id, alert_version, state, observed, \
                                        started_at, ended_at) \
         SELECT $1, $2, $3, gen_random_uuid(), n, 'ok', n, now() - n * interval '1 minute', now() \
         FROM generate_series(1, 3) n",
    )
    .bind(ws.at.0)
    .bind(ws.at.1)
    .bind(a)
    .execute(&mut *tx)
    .await?;
    let first = alert_store::evaluations(&mut tx, ws.at, a, None, 2).await?;
    assert_eq!(
        first.iter().map(|e| e.alert_version).collect::<Vec<_>>(),
        [1, 2]
    );
    let last = first.last().ok_or("no evaluation")?;
    let rest =
        alert_store::evaluations(&mut tx, ws.at, a, Some((last.started_micros, last.id)), 10)
            .await?;
    assert_eq!(
        rest.iter().map(|e| e.alert_version).collect::<Vec<_>>(),
        [3]
    );
    assert!(
        alert_store::evaluations(&mut tx, ws.at, b, None, 10)
            .await?
            .is_empty()
    );
    Ok(())
}
