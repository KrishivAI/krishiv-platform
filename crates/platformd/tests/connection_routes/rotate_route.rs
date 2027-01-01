// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `POST .../connections/{con}:rotate`: who may begin one, that no reader gets the new password before its test passed,
//! and that every other end leaves the old one, no version of the new one, and no word of it anywhere.

use std::sync::atomic::{AtomicUsize, Ordering};

use krishiv_platform_catalog::connections::rotation::{
    NewValue, RotatedSecrets, SealFuture, SealingKey,
};
use krishiv_platform_store::TenantTx;
use sqlx::Connection as _;

use super::*;

/// The new password. No other secret of these tests has these letters.
const NEW: &str = "correct-horse-do-not-print";

const CHANGED: &str = "KRISHIV_CONNECTION_CHANGED";

impl Bench {
    /// `POST :rotate` of the connection at `path`, with its current version.
    async fn rotation_of(
        &self,
        who: Uuid,
        path: &str,
        body: Value,
    ) -> Result<Answer, Box<dyn Error>> {
        let tag = self.w.get(self.w.admin, path).await?.tag.ok_or("no ETag")?;
        self.w
            .send(
                who,
                "POST",
                &format!("{path}:rotate"),
                Some(&tag),
                Some(body),
            )
            .await
    }

    /// Begins a rotation of `maker` to [`NEW`], who gets the right to it, and returns its operation.
    async fn rotating(&self) -> Result<Uuid, Box<dyn Error>> {
        self.let_rotate(self.w.maker).await?;
        let told = self
            .rotation_of(self.w.maker, &self.path, json!({"value": NEW}))
            .await?;
        assert_eq!(told.status, 202, "{}", told.body);
        operation_of(&told.body["id"])
    }

    async fn let_rotate(&self, who: Uuid) -> TestResult {
        self.w.see_schema(who).await?;
        self.w.grant(who, "MANAGE", "", "secret", self.secret).await
    }

    /// What every reader of the secret gets.
    async fn value(&self) -> Result<String, Box<dyn Error>> {
        let secrets = self.keys.secrets().await?.ok_or("no root key")?;
        let value = secrets
            .resolve(self.w.org, self.w.ws, self.secret, &Binding::Generic)
            .await?;
        Ok(String::from_utf8(value.expose().to_vec())?)
    }

    /// The secret's versions that are stored.
    async fn versions(&self) -> Result<Vec<i64>, Box<dyn Error>> {
        let mut admin = self.w.db.connect_admin().await?;
        Ok(sqlx::query_scalar(
            "SELECT version FROM secret_versions WHERE secret_id = $1 ORDER BY version",
        )
        .bind(self.secret)
        .fetch_all(&mut admin)
        .await?)
    }

    /// The old password is the only one there is.
    async fn assert_old(&self) -> TestResult {
        assert_eq!(self.value().await?, MARK);
        assert_eq!(self.versions().await?, [1]);
        Ok(())
    }

    /// What the failed operation says.
    async fn message(&self, id: Uuid) -> Result<String, Box<dyn Error>> {
        let mut tx = self.w.db.store.workspace(self.w.org, self.w.ws).await?;
        Ok(
            sqlx::query_scalar("SELECT error ->> 'message' FROM operations WHERE id = $1")
                .bind(id)
                .fetch_one(&mut *tx)
                .await?,
        )
    }
}

#[tokio::test]
async fn a_rotation_that_passes_gives_every_reader_the_new_password() -> TestResult {
    let b = bench().await?;
    b.let_rotate(b.w.maker).await?;
    let told = b
        .rotation_of(b.w.maker, &b.path, json!({"value": NEW}))
        .await?;
    assert_eq!(told.status, 202, "{}", told.body);
    assert_eq!(told.body["kind"], "connection.rotate");
    assert_eq!(told.body["shared_with"], json!([]));
    let id = operation_of(&told.body["id"])?;

    // Nobody else gets it early: not a reader, and not a test asked for meanwhile.
    assert_eq!(b.value().await?, MARK);
    assert_eq!(b.versions().await?, [1, 2]);
    let elsewhere = b.connection("till").await?;
    let test = b.test_of(b.w.maker, &elsewhere, None).await?.answer;
    let test = operation_of(&test.body["id"])?;
    assert_eq!(b.claim(ONE).await?, Some(id));
    assert_eq!(b.claim(TWO).await?, Some(test));
    let (status, target) = b.resolve(id, ONE).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(target["password"], NEW);
    assert_eq!(b.resolve(test, TWO).await?.1["password"], MARK);
    assert_eq!(b.value().await?, MARK);

    assert_eq!(
        b.finish(id, ONE, all_passed()).await?,
        StatusCode::NO_CONTENT
    );
    let (state, progress, _) = b.operation(id).await?;
    assert_eq!(state, "succeeded");
    assert_eq!(progress["checks"].as_array().map(Vec::len), Some(6));
    assert_eq!(b.value().await?, NEW);
    assert_eq!(b.versions().await?, [2], "the old one is gone");
    assert_eq!(
        b.w.outcomes("connection.rotate").await?,
        ["allowed", "allowed"]
    );

    // The next one starts from there.
    let next = b.rotating().await?;
    assert_eq!(b.versions().await?, [2, 3]);
    assert_eq!(b.claim(ONE).await?, Some(next));
    Ok(())
}

#[tokio::test]
async fn a_rotation_that_does_not_pass_leaves_the_old_password() -> TestResult {
    let b = bench().await?;
    let id = b.rotating().await?;
    assert_eq!(b.claim(ONE).await?, Some(id));
    assert_eq!(b.resolve(id, ONE).await?.0, StatusCode::OK);
    let checks = json!([
        {"name": "reach", "result": "passed"},
        {"name": "tls", "result": "passed"},
        {"name": "login", "result": "failed", "reason": "auth_failed", "sqlstate": "28P01"},
    ]);
    assert_eq!(b.finish(id, ONE, checks).await?, StatusCode::NO_CONTENT);
    b.assert_failed(id, "KRISHIV_CONNECTION_TEST_FAILED")
        .await?;
    let said = b.message(id).await?;
    assert!(
        said.ends_with(" The old password is still in use."),
        "{said}"
    );
    b.assert_old().await?;

    // No data plane; one lost with the task; one lost with the password.
    for (claimed, resolved, class) in [
        (false, false, "KRISHIV_CONNECTION_NO_WORKER"),
        (true, false, "KRISHIV_CONNECTION_TEST_LOST"),
        (true, true, "KRISHIV_CONNECTION_TEST_LOST"),
    ] {
        let id = b.rotating().await?;
        if claimed {
            assert_eq!(b.claim(ONE).await?, Some(id));
        }
        if resolved {
            assert_eq!(b.resolve(id, ONE).await?.0, StatusCode::OK);
        }
        b.edit(END_DEADLINE, id).await?;
        b.keep_house().await?;
        b.assert_failed(id, class).await?;
        let said = b.message(id).await?;
        assert!(
            said.ends_with(" The old password is still in use."),
            "{said}"
        );
        b.assert_old().await?;
        // A report that comes too late changes nothing.
        assert_eq!(
            b.finish(id, ONE, all_passed()).await?,
            StatusCode::NOT_FOUND
        );
        b.assert_old().await?;
        // Its place is free for the next one.
        b.edit(
            "UPDATE connection_tasks SET deadline = now() - interval '11 seconds' WHERE id = $1",
            id,
        )
        .await?;
    }
    assert_eq!(
        b.w.outcomes("connection.rotate")
            .await?
            .iter()
            .filter(|o| *o == "failed")
            .count(),
        4
    );
    Ok(())
}

#[tokio::test]
async fn a_pass_before_the_new_password_is_open_keeps_nothing() -> TestResult {
    let mut b = bench().await?;
    let slow = Slow(RootConnectionSecrets::new(Some(Arc::clone(&b.keys))));
    b.external = External::new(b.w.db.store.clone(), Arc::new(slow)).with_wait(Duration::ZERO);
    let id = b.rotating().await?;
    assert_eq!(b.claim(ONE).await?, Some(id));
    let early = async {
        until_released(&b, id).await?;
        let status = b.finish(id, ONE, all_passed()).await?;
        Ok::<_, Box<dyn Error>>((status, b.versions().await?))
    };
    let (told, early) = tokio::join!(b.resolve(id, ONE), early);
    assert_eq!(early?, (StatusCode::CONFLICT, vec![1, 2]));
    assert_eq!(told?.1["password"], NEW);
    assert_eq!(b.value().await?, MARK);
    assert_eq!(
        b.finish(id, ONE, all_passed()).await?,
        StatusCode::NO_CONTENT
    );
    assert_eq!(b.value().await?, NEW);
    assert_eq!(b.versions().await?, [2]);
    Ok(())
}

#[tokio::test]
async fn a_pass_that_waits_while_the_new_password_goes_out_keeps_nothing() -> TestResult {
    let mut b = bench().await?;
    let slow = Slow(RootConnectionSecrets::new(Some(Arc::clone(&b.keys))));
    b.external = External::new(b.w.db.store.clone(), Arc::new(slow)).with_wait(Duration::ZERO);
    let id = b.rotating().await?;
    assert_eq!(b.claim(ONE).await?, Some(id));
    let mut held = b.w.db.connect_admin().await?;
    // The hand-over stops at the connection's row, with its lock on the task taken.
    let hold = async {
        until_released(&b, id).await?;
        sqlx::query("BEGIN").execute(&mut held).await?;
        sqlx::query(
            "SELECT 1 FROM connections WHERE id = (SELECT connection_id FROM connection_tasks WHERE id = $1) \
             FOR UPDATE",
        )
        .bind(id)
        .execute(&mut held)
        .await?;
        b.w.until_waiting(2).await?;
        sqlx::query("COMMIT").execute(&mut held).await?;
        TestResult::Ok(())
    };
    let early = async {
        until_released(&b, id).await?;
        b.w.until_waiting(1).await?;
        b.finish(id, ONE, all_passed()).await
    };
    let (told, early, hold) = tokio::join!(b.resolve(id, ONE), early, hold);
    hold?;
    assert_eq!(told?.1["password"], NEW);
    assert_eq!(early?, StatusCode::CONFLICT);
    assert_eq!(b.value().await?, MARK);
    assert_eq!(b.versions().await?, [1, 2]);
    // A report made with the password passes.
    assert_eq!(
        b.finish(id, ONE, all_passed()).await?,
        StatusCode::NO_CONTENT
    );
    assert_eq!(b.value().await?, NEW);
    Ok(())
}

/// The hand-over has the only connection across organizations, so an early report reads nothing of the task until the new
/// password is out.
#[tokio::test]
async fn a_pass_that_waits_for_a_database_connection_keeps_nothing() -> TestResult {
    let mut b = bench().await?;
    let store = Store::connect_lazy(&StoreConfig {
        app: b.w.db.options(Role::App),
        cross_org: b.w.db.options(Role::CrossOrg),
        position: b.w.db.options(Role::Position),
        housekeeping: b.w.db.options(Role::Housekeeping),
        app_max_connections: 4,
        cross_org_max_connections: 1,
        acquire_timeout: Duration::from_secs(30),
    });
    let slow = Slow(RootConnectionSecrets::new(Some(Arc::clone(&b.keys))));
    b.external = External::new(store, Arc::new(slow)).with_wait(Duration::ZERO);
    let id = b.rotating().await?;
    assert_eq!(b.claim(ONE).await?, Some(id));
    let mut held = b.w.db.connect_admin().await?;
    let started = AtomicUsize::new(0);
    let hold = async {
        until_released(&b, id).await?;
        sqlx::query("BEGIN").execute(&mut held).await?;
        sqlx::query(
            "SELECT 1 FROM connections WHERE id = (SELECT connection_id FROM connection_tasks WHERE id = $1) \
             FOR UPDATE",
        )
        .bind(id)
        .execute(&mut held)
        .await?;
        // Not for ever: the report does not start when its own wait failed, and that error has to come out.
        for _ in 0..3_500 {
            if started.load(Ordering::SeqCst) > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // The report waits in the pool, which the database does not show.
        tokio::time::sleep(Duration::from_millis(500)).await;
        sqlx::query("COMMIT").execute(&mut held).await?;
        TestResult::Ok(())
    };
    let early = async {
        until_released(&b, id).await?;
        b.w.until_waiting(1).await?;
        started.store(1, Ordering::SeqCst);
        b.finish(id, ONE, all_passed()).await
    };
    let (told, early, hold) = tokio::join!(b.resolve(id, ONE), early, hold);
    hold?;
    assert_eq!(told?.1["password"], NEW);
    assert_eq!(early?, StatusCode::CONFLICT);
    assert_eq!(b.value().await?, MARK);
    assert_eq!(b.versions().await?, [1, 2]);
    Ok(())
}

#[tokio::test]
async fn a_direct_rotation_of_the_secret_wins() -> TestResult {
    let b = bench().await?;
    for (step, text) in ["third", "fourth", "fifth"].into_iter().enumerate() {
        let id = b.rotating().await?;
        // While it waits, while an instance has it, and while the instance has the password.
        if step > 0 {
            assert_eq!(b.claim(ONE).await?, Some(id));
        }
        if step > 1 {
            assert_eq!(b.resolve(id, ONE).await?.1["password"], NEW);
        }
        b.rotate(text).await?;
        assert_eq!(b.versions().await?.len(), 1);
        if step == 0 {
            assert_eq!(b.claim(ONE).await?, Some(id));
        }
        if step < 2 {
            assert_eq!(b.resolve(id, ONE).await?.0, StatusCode::NOT_FOUND);
        } else {
            assert_eq!(
                b.finish(id, ONE, all_passed()).await?,
                StatusCode::NO_CONTENT
            );
        }
        b.assert_failed(id, CHANGED).await?;
        assert_eq!(b.value().await?, text);
        assert_eq!(b.versions().await?.len(), 1);
    }
    Ok(())
}

#[tokio::test]
async fn a_change_of_the_connection_ends_the_rotation_with_the_old_password() -> TestResult {
    let b = bench().await?;
    let id = b.rotating().await?;
    assert_eq!(b.claim(ONE).await?, Some(id));
    assert_eq!(b.resolve(id, ONE).await?.0, StatusCode::OK);
    let edit = json!({"options": {"host": "db2.example.com"}});
    assert_eq!(b.w.patch(b.w.maker, &b.path, edit).await?.status, 200);
    assert_eq!(
        b.finish(id, ONE, all_passed()).await?,
        StatusCode::NO_CONTENT
    );
    b.assert_failed(id, CHANGED).await?;
    b.assert_old().await?;

    // And so does its end.
    let id = b.rotating().await?;
    assert_eq!(b.claim(ONE).await?, Some(id));
    assert_eq!(b.resolve(id, ONE).await?.0, StatusCode::OK);
    assert_eq!(b.w.delete(b.w.maker, &b.path).await?.status, 204);
    assert_eq!(
        b.finish(id, ONE, all_passed()).await?,
        StatusCode::NO_CONTENT
    );
    b.assert_failed(id, CHANGED).await?;
    b.assert_old().await
}

#[tokio::test]
async fn a_change_that_has_not_committed_is_waited_for() -> TestResult {
    let b = bench().await?;
    for change in [
        "UPDATE connections SET version = version + 1 WHERE id = $1",
        "DELETE FROM connections WHERE id = $1",
    ] {
        let id = b.rotating().await?;
        assert_eq!(b.claim(ONE).await?, Some(id));
        assert_eq!(b.resolve(id, ONE).await?.0, StatusCode::OK);
        let mut admin = b.w.db.connect_admin().await?;
        let mut tx = admin.begin().await?;
        sqlx::query(change)
            .bind(uuid_of(&b.path)?)
            .execute(&mut *tx)
            .await?;
        let finish = async { b.finish(id, ONE, all_passed()).await };
        let commit = async {
            let mut watch = b.w.db.connect_admin().await?;
            for _ in 0..500 {
                let waits: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE datname = current_database() \
                     AND wait_event_type = 'Lock' AND query LIKE '%FROM connections%FOR SHARE%')",
                )
                .fetch_one(&mut watch)
                .await?;
                if waits {
                    tx.commit().await?;
                    return Ok(());
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            Err(Box::<dyn Error>::from(
                "the end did not wait for the change",
            ))
        };
        let (finished, committed) = tokio::join!(finish, commit);
        committed?;
        assert_eq!(finished?, StatusCode::NO_CONTENT);
        b.assert_failed(id, CHANGED).await?;
        b.assert_old().await?;
    }
    Ok(())
}

/// A claim locks the connection and then the task. The expiry waits for the connection without the task in its hands, or
/// the two would wait for each other.
#[tokio::test]
async fn an_expiry_waits_for_the_connection_before_it_takes_the_task() -> TestResult {
    let b = bench().await?;
    let id = b.rotating().await?;
    b.edit(
        "UPDATE connection_tasks SET deadline = now() - interval '1 second' WHERE id = $1",
        id,
    )
    .await?;
    let mut admin = b.w.db.connect_admin().await?;
    let mut claim = admin.begin().await?;
    sqlx::query("SELECT 1 FROM connections WHERE id = $1 FOR UPDATE")
        .bind(uuid_of(&b.path)?)
        .execute(&mut *claim)
        .await?;
    let house = async { b.keep_house().await };
    let take = async {
        let mut watch = b.w.db.connect_admin().await?;
        for _ in 0..500 {
            let waits: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE datname = current_database() \
                 AND wait_event_type = 'Lock' AND query LIKE '%connections%FOR SHARE%')",
            )
            .fetch_one(&mut watch)
            .await?;
            if waits {
                // `NOWAIT`: fails at once when the expiry has the task.
                let taken =
                    sqlx::query("SELECT 1 FROM connection_tasks WHERE id = $1 FOR UPDATE NOWAIT")
                        .bind(id)
                        .execute(&mut *claim)
                        .await;
                claim.rollback().await?;
                taken?;
                return Ok(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        Err(Box::<dyn Error>::from(
            "the expiry did not wait for the connection",
        ))
    };
    let (kept_house, taken) = tokio::join!(house, take);
    taken?;
    kept_house?;
    b.assert_failed(id, "KRISHIV_CONNECTION_NO_WORKER").await?;
    b.assert_old().await
}

#[tokio::test]
async fn a_replaced_password_is_a_change_whatever_the_test_said() -> TestResult {
    let b = bench().await?;
    // The test fails.
    let id = b.rotating().await?;
    assert_eq!(b.claim(ONE).await?, Some(id));
    assert_eq!(b.resolve(id, ONE).await?.0, StatusCode::OK);
    b.rotate("third").await?;
    let refused = json!([
        {"name": "reach", "result": "passed"},
        {"name": "tls", "result": "passed"},
        {"name": "login", "result": "failed", "reason": "auth_failed", "sqlstate": "28P01"},
    ]);
    assert_eq!(
        b.finish(id, ONE, refused.clone()).await?,
        StatusCode::NO_CONTENT
    );
    b.assert_failed(id, CHANGED).await?;
    // The same after a change of the connection, and the new password goes.
    let id = b.rotating().await?;
    assert_eq!(b.claim(ONE).await?, Some(id));
    assert_eq!(b.resolve(id, ONE).await?.0, StatusCode::OK);
    let edit = json!({"name": "shop two"});
    assert_eq!(b.w.patch(b.w.maker, &b.path, edit).await?.status, 200);
    assert_eq!(b.finish(id, ONE, refused).await?, StatusCode::NO_CONTENT);
    b.assert_failed(id, CHANGED).await?;
    assert_eq!(b.value().await?, "third");
    assert_eq!(b.versions().await?.len(), 1);
    // Nobody takes it in time.
    let id = b.rotating().await?;
    b.rotate("fourth").await?;
    b.edit(
        "UPDATE connection_tasks SET deadline = now() - interval '1 second' WHERE id = $1",
        id,
    )
    .await?;
    b.keep_house().await?;
    b.assert_failed(id, CHANGED).await?;
    assert_eq!(b.value().await?, "fourth");
    Ok(())
}

#[tokio::test]
async fn a_secret_has_one_rotation_at_a_time() -> TestResult {
    let b = bench().await?;
    b.let_rotate(b.w.maker).await?;
    let till = b.connection("till").await?;
    // Of two at once over the same secret, one begins.
    let body = || json!({"value": NEW});
    let (left, right) = tokio::join!(
        b.rotation_of(b.w.maker, &b.path, body()),
        b.rotation_of(b.w.maker, &till, body())
    );
    let (left, right) = (left?, right?);
    let mut both = [left.status, right.status];
    both.sort_unstable();
    assert_eq!(both, [202, 409], "{} {}", left.body, right.body);
    assert_eq!(b.versions().await?, [1, 2]);

    let id: Uuid = operation_of(if left.status == 202 {
        &left.body["id"]
    } else {
        &right.body["id"]
    })?;
    assert_eq!(b.claim(ONE).await?, Some(id));
    let third = b.rotation_of(b.w.maker, &till, body()).await?;
    assert_eq!(code(&third), (409, "conflict"), "{}", third.body);
    assert_eq!(b.resolve(id, ONE).await?.0, StatusCode::OK);
    assert_eq!(
        b.finish(id, ONE, all_passed()).await?,
        StatusCode::NO_CONTENT
    );
    let after = b.rotation_of(b.w.maker, &till, body()).await?;
    assert_eq!(after.status, 202, "{}", after.body);
    Ok(())
}

#[tokio::test]
async fn the_answer_names_the_others_with_the_secret_that_the_caller_manages() -> TestResult {
    let b = bench().await?;
    b.let_rotate(b.w.maker).await?;
    b.connection("till").await?;
    b.w.grant(b.w.other, "CREATE", "connection", "workspace", b.w.ws)
        .await?;
    b.w.let_read(b.w.other, b.secret).await?;
    let hidden = b.w.create(b.w.other, "ledger", "main.sales.live").await?;
    assert_eq!(hidden.status, 201, "{}", hidden.body);
    // One that they may use, whose secret no read tells them.
    let used = b.w.create(b.w.other, "orders", "main.sales.live").await?;
    assert_eq!(used.status, 201, "{}", used.body);
    let used = uuid_of(used.body["id"].as_str().ok_or("no id")?)?;
    b.w.grant(b.w.maker, "USE", "", "connection", used).await?;
    let told = b
        .rotation_of(b.w.maker, &b.path, json!({"value": NEW}))
        .await?;
    assert_eq!(told.status, 202, "{}", told.body);
    assert_eq!(told.body["shared_with"], json!(["till"]));
    assert!(told.body.get("shared_with_others").is_none());
    assert!(!told.body.to_string().contains("orders"), "{}", told.body);
    assert!(!told.body.to_string().contains("ledger"), "{}", told.body);
    Ok(())
}

#[tokio::test]
async fn a_rotation_needs_manage_on_the_connection_and_on_the_secret() -> TestResult {
    let b = bench().await?;
    let (w, other) = (&b.w, b.w.other);
    let id = uuid_of(&b.path)?;
    let body = || json!({"value": NEW});

    let hidden = b.rotation_of(other, &b.path, body()).await?;
    assert_eq!(code(&hidden), (404, "not_found"));
    let absent = format!("connections/{}", ConnectionId::from_uuid(Uuid::new_v4()));
    let none = w
        .send(
            other,
            "POST",
            &format!("{absent}:rotate"),
            Some("\"1\""),
            Some(body()),
        )
        .await?;
    assert_eq!(code(&none), (404, "not_found"));

    // Each right alone is not enough.
    w.grant(other, "USE", "", "connection", id).await?;
    b.let_rotate(other).await?;
    let refused = b.rotation_of(other, &b.path, body()).await?;
    assert_eq!(code(&refused), (403, "permission_denied"));
    // `maker` owns the connection and reads the secret; the workspace's admin holds nothing on the secret.
    let refused = b.rotation_of(w.maker, &b.path, body()).await?;
    assert_eq!(code(&refused), (403, "permission_denied"));
    assert_eq!(b.versions().await?, [1]);
    assert_eq!(
        w.outcomes("connection.rotate").await?,
        ["denied"; 3],
        "each refusal has its record"
    );

    w.grant(other, "MANAGE", "", "connection", id).await?;
    let made = b.rotation_of(other, &b.path, body()).await?;
    assert_eq!(made.status, 202, "{}", made.body);
    Ok(())
}

#[tokio::test]
async fn an_organization_admin_rotates_only_from_inside_the_workspace() -> TestResult {
    let b = bench().await?;
    let admin = b.w.other;
    b.edit(
        "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) \
         SELECT org_id, id, 'org_admin', id FROM principals WHERE id = $1",
        admin,
    )
    .await?;
    b.let_rotate(admin).await?;
    b.edit(
        "DELETE FROM workspace_members WHERE principal_id = $1",
        admin,
    )
    .await?;
    let body = || json!({"value": NEW});
    let told = b.rotation_of(admin, &b.path, body()).await?;
    assert_eq!(code(&told), (403, "permission_denied"), "{}", told.body);
    assert!(
        told.body
            .to_string()
            .contains("a member of it or hold a role there"),
        "{}",
        told.body
    );
    b.assert_old().await?;

    b.edit(
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) \
         SELECT p.org_id, w.id, p.id, p.id FROM principals p JOIN workspaces w ON w.org_id = p.org_id WHERE p.id = $1",
        admin,
    )
    .await?;
    let told = b.rotation_of(admin, &b.path, body()).await?;
    assert_eq!(told.status, 202, "{}", told.body);
    Ok(())
}

#[tokio::test]
async fn a_rotation_that_cannot_run_is_refused() -> TestResult {
    let mut b = bench().await?;
    let maker = b.w.maker;
    b.let_rotate(maker).await?;
    for body in [
        json!({}),
        json!({"value": ""}),
        json!({"password": NEW}),
        json!({"value": NEW, "slot": "replication_password"}),
        json!([NEW]),
    ] {
        let told = b.rotation_of(maker, &b.path, body.clone()).await?;
        assert_eq!(told.status, 400, "{body}: {}", told.body);
        assert!(!told.body.to_string().contains(NEW), "{}", told.body);
    }
    // A version that is not the connection's.
    let path = format!("{}:rotate", b.path);
    let body = || Some(json!({"value": NEW}));
    let stale =
        b.w.send(maker, "POST", &path, Some("\"99\""), body())
            .await?;
    assert_eq!(stale.status, 412, "{}", stale.body);
    // None, and one that stands for any.
    for tag in [None, Some("*")] {
        let bare = b.w.send(maker, "POST", &path, tag, body()).await?;
        assert_eq!(code(&bare), (400, "invalid_request"), "{}", bare.body);
        assert!(bare.body.to_string().contains("If-Match"), "{}", bare.body);
    }

    let kafka = json!({
        "name": "events", "kind": "kafka",
        "options": {"bootstrap_servers": "k.example.com:9093", "user": "u"},
        "secret_refs": {"password": "main.sales.live"},
    });
    let made =
        b.w.send(maker, "POST", "connections", None, Some(kafka))
            .await?;
    assert_eq!(made.status, 201, "{}", made.body);
    let told = b
        .rotation_of(maker, &path_of(&made.body)?, json!({"value": NEW}))
        .await?;
    assert_eq!(code(&told), (400, "invalid_request"));

    // An install without a secrets store.
    b.w.rotated = None;
    let told = b.rotation_of(maker, &b.path, json!({"value": NEW})).await?;
    assert_eq!(told.status, 503, "{}", told.body);
    assert!(
        told.body
            .to_string()
            .contains("KRISHIV_CONNECTION_SECRET_UNAVAILABLE"),
        "{}",
        told.body
    );
    assert_eq!(
        b.w.outcomes("connection.rotate")
            .await?
            .last()
            .map(String::as_str),
        Some("failed"),
        "it has its record"
    );
    assert_eq!(b.versions().await?, [1]);
    let all = "SELECT count(*) FROM connection_tasks WHERE kind = $1";
    assert_eq!(b.w.count(all, "test").await?, 0);
    Ok(())
}

/// The secrets store of an organization whose key is replaced `left` times, each time after a value was stored with it.
struct Replaced {
    real: RootConnectionSecrets,
    left: Arc<AtomicUsize>,
}

struct ReplacedKey {
    real: Box<dyn SealingKey>,
    left: Arc<AtomicUsize>,
}

impl RotatedSecrets for Replaced {
    fn key(&self, org_id: Uuid) -> SealFuture<'_, Box<dyn SealingKey>> {
        Box::pin(async move {
            let key = ReplacedKey {
                real: self.real.key(org_id).await?,
                left: Arc::clone(&self.left),
            };
            Ok(Box::new(key) as Box<dyn SealingKey>)
        })
    }
}

impl SealingKey for ReplacedKey {
    fn store<'a>(&'a self, tx: &'a mut TenantTx, new: NewValue<'a>) -> SealFuture<'a, Option<i64>> {
        Box::pin(async move {
            let stored = self.real.store(tx, new).await?;
            let replaced = self
                .left
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1));
            Ok(stored.filter(|_| replaced.is_err()))
        })
    }
}

#[tokio::test]
async fn a_rotation_starts_over_when_the_organizations_key_is_replaced() -> TestResult {
    let mut b = bench().await?;
    b.let_rotate(b.w.maker).await?;
    let left = Arc::new(AtomicUsize::new(usize::MAX));
    b.w.rotated = Some(Arc::new(Replaced {
        real: RootConnectionSecrets::new(Some(Arc::clone(&b.keys))),
        left: Arc::clone(&left),
    }));
    let tasks = "SELECT count(*) FROM connection_tasks WHERE state = $1";

    // Again and again: it gives up, and leaves its record and nothing else.
    let told = b
        .rotation_of(b.w.maker, &b.path, json!({"value": NEW}))
        .await?;
    assert_eq!(told.status, 503, "{}", told.body);
    assert_eq!(b.w.outcomes("connection.rotate").await?, ["failed"]);
    assert_eq!(b.w.count(tasks, "queued").await?, 0);
    b.assert_old().await?;

    // Once: the second try is the only one that is kept.
    left.store(1, Ordering::SeqCst);
    let told = b
        .rotation_of(b.w.maker, &b.path, json!({"value": NEW}))
        .await?;
    assert_eq!(told.status, 202, "{}", told.body);
    assert_eq!(left.load(Ordering::SeqCst), 0);
    assert_eq!(b.versions().await?, [1, 2]);
    assert_eq!(b.w.count(tasks, "queued").await?, 1);
    assert_eq!(
        b.w.outcomes("connection.rotate").await?,
        ["failed", "allowed"]
    );
    Ok(())
}

#[tokio::test]
async fn a_secret_deleted_during_the_rotation_ends_it() -> TestResult {
    let b = bench().await?;
    let id = b.rotating().await?;
    assert_eq!(b.claim(ONE).await?, Some(id));
    assert_eq!(b.resolve(id, ONE).await?.0, StatusCode::OK);
    let mut admin = b.w.db.connect_admin().await?;
    sqlx::query("DELETE FROM objects WHERE id = $1")
        .bind(b.secret)
        .execute(&mut admin)
        .await?;
    assert_eq!(b.versions().await?, [] as [i64; 0]);
    assert_eq!(
        b.finish(id, ONE, all_passed()).await?,
        StatusCode::NO_CONTENT
    );
    b.assert_failed(id, CHANGED).await?;
    assert_eq!(b.versions().await?, [] as [i64; 0]);
    Ok(())
}

#[tokio::test]
async fn a_secret_that_replication_uses_too_is_not_rotated() -> TestResult {
    let b = bench().await?;
    b.let_rotate(b.w.maker).await?;
    let both = json!({"secret_refs": {
        "password": "main.sales.live", "replication_password": "main.sales.live",
    }});
    let set = b.w.patch(b.w.maker, &b.path, both).await?;
    assert_eq!(set.status, 200, "{}", set.body);
    let told = b
        .rotation_of(b.w.maker, &b.path, json!({"value": NEW}))
        .await?;
    assert_eq!(code(&told), (409, "conflict"), "{}", told.body);
    assert!(
        told.body.to_string().contains("replication"),
        "{}",
        told.body
    );
    b.assert_old().await
}

#[tokio::test]
async fn the_new_password_is_written_nowhere() -> TestResult {
    let log = Log::default();
    let _on = tracing::subscriber::set_default(tracing_subscriber::registry().with(log.clone()));
    let b = bench().await?;
    b.let_rotate(b.w.maker).await?;
    // No key is ever reserved with a hash of the request, not even while the call runs: here that would fail it.
    let mut admin = b.w.db.connect_admin().await?;
    sqlx::raw_sql(
        "CREATE FUNCTION no_key() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'a key'; END $$; \
         CREATE TRIGGER no_key BEFORE INSERT ON idempotency_keys FOR EACH ROW EXECUTE FUNCTION no_key()",
    )
    .execute(&mut admin)
    .await?;
    // One that is refused, and one sent twice under a key: the second finds the first one open.
    let refused = b
        .rotation_of(b.w.maker, &b.path, json!({"value": NEW, NEW: 1}))
        .await?;
    assert!(!refused.body.to_string().contains(NEW), "{}", refused.body);
    let ws = WorkspaceId::from_uuid(b.w.ws);
    let tag = b.w.get(b.w.admin, &b.path).await?.tag.ok_or("no ETag")?;
    let mut made = Vec::new();
    for status in [StatusCode::ACCEPTED, StatusCode::CONFLICT] {
        let request = Request::post(format!("/api/v1/w/{ws}/{}:rotate", b.path))
            .header("idempotency-key", "again")
            .header("if-match", &tag)
            .header("content-type", "application/json")
            .body(Body::from(json!({"value": NEW}).to_string()))?;
        let response = b.w.app(b.w.maker)?.oneshot(request).await?;
        assert_eq!(response.status(), status);
        let bytes = to_bytes(response.into_body(), 1 << 20).await?;
        let body: Value = serde_json::from_slice(&bytes)?;
        assert!(!body.to_string().contains(NEW), "{body}");
        if status == StatusCode::ACCEPTED {
            made.push(operation_of(&body["id"])?);
        }
    }
    let id = made[0];
    assert_eq!(b.claim(ONE).await?, Some(id));
    assert_eq!(b.resolve(id, ONE).await?.1["password"], NEW);
    let words = json!([{"name": NEW, "result": "failed", "reason": NEW, "sqlstate": NEW}]);
    assert_eq!(b.finish(id, ONE, words).await?, StatusCode::BAD_REQUEST);
    assert_eq!(
        b.finish(id, ONE, all_passed()).await?,
        StatusCode::NO_CONTENT
    );
    assert_eq!(b.value().await?, NEW);
    let logged = log.text();
    assert!(!logged.is_empty(), "caught");
    assert_not_written(&b, &logged, NEW).await?;
    assert_not_written(&b, &logged, MARK).await
}
