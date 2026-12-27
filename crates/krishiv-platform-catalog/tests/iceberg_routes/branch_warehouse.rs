// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The warehouse of a zero-copy branch, `<workspace>@<branch>/<catalog>`: what it serves, what a load and a commit
//! through it do, and what `main` sees of it (journeys J14 and J-DEV).

use krishiv_platform_catalog::iceberg::BRANCH_ENDPOINTS;
use krishiv_platform_catalog::samples::manifest_out::{DataFile, manifest, manifest_list};

use super::*;

const DATA_BYTES: u64 = 100;

type Answer = (StatusCode, Value);

fn every() -> Fixed {
    Fixed {
        verbs: all_verbs(),
        ..Fixed::default()
    }
}

fn without(verb: Verb) -> Fixed {
    Fixed {
        verbs: all_but(verb),
        ..Fixed::default()
    }
}

fn hiding(name: &str) -> Fixed {
    Fixed {
        hidden: BTreeSet::from([name.to_owned()]),
        ..every()
    }
}

fn class(body: &Value) -> &str {
    body["error"]["krishiv_error_class"]
        .as_str()
        .unwrap_or_default()
}

fn snapshots(body: &Value) -> Vec<i64> {
    let list = body["metadata"]["snapshots"].as_array();
    let mut ids: Vec<i64> = list
        .into_iter()
        .flatten()
        .filter_map(|s| s["snapshot-id"].as_i64())
        .collect();
    ids.sort_unstable();
    ids
}

fn current(body: &Value) -> Option<i64> {
    body["metadata"]["current-snapshot-id"]
        .as_i64()
        .filter(|id| *id != -1)
}

impl Table {
    /// One request under the prefix of `branch`, or of the catalog itself.
    async fn ask(
        &self,
        gate: Fixed,
        branch: Option<Uuid>,
        method: Method,
        rest: &str,
        body: Option<Value>,
    ) -> Result<Answer, Box<dyn Error>> {
        let mut state = self.w.state(gate);
        state.commits = Arc::new(self.memory.clone());
        let app = router(state).layer(Extension(self.w.caller));
        let prefix = Prefix {
            workspace_id: self.w.ws,
            catalog_id: self.w.catalog,
            branch_id: branch,
        };
        let uri = format!("/iceberg/v1/{}/{rest}", prefix.encode());
        call(&app, method, &uri, body).await
    }

    async fn config(&self, gate: Fixed, warehouse: &str) -> Result<Answer, Box<dyn Error>> {
        let app = self.w.app(gate);
        let name = warehouse.replace('@', "%40").replace('/', "%2F");
        let uri = format!("/iceberg/v1/config?warehouse={name}");
        call(&app, Method::GET, &uri, None).await
    }

    async fn read(&self, branch: Option<Uuid>) -> Result<Value, Box<dyn Error>> {
        let rest = "namespaces/n/tables/t";
        let (status, body) = self.ask(every(), branch, Method::GET, rest, None).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        Ok(body)
    }

    async fn write(&self, branch: Option<Uuid>, body: Value) -> Result<Answer, Box<dyn Error>> {
        let rest = "namespaces/n/tables/t";
        self.ask(every(), branch, Method::POST, rest, Some(body))
            .await
    }

    /// An append of one data file as an Iceberg client sends it, its manifest and manifest list written: snapshot `id`
    /// on `parent` with sequence number `seq`. `asserts` is the `main` the client says it read, if it says one.
    fn append(
        &self,
        id: i64,
        parent: Option<i64>,
        seq: i64,
        asserts: Option<Option<i64>>,
    ) -> Result<Value, Box<dyn Error>> {
        let unique = Uuid::new_v4();
        let under = |name: &str| format!("{}/{name}", self.location);
        let files = [DataFile {
            path: under(&format!("data/{unique}.parquet")),
            size: DATA_BYTES,
            rows: 1,
        }];
        let schema = json!({"type": "struct", "schema-id": 0, "fields": [
            {"id": 1, "name": "a", "required": false, "type": "long"}]});
        let entries = manifest(&schema, id, &files, [7; 16]);
        let path = under(&format!("metadata/m-{unique}.avro"));
        let rows = manifest_list(&path, u64::try_from(entries.len())?, id, &files, [7; 16]);
        let list = under(&format!("metadata/l-{unique}.avro"));
        let mut stored = self.memory.files.lock().map_err(|e| e.to_string())?;
        stored.insert(path, entries);
        stored.insert(list.clone(), rows);
        let mut snapshot = json!({
            "snapshot-id": id, "sequence-number": seq, "timestamp-ms": Timestamp::now().as_millisecond(),
            "manifest-list": list, "schema-id": 0, "summary": {"operation": "append"}});
        if let Some(parent) = parent {
            snapshot["parent-snapshot-id"] = json!(parent);
        }
        let requirements = match asserts {
            Some(read) => {
                json!([{"type": "assert-ref-snapshot-id", "ref": "main", "snapshot-id": read}])
            }
            None => json!([]),
        };
        Ok(json!({"requirements": requirements, "updates": [
            {"action": "add-snapshot", "snapshot": snapshot},
            {"action": "set-snapshot-ref", "ref-name": "main", "type": "branch", "snapshot-id": id}]}))
    }

    /// Appends snapshot `id` as a client that has just loaded the table.
    async fn appended(&self, branch: Option<Uuid>, id: i64) -> Result<Value, Box<dyn Error>> {
        let seen = self.read(branch).await?;
        let seq = seen["metadata"]["last-sequence-number"]
            .as_i64()
            .unwrap_or(0);
        let head = current(&seen);
        let body = self.append(id, head, seq + 1, Some(head))?;
        let (status, body) = self.write(branch, body).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        Ok(body)
    }

    async fn bytes(&self) -> Result<i64, Box<dyn Error>> {
        let mut tx = self.w.db.store.workspace(self.w.org, self.w.ws).await?;
        Ok(
            sqlx::query_scalar("SELECT stored_bytes::bigint FROM tables")
                .fetch_one(&mut *tx)
                .await?,
        )
    }

    fn in_store(&self) -> Result<usize, Box<dyn Error>> {
        let files = self.memory.files.lock().map_err(|e| e.to_string())?;
        Ok(files.values().map(Vec::len).sum())
    }

    /// Makes the one branch a branch of the table `t` alone.
    async fn narrow(&self) -> TestResult {
        self.exec("UPDATE branches SET scope = 'table', table_id = (SELECT object_id FROM tables)")
            .await
    }

    async fn end(&self, branch: Uuid) -> Result<(), sqlx::Error> {
        let failed = |e: krishiv_platform_store::StoreError| sqlx::Error::Protocol(e.to_string());
        let store = &self.w.db.store;
        let mut tx = store
            .workspace(self.w.org, self.w.ws)
            .await
            .map_err(failed)?;
        sqlx::query("UPDATE branches SET state = 'discarding', discarded_at = now() WHERE id = $1")
            .bind(branch)
            .execute(&mut *tx)
            .await?;
        tx.commit().await.map_err(failed)
    }
}

#[tokio::test]
async fn a_branch_config_lists_only_its_routes() -> TestResult {
    let t = Table::new().await?;
    let branch = t.branch("dev", true).await?;
    for warehouse in ["Acme@dev/Acme", "acme@DEV/workspace"] {
        let (status, body) = t.config(every(), warehouse).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["overrides"]["prefix"],
            json!(format!("{}~{branch}", t.w.prefix()))
        );
        assert_eq!(body["endpoints"], json!(BRANCH_ENDPOINTS));
    }
    // What Spark's `USE n` asks.
    for (method, rest) in [
        (Method::GET, "namespaces"),
        (Method::GET, "namespaces/n"),
        (Method::GET, "namespaces/n/tables"),
        (Method::HEAD, "namespaces/n"),
        (Method::HEAD, "namespaces/n/tables/t"),
    ] {
        let (status, body) = t
            .ask(every(), Some(branch), method.clone(), rest, None)
            .await?;
        assert!(status.is_success(), "{method} {rest}: {status} {body}");
    }
    // Every other route is refused, so none reaches the table behind the branch.
    let rename = json!({"source": {"namespace": ["n"], "name": "t"},
                        "destination": {"namespace": ["n"], "name": "u"}});
    let rename_view = rename.clone();
    let transaction = json!({"table-changes": [{
        "identifier": {"namespace": ["n"], "name": "t"},
        "requirements": [],
        "updates": [{"action": "set-properties", "updates": {"a": "b"}}],
    }]});
    for (method, rest, body) in [
        (
            Method::POST,
            "namespaces",
            Some(json!({"namespace": ["m"]})),
        ),
        (Method::DELETE, "namespaces/n", None),
        (
            Method::POST,
            "namespaces/n/properties",
            Some(json!({"updates": {"a": "b"}})),
        ),
        (Method::POST, "namespaces/n/tables", Some(new_table("u"))),
        (
            Method::POST,
            "namespaces/n/register",
            Some(json!({"name": "u", "metadata-location": "s3://b/m.json"})),
        ),
        (Method::DELETE, "namespaces/n/tables/t", None),
        (
            Method::POST,
            "namespaces/n/tables/t/metrics",
            Some(json!({"report-type": "scan-report", "metrics": {}})),
        ),
        (Method::POST, "tables/rename", Some(rename)),
        (Method::GET, "namespaces/n/views", None),
        (
            Method::POST,
            "namespaces/n/views",
            Some(views::new_view("v")),
        ),
        (Method::GET, "namespaces/n/views/v", None),
        (Method::HEAD, "namespaces/n/views/v", None),
        (
            Method::POST,
            "namespaces/n/views/v",
            Some(json!({"updates": []})),
        ),
        (Method::DELETE, "namespaces/n/views/v", None),
        (Method::POST, "views/rename", Some(rename_view)),
        (Method::POST, "transactions/commit", Some(transaction)),
    ] {
        let (status, body) = t
            .ask(every(), Some(branch), method.clone(), rest, body)
            .await?;
        assert_eq!(
            status,
            StatusCode::NOT_IMPLEMENTED,
            "{method} {rest}: {body}"
        );
    }
    t.unchanged(&[]).await
}

#[tokio::test]
async fn a_branch_that_is_not_live_is_no_warehouse() -> TestResult {
    let t = Table::new().await?;
    let branch = t.branch("dev", true).await?;
    for (sql, live) in [
        ("SELECT 1", true),
        (
            "UPDATE branches SET created_at = now() - interval '2 days', expires_at = now() - interval '1 s'",
            false,
        ),
        (
            "UPDATE branches SET expires_at = now() + interval '1 day'",
            true,
        ),
        (
            "UPDATE branches SET state = 'discarding', discarded_at = now()",
            false,
        ),
    ] {
        t.exec(sql).await?;
        let config = t.config(every(), "Acme@dev/Acme").await?;
        let load = t
            .ask(
                every(),
                Some(branch),
                Method::GET,
                "namespaces/n/tables/t",
                None,
            )
            .await?;
        for (status, body) in [config, load] {
            if live {
                assert_eq!(status, StatusCode::OK, "{sql}: {body}");
            } else {
                assert_eq!(
                    (status, kind(&body)),
                    (StatusCode::NOT_FOUND, "NoSuchWarehouseException"),
                    "{sql}"
                );
            }
        }
    }
    for absent in ["Acme@other/Acme", "Acme@main/Acme", "Acme@dev/none"] {
        let (status, _) = t.config(every(), absent).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{absent}");
    }
    Ok(())
}

#[tokio::test]
async fn a_table_branch_shows_its_table_only_and_only_to_who_sees_it() -> TestResult {
    let t = Table::new().await?;
    let branch = t.branch("fix", true).await?;
    t.narrow().await?;
    assert_eq!(t.config(every(), "Acme@fix/Acme").await?.0, StatusCode::OK);
    // Its table is in the catalog `Acme`: another catalog has nothing of it.
    for (gate, warehouse) in [(every(), "Acme@fix/users"), (hiding("t"), "Acme@fix/Acme")] {
        let (status, body) = t.config(gate, warehouse).await?;
        assert_eq!(
            (status, kind(&body)),
            (StatusCode::NOT_FOUND, "NoSuchWarehouseException"),
            "{warehouse}"
        );
    }
    // A name tells the same of a hidden table's branch as of none.
    let hidden = t.config(hiding("t"), "Acme@fix/Acme").await?.1;
    let none = t.config(every(), "Acme@fox/Acme").await?.1;
    assert_eq!(shape(&hidden, "fix"), shape(&none, "fox"));
    let load = "namespaces/n/tables/t";
    let (status, _) = t
        .ask(hiding("t"), Some(branch), Method::GET, load, None)
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // Every route answers as `getConfig` does: the namespaces too.
    for (gate, want) in [
        (every(), StatusCode::OK),
        (hiding("t"), StatusCode::NOT_FOUND),
    ] {
        let (status, body) = t
            .ask(gate, Some(branch), Method::GET, "namespaces", None)
            .await?;
        assert_eq!(status, want, "{body}");
    }
    t.exec("UPDATE objects SET deleted_at = now(), purge_after = now() + interval '1 day'")
        .await?;
    let (status, _) = t.config(every(), "Acme@fix/Acme").await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
async fn a_renamed_workspace_answers_its_new_name_with_the_branch() -> TestResult {
    let t = Table::new().await?;
    t.branch("dev", true).await?;
    let mut tx = t.w.db.store.organization(t.w.org).await?;
    sqlx::query("UPDATE workspaces SET name = 'beta', name_key = 'beta' WHERE id = $1")
        .bind(t.w.ws)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspace_old_names (org_id, renamed_workspace_id, name_key, until) \
         VALUES ($1, $2, 'acme', now() + interval '1 day')",
    )
    .bind(t.w.org)
    .bind(t.w.ws)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let (status, body) = t.config(every(), "Acme@dev/workspace").await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(
        body["error"]["details"]["warehouse"],
        json!("beta@dev/workspace")
    );
    Ok(())
}

#[tokio::test]
async fn j14_branch_a_table_write_and_discard() -> TestResult {
    let t = Table::new().await?;
    t.appended(None, 1).await?;
    let branch = t.branch("dev", true).await?;
    let before = (t.bytes().await?, t.in_store()?);

    let answer = t.appended(Some(branch), 2).await?;
    assert_eq!(current(&answer), Some(2), "the answer shows the branch");
    assert_eq!(
        answer["metadata"]["refs"],
        json!({"main": {"snapshot-id": 2, "type": "branch"}})
    );
    assert_eq!(current(&t.read(Some(branch)).await?), Some(2));

    // The storage grew by what was written: the data file and the three metadata files.
    let written = t.in_store()? - before.1 + usize::try_from(DATA_BYTES)?;
    assert_eq!(t.bytes().await? - before.0, i64::try_from(written)?);

    // `main` is where it was, and shows the branch's ref, so that a client's own expiry keeps its snapshot.
    let main = t.read(None).await?;
    assert_eq!(current(&main), Some(1));
    assert_eq!(
        main["metadata"]["refs"][branch_ref(branch)],
        json!({"snapshot-id": 2, "type": "branch"})
    );
    assert_eq!(
        main["metadata"]["snapshot-log"].as_array().map(Vec::len),
        Some(1)
    );

    // A second write goes on from the first.
    t.appended(Some(branch), 3).await?;
    assert_eq!(current(&t.read(None).await?), Some(1));

    t.end(branch).await?;
    let (status, body) = t
        .write(Some(branch), t.append(4, Some(3), 4, Some(Some(3)))?)
        .await?;
    assert_eq!(
        (status, kind(&body)),
        (StatusCode::NOT_FOUND, "NoSuchWarehouseException")
    );
    assert_eq!(t.clean(&t.cleanup()).await?, 1);
    let main = t.read(None).await?;
    assert_eq!(current(&main), Some(1));
    assert_eq!(
        main["metadata"]["refs"]
            .as_object()
            .map(serde_json::Map::len),
        Some(1)
    );
    Ok(())
}

#[tokio::test]
async fn a_branch_commit_says_its_branch() -> TestResult {
    let t = Table::new().await?;
    t.appended(None, 1).await?;
    let branch = t.branch("dev", true).await?;
    t.appended(Some(branch), 2).await?;
    let id = BranchId::from_uuid(branch).to_string();
    let mut tx = t.w.db.store.workspace(t.w.org, t.w.ws).await?;
    let log: Vec<(Option<Uuid>, Option<Uuid>, Option<i64>)> =
        sqlx::query_as("SELECT branch_id, committed_by, snapshot_id FROM commit_log ORDER BY seq")
            .fetch_all(&mut *tx)
            .await?;
    // The log's snapshot is `main`'s in the file, which a later branch is cut at.
    let who = Some(t.w.caller.principal_id);
    assert_eq!(log, [(None, who, Some(1)), (Some(branch), who, Some(1))]);
    let events: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT data->>'branch_id' FROM outbox WHERE type = 'table.committed' ORDER BY seq",
    )
    .fetch_all(&mut *tx)
    .await?;
    assert_eq!(events, [None, Some(id.clone())]);
    let records: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT details->>'branch_id' FROM audit_records WHERE action = 'table.commit' ORDER BY at, id",
    )
    .fetch_all(&mut *tx)
    .await?;
    assert_eq!(records, [None, Some(id)]);
    Ok(())
}

#[tokio::test]
async fn a_workspace_branch_is_one_consistent_cut() -> TestResult {
    let t = Table::new().await?;
    t.appended(None, 1).await?;
    let branch = t.branch("dev", true).await?;
    t.appended(None, 2).await?;
    t.w.table("n", "later").await?;

    // The create found no log row here: the base is read from the base file, though the table has moved on, and kept.
    let seen = t.read(Some(branch)).await?;
    assert_eq!(current(&seen), Some(1));
    let mut tx = t.w.db.store.workspace(t.w.org, t.w.ws).await?;
    let base: (bool, Option<i64>) =
        sqlx::query_as("SELECT base_resolved, base_snapshot_id FROM branch_tables")
            .fetch_one(&mut *tx)
            .await?;
    assert_eq!(base, (true, Some(1)));
    drop(tx);
    assert_eq!(current(&t.read(Some(branch)).await?), Some(1));

    // `TIMESTAMP AS OF` after the cut stays on the branch's line.
    let log = seen["metadata"]["snapshot-log"].as_array().cloned();
    let ids: Vec<Option<i64>> = log
        .into_iter()
        .flatten()
        .map(|e| e["snapshot-id"].as_i64())
        .collect();
    assert_eq!(ids, [Some(1)]);

    let names = |body: &Value| body["identifiers"].as_array().map(Vec::len);
    let list = "namespaces/n/tables";
    let (_, on_branch) = t
        .ask(every(), Some(branch), Method::GET, list, None)
        .await?;
    assert_eq!(names(&on_branch), Some(1), "{on_branch}");
    let (_, on_main) = t.ask(every(), None, Method::GET, list, None).await?;
    assert_eq!(names(&on_main), Some(2));
    for method in [Method::GET, Method::HEAD, Method::POST] {
        let body = (method == Method::POST).then(set_property);
        let rest = "namespaces/n/tables/later";
        let (status, _) = t
            .ask(every(), Some(branch), method.clone(), rest, body)
            .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method}");
    }
    Ok(())
}

#[tokio::test]
async fn a_load_through_a_branch_has_its_own_etag() -> TestResult {
    let t = Table::new().await?;
    t.appended(None, 1).await?;
    let branch = t.branch("dev", true).await?;
    let (_, tag, _) = t.load(every(), "", None).await?;
    let tag = tag.ok_or("no ETag")?;
    let mut state = t.w.state(every());
    state.commits = Arc::new(t.memory.clone());
    let app = router(state).layer(Extension(t.w.caller));
    let uri = format!(
        "/iceberg/v1/{}~{branch}/namespaces/n/tables/t?snapshots=refs",
        t.w.prefix()
    );
    let asked = async |tag: &str| -> Result<(StatusCode, String), Box<dyn Error>> {
        let request = Request::builder().uri(&uri).header("if-none-match", tag);
        let response = app.clone().oneshot(request.body(Body::empty())?).await?;
        let etag = response.headers().get("etag").ok_or("no ETag")?.to_str()?;
        Ok((response.status(), etag.to_owned()))
    };
    let (status, own) = asked(&tag).await?;
    assert_eq!(
        status,
        StatusCode::OK,
        "the table's tag is not the branch's"
    );
    assert_eq!(asked(&own).await?.0, StatusCode::NOT_MODIFIED);
    t.appended(Some(branch), 2).await?;
    assert_eq!(asked(&own).await?.0, StatusCode::OK);
    Ok(())
}

#[tokio::test]
async fn two_first_writes_race_and_one_wins() -> TestResult {
    let t = Table::new().await?;
    t.appended(None, 1).await?;
    let mut next = 2;
    for run in 0..100 {
        let branch = t.branch(&format!("b{run}"), true).await?;
        let seen = t.read(Some(branch)).await?;
        let seq = seen["metadata"]["last-sequence-number"]
            .as_i64()
            .ok_or("no number")?
            + 1;
        // One client of each kind: one that says what it read, one that does not.
        let a = t.append(next, Some(1), seq, Some(Some(1)))?;
        let b = t.append(next + 1, Some(1), seq, None)?;
        let (a, b) = tokio::join!(t.write(Some(branch), a), t.write(Some(branch), b));
        let (a, b) = (a?, b?);
        let (winner, loser) = match (a.0, b.0) {
            (StatusCode::OK, StatusCode::CONFLICT) => (next, b.1),
            (StatusCode::CONFLICT, StatusCode::OK) => (next + 1, a.1),
            other => return Err(format!("run {run}: {other:?} {} {}", a.1, b.1).into()),
        };
        assert_eq!(kind(&loser), "CommitFailedException");
        assert_eq!(current(&t.read(Some(branch)).await?), Some(winner));
        // Reloaded, the loser goes on from the winner.
        let after = t.appended(Some(branch), next + 2).await?;
        assert!(snapshots(&after).contains(&winner));
        next += 3;
    }
    assert_eq!(current(&t.read(None).await?), Some(1));
    Ok(())
}

#[tokio::test]
async fn a_first_write_with_no_requirement_never_drops_another() -> TestResult {
    for empty in [false, true] {
        let t = Table::new().await?;
        if !empty {
            t.appended(None, 1).await?;
        }
        let base = (!empty).then_some(1);
        let branch = t.branch("dev", true).await?;
        // Both were made on the cut; the second one's numbers are fresh, so only its parent tells.
        let (status, body) = t.write(Some(branch), t.append(2, base, 2, None)?).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status, body) = t.write(Some(branch), t.append(3, base, 3, None)?).await?;
        assert_eq!(
            (status, kind(&body)),
            (StatusCode::CONFLICT, "CommitFailedException"),
            "{body}"
        );
        assert_eq!(current(&t.read(Some(branch)).await?), Some(2));
        assert_eq!(current(&t.read(None).await?), base);
    }
    Ok(())
}

#[tokio::test]
async fn a_commit_numbered_before_another_refs_commit_is_a_conflict_to_retry() -> TestResult {
    let t = Table::new().await?;
    t.appended(None, 1).await?;
    let branch = t.branch("dev", true).await?;
    // Both clients read sequence number 1; `main` and the branch each stay where their client read them.
    let on_main = t.append(2, Some(1), 2, Some(Some(1)))?;
    let on_branch = t.append(3, Some(1), 2, Some(Some(1)))?;
    assert_eq!(t.write(Some(branch), on_branch).await?.0, StatusCode::OK);
    let (status, body) = t.write(None, on_main).await?;
    assert_eq!(
        (status, kind(&body)),
        (StatusCode::CONFLICT, "CommitFailedException"),
        "{body}"
    );
    t.appended(None, 2).await?;

    let (status, body) = t
        .write(Some(branch), t.append(4, Some(3), 3, Some(Some(3)))?)
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    t.appended(Some(branch), 4).await?;
    assert_eq!(current(&t.read(None).await?), Some(2));
    Ok(())
}

#[tokio::test]
async fn a_commit_that_changes_the_table_or_another_ref_is_refused() -> TestResult {
    let t = Table::new().await?;
    t.appended(None, 1).await?;
    let branch = t.branch("dev", true).await?;
    let before = t.rows().await?;
    for (update, expected) in [
        (
            json!({"action": "set-properties", "updates": {"a": "b"}}),
            "KRISHIV_BRANCH_TABLE_CHANGE",
        ),
        (
            json!({"action": "remove-snapshots", "snapshot-ids": [1]}),
            "KRISHIV_BRANCH_TABLE_CHANGE",
        ),
        (
            json!({"action": "remove-statistics", "snapshot-id": 1}),
            "KRISHIV_BRANCH_TABLE_CHANGE",
        ),
        (
            json!({"action": "set-snapshot-ref", "ref-name": "x", "type": "branch", "snapshot-id": 1}),
            "KRISHIV_BRANCH_OTHER_REF",
        ),
        (
            json!({"action": "remove-snapshot-ref", "ref-name": branch_ref(branch)}),
            "KRISHIV_BRANCH_REF_RESERVED",
        ),
    ] {
        let body = json!({"requirements": [], "updates": [update]});
        let (status, body) = t.write(Some(branch), body).await?;
        assert_eq!(
            (status, class(&body)),
            (StatusCode::BAD_REQUEST, expected),
            "{body}"
        );
    }
    // Requirements that hold and no updates answer the table as the branch shows it, and make no ref.
    t.appended(None, 2).await?;
    let pointer = t.rows().await?.0;
    let hold = |id: i64| {
        json!({"requirements": [
            {"type": "assert-ref-snapshot-id", "ref": "main", "snapshot-id": id}], "updates": []})
    };
    let (status, body) = t.write(Some(branch), hold(1)).await?;
    assert_eq!(
        (status, current(&body)),
        (StatusCode::OK, Some(1)),
        "{body}"
    );
    assert_eq!(
        t.write(Some(branch), hold(2)).await?.0,
        StatusCode::CONFLICT
    );
    assert_eq!(t.rows().await?.0, pointer);
    assert_eq!(before.1, t.rows().await?.1, "no file was written");
    Ok(())
}

#[tokio::test]
async fn a_branch_keeps_the_tables_grants() -> TestResult {
    let t = Table::new().await?;
    t.appended(None, 1).await?;
    let branch = Some(t.branch("dev", true).await?);
    let rest = "namespaces/n/tables/t";
    let (status, body) = t
        .ask(without(Verb::Read), branch, Method::GET, rest, None)
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let body = Some(t.append(2, Some(1), 2, None)?);
    let (status, body) = t
        .ask(without(Verb::Write), branch, Method::POST, rest, body)
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, _) = t.ask(hiding("t"), branch, Method::GET, rest, None).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let no_workspace = Fixed {
        no_workspace: true,
        ..every()
    };
    let (status, body) = t.ask(no_workspace, branch, Method::GET, rest, None).await?;
    assert_eq!(
        (status, kind(&body)),
        (StatusCode::NOT_FOUND, "NoSuchWarehouseException")
    );
    Ok(())
}

#[tokio::test]
async fn main_keeps_the_snapshots_a_branch_stands_on_until_its_discard() -> TestResult {
    let t = Table::new().await?;
    t.appended(None, 1).await?;
    let branch = t.branch("dev", true).await?;
    t.appended(None, 2).await?;
    let expire = |id: i64| json!({"requirements": [], "updates": [{"action": "remove-snapshots", "snapshot-ids": [id]}]});
    // The base, not read yet and then read; then the head of the written branch.
    for step in ["unresolved", "resolved", "written"] {
        let pinned = if step == "written" { 3 } else { 1 };
        match step {
            "resolved" => drop(t.read(Some(branch)).await?),
            "written" => drop(t.appended(Some(branch), 3).await?),
            _ => {}
        }
        let (status, body) = t.write(None, expire(pinned)).await?;
        assert_eq!(
            (status, class(&body)),
            (StatusCode::BAD_REQUEST, "KRISHIV_SNAPSHOT_PINNED_BY_BRANCH"),
            "{step}: {body}"
        );
    }
    assert_eq!(current(&t.appended(Some(branch), 4).await?), Some(4));
    t.end(branch).await?;
    t.clean(&t.cleanup()).await?;
    let (status, body) = t.write(None, expire(4)).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    Ok(())
}

#[tokio::test]
async fn a_branch_follows_its_tables_drop_undrop_and_rename() -> TestResult {
    let t = Table::new().await?;
    t.appended(None, 1).await?;
    let branch = t.branch("dev", true).await?;
    t.appended(Some(branch), 2).await?;
    let at = async |name: &str| -> Result<Answer, Box<dyn Error>> {
        let rest = format!("namespaces/n/tables/{name}");
        t.ask(every(), Some(branch), Method::GET, &rest, None).await
    };
    t.exec("UPDATE objects SET deleted_at = now(), purge_after = now() + interval '1 day'")
        .await?;
    let (status, body) = at("t").await?;
    assert_eq!(
        (status, kind(&body)),
        (StatusCode::NOT_FOUND, "NoSuchTableException")
    );
    t.exec("UPDATE objects SET deleted_at = NULL, purge_after = NULL, name = 'u', name_key = 'u'")
        .await?;
    assert_eq!(at("t").await?.0, StatusCode::NOT_FOUND);
    let (status, body) = at("u").await?;
    assert_eq!((status, current(&body)), (StatusCode::OK, Some(2)));
    Ok(())
}

#[tokio::test]
async fn a_discard_racing_a_first_write_leaves_no_ref() -> TestResult {
    let t = Table::new().await?;
    t.appended(None, 1).await?;
    let (mut landed, mut refused) = (0, 0);
    for run in 0..100_i64 {
        let branch = t.branch(&format!("b{run}"), true).await?;
        let seen = t.read(Some(branch)).await?;
        let seq = seen["metadata"]["last-sequence-number"]
            .as_i64()
            .ok_or("no number")?
            + 1;
        let body = t.append(run + 2, Some(1), seq, Some(Some(1)))?;
        let late = Duration::from_millis(u64::try_from(run % 10)?);
        let discard = async {
            tokio::time::sleep(late).await;
            t.end(branch).await
        };
        let (write, discard) = tokio::join!(t.write(Some(branch), body), discard);
        discard?;
        let (status, body) = write?;
        match status {
            StatusCode::OK => landed += 1,
            StatusCode::NOT_FOUND => refused += 1,
            other => return Err(format!("run {run}: {other} {body}").into()),
        }
        t.clean(&t.cleanup()).await?;
        let refs = t.stored().await?["refs"].clone();
        assert_eq!(
            refs.as_object().map(serde_json::Map::len),
            Some(1),
            "run {run}: {refs}"
        );
    }
    assert_eq!(landed + refused, 100);
    assert_eq!(t.branches().await?.0, 0);
    Ok(())
}

/// A discard that comes after the commit's first read and before its swap: the swap's own look at the branch refuses it.
#[tokio::test]
async fn a_discard_during_the_write_refuses_the_commit() -> TestResult {
    let mut t = Table::new().await?;
    t.appended(None, 1).await?;
    let branch = t.branch("dev", true).await?;
    let pointer = t.rows().await?.0;
    let body = t.append(2, Some(1), 2, Some(Some(1)))?;
    let hold = Arc::new((AtomicBool::new(false), AtomicBool::new(false)));
    t.memory.hold = Some(hold.clone());
    let discard = async {
        while !hold.0.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let ended = t.end(branch).await;
        hold.1.store(true, Ordering::SeqCst);
        ended
    };
    let (write, discard) = tokio::join!(t.write(Some(branch), body), discard);
    discard?;
    let (status, body) = write?;
    assert_eq!(
        (status, kind(&body)),
        (StatusCode::NOT_FOUND, "NoSuchWarehouseException"),
        "{body}"
    );
    let (now, refused, _) = t.rows().await?;
    assert_eq!(now, pointer);
    assert_eq!(refused, ["NoSuchWarehouseException"]);
    Ok(())
}
