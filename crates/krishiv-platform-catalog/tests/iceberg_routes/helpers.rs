// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The helper table of an AUTO CDC dataset: only a run of the pipeline that fills the dataset makes it and uses it,
//! for everybody else it is not there, and it goes where its target goes.

use krishiv_platform_catalog::iceberg::helpers::PipelineRun;
use krishiv_platform_catalog::trash::Trash;

use super::*;

const HELPER: &str = "__spark_autocdc_aux_state_orders";

/// The namespace `n` with the tables `orders` and `items`.
struct Filled {
    c: Creates,
    orders: Uuid,
    items: Uuid,
}

/// A row of `objects` as the cross-organisation role sees it: name, schema, owner, and when it was dropped and goes.
type Row = (String, Uuid, Uuid, Option<String>, Option<String>);

impl Filled {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let c = Creates::new().await?;
        let mut ids = Vec::new();
        for name in ["orders", "items"] {
            let (status, body) = c.send(Method::POST, "", Some(new_table(name))).await?;
            assert_eq!(status, StatusCode::OK, "{body}");
            let mut tx = c.w.db.store.workspace(c.w.org, c.w.ws).await?;
            ids.push(
                sqlx::query_scalar("SELECT id FROM objects WHERE name = $1")
                    .bind(name)
                    .fetch_one(&mut *tx)
                    .await?,
            );
        }
        let [orders, items] = ids[..] else {
            return Err("two tables".into());
        };
        Ok(Self { c, orders, items })
    }

    /// Sends a call of a run whose pipeline fills `target` with AUTO CDC; of nobody's run without one. The caller has
    /// every verb on every table.
    async fn send(
        &self,
        target: Option<Uuid>,
        method: Method,
        tail: &str,
        body: Option<Value>,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let gate = Fixed {
            verbs: all_verbs(),
            ..Fixed::default()
        };
        let mut app = self.c.app(gate, &self.c.memory);
        if let Some(target) = target {
            app = app.layer(Extension(PipelineRun {
                id: Uuid::new_v4(),
                targets: Arc::from([target]),
            }));
        }
        let uri = format!("/iceberg/v1/{}{tail}", self.c.w.prefix());
        call(&app, method, &uri, body).await
    }

    /// Makes the helper of `orders` as a run of its pipeline does.
    async fn make_helper(&self) -> TestResult {
        let tables = "/namespaces/n/tables";
        let made = self
            .send(
                Some(self.orders),
                Method::POST,
                tables,
                Some(new_table(HELPER)),
            )
            .await?;
        assert_eq!(made.0, StatusCode::OK, "{}", made.1);
        Ok(())
    }

    /// The target's row and those of its helpers, the newest helper first.
    async fn rows(&self) -> Result<(Row, Vec<Row>), Box<dyn Error>> {
        const ROW: &str =
            "SELECT name, schema_id, owner_id, deleted_at::text, purge_after::text FROM objects";
        let mut tx = self.c.w.db.store.cross_organization().await?;
        let target = sqlx::query_as(sqlx::AssertSqlSafe(format!("{ROW} WHERE id = $1")))
            .bind(self.orders)
            .fetch_one(&mut *tx)
            .await?;
        let helpers = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "{ROW} WHERE helper_of = $1 ORDER BY created_at DESC"
        )))
        .bind(self.orders)
        .fetch_all(&mut *tx)
        .await?;
        Ok((target, helpers))
    }

    /// The helper has the target's name after the prefix, and its place, owner and trash times.
    async fn together(&self) -> TestResult {
        let (target, helpers) = self.rows().await?;
        let [helper] = &helpers[..] else {
            return Err(format!("one helper, not {helpers:?}").into());
        };
        assert_eq!(helper.0, format!("__spark_autocdc_aux_state_{}", target.0));
        assert_eq!(
            (&helper.1, &helper.2, &helper.3, &helper.4),
            (&target.1, &target.2, &target.3, &target.4)
        );
        Ok(())
    }
}

#[tokio::test]
async fn only_a_run_of_the_targets_pipeline_makes_a_helper() -> TestResult {
    let f = Filled::new().await?;
    let tables = "/namespaces/n/tables";
    for (who, run) in [("a person", None), ("another pipeline", Some(f.items))] {
        let (status, body) = f
            .send(run, Method::POST, tables, Some(new_table(HELPER)))
            .await?;
        assert!(status.is_client_error(), "{who}: {status} {body}");
    }
    // Nor does the right run make another reserved name.
    let (status, body) = f
        .send(Some(f.orders), Method::POST, tables, Some(new_table("__x")))
        .await?;
    assert!(status.is_client_error(), "{status} {body}");
    assert!(f.rows().await?.1.is_empty());
    f.make_helper().await?;
    f.together().await
}

#[tokio::test]
async fn a_helper_is_not_there_for_anybody_but_its_run() -> TestResult {
    let f = Filled::new().await?;
    f.make_helper().await?;
    let at = |name: &str| format!("/namespaces/n/tables/{name}");
    let calls = |name: &str| {
        let moved = json!({"source": {"namespace": ["n"], "name": name},
                           "destination": {"namespace": ["n"], "name": "mine"}});
        let many = json!({"table-changes": [{
            "identifier": {"namespace": ["n"], "name": name}, "requirements": [],
            "updates": [{"action": "set-properties", "updates": {"k": "v"}}]
        }]});
        vec![
            (Method::GET, at(name), None),
            (Method::GET, format!("{}/credentials", at(name)), None),
            (Method::POST, at(name), Some(set_property())),
            (Method::POST, "/transactions/commit".to_owned(), Some(many)),
            (Method::POST, "/tables/rename".to_owned(), Some(moved)),
            (Method::DELETE, at(name), None),
        ]
    };
    for run in [None, Some(f.items)] {
        // `__none` was never made: the answers are the same but for the name.
        for (real, absent) in calls(HELPER).into_iter().zip(calls("__none")) {
            let what = format!("{} {}", real.0, real.1);
            let (status, body) = f.send(run, real.0, &real.1, real.2).await?;
            let (none, other) = f.send(run, absent.0, &absent.1, absent.2).await?;
            assert!(status.is_client_error(), "{what}: {status} {body}");
            assert_eq!((status, kind(&body)), (none, kind(&other)), "{what}");
        }
    }
    for run in [None, Some(f.items), Some(f.orders)] {
        let (_, listed) = f
            .send(run, Method::GET, "/namespaces/n/tables", None)
            .await?;
        assert!(!listed.to_string().contains("__spark_autocdc"), "{listed}");
    }
    // Every other query of the platform reads the same rows with the same role.
    let names: Vec<String> = f.c.objects().await?.into_iter().map(|row| row.0).collect();
    assert_eq!(names, ["items", "orders"]);

    // The run loads it and commits to it.
    for (method, body) in [(Method::GET, None), (Method::POST, Some(set_property()))] {
        let (status, answer) = f.send(Some(f.orders), method, &at(HELPER), body).await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
    }
    Ok(())
}

#[tokio::test]
async fn a_full_refresh_drops_the_helper_and_makes_it_again() -> TestResult {
    let f = Filled::new().await?;
    f.make_helper().await?;
    let helper = format!("/namespaces/n/tables/{HELPER}");
    let (status, body) = f
        .send(Some(f.orders), Method::DELETE, &helper, None)
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    f.make_helper().await?;
    let (target, helpers) = f.rows().await?;
    assert_eq!(target.3, None, "the target stays");
    let dropped: Vec<bool> = helpers.iter().map(|row| row.3.is_some()).collect();
    assert_eq!(dropped, [false, true]);
    Ok(())
}

#[tokio::test]
async fn a_helper_goes_where_its_target_goes() -> TestResult {
    let f = Filled::new().await?;
    f.make_helper().await?;
    let (org, ws) = (f.c.w.org, f.c.w.ws);

    let (status, body) = f
        .send(None, Method::DELETE, "/namespaces/n/tables/orders", None)
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert!(f.rows().await?.0.3.is_some());
    f.together().await?;

    let mut tx = f.c.w.db.store.workspace(org, ws).await?;
    Trash::default()
        .undrop_object(&mut tx, f.orders, None, Timestamp::now())
        .await?;
    tx.commit().await?;
    assert_eq!(f.rows().await?.0.3, None);
    f.together().await?;

    let moved = json!({"source": {"namespace": ["n"], "name": "orders"},
                       "destination": {"namespace": ["n"], "name": "Sold"}});
    let (status, body) = f
        .send(None, Method::POST, "/tables/rename", Some(moved))
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(f.rows().await?.0.0, "Sold");
    f.together().await?;

    let owner = Uuid::new_v4();
    let mut tx = f.c.w.db.store.workspace(org, ws).await?;
    sqlx::query("UPDATE objects SET owner_id = $2 WHERE id = $1")
        .bind(f.orders)
        .bind(owner)
        .execute(&mut *tx)
        .await?;
    // The trigger leaves the helper as hidden as it was.
    let seen: i64 = sqlx::query_scalar("SELECT count(*) FROM objects WHERE helper_of IS NOT NULL")
        .fetch_one(&mut *tx)
        .await?;
    assert_eq!(seen, 0);
    tx.commit().await?;
    assert_eq!(f.rows().await?.0.2, owner);
    f.together().await
}
