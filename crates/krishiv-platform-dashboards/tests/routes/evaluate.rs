// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `:evaluate` with a fake reader: what it asks to run and for whom, the state each outcome gives, that nothing is
//! kept and no value of a result is answered, and its limits.

use krishiv_platform_api::statement_read::{
    ReadAnswer, ReadFuture, ReadOutcome, ReadRows, ReadStatement, StatementReads,
};
use krishiv_platform_types::Parameters;
use tokio::sync::Semaphore;

use super::alerts::{alert, body, few};
use super::*;

const MARKER: &str = "marker-7f3a";

/// Runs nothing: keeps what it was asked, and answers by the statement's text.
pub(super) struct Reads {
    asked: Mutex<Vec<(Uuid, Option<String>, StartStatement)>>,
    /// Where `HOLD` waits: closed until a test adds permits.
    gate: Semaphore,
}

impl Default for Reads {
    fn default() -> Self {
        Self {
            asked: Mutex::default(),
            gate: Semaphore::new(0),
        }
    }
}

impl Reads {
    fn asked(&self) -> Vec<(Uuid, Option<String>, StartStatement)> {
        std::mem::take(&mut *self.asked.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Waits until `n` statements were asked for.
    async fn wait_for(&self, n: usize) -> TestResult {
        for _ in 0..500 {
            let asked = self
                .asked
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .len();
            if asked >= n {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Err(format!("fewer than {n} statements were asked for").into())
    }
}

fn rows(cells: Vec<Value>, whole: bool) -> ReadOutcome {
    ReadOutcome::Rows(ReadRows {
        columns: vec!["n".to_owned()],
        rows: cells.into_iter().map(|cell| vec![cell]).collect(),
        whole,
    })
}

impl StatementReads for Reads {
    fn read<'a>(&'a self, caller: &'a Caller, request: ReadStatement<'a>) -> ReadFuture<'a> {
        Box::pin(async move {
            assert!(request.within < Duration::from_secs(30));
            let text = request.statement.text.clone();
            self.asked
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((
                    caller.principal_id,
                    request.compute.map(str::to_owned),
                    request.statement,
                ));
            let outcome = match text.as_str() {
                "SEVEN" => rows(vec![json!(7)], true),
                "NO ROWS" => rows(Vec::new(), true),
                "TEXT" => rows(vec![json!(MARKER)], true),
                "MANY" => rows(vec![json!(7), json!(8)], false),
                "SLOW" => ReadOutcome::TimedOut,
                "REFUSED" => {
                    return Err(ApiError::new(ErrorCode::NotReady, "Stopped.")
                        .with_class("KRISHIV_COMPUTE_STOPPED", None));
                }
                "HOLD" => {
                    let _permit = self.gate.acquire().await;
                    rows(vec![json!(7)], true)
                }
                _ => ReadOutcome::Failed {
                    class: "TABLE_OR_VIEW_NOT_FOUND".to_owned(),
                },
            };
            Ok(ReadAnswer {
                statement_id: StatementId::from_uuid(Uuid::now_v7()),
                outcome,
            })
        })
    }
}

/// An alert on a query with this text: `sum(n) > 5`, and what `change` makes of it. Its path.
async fn on(
    f: &Fixture,
    app: &Router,
    name: &str,
    sql: &str,
    change: Value,
) -> Result<String, Box<dyn Error>> {
    let made = make(app, &f.path("saved-queries"), name, query(sql)).await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    let mut document = alert(name);
    document["condition"] = json!({
        "type": "threshold", "column": "n", "reduce": "sum", "operator": "gt", "threshold": 5
    });
    for (field, value) in change.as_object().into_iter().flatten() {
        document[field] = value.clone();
    }
    let alerts = f.path("alerts");
    let made = send(app, "POST", &alerts, Some(body(name, &document)), None).await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    Ok(format!("{alerts}/{}", made.id()))
}

async fn evaluate(app: &Router, uri: &str) -> Result<Reply, Box<dyn Error>> {
    send(app, "POST", &format!("{uri}:evaluate"), None, None).await
}

#[tokio::test]
async fn each_outcome_has_its_state_and_nothing_is_kept() -> TestResult {
    let f = Fixture::with_principals().await?;
    let app = app(&f, f.me, &[])?;
    let none = json!({});
    let cases = [
        ("a", "SEVEN", none.clone(), "triggered", json!(7.0), None),
        // One evaluation says what the result says, whatever the alert waits for.
        (
            "b",
            "SEVEN",
            json!({"for_seconds": 600}),
            "triggered",
            json!(7.0),
            None,
        ),
        ("c", "NO ROWS", none.clone(), "no_data", Value::Null, None),
        (
            "d",
            "NO ROWS",
            json!({"on_no_data": "ok"}),
            "ok",
            Value::Null,
            None,
        ),
        (
            "e",
            "NO ROWS",
            json!({"on_no_data": "triggered"}),
            "triggered",
            Value::Null,
            None,
        ),
        (
            "g",
            "TEXT",
            none.clone(),
            "error",
            Value::Null,
            Some("KRISHIV_ALERT_COLUMN_NOT_NUMERIC"),
        ),
        (
            "h",
            "MANY",
            none.clone(),
            "error",
            Value::Null,
            Some("KRISHIV_ALERT_RESULT_TOO_LARGE"),
        ),
        (
            "i",
            "SLOW",
            none.clone(),
            "error",
            Value::Null,
            Some("KRISHIV_ALERT_TIMED_OUT"),
        ),
        (
            "j",
            "FAILS",
            none,
            "error",
            Value::Null,
            Some("TABLE_OR_VIEW_NOT_FOUND"),
        ),
    ];
    for (name, sql, change, state, observed, class) in cases {
        let uri = on(&f, &app, name, sql, change).await?;
        let before = get(&app, &uri).await?;
        let reply = evaluate(&app, &uri).await?;
        assert_eq!(reply.status, StatusCode::OK, "{name}: {}", reply.body);
        assert_eq!(reply.body["state"], state, "{name}");
        assert_eq!(reply.body["observed"], observed, "{name}");
        assert_eq!(reply.body["error_class"], json!(class), "{name}");
        assert_eq!(reply.body["alert_version"], 1, "{name}");
        let statement = reply.body["statement_id"].as_str().unwrap_or_default();
        assert!(statement.starts_with("stmt_"), "{}", reply.body);
        assert!(!reply.body.to_string().contains(MARKER), "{}", reply.body);
        assert_eq!(get(&app, &uri).await?.body, before.body, "{name}");
        let kept = get(&app, &format!("{uri}/evaluations")).await?;
        assert_eq!(kept.body["items"], json!([]), "{name}");
    }
    Ok(())
}

#[tokio::test]
async fn it_runs_the_kept_copy_as_the_one_who_asks() -> TestResult {
    let f = Fixture::with_principals().await?;
    let mine = app(&f, f.me, &[])?;
    let queries = f.path("saved-queries");
    let document = json!({
        "version": 1, "title": "Orders", "sql": "SEVEN", "compute": "etl",
        "parameters": [{"name": "day", "type": "long"}]
    });
    let made = make(&mine, &queries, "orders", document).await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    let mut document = alert("orders");
    document["parameters"] = json!({"day": "12"});
    let alerts = f.path("alerts");
    let few = send(&mine, "POST", &alerts, Some(body("few", &document)), None).await?;
    assert_eq!(few.status, StatusCode::CREATED, "{}", few.body);
    let uri = format!("{alerts}/{}", few.id());
    let moved = json!({"document": query("REFUSED")});
    let moved = send(
        &mine,
        "PATCH",
        &format!("{queries}/{}", made.id()),
        Some(moved),
        Some("\"1\""),
    )
    .await?;
    assert_eq!(moved.status, StatusCode::OK, "{}", moved.body);

    let reader = app(&f, f.other, &["read"])?;
    let reply = evaluate(&reader, &uri).await?;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let asked = f.reads.asked();
    assert_eq!(asked.len(), 1);
    let (who, compute, statement) = &asked[0];
    assert_eq!(*who, f.other.principal_id);
    assert_eq!(compute.as_deref(), Some("etl"));
    assert_eq!(statement.text, "SEVEN");
    let Parameters::Named(values) = &statement.parameters else {
        return Err(format!("not named: {statement:?}").into());
    };
    let names: Vec<_> = values.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["day"]);

    let stranger = app(&f, f.other, &[])?;
    let hidden = evaluate(&stranger, &uri).await?;
    assert_eq!(hidden.status, StatusCode::NOT_FOUND, "{}", hidden.body);
    assert_eq!(hidden.class(), "KRISHIV_ALERT_NOT_FOUND");
    assert!(f.reads.asked().is_empty());
    Ok(())
}

#[tokio::test]
async fn a_refusal_before_the_statement_is_the_requests_error() -> TestResult {
    let f = Fixture::with_principals().await?;
    let app = app(&f, f.me, &[])?;
    let uri = on(&f, &app, "stopped", "REFUSED", json!({})).await?;
    // Twice: a refused evaluation gives its place back.
    for _ in 0..2 {
        let reply = evaluate(&app, &uri).await?;
        assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.body);
        assert_eq!(reply.class(), "KRISHIV_COMPUTE_STOPPED");
    }
    Ok(())
}

#[tokio::test]
async fn one_at_a_time_for_an_alert_and_four_for_a_workspace() -> TestResult {
    const LIMIT: &str = "KRISHIV_ALERT_EVALUATION_LIMIT_EXCEEDED";
    let f = Fixture::with_principals().await?;
    let app = app(&f, f.me, &[])?;
    let mut held = Vec::new();
    for name in ["a", "b", "c", "d"] {
        held.push(on(&f, &app, name, "HOLD", json!({})).await?);
    }
    let fifth = few(&f, &app).await?;
    let before = records(&f).await?.len();

    let post = |uri: &str| Request::post(format!("{uri}:evaluate")).body(Body::empty());
    let first = tokio::spawn(app.clone().oneshot(post(&held[0])?));
    f.reads.wait_for(1).await?;
    let again = evaluate(&app, &held[0]).await?;
    assert_eq!(
        again.status,
        StatusCode::TOO_MANY_REQUESTS,
        "{}",
        again.body
    );
    assert_eq!(again.class(), LIMIT);

    // A caller who leaves does not end the evaluation, nor free its place.
    first.abort();
    assert!(first.await.is_err_and(|e| e.is_cancelled()));
    let mut rest = Vec::new();
    for uri in &held[1..] {
        rest.push(tokio::spawn(app.clone().oneshot(post(uri)?)));
    }
    f.reads.wait_for(4).await?;
    let full = evaluate(&app, &fifth).await?;
    assert_eq!(full.status, StatusCode::TOO_MANY_REQUESTS, "{}", full.body);
    assert_eq!(full.class(), LIMIT);
    // Four evaluations run and none has ended: a refusal of the limits leaves no record, however often it is asked for.
    assert_eq!(records(&f).await?.len(), before);

    f.reads.gate.add_permits(4);
    for one in rest {
        assert_eq!(one.await??.status(), StatusCode::OK);
    }
    let free = evaluate(&app, &fifth).await?;
    assert_eq!(free.status, StatusCode::OK, "{}", free.body);
    Ok(())
}

#[tokio::test]
async fn an_evaluation_leaves_one_record_on_the_alert() -> TestResult {
    let f = Fixture::with_principals().await?;
    let app = app(&f, f.me, &[])?;
    let good = on(&f, &app, "good", "SEVEN", json!({})).await?;
    let stopped = on(&f, &app, "stopped", "REFUSED", json!({})).await?;
    let before = records(&f).await?.len();
    assert_eq!(evaluate(&app, &good).await?.status, StatusCode::OK);
    let refused = evaluate(&app, &stopped).await?;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);

    let id = |uri: &str| uri.rsplit('/').next().unwrap_or_default().to_owned();
    let left = records(&f).await?;
    let outline: Vec<_> = left[before..]
        .iter()
        .map(|[action, outcome, reason, kind, id, name]| {
            assert_eq!(reason.is_empty(), outcome == "allowed", "{action} {reason}");
            [action, outcome, kind, id, name].map(String::as_str)
        })
        .collect();
    let (good, stopped) = (id(&good), id(&stopped));
    assert_eq!(
        outline,
        [
            ["alert.evaluate", "allowed", "alert", &good, "good"],
            ["alert.evaluate", "failed", "alert", &stopped, "stopped"],
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_caller_who_leaves_does_not_take_the_record_away() -> TestResult {
    let f = Fixture::with_principals().await?;
    let app = app(&f, f.me, &[])?;
    let uri = on(&f, &app, "left", "HOLD", json!({})).await?;
    let before = records(&f).await?.len();
    let post = Request::post(format!("{uri}:evaluate")).body(Body::empty())?;
    let call = tokio::spawn(app.clone().oneshot(post));
    f.reads.wait_for(1).await?;
    call.abort();
    assert!(call.await.is_err());
    f.reads.gate.add_permits(1);
    for _ in 0..500 {
        if let [record] = &records(&f).await?[before..] {
            assert_eq!(record[..2], ["alert.evaluate", "allowed"]);
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Err("the evaluation left no record".into())
}
