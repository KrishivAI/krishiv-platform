// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `commitTransaction`: several tables of one catalog move together or not at all.

use krishiv_platform_catalog::iceberg::commit::transaction::MAX_TABLES;

use super::*;

const T_UUID: &str = "9c12d441-03fe-4693-9a96-a0705ddf69c1";
const U_UUID: &str = "1b7e1a52-7c0e-4f0c-8d0e-3a1f0f6b2c11";

/// The tables `n.t` and `u`, which is in `n` too unless a test says otherwise, each with its metadata file in memory.
struct Two {
    t: Table,
    /// Where `u` lies, and its first metadata file.
    location: String,
    base: String,
}

fn every() -> Fixed {
    Fixed {
        verbs: all_verbs(),
        ..Fixed::default()
    }
}

/// One table's change: the requirement that it is the table `uuid`, and a property to set unless `keep`.
fn change(name: &str, uuid: &str, keep: bool) -> Value {
    change_in("n", name, uuid, keep)
}

fn change_in(namespace: &str, name: &str, uuid: &str, keep: bool) -> Value {
    let updates = if keep {
        json!([])
    } else {
        json!([{"action": "set-properties", "updates": {"k": "v"}}])
    };
    json!({"identifier": {"namespace": [namespace], "name": name},
           "requirements": [{"type": "assert-table-uuid", "uuid": uuid}], "updates": updates})
}

fn both() -> Vec<Value> {
    vec![change("t", T_UUID, false), change("u", U_UUID, false)]
}

impl Two {
    async fn new() -> Result<Self, Box<dyn Error>> {
        Self::with_u_in("n").await
    }

    /// `u` in the namespace `namespace`, which is made when it is not `n`.
    async fn with_u_in(namespace: &str) -> Result<Self, Box<dyn Error>> {
        let t = Table::new().await?;
        if namespace != "n" {
            let app = router(t.w.state(every())).layer(Extension(t.w.caller));
            let uri = format!("/iceberg/v1/{}/namespaces", t.w.prefix());
            let asked = json!({"namespace": [namespace]});
            let (status, body) = call(&app, Method::POST, &uri, Some(asked)).await?;
            assert_eq!(status, StatusCode::OK, "{body}");
        }
        t.w.table(namespace, "u").await?;
        let mut tx = t.w.db.store.workspace(t.w.org, t.w.ws).await?;
        let (location, base): (String, String) =
            sqlx::query_as("SELECT location, metadata_location FROM tables WHERE location <> $1")
                .bind(&t.location)
                .fetch_one(&mut *tx)
                .await?;
        tx.commit().await?;
        {
            let mut files = t.memory.files.lock().map_err(|e| e.to_string())?;
            let mut metadata: Value =
                serde_json::from_slice(files.get(&t.base).ok_or("no metadata file")?)?;
            metadata["location"] = json!(location);
            metadata["table-uuid"] = json!(U_UUID);
            files.insert(base.clone(), serde_json::to_vec(&metadata)?);
        }
        Ok(Self { t, location, base })
    }

    async fn send(
        &self,
        gate: Fixed,
        changes: Vec<Value>,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let mut state = self.t.w.state(gate);
        state.commits = Arc::new(self.t.memory.clone());
        state.commit_limits = self.t.limits.clone();
        let app = router(state).layer(Extension(self.t.w.caller));
        let uri = format!("/iceberg/v1/{}/transactions/commit", self.t.w.prefix());
        call(
            &app,
            Method::POST,
            &uri,
            Some(json!({"table-changes": changes})),
        )
        .await
    }

    /// The metadata file `n.t` and `n.u` point to, and the number of commits logged.
    async fn state(&self) -> Result<(String, String, i64), Box<dyn Error>> {
        let mut tx = self
            .t
            .w
            .db
            .store
            .workspace(self.t.w.org, self.t.w.ws)
            .await?;
        let mut pointers = Vec::new();
        for location in [&self.t.location, &self.location] {
            let pointer: String =
                sqlx::query_scalar("SELECT metadata_location FROM tables WHERE location = $1")
                    .bind(location)
                    .fetch_one(&mut *tx)
                    .await?;
            pointers.push(pointer);
        }
        let commits = sqlx::query_scalar("SELECT count(*) FROM commit_log")
            .fetch_one(&mut *tx)
            .await?;
        let u = pointers.pop().ok_or("no u")?;
        let t = pointers.pop().ok_or("no t")?;
        Ok((t, u, commits))
    }

    async fn nothing_moved(&self) -> TestResult {
        let expected = (self.t.base.clone(), self.base.clone(), 0);
        assert_eq!(self.state().await?, expected);
        Ok(())
    }

    /// Sends `changes`, and moves `n.u` as another commit does while the metadata files are written.
    async fn send_while_u_moves(
        &mut self,
        changes: Vec<Value>,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let hold = Arc::new((AtomicBool::new(false), AtomicBool::new(false)));
        self.t.memory.hold = Some(hold.clone());
        let other = async {
            while !hold.0.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let mut tx = self
                .t
                .w
                .db
                .store
                .workspace(self.t.w.org, self.t.w.ws)
                .await?;
            sqlx::query(
                "UPDATE tables SET metadata_location = 's3://b/other.json' WHERE location = $1",
            )
            .bind(&self.location)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            hold.1.store(true, Ordering::SeqCst);
            Ok::<(), Box<dyn Error>>(())
        };
        let (answer, moved) = tokio::join!(self.send(every(), changes), other);
        moved?;
        answer
    }
}

fn refused_for(body: &Value) -> &str {
    body["error"]["details"]["table"]
        .as_str()
        .unwrap_or_default()
}

#[tokio::test]
async fn both_tables_move_in_one_request() -> TestResult {
    let two = Two::new().await?;
    let (status, body) = two.send(every(), both()).await?;
    assert_eq!((status, &body), (StatusCode::NO_CONTENT, &Value::Null));
    let (t, u, commits) = two.state().await?;
    assert!(
        t.starts_with(&format!("{}/metadata/", two.t.location)),
        "{t}"
    );
    assert!(u.starts_with(&format!("{}/metadata/", two.location)), "{u}");
    assert_ne!((&t, &u), (&two.t.base, &two.base));
    assert_eq!(commits, 2);
    Ok(())
}

#[tokio::test]
async fn a_requirement_that_fails_on_the_second_table_moves_none() -> TestResult {
    let two = Two::new().await?;
    let changes = vec![change("t", T_UUID, false), change("u", T_UUID, false)];
    let (status, body) = two.send(every(), changes).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["type"], json!("CommitFailedException"));
    assert_eq!(refused_for(&body), "Acme.n.u");
    // No file was written either: only the two there were.
    assert_eq!(
        two.t.memory.files.lock().map_err(|e| e.to_string())?.len(),
        2
    );
    two.nothing_moved().await
}

#[tokio::test]
async fn a_table_another_commit_moves_during_the_write_refuses_all() -> TestResult {
    // With updates of its own, and with requirements only.
    for keep in [false, true] {
        let mut two = Two::new().await?;
        let changes = vec![change("t", T_UUID, false), change("u", U_UUID, keep)];
        let (status, body) = two.send_while_u_moves(changes).await?;
        assert_eq!(status, StatusCode::CONFLICT, "{keep}: {body}");
        assert_eq!(body["error"]["type"], json!("CommitFailedException"));
        assert_eq!(refused_for(&body), "Acme.n.u");
        let expected = (two.t.base.clone(), "s3://b/other.json".to_owned(), 0);
        assert_eq!(two.state().await?, expected);
    }
    Ok(())
}

#[tokio::test]
async fn a_table_with_requirements_only_stays_as_it_is() -> TestResult {
    let two = Two::new().await?;
    let changes = vec![change("t", T_UUID, false), change("u", U_UUID, true)];
    let (status, body) = two.send(every(), changes).await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (t, u, commits) = two.state().await?;
    assert_ne!(t, two.t.base);
    assert_eq!((u, commits), (two.base.clone(), 1));
    Ok(())
}

#[tokio::test]
async fn a_quota_holds_for_what_the_tables_add_together() -> TestResult {
    let mut two = Two::new().await?;
    // One commit tells how large a new metadata file is.
    let (status, body, _) = two.t.set().await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let file = body["metadata-location"].as_str().ok_or("no location")?;
    let size = two
        .t
        .memory
        .files
        .lock()
        .map_err(|e| e.to_string())?
        .get(file)
        .ok_or("not written")?
        .len();
    let before = two.state().await?;
    two.t.memory.facts.quotas = vec![QuotaRoom {
        scope: "schema",
        used: 0,
        limit: u64::try_from(size * 3 / 2)?,
    }];
    let (status, body) = two.send(every(), both()).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    // No one table is the reason, so none is named.
    assert_eq!(body["error"]["details"].get("table"), None, "{body}");
    assert_eq!(two.state().await?, before);
    // Each of them has room alone.
    for one in both() {
        let (status, body) = two.send(every(), vec![one]).await?;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    }
    Ok(())
}

#[tokio::test]
async fn a_second_file_that_is_not_written_moves_none() -> TestResult {
    let mut two = Two::new().await?;
    two.t.memory.write_error = Some(WriteError::NotWritten("refused".to_owned()));
    two.t.memory.fails_under = Some(two.location.clone());
    let (status, body) = two.send(every(), both()).await?;
    assert!(!status.is_success(), "{body}");
    assert_eq!(refused_for(&body), "Acme.n.u");
    two.nothing_moved().await
}

#[tokio::test]
async fn a_second_write_that_outlasts_its_bound_moves_none_and_records_both_files() -> TestResult {
    let mut two = Two::new().await?;
    // Long enough for the first table's write, which must end in time.
    two.t.limits.write_within = Duration::from_secs(1);
    two.t.memory.stalls_under = Some(two.location.clone());
    let (status, body) = two.send(every(), both()).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        body["error"]["krishiv_error_class"],
        json!("KRISHIV_COMMIT_DEADLINE")
    );
    assert_eq!(refused_for(&body), "Acme.n.u");
    two.nothing_moved().await?;
    // The first file is there and the second may be: housekeeping needs a record of each.
    let store = &two.t.w.db.store;
    let mut tx = store.workspace(two.t.w.org, two.t.w.ws).await?;
    let refused: Vec<(String, String)> =
        sqlx::query_as("SELECT metadata_location, reason FROM refused_commits")
            .fetch_all(&mut *tx)
            .await?;
    assert_eq!(refused.len(), 2, "{refused:?}");
    for location in [&two.t.location, &two.location] {
        assert!(
            refused.iter().any(|(at, reason)| {
                at.starts_with(location.as_str()) && reason == "KRISHIV_COMMIT_DEADLINE"
            }),
            "{location}: {refused:?}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_list_that_is_empty_too_long_or_names_a_table_twice_is_a_bad_request() -> TestResult {
    let two = Two::new().await?;
    let t = || change("t", T_UUID, false);
    let mut unnamed = t();
    unnamed["identifier"] = Value::Null;
    let long = (0..=MAX_TABLES)
        .map(|i| change(&format!("t{i}"), T_UUID, false))
        .collect();
    for changes in [
        vec![],
        long,
        vec![t(), t()],
        // Another spelling of the same table.
        vec![t(), change("T", T_UUID, false)],
        vec![t(), unnamed],
    ] {
        let (status, body) = two.send(every(), changes).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
    two.nothing_moved().await
}

#[tokio::test]
async fn a_table_the_caller_may_not_write_or_see_refuses_all() -> TestResult {
    let two = Two::new().await?;
    let reader = Fixed {
        verbs: all_but(Verb::Write),
        ..Fixed::default()
    };
    let (status, body) = two.send(reader, both()).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let blind = Fixed {
        hidden: BTreeSet::from(["u".to_owned()]),
        ..every()
    };
    let (before, _) = two.t.w.traces().await?;
    let (status, hidden) = two.send(blind, both()).await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{hidden}");
    assert_eq!(refused_for(&hidden), "Acme.n.u");
    let (after, _) = two.t.w.traces().await?;
    assert_eq!(
        after.get(before.len()..).unwrap_or_default(),
        ["table.commit denied table Acme.n.u WRITE"]
    );
    // A table that is not there answers alike.
    let absent = vec![change("t", T_UUID, false), change("x", U_UUID, false)];
    let (status, body) = two.send(every(), absent).await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["type"], hidden["error"]["type"]);
    two.nothing_moved().await
}

#[tokio::test]
async fn a_staged_create_commits_with_an_update_of_another_table() -> TestResult {
    let two = Two::new().await?;
    let mut state = two.t.w.state(every());
    state.commits = Arc::new(two.t.memory.clone());
    let app = router(state).layer(Extension(two.t.w.caller));
    let uri = format!("/iceberg/v1/{}/namespaces/n/tables", two.t.w.prefix());
    let mut asked = new_table("s");
    asked["stage-create"] = json!(true);
    let (status, staged) = call(&app, Method::POST, &uri, Some(asked)).await?;
    assert_eq!(status, StatusCode::OK, "{staged}");
    let meta = &staged["metadata"];
    let first = json!({"identifier": {"namespace": ["n"], "name": "s"},
    "requirements": [{"type": "assert-create"}], "updates": [
        {"action": "assign-uuid", "uuid": meta["table-uuid"]},
        {"action": "add-schema", "schema": meta["schemas"][0], "last-column-id": 2},
        {"action": "set-current-schema", "schema-id": -1},
        {"action": "add-spec", "spec": meta["partition-specs"][0]},
        {"action": "set-default-spec", "spec-id": -1},
        {"action": "add-sort-order", "sort-order": meta["sort-orders"][0]},
        {"action": "set-default-sort-order", "sort-order-id": -1},
        {"action": "set-location", "location": meta["location"]}]});

    // With a change that is refused, the stage stays a stage.
    let changes = vec![first.clone(), change("t", U_UUID, false)];
    let (status, body) = two.send(every(), changes).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let (status, _) = call(&app, Method::GET, &format!("{uri}/s"), None).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    two.nothing_moved().await?;

    let changes = vec![first, change("t", T_UUID, false)];
    let (status, body) = two.send(every(), changes).await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body) = call(&app, Method::GET, &format!("{uri}/s"), None).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_ne!(two.state().await?.0, two.t.base);
    Ok(())
}

#[tokio::test]
async fn two_transactions_in_opposite_order_do_not_block_each_other() -> TestResult {
    // In one schema, and in two: a commit locks the schemas too.
    for namespace in ["n", "m"] {
        let two = Two::with_u_in(namespace).await?;
        let changes = vec![
            change("t", T_UUID, false),
            change_in(namespace, "u", U_UUID, false),
        ];
        let mut turned = changes.clone();
        turned.reverse();
        for round in 0..10 {
            let (a, b) = tokio::join!(
                two.send(every(), changes.clone()),
                two.send(every(), turned.clone())
            );
            let answers = [a?, b?];
            // Both when one came after the other, or one with the other told to try again; never a deadlock's 500.
            assert!(
                answers.iter().any(|(s, _)| *s == StatusCode::NO_CONTENT),
                "{namespace} {round}: {answers:?}"
            );
            assert!(
                answers
                    .iter()
                    .all(|(s, _)| [StatusCode::NO_CONTENT, StatusCode::CONFLICT].contains(s)),
                "{namespace} {round}: {answers:?}"
            );
        }
    }
    Ok(())
}
