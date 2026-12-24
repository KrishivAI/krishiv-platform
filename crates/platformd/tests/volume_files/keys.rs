// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `POST .../volumes/{vol}:credentials` through `serve`: who gets a key of a volume, what the key reaches on a real
//! `MinIO`, and what is written down of a key and of a refusal.

use super::*;
use krishiv_platform_catalog::volumes::api::CredentialsAnswer;
use krishiv_platform_ext::storage::VendedKey;
use krishiv_platform_types::PersonId;

/// The parts of a key the store of [`store_with_sts`] gives, none of which may be written down.
const KEY_PARTS: [&str; 2] = ["cut secret", "cut-token"];

impl World {
    /// Asks a key of the volume with `token`.
    async fn key(
        &self,
        running: &Running,
        token: &str,
        prefix: &str,
        mode: &str,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let uri = format!(
            "/api/v1/w/{}/volumes/{}:credentials",
            WorkspaceId::from_uuid(self.ws),
            VolumeId::from_uuid(self.volume)
        );
        let request = Request::builder()
            .method(Method::POST)
            .uri(uri)
            .header(header::HOST, "localhost")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .header("Idempotency-Key", Uuid::new_v4().to_string())
            .body(Body::from(
                json!({"prefix": prefix, "mode": mode}).to_string(),
            ))?;
        let stream = TcpStream::connect(running.public).await?;
        let (mut sender, connection) =
            hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
        let connection = tokio::spawn(connection);
        let answer = sender.send_request(request).await?;
        let status = answer.status();
        if status == StatusCode::OK {
            assert_eq!(answer.headers()[header::CACHE_CONTROL], "no-store");
        }
        let bytes = axum::body::to_bytes(Body::new(answer.into_body()), 1 << 20).await?;
        connection.abort();
        Ok((status, serde_json::from_slice(&bytes)?))
    }

    /// The admin's first key, asked again until the start's probe of the keys has passed.
    async fn first_key(
        &self,
        running: &Running,
        prefix: &str,
    ) -> Result<CredentialsAnswer, Box<dyn Error>> {
        for _ in 0..200 {
            let (status, body) = self.key(running, &self.token, prefix, "read").await?;
            if status == StatusCode::OK {
                return Ok(serde_json::from_value(body)?);
            }
            assert!(
                body.to_string().contains("KRISHIV_STORAGE_KEYS_NOT_READY"),
                "{status}: {body}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Err("the key probe did not pass".into())
    }

    /// A person who may see the workspace, with a token, and holds nothing on the volume.
    async fn viewer(&self) -> Result<(Uuid, String), Box<dyn Error>> {
        let id = Uuid::new_v4();
        let mut tx = self.db.store.organization(self.org).await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             VALUES ($1, $2, 'person', $3, $3, $4, $4)",
        )
        .bind(self.org)
        .bind(id)
        .bind(id.to_string())
        .bind(format!("{id}@example.com"))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        // A role counts only for a member.
        sqlx::query(
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) \
             VALUES ($1, $2, $3, $3)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
             VALUES ($1, $2, $3, 'viewer', $3)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut tx = self.db.store.organization(self.org).await?;
        let created = token::create(
            &mut tx,
            self.org,
            &NewRow {
                kind: TokenKind::Personal,
                principal_id: id,
                name: "keys",
                scope: TokenScope::Write,
                expiry: Expiry::Longest,
                workspaces: &[],
            },
        )
        .await?
        .map_err(|r| format!("the token is made: {r:?}"))?;
        tx.commit().await?;
        Ok((id, created.text.expose().to_owned()))
    }

    /// Grants `verb` on the volume, and the use of its schema.
    async fn grant(&self, to: Uuid, verb: &str) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let schema: Uuid = sqlx::query_scalar("SELECT schema_id FROM objects WHERE id = $1")
            .bind(self.volume)
            .fetch_one(&mut *tx)
            .await?;
        for (object, id, verb) in [("schema", schema, "USE"), ("volume", self.volume, verb)] {
            sqlx::query(
                "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, \
                 granted_by) VALUES ($1, $2, gen_random_uuid(), $3, $4, $5, '', $6, $6) ON CONFLICT DO NOTHING",
            )
            .bind(self.org)
            .bind(self.ws)
            .bind(object)
            .bind(id.to_string())
            .bind(verb)
            .bind(to)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Makes the schema a personal one, with a limit its one file is over.
    async fn fill_personal_schema(&self) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "UPDATE schemas SET personal_of = (SELECT id FROM principals WHERE kind = 'person' LIMIT 1)",
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO workspace_settings (org_id, workspace_id, key, value) \
             VALUES ($1, $2, 'schema.personal_quota_bytes', '0')",
        )
        .bind(self.org)
        .bind(self.ws)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The outcome and reason of every audit record of the route, and all of them as text.
    async fn denials(&self) -> Result<(Vec<(String, Option<String>)>, String), Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let rows = sqlx::query_as(
            "SELECT outcome, reason_class FROM audit_records WHERE action = 'volume.credentials' ORDER BY at, id",
        )
        .fetch_all(&mut *tx)
        .await?;
        let text: Option<String> =
            sqlx::query_scalar("SELECT string_agg(to_jsonb(r)::text, ' ') FROM audit_records r")
                .fetch_one(&mut *tx)
                .await?;
        tx.commit().await?;
        Ok((rows, text.unwrap_or_default()))
    }
}

/// A `serve` over the store of [`store_with_sts`]; the forms its STS was sent are in `asked`.
async fn serve_with_keys(
    w: &World,
    up: &Arc<AtomicBool>,
    asked: &Arc<Mutex<Vec<String>>>,
) -> Result<Running, Box<dyn Error>> {
    let endpoint = store_with_sts(Arc::clone(up), Arc::clone(asked)).await?;
    let mut config = w.config()?;
    config.console_url = "http://localhost:8470".to_owned();
    config.object_store = Some(ObjectStoreConfig {
        endpoint: endpoint.clone(),
        public_endpoint: None,
        bucket: "files".to_owned(),
        make_bucket: false,
        region: REGION.to_owned(),
        keys: StoreKeys::Sts(StsSettings {
            endpoint,
            role_arn: Some("arn:aws:iam::1:role/files".to_owned()),
            dialect: PolicyDialect::Minio,
        }),
        access_key_id: "install-key".to_owned(),
        secret_access_key: "a secret of the test".into(),
    });
    run(&config).await
}

fn assert_no_key(body: &Value) {
    let text = body.to_string();
    for part in KEY_PARTS.into_iter().chain(["cut-", "install-key"]) {
        assert!(!text.contains(part), "{text}");
    }
}

#[tokio::test]
async fn a_key_needs_the_right_on_the_volume_and_a_refusal_is_recorded() -> TestResult {
    let w = world().await?;
    let asked = Arc::new(Mutex::new(Vec::new()));
    let running = serve_with_keys(&w, &Arc::new(AtomicBool::new(true)), &asked).await?;
    let given = w.first_key(&running, "raw/").await?;
    assert_eq!(given.bucket, "files");
    assert!(given.prefix.ends_with("/raw/"), "{}", given.prefix);
    let id = VolumeId::from_uuid(w.volume).to_string();
    assert_eq!(
        w.vended().await?,
        [(id.clone(), given.prefix.clone(), "read".to_owned())]
    );

    // With no grant the gate refuses; with `READ`, only a key that reads is given.
    let (who, token) = w.viewer().await?;
    let (status, body) = w.key(&running, &token, "raw/", "read").await?;
    assert!(
        matches!(status, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
        "{status}: {body}"
    );
    assert_no_key(&body);
    w.grant(who, "READ").await?;
    let (status, body) = w.key(&running, &token, "raw/", "read").await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let before = w.denials().await?.0;
    assert_eq!(before.len(), 1, "the gate's refusal: {before:?}");
    for mode in ["write_files", "delete_files"] {
        let (status, body) = w.key(&running, &token, "raw/", mode).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{mode}: {body}");
        assert_no_key(&body);
    }
    let (denials, _) = w.denials().await?;
    assert_eq!(denials.len(), 3, "one record a refusal: {denials:?}");
    assert!(
        denials.iter().all(|(outcome, _)| outcome == "denied"),
        "a key that is given leaves its record in `vended_keys` only: {denials:?}"
    );
    w.grant(who, "WRITE").await?;
    let (status, body) = w.key(&running, &token, "raw/", "write_files").await?;
    assert_eq!(status, StatusCode::OK, "{body}");

    // The two callers' keys are two keys, though they are for one place.
    let vended = w.vended().await?;
    assert_eq!(vended.len(), 3, "{vended:?}");
    assert_eq!(vended[2], (id, given.prefix, "write_files".to_owned()));
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let holders: Vec<String> =
        sqlx::query_scalar("SELECT principal_id FROM vended_keys ORDER BY at")
            .fetch_all(&mut *tx)
            .await?;
    tx.commit().await?;
    let who = PersonId::from_uuid(who).to_string();
    assert_ne!(holders[0], who);
    assert_eq!(holders[1..], [who.clone(), who]);
    running.stop().await
}

/// The cutter hands a cached key again: the right is asked each time all the same.
#[tokio::test]
async fn a_right_taken_away_stops_the_next_key_though_one_is_cached() -> TestResult {
    let w = world().await?;
    let asked = Arc::new(Mutex::new(Vec::new()));
    let running = serve_with_keys(&w, &Arc::new(AtomicBool::new(true)), &asked).await?;
    w.first_key(&running, "").await?;
    let (who, token) = w.viewer().await?;
    w.grant(who, "READ").await?;
    let cut = || asked.lock().unwrap_or_else(PoisonError::into_inner).len();
    let (status, first) = w.key(&running, &token, "raw/", "read").await?;
    assert_eq!(status, StatusCode::OK, "{first}");
    let cuts = cut();
    let (status, again) = w.key(&running, &token, "raw/", "read").await?;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(first, again);
    assert_eq!(cut(), cuts, "the second key is the cached one");

    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query("DELETE FROM grants WHERE grantee_id = $1 AND verb = 'READ'")
        .bind(who)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let (status, body) = w.key(&running, &token, "raw/", "read").await?;
    assert!(
        matches!(status, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
        "{status}: {body}"
    );
    assert_no_key(&body);
    running.stop().await
}

#[tokio::test]
async fn a_refused_key_is_a_403_with_a_record_and_no_key_goes_out_unrecorded() -> TestResult {
    let w = world().await?;
    let up = Arc::new(AtomicBool::new(true));
    let asked = Arc::new(Mutex::new(Vec::new()));
    let running = serve_with_keys(&w, &up, &asked).await?;
    w.first_key(&running, "").await?;

    // A place the server keeps, and a prefix that is no path: both are recorded.
    let (status, body) = w.key(&running, &w.token, ".staging/", "read").await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(
        body.to_string().contains("KRISHIV_STORAGE_KEY_REFUSED"),
        "{body}"
    );
    let refused = (
        "denied".to_owned(),
        Some("KRISHIV_STORAGE_KEY_REFUSED".to_owned()),
    );
    assert_eq!(w.denials().await?.0, std::slice::from_ref(&refused));
    let (status, body) = w.key(&running, &w.token, "a/../../b/", "read").await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("\"prefix\""), "{body}");
    let malformed = ("denied".to_owned(), Some("invalid_request".to_owned()));
    assert_eq!(w.denials().await?.0, [refused.clone(), malformed.clone()]);

    // An STS that refuses is no failure of the server.
    up.store(false, Ordering::Relaxed);
    let (status, body) = w.key(&running, &w.token, "other/", "read").await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(
        body.to_string().contains("KRISHIV_STORAGE_KEY_REFUSED"),
        "{body}"
    );
    assert_no_key(&body);
    assert_eq!(w.denials().await?.0, [refused.clone(), malformed, refused]);
    up.store(true, Ordering::Relaxed);

    // The database takes no more records of keys.
    let kept = w.vended().await?;
    let mut admin = w.db.connect_admin().await?;
    sqlx::query("ALTER TABLE vended_keys ADD CONSTRAINT no_more CHECK (false) NOT VALID")
        .execute(&mut admin)
        .await?;
    let cuts = asked.lock().unwrap_or_else(PoisonError::into_inner).len();
    let (status, body) = w.key(&running, &w.token, "unrecorded/", "read").await?;
    assert!(status.is_server_error(), "{status}: {body}");
    assert_no_key(&body);
    let after = asked.lock().unwrap_or_else(PoisonError::into_inner).len();
    assert_eq!(after, cuts + 1, "the store had cut the key");
    assert_eq!(w.vended().await?, kept);

    let (_, text) = w.denials().await?;
    for part in KEY_PARTS {
        assert!(!text.contains(part), "an audit record holds a key");
    }
    running.stop().await
}

#[tokio::test]
async fn a_schema_over_its_quota_gives_a_key_that_deletes_and_none_that_writes() -> TestResult {
    let w = world().await?;
    let asked = Arc::new(Mutex::new(Vec::new()));
    let running = serve_with_keys(&w, &Arc::new(AtomicBool::new(true)), &asked).await?;
    w.first_key(&running, "").await?;
    w.fill_personal_schema().await?;
    let (status, body) = w.key(&running, &w.token, "", "write_files").await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(body.to_string().contains("quota_exceeded"), "{body}");
    assert_eq!(
        w.denials().await?.0,
        [("denied".to_owned(), Some("quota_exceeded".to_owned()))]
    );
    for mode in ["delete_files", "read"] {
        let (status, body) = w.key(&running, &w.token, "", mode).await?;
        assert_eq!(status, StatusCode::OK, "{mode}: {body}");
    }
    running.stop().await
}

#[tokio::test]
async fn a_store_without_keys_for_clients_says_so() -> TestResult {
    let w = world().await?;
    let endpoint = store_with_sts(Arc::default(), Arc::default()).await?;
    let mut config = w.config()?;
    config.console_url = "http://localhost:8470".to_owned();
    config.object_store = Some(ObjectStoreConfig {
        endpoint,
        public_endpoint: None,
        bucket: "files".to_owned(),
        make_bucket: false,
        region: REGION.to_owned(),
        keys: StoreKeys::Static,
        access_key_id: "install-key".to_owned(),
        secret_access_key: "a secret of the test".into(),
    });
    let running = run(&config).await?;
    let (status, body) = w.key(&running, &w.token, "", "read").await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body.to_string()
            .contains("KRISHIV_STORAGE_KEYS_UNAVAILABLE"),
        "{body}"
    );
    assert_no_key(&body);
    assert_eq!(w.denials().await?.0, []);
    running.stop().await
}

/// What a key does at the store, as HTTP statuses.
struct Holder<'a> {
    minio: &'a Minio,
    key: VendedKey,
}

impl Holder<'_> {
    async fn send(
        &self,
        method: StoreMethod,
        key: &str,
        query: &[(&str, &str)],
    ) -> Result<u16, Box<dyn Error>> {
        let body = if method == StoreMethod::Put {
            b"new".to_vec()
        } else {
            Vec::new()
        };
        let answer = self
            .minio
            .send(&self.key, method, key, body, query, &[])
            .await;
        Ok(answer.map_err(|e| e.to_string())?.status)
    }

    /// Get, put, delete, and the list of `key` as a prefix, in this order.
    async fn all(&self, key: &str) -> Result<[u16; 4], Box<dyn Error>> {
        Ok([
            self.send(StoreMethod::Get, key, &[]).await?,
            self.send(StoreMethod::Put, key, &[]).await?,
            self.send(StoreMethod::Delete, key, &[]).await?,
            self.send(StoreMethod::Get, "", &[("list-type", "2"), ("prefix", key)])
                .await?,
        ])
    }
}

/// Asks a key as the admin, and gives it with its prefix.
async fn holder<'a>(
    w: &World,
    running: &Running,
    minio: &'a Minio,
    prefix: &str,
    mode: &str,
) -> Result<Holder<'a>, Box<dyn Error>> {
    let (status, body) = w.key(running, &w.token, prefix, mode).await?;
    assert_eq!(status, StatusCode::OK, "{prefix} {mode}: {body}");
    let answer: CredentialsAnswer = serde_json::from_value(body)?;
    let expires: Timestamp = answer.expires_at.parse()?;
    assert!(expires <= Timestamp::now() + SignedDuration::from_mins(16));
    Ok(Holder {
        minio,
        key: VendedKey {
            access_key_id: answer.access_key_id,
            secret_access_key: answer.secret_access_key,
            session_token: Some(answer.session_token),
            expires_at: Some(expires),
        },
    })
}

#[tokio::test]
async fn minio_a_volumes_key_reaches_its_own_folder_and_nothing_beside_it() -> TestResult {
    let w = world().await?;
    let minio = Minio::new().await.map_err(|e| e.to_string())?;
    let endpoint = std::env::var(ENDPOINT_VAR)?;
    let mut config = w.config()?;
    config.console_url = "http://localhost:8470".to_owned();
    config.object_store = Some(store_at(&minio, endpoint, minio.bucket().to_owned(), true));
    let running = run(&config).await?;
    w.first_key(&running, "").await?;

    let volume = format!("o/{}/w/{}/v/{}", w.org, w.ws, w.volume);
    let other = format!("o/{}/w/{}/v/{}", w.org, w.ws, Uuid::new_v4());
    let root = Holder {
        minio: &minio,
        key: minio.root_key().clone(),
    };
    let outside = [
        format!("{volume}/reports-secret/f"),
        format!("{volume}/reports"),
        format!("{volume}/top"),
        format!("{volume}/.staging/f"),
        format!("{volume}/.versions/f"),
        format!("{other}/reports/f"),
    ];
    for key in outside.iter().chain([&format!("{volume}/reports/f")]) {
        assert_eq!(root.send(StoreMethod::Put, key, &[]).await?, 200, "{key}");
    }

    // Get, put, delete, list.
    for (mode, inside) in [
        ("read", [200, 403, 403, 200]),
        ("write_files", [200, 200, 204, 200]),
        ("delete_files", [200, 403, 204, 200]),
    ] {
        let key = format!("{volume}/reports/f");
        assert_eq!(root.send(StoreMethod::Put, &key, &[]).await?, 200);
        let folder = holder(&w, &running, &minio, "reports/", mode).await?;
        assert_eq!(folder.all(&key).await?, inside, "{mode}");
        for key in &outside {
            assert_eq!(folder.all(key).await?, [403; 4], "{mode} {key}");
        }
    }

    // A key on the whole volume is kept off the folders of the server.
    let whole = holder(&w, &running, &minio, "", "write_files").await?;
    for folder in [".staging", ".versions"] {
        let key = format!("{volume}/{folder}/f");
        assert_eq!(whole.all(&key).await?, [403; 4], "{key}");
    }

    // MinIO reads these as a pattern and has no escape for them: a key would open another folder (`a${x}/` for `a*/`).
    for asked in ["a*/", "q?/", "a${x}/", "${aws:username}/", "a*"] {
        let (status, body) = w.key(&running, &w.token, asked, "read").await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{asked}: {body}");
        assert!(
            body.to_string().contains("KRISHIV_STORAGE_KEY_REFUSED"),
            "{asked}: {body}"
        );
        assert_no_key(&body);
    }

    // A backslash is in no file's path.
    let (status, body) = w.key(&running, &w.token, "d\\e/", "read").await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_no_key(&body);

    // The other characters that some policies read as more are plain ones.
    for (asked, near) in [("a$x/", "a${$}x/f"), ("b[c]/", "bc/f")] {
        let own = format!("{volume}/{asked}f");
        let near = format!("{volume}/{near}");
        for key in [&own, &near] {
            assert_eq!(root.send(StoreMethod::Put, key, &[]).await?, 200, "{key}");
        }
        let reader = holder(&w, &running, &minio, asked, "read").await?;
        assert_eq!(
            reader.send(StoreMethod::Get, &own, &[]).await?,
            200,
            "{own}"
        );
        assert_eq!(
            reader.send(StoreMethod::Get, &near, &[]).await?,
            403,
            "{near}"
        );
    }

    // One exact file.
    assert_eq!(
        root.send(StoreMethod::Put, &format!("{volume}/top2"), &[])
            .await?,
        200
    );
    let file = holder(&w, &running, &minio, "top", "read").await?;
    let get = |k: &str| format!("{volume}/{k}");
    assert_eq!(file.send(StoreMethod::Get, &get("top"), &[]).await?, 200);
    assert_eq!(file.send(StoreMethod::Get, &get("top2"), &[]).await?, 403);
    running.stop().await
}
