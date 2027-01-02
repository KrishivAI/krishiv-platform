// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! How an engine reads a foreign catalog's table: whose rights count, who gets a session and its password, when a
//! session is over, and that the password is written nowhere.

use super::listing::database;
use super::*;
use krishiv_platform_catalog::api::browse::compute::{self, ForeignReads};
use krishiv_platform_catalog::connections::reads::Reader;
use krishiv_platform_http::{answered_error, new_support_id};

/// What a route told an engine.
struct Said {
    status: u16,
    retry_after: Option<String>,
    cache: Option<String>,
    body: Value,
}

/// An engine's member that runs a statement of `who`.
#[derive(Clone, Copy)]
struct Engine {
    who: Uuid,
    member: Uuid,
    statement: Option<Uuid>,
}

impl Engine {
    fn of(who: Uuid) -> Self {
        Self {
            who,
            member: Uuid::new_v4(),
            statement: Some(Uuid::new_v4()),
        }
    }
}

fn wants(read: Uuid, schema: &str, table: &str) -> Value {
    json!({"read_id": read, "schema": schema, "table": table})
}

impl Bench {
    /// Calls `path` below the foreign catalogs' root as the act-as layer does for `engine`.
    async fn engine(
        &self,
        engine: Engine,
        path: &str,
        body: Option<Value>,
    ) -> Result<Said, Box<dyn Error>> {
        let w = &self.w;
        let browse =
            browse_routes(w.db.store.clone(), Arc::new(NoFiles)).with_listings(w.listings.clone());
        let secrets = RootConnectionSecrets::new(Some(Arc::clone(&self.keys)));
        let app = compute::routes(ForeignReads::new(browse, Arc::new(secrets)))
            .layer(Extension(Caller {
                org_id: w.org,
                principal_id: engine.who,
            }))
            .layer(Extension(Reader {
                member: engine.member,
                statement: engine.statement,
                workspace: w.ws,
            }));
        let method = if body.is_some() { "POST" } else { "GET" };
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json")
            .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))?;
        let mut response = app.oneshot(request).await?;
        // The listener's frame writes the body of these errors.
        if let Some(error) = answered_error(&response) {
            response = compute::frame_error(error, new_support_id());
        }
        let header = |name: &str| {
            let value = response.headers().get(name)?;
            value.to_str().ok().map(str::to_owned)
        };
        let (retry_after, cache) = (header("retry-after"), header("cache-control"));
        let status = response.status().as_u16();
        let bytes = to_bytes(response.into_body(), 1 << 20).await?;
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        Ok(Said {
            status,
            retry_after,
            cache,
            body,
        })
    }

    async fn read(&self, engine: Engine, read: Uuid) -> Result<Said, Box<dyn Error>> {
        let body = wants(read, "public", "orders");
        self.engine(engine, "/a/crm/reads", Some(body)).await
    }

    async fn end(&self, engine: Engine, read: Uuid, how: Value) -> Result<Said, Box<dyn Error>> {
        let path = format!("/a/crm/reads/{read}:finish");
        self.engine(engine, &path, Some(how)).await
    }

    /// The catalog `crm`, whose database was listed, so that no read waits for a listing.
    async fn listed(&self, more: Value) -> Result<String, Box<dyn Error>> {
        let path = self.foreign(more).await?;
        let schemas = format!("{path}/schemas");
        let (seen, served) =
            tokio::join!(self.w.get(self.w.maker, &schemas), self.serve(database()));
        served?;
        assert_eq!(seen?.status, 200);
        Ok(path)
    }

    /// Sets how many sessions the connection may have, without a new version, so that its listing stays.
    async fn allow(&self, sessions: &'static str) -> TestResult {
        let mut admin = self.w.db.connect_admin().await?;
        sqlx::query(
            "UPDATE connections SET options = options || jsonb_build_object('read.max_sessions', $1::int)",
        )
        .bind(sessions.parse::<i32>()?)
        .execute(&mut admin)
        .await?;
        Ok(())
    }
}

#[tokio::test]
async fn a_read_needs_the_persons_own_right_on_the_table() -> TestResult {
    let b = bench().await?;
    let path = b.listed(json!({})).await?;
    let id = catalog_id(&path)?;
    let other = Engine::of(b.w.other);

    // No right on the catalog: it is not there.
    let hidden = b.read(other, Uuid::new_v4()).await?;
    assert_eq!(hidden.status, 404, "{}", hidden.body);
    assert_eq!(hidden.body["code"], "not_found", "{}", hidden.body);

    // The catalog is seen, its table is not.
    let object = format!("foreign_catalog/{id}");
    let given = b.w.give(b.w.maker, &object, &["USE"]).await?;
    assert!(given.status < 300, "{}", given.body);
    let unseen = b.read(other, Uuid::new_v4()).await?;
    assert_eq!(unseen.status, 404, "{}", unseen.body);

    let object = format!("table/{id}/public/orders");
    let given = b.w.give(b.w.maker, &object, &["READ"]).await?;
    assert!(given.status < 300, "{}", given.body);
    let read = b.read(other, Uuid::new_v4()).await?;
    assert_eq!(read.status, 200, "{}", read.body);

    // The right is on that table alone, and the lists show no more than it.
    let late = wants(Uuid::new_v4(), "public", "late");
    let late = b.engine(other, "/a/crm/reads", Some(late)).await?;
    assert_eq!(late.status, 404, "{}", late.body);
    let tables = b
        .engine(other, "/a/crm/schemas/public/tables", None)
        .await?;
    let items = tables.body["items"].as_array().ok_or("no items")?;
    assert_eq!(items.len(), 1, "{}", tables.body);
    assert_eq!(items[0]["name"], "orders");

    // The workspace is the token's, whatever the path says, and a managed catalog is not read here.
    for path in ["/b/crm/reads", "/a/main/reads", "/a/nothing/reads"] {
        let body = wants(Uuid::new_v4(), "public", "orders");
        let said = b.engine(Engine::of(b.w.maker), path, Some(body)).await?;
        assert_eq!(said.status, 404, "{path}: {}", said.body);
    }
    Ok(())
}

/// Who sees what they may not read is told so, and the audit log says it; what they do not see is a `404` alone.
#[tokio::test]
async fn a_read_refused_to_who_sees_the_object_is_recorded() -> TestResult {
    const REFUSED: &str = "SELECT count(*) FROM audit_records WHERE action = 'table.read' AND outcome = 'denied' \
                           AND object_id = $1";
    // What the person has, and the right and the object that the refusal is about.
    for (grants, lacks, table) in [
        (&[("foreign_catalog/{id}", "READ")][..], "USE", false),
        (
            &[
                ("foreign_catalog/{id}", "USE"),
                ("table/{id}/public/orders", "WRITE"),
            ],
            "READ",
            true,
        ),
    ] {
        let b = bench().await?;
        let path = b.listed(json!({})).await?;
        let id = catalog_id(&path)?.to_string();
        let other = Engine::of(b.w.other);
        let before = b.releases().await?;
        assert_eq!(b.read(other, Uuid::new_v4()).await?.status, 404);
        assert!(b.w.outcomes("table.read").await?.is_empty());
        for (object, verb) in grants {
            let object = object.replace("{id}", &id);
            let given = b.w.give(b.w.maker, &object, &[verb]).await?;
            assert!(given.status < 300, "{object}: {}", given.body);
        }
        let said = b.read(other, Uuid::new_v4()).await?;
        assert_eq!(said.status, 403, "{}", said.body);
        assert_eq!(said.body["code"], "permission_denied", "{}", said.body);
        let message = said.body["message"].as_str().ok_or("no message")?;
        assert!(message.contains(lacks), "{message}");
        assert_eq!(b.w.outcomes("table.read").await?, ["denied"]);
        let object = if table {
            format!("{id}/public/orders")
        } else {
            id
        };
        assert_eq!(b.w.count(REFUSED, &object).await?, 1, "{object}");
        assert_eq!(b.releases().await?, before);
    }
    Ok(())
}

#[tokio::test]
async fn a_name_that_differs_by_case_alone_is_found_when_it_is_the_only_one() -> TestResult {
    let b = bench().await?;
    b.listed(json!({})).await?;
    let maker = Engine::of(b.w.maker);
    let only = wants(Uuid::new_v4(), "PUBLIC", "LATE");
    let only = b.engine(maker, "/a/crm/reads", Some(only)).await?;
    assert_eq!(only.status, 200, "{}", only.body);
    assert_eq!(only.body["schema"], "public");
    assert_eq!(only.body["table"], "late");
    let two = wants(Uuid::new_v4(), "public", "ORDERS");
    let two = b.engine(maker, "/a/crm/reads", Some(two)).await?;
    assert_eq!(two.status, 400, "{}", two.body);
    let mut names: Vec<_> = two.body["details"]["names"]
        .as_array()
        .ok_or("no names")?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["Orders", "orders"]);
    Ok(())
}

#[tokio::test]
async fn one_reader_gets_the_password_and_the_same_session_again() -> TestResult {
    let b = bench().await?;
    // Stricter than the connection for one limit, looser for the other.
    b.edit(
        "UPDATE connections SET options = options || \
         '{\"read.statement_timeout_seconds\": 120, \"read.max_estimated_rows\": 1000}'::jsonb \
         WHERE $1::uuid IS NOT NULL",
        b.w.ws,
    )
    .await?;
    b.listed(json!({"settings": {"read.statement_timeout_seconds": "60"}}))
        .await?;
    let (maker, read) = (Engine::of(b.w.maker), Uuid::new_v4());
    let before = b.releases().await?;
    let first = b.read(maker, read).await?;
    assert_eq!(first.status, 200, "{}", first.body);
    assert_eq!(first.cache.as_deref(), Some("no-store"));
    assert_eq!(first.body["read_id"], json!(read));
    assert_eq!(first.body["schema"], "public");
    assert_eq!(first.body["table"], "orders");
    let target = &first.body["target"];
    assert_eq!(target["host"], "db.example.com");
    // The catalog's database, not the connection's.
    assert_eq!(target["database"], "shop");
    assert_eq!(target["user"], "reader");
    assert_eq!(target["password"], MARK);
    assert_eq!(
        first.body["limits"],
        json!({"statement_timeout_seconds": 60, "max_estimated_rows": 1000})
    );
    let left = first.body["expires_in_seconds"]
        .as_u64()
        .unwrap_or_default();
    assert!((1..=300).contains(&left), "{left}");

    // Its answer was lost: the same session, and another record that the password went out.
    let again = b.read(maker, read).await?;
    assert_eq!(again.status, 200, "{}", again.body);
    assert_eq!(again.body["target"], first.body["target"]);
    assert_eq!(b.releases().await?, before + 2);
    let reads = "SELECT count(*) FROM connection_tasks WHERE kind = $1";
    assert_eq!(b.w.count(reads, "read").await?, 1);

    // The id is nobody else's: another person, another member, another statement, another table.
    let others = [
        Engine {
            who: b.w.admin,
            ..maker
        },
        Engine {
            member: Uuid::new_v4(),
            ..maker
        },
        Engine {
            statement: Some(Uuid::new_v4()),
            ..maker
        },
        Engine {
            statement: None,
            ..maker
        },
    ];
    for engine in others {
        let said = b.read(engine, read).await?;
        assert_eq!(said.status, 404, "{}", said.body);
        let said = b.end(engine, read, json!({"outcome": "done"})).await?;
        assert_eq!(said.status, 404, "{}", said.body);
    }
    let table = wants(read, "public", "late");
    let table = b.engine(maker, "/a/crm/reads", Some(table)).await?;
    assert_eq!(table.status, 404, "{}", table.body);
    assert_eq!(b.releases().await?, before + 2);
    Ok(())
}

#[tokio::test]
async fn a_session_has_its_place_until_its_end_is_told() -> TestResult {
    let b = bench().await?;
    b.listed(json!({})).await?;
    b.allow("1").await?;
    let maker = Engine::of(b.w.maker);
    let (one, two) = (Uuid::new_v4(), Uuid::new_v4());
    assert_eq!(b.read(maker, one).await?.status, 200);

    let before = b.releases().await?;
    let full = b.read(maker, two).await?;
    assert_eq!(full.status, 429, "{}", full.body);
    assert_eq!(full.body["code"], "cap_busy");
    assert_eq!(full.retry_after.as_deref(), Some("2"));
    assert_eq!(b.releases().await?, before);

    // Who manages the connection sees the session.
    let sessions = b.w.get(b.w.maker, &format!("{}/sessions", b.path)).await?;
    assert_eq!(
        sessions.body["items"][0]["kind"], "read",
        "{}",
        sessions.body
    );

    // An end that says more than the known words is no end.
    for how in [
        json!({"outcome": "failed", "reason": MARK}),
        json!({"outcome": "failed", "reason": "auth_failed", "sqlstate": MARK}),
        json!({"outcome": "lost"}),
    ] {
        assert_eq!(b.end(maker, one, how).await?.status, 400);
    }
    assert_eq!(b.read(maker, two).await?.status, 429);

    // Told twice, it is the first that counts.
    let failed = json!({"outcome": "failed", "reason": "server_error", "sqlstate": "57014"});
    for how in [failed, json!({"outcome": "done"})] {
        let said = b.end(maker, one, how).await?;
        assert_eq!(said.status, 204, "{}", said.body);
    }
    let kept = "SELECT count(*) FROM connection_tasks WHERE state = 'done' AND failure = $1";
    assert_eq!(b.w.count(kept, "server_error:57014").await?, 1);

    // The place is free, and the id that ended is not used again.
    assert_eq!(b.read(maker, one).await?.status, 404);
    assert_eq!(b.read(maker, two).await?.status, 200);
    Ok(())
}

#[tokio::test]
async fn a_session_whose_end_nobody_tells_ends_by_its_deadline() -> TestResult {
    let b = bench().await?;
    b.listed(json!({})).await?;
    b.allow("1").await?;
    let (maker, one) = (Engine::of(b.w.maker), Uuid::new_v4());
    assert_eq!(b.read(maker, one).await?.status, 200);
    b.edit(
        "UPDATE connection_tasks SET created_at = created_at - interval '2 hours', \
         claimed_at = claimed_at - interval '2 hours', released_at = released_at - interval '2 hours', \
         opened_at = opened_at - interval '2 hours', deadline = deadline - interval '2 hours' WHERE id = $1",
        one,
    )
    .await?;
    assert_eq!(b.read(maker, one).await?.status, 404, "it is over");
    assert_eq!(b.read(maker, Uuid::new_v4()).await?.status, 200);
    b.keep_house().await?;
    let open = "SELECT count(*) FROM connection_tasks WHERE kind = $1 AND state = 'claimed'";
    assert_eq!(b.w.count(open, "read").await?, 1);
    Ok(())
}

#[tokio::test]
async fn a_session_does_not_outlive_the_password_it_was_given_for() -> TestResult {
    let b = bench().await?;
    b.listed(json!({})).await?;
    let (maker, read) = (Engine::of(b.w.maker), Uuid::new_v4());
    assert_eq!(b.read(maker, read).await?.status, 200);
    b.rotate("another-password").await?;
    // A later session signs in with the new one.
    let later = b.read(maker, Uuid::new_v4()).await?;
    assert_eq!(later.body["target"]["password"], "another-password");

    // Without the secret no session begins, and the answer says to run the query again.
    b.edit(
        "UPDATE connections SET secret_refs = '{}' WHERE $1::uuid IS NOT NULL",
        b.w.ws,
    )
    .await?;
    let gone = b.read(maker, Uuid::new_v4()).await?;
    assert_eq!(gone.status, 409, "{}", gone.body);
    assert_eq!(gone.body["code"], "conflict");
    Ok(())
}

#[tokio::test]
async fn the_password_of_a_read_is_written_nowhere() -> TestResult {
    let log = Log::default();
    let _on = tracing::subscriber::set_default(tracing_subscriber::registry().with(log.clone()));
    let b = bench().await?;
    b.listed(json!({})).await?;
    let (maker, read) = (Engine::of(b.w.maker), Uuid::new_v4());
    assert_eq!(b.read(maker, read).await?.body["target"]["password"], MARK);
    assert_eq!(
        b.end(maker, read, json!({"outcome": "done"})).await?.status,
        204
    );
    b.edit(
        "UPDATE secret_versions SET ct = set_byte(ct, 0, get_byte(ct, 0) # 1) WHERE secret_id = $1",
        b.secret,
    )
    .await?;
    let closed = b.read(maker, Uuid::new_v4()).await?;
    assert_eq!(closed.status, 503, "{}", closed.body);
    assert!(!closed.body.to_string().contains(MARK), "{}", closed.body);

    for table in [
        "connection_tasks",
        "audit_records",
        "connections",
        "catalogs",
    ] {
        let sql = format!("SELECT count(*) FROM {table} t WHERE position($1 IN t::text) > 0");
        assert_eq!(b.w.count(&sql, MARK).await?, 0, "{table}");
    }
    let logged = log.0.lock().unwrap_or_else(PoisonError::into_inner).clone();
    assert!(!logged.contains(MARK), "{logged}");
    assert!(
        !logged.contains(&format!("{:?}", MARK.as_bytes())),
        "{logged}"
    );
    Ok(())
}
