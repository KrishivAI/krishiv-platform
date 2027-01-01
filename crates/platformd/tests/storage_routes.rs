// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `/storage-credentials` and `/external-locations` as `platformd` serves them: the rights of the caller's real grants,
//! what each caller sees, which urls a location may have, and a delete against what still depends on the object.

use std::error::Error;
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::Request;
use axum::{Extension, Router};
use krishiv_platform_access::grant_routes::{GrantRoutes, mount_grants};
use krishiv_platform_access::grants;
use krishiv_platform_api::denials::Denials;
use krishiv_platform_api::idempotency::Idempotency;
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteTable};
use krishiv_platform_catalog::location::Location;
use krishiv_platform_catalog::storage::credentials::mount_storage_credentials;
use krishiv_platform_catalog::storage::locations::mount_external_locations;
use krishiv_platform_catalog::storage::{Storage, entries};
use krishiv_platform_store::owned;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::clock::SystemClock;
use krishiv_platform_types::{
    ExternalLocationId, PersonId, PlatformId, StorageCredentialId, WorkspaceId,
};
use platformd::catalog_objects::with_catalog_objects;
use platformd::storage_access::{StorageGrants, with_storage};
use platformd::volume_access::PublicCheck;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const ROLE: &str = "arn:aws:iam::123456789012:role/lake";

/// A workspace whose install keeps its managed files in `s3://lake`. `admin` is the workspace's admin, the others are
/// plain members.
struct World {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    boss: Uuid,
    admin: Uuid,
    maker: Uuid,
    other: Uuid,
}

/// An answer: its status, its `ETag` and its body.
struct Answer {
    status: u16,
    tag: Option<String>,
    body: Value,
}

async fn world() -> Result<World, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let [org, ws, boss, admin, maker, other] = std::array::from_fn(|_| Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(ws.to_string())
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'a', 'a', $2::text, 'local')",
    )
    .bind(org)
    .bind(ws)
    .execute(&mut *tx)
    .await?;
    for (id, name) in [
        (boss, "boss"),
        (admin, "admin"),
        (maker, "maker"),
        (other, "other"),
    ] {
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             VALUES ($1, $2, 'person', $3, $3, $3 || '@example.com', $3 || '@example.com')",
        )
        .bind(org)
        .bind(id)
        .bind(name)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    let mut tx = db.store.workspace(org, ws).await?;
    for id in [boss, admin, maker, other] {
        sqlx::query(
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $3)",
        )
        .bind(org)
        .bind(ws)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(
        "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) VALUES ($1, $2, $3, 'admin', $3)",
    )
    .bind(org)
    .bind(ws)
    .bind(admin)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(World {
        db,
        org,
        ws,
        boss,
        admin,
        maker,
        other,
    })
}

fn code(answer: &Answer) -> (u16, &str) {
    let code = answer.body["error"]["code"].as_str().unwrap_or_default();
    (answer.status, code)
}

impl World {
    fn app(&self, who: Uuid) -> Result<Router, Box<dyn Error>> {
        let mut served = entries();
        served.extend([&grants::GRANTS, &grants::GRANT_ADD, &grants::GRANT_REMOVE]);
        let table = RouteTable::new(served).map_err(|p| format!("{p:?}"))?;
        let store = self.db.store.clone();
        let router = ApiRouter::new(table, Listener::Public)
            .access(Arc::new(PublicCheck::new(&store)))
            .denials(Denials::new(store.clone(), Arc::new(SystemClock)))
            .authenticate(Extension(Caller {
                org_id: self.org,
                principal_id: who,
            }))
            .idempotency(Idempotency::new(store.clone(), Arc::new(SystemClock)));
        let objects = with_storage(with_catalog_objects(GrantRoutes::new(store.clone())));
        let lake = Location::parse("s3://lake")?;
        let storage = Storage::new(store, Arc::new(StorageGrants), Some(lake));
        let router = mount_storage_credentials(mount_grants(router, &objects)?, &storage)?;
        Ok(mount_external_locations(router, &storage)?.finish((), FrameConfig::default())?)
    }

    async fn send(
        &self,
        who: Uuid,
        method: &str,
        path: &str,
        tag: Option<&str>,
        body: Option<Value>,
    ) -> Result<Answer, Box<dyn Error>> {
        let ws = WorkspaceId::from_uuid(self.ws);
        let mut request = Request::builder()
            .method(method)
            .uri(format!("/api/v1/w/{ws}/{path}"));
        if let Some(tag) = tag {
            request = request.header("if-match", tag);
        }
        let body = match body {
            Some(b) => {
                request = request.header("content-type", "application/json");
                Body::from(b.to_string())
            }
            None => Body::empty(),
        };
        let response = self.app(who)?.oneshot(request.body(body)?).await?;
        let status = response.status().as_u16();
        let tag = response
            .headers()
            .get("etag")
            .map(|v| v.to_str().map(str::to_owned))
            .transpose()?;
        let bytes = to_bytes(response.into_body(), 1 << 20).await?;
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        Ok(Answer { status, tag, body })
    }

    async fn get(&self, who: Uuid, path: &str) -> Result<Answer, Box<dyn Error>> {
        self.send(who, "GET", path, None, None).await
    }

    async fn credential(&self, who: Uuid, name: &str) -> Result<Answer, Box<dyn Error>> {
        let body = json!({"name": name, "cloud": "aws", "identity": {"role_arn": ROLE}});
        self.send(who, "POST", "storage-credentials", None, Some(body))
            .await
    }

    async fn location(
        &self,
        who: Uuid,
        name: &str,
        url: &str,
        credential: &str,
    ) -> Result<Answer, Box<dyn Error>> {
        let body = json!({"name": name, "url": url, "credential_id": credential});
        self.send(who, "POST", "external-locations", None, Some(body))
            .await
    }

    /// The path of a new storage credential of `maker`, who may create it.
    async fn made_credential(&self) -> Result<String, Box<dyn Error>> {
        self.grant(
            self.maker,
            "CREATE",
            "storage_credential",
            "workspace",
            self.ws,
        )
        .await?;
        let answer = self.credential(self.maker, "lake").await?;
        assert_eq!(answer.status, 201, "{}", answer.body);
        path_of("storage-credentials", &answer.body)
    }

    /// The paths of a new storage credential of `maker` and of the external location `s3://acme/raw` on it.
    async fn made(&self) -> Result<(String, String), Box<dyn Error>> {
        let credential = self.made_credential().await?;
        let answer = self
            .location(self.maker, "raw", "s3://acme/raw", id_of(&credential)?)
            .await?;
        assert_eq!(answer.status, 201, "{}", answer.body);
        Ok((credential, path_of("external-locations", &answer.body)?))
    }

    /// `who` may create external locations on the credential.
    async fn let_locate(&self, who: Uuid, credential: &str) -> TestResult {
        let id = uuid_of(credential)?;
        self.grant(who, "CREATE", "external_location", "storage_credential", id)
            .await
    }

    /// A catalog of `owner` whose files are at the location.
    async fn catalog_at(&self, location: &str, name: &str, owner: Uuid) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, location_id, owner_id, created_by) \
             VALUES ($1, $2, gen_random_uuid(), $3, $3, 'managed', $4, $5, $5)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(name)
        .bind(uuid_of(location)?)
        .bind(owner)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// `PATCH` with the object's current version.
    async fn patch(&self, who: Uuid, path: &str, body: Value) -> Result<Answer, Box<dyn Error>> {
        let tag = self.get(self.admin, path).await?.tag.ok_or("no ETag")?;
        self.send(who, "PATCH", path, Some(&tag), Some(body)).await
    }

    /// `DELETE` with the object's current version.
    async fn delete(&self, who: Uuid, path: &str) -> Result<Answer, Box<dyn Error>> {
        let tag = self.get(self.admin, path).await?.tag.ok_or("no ETag")?;
        self.send(who, "DELETE", path, Some(&tag), None).await
    }

    async fn grant(&self, to: Uuid, verb: &str, of: &str, on: &str, id: Uuid) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, \
                                 granted_by) \
             VALUES ($1, $2, gen_random_uuid(), $3, $4, $5, $6, $7, $7) ON CONFLICT DO NOTHING",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(on)
        .bind(id.to_string())
        .bind(verb)
        .bind(of)
        .bind(to)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The number that `sql` counts, with `$1` = `text`.
    async fn count(&self, sql: &str, text: &str) -> Result<i64, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let n = sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
            .bind(text)
            .fetch_one(&mut *tx)
            .await?;
        tx.rollback().await?;
        Ok(n)
    }

    /// The audit records of `action`: how each ended, in order.
    async fn outcomes(&self, action: &str) -> Result<Vec<String>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let rows = sqlx::query_scalar(
            "SELECT outcome FROM audit_records WHERE action = $1 ORDER BY at, id",
        )
        .bind(action)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(rows)
    }
}

fn path_of(route: &str, made: &Value) -> Result<String, Box<dyn Error>> {
    Ok(format!("{route}/{}", made["id"].as_str().ok_or("no id")?))
}

fn id_of(path: &str) -> Result<&str, Box<dyn Error>> {
    Ok(path.rsplit('/').next().ok_or("no id")?)
}

fn uuid_of(path: &str) -> Result<Uuid, Box<dyn Error>> {
    let id = id_of(path)?;
    Ok(if path.starts_with("storage") {
        id.parse::<StorageCredentialId>()?.as_uuid()
    } else {
        id.parse::<ExternalLocationId>()?.as_uuid()
    })
}

#[tokio::test]
async fn creating_a_credential_needs_the_right_and_only_its_managers_see_the_role() -> TestResult {
    let w = world().await?;
    let refused = w.credential(w.maker, "lake").await?;
    assert_eq!(code(&refused), (403, "permission_denied"));
    let path = w.made_credential().await?;
    let made = w.get(w.maker, &path).await?;
    assert_eq!(made.body["identity"], json!({"role_arn": ROLE}));
    assert_eq!(made.body["owner"], PersonId::from_uuid(w.maker).to_string());
    assert_eq!(w.credential(w.maker, "LAKE").await?.status, 409);

    // Without a right on it, it is absent; `USE` shows it without the role.
    assert_eq!(w.get(w.other, &path).await?.status, 404);
    let page = w.get(w.other, "storage-credentials").await?;
    assert_eq!((page.status, &page.body["items"]), (200, &json!([])));
    w.grant(w.other, "USE", "", "storage_credential", uuid_of(&path)?)
        .await?;
    let used = w.get(w.other, &path).await?;
    assert_eq!((used.status, &used.body["identity"]), (200, &Value::Null));
    assert!(!used.body.to_string().contains("arn:aws"), "{}", used.body);
    let page = w.get(w.other, "storage-credentials").await?;
    assert_eq!(page.body["items"][0], used.body);
    let refused = w.patch(w.other, &path, json!({"name": "x"})).await?;
    assert_eq!(code(&refused), (403, "permission_denied"));
    assert_eq!(w.delete(w.other, &path).await?.status, 403);
    assert_eq!(
        w.get(w.admin, &path).await?.body["identity"]["role_arn"],
        ROLE
    );
    Ok(())
}

#[tokio::test]
async fn creating_a_location_needs_the_right_on_its_credential() -> TestResult {
    let w = world().await?;
    let path = w.made_credential().await?;
    let credential = id_of(&path)?;
    let absent = StorageCredentialId::from_uuid(Uuid::new_v4()).to_string();

    // A credential that the caller does not see answers as one that does not exist.
    let hidden = w
        .location(w.other, "raw", "s3://acme/raw", credential)
        .await?;
    let missing = w.location(w.other, "raw", "s3://acme/raw", &absent).await?;
    for answer in [&hidden, &missing] {
        assert_eq!(answer.status, 400, "{}", answer.body);
        assert!(answer.body.to_string().contains("credential_id"));
    }
    assert_eq!(
        hidden.body["error"]["message"],
        missing.body["error"]["message"]
    );
    w.grant(w.other, "USE", "", "storage_credential", uuid_of(&path)?)
        .await?;
    let refused = w
        .location(w.other, "raw", "s3://acme/raw", credential)
        .await?;
    assert_eq!(code(&refused), (403, "permission_denied"));

    w.let_locate(w.other, &path).await?;
    let made = w
        .location(w.other, "raw", "s3://acme/raw", credential)
        .await?;
    assert_eq!(made.status, 201, "{}", made.body);
    assert_eq!(made.body["owner"], PersonId::from_uuid(w.other).to_string());
    assert_eq!(made.body["credential_id"], credential);
    let read = w
        .get(w.other, &path_of("external-locations", &made.body)?)
        .await?;
    assert_eq!((read.status, &read.tag), (200, &made.tag));
    assert_eq!(read.body, made.body);
    let again = w
        .location(w.other, "RAW", "s3://acme/else", credential)
        .await?;
    assert_eq!(again.status, 409, "{}", again.body);
    Ok(())
}

#[tokio::test]
async fn a_location_overlaps_no_other_and_not_the_managed_files() -> TestResult {
    let w = world().await?;
    let (path, _) = w.made().await?;
    let credential = id_of(&path)?;
    w.let_locate(w.other, &path).await?;
    for url in ["s3://acme/raw", "s3://acme/raw/eu", "s3://acme"] {
        let mine = w.location(w.maker, "b", url, credential).await?;
        assert_eq!(mine.status, 409, "{url}: {}", mine.body);
        let text = mine.body.to_string();
        assert!(text.contains("KRISHIV_EXTERNAL_LOCATION_OVERLAP"), "{text}");
        assert!(text.contains(r#""external_locations":["raw"]"#), "{text}");
        // One who does not see the other location is told that there is one, not which.
        let theirs = w.location(w.other, "b", url, credential).await?;
        let text = theirs.body.to_string();
        assert_eq!(theirs.status, 409, "{url}: {text}");
        assert!(text.contains(r#""others":true"#), "{text}");
        assert!(!text.contains(r#""raw""#), "{text}");
    }
    for url in ["s3://lake", "s3://lake/x"] {
        let refused = w.location(w.maker, "b", url, credential).await?;
        let text = refused.body.to_string();
        assert!(refused.status >= 400, "{url}: {text}");
        assert!(
            text.contains("KRISHIV_MANAGED_LOCATION_NOT_ALLOWED"),
            "{text}"
        );
    }
    // A name that only starts the same is another folder.
    let beside = w
        .location(w.maker, "b", "s3://acme/raw2", credential)
        .await?;
    assert_eq!(beside.status, 201, "{}", beside.body);
    let beside = path_of("external-locations", &beside.body)?;
    let moved = w
        .patch(w.maker, &beside, json!({"url": "s3://acme/raw/eu"}))
        .await?;
    assert_eq!(moved.status, 409, "{}", moved.body);
    Ok(())
}

#[tokio::test]
async fn two_overlapping_locations_at_the_same_time_make_one() -> TestResult {
    let w = world().await?;
    let path = w.made_credential().await?;
    let credential = id_of(&path)?;
    let (a, b) = tokio::join!(
        w.location(w.maker, "a", "s3://acme/raw", credential),
        w.location(w.maker, "b", "s3://acme/raw/eu", credential),
    );
    let mut statuses = [a?.status, b?.status];
    statuses.sort_unstable();
    assert_eq!(statuses, [201, 409]);
    Ok(())
}

#[tokio::test]
async fn each_caller_sees_the_locations_that_their_grants_allow() -> TestResult {
    let w = world().await?;
    let (credential, path) = w.made().await?;
    assert_eq!(w.get(w.other, &path).await?.status, 404);
    let page = w.get(w.other, "external-locations").await?;
    assert_eq!((page.status, &page.body["items"]), (200, &json!([])));

    // The credential's id shows only to one who sees the credential.
    w.grant(w.other, "USE", "", "external_location", uuid_of(&path)?)
        .await?;
    let used = w.get(w.other, &path).await?;
    assert_eq!(
        (used.status, &used.body["url"]),
        (200, &json!("s3://acme/raw"))
    );
    assert_eq!(used.body["credential_id"], Value::Null);
    let page = w.get(w.other, "external-locations").await?;
    assert_eq!(page.body["items"][0], used.body);
    w.grant(
        w.other,
        "USE",
        "",
        "storage_credential",
        uuid_of(&credential)?,
    )
    .await?;
    let used = w.get(w.other, &path).await?;
    assert_eq!(used.body["credential_id"], id_of(&credential)?);
    let refused = w.patch(w.other, &path, json!({"name": "x"})).await?;
    assert_eq!(code(&refused), (403, "permission_denied"));
    assert_eq!(w.delete(w.other, &path).await?.status, 403);
    Ok(())
}

#[tokio::test]
async fn reaching_other_files_needs_the_right_on_the_credential() -> TestResult {
    let w = world().await?;
    let (credential, path) = w.made().await?;
    w.grant(w.other, "MANAGE", "", "external_location", uuid_of(&path)?)
        .await?;
    // `MANAGE` is enough for a name and for less access.
    for body in [json!({"name": "landing"}), json!({"read_only": true})] {
        let changed = w.patch(w.other, &path, body).await?;
        assert_eq!(changed.status, 200, "{}", changed.body);
    }
    let reaching = [
        json!({"url": "s3://acme/other"}),
        json!({"read_only": false}),
    ];
    for body in &reaching {
        let refused = w.patch(w.other, &path, body.clone()).await?;
        assert_eq!(code(&refused), (403, "permission_denied"), "{body}");
    }
    let kept = w.get(w.maker, &path).await?.body;
    assert_eq!(
        (&kept["url"], &kept["read_only"]),
        (&json!("s3://acme/raw"), &json!(true))
    );
    w.let_locate(w.other, &credential).await?;
    for body in reaching {
        let changed = w.patch(w.other, &path, body.clone()).await?;
        assert_eq!(changed.status, 200, "{body}: {}", changed.body);
    }

    // Another credential needs the right on that one.
    let second = w.credential(w.maker, "second").await?;
    let second = path_of("storage-credentials", &second.body)?;
    let body = json!({"credential_id": id_of(&second)?});
    assert_eq!(w.patch(w.other, &path, body.clone()).await?.status, 400);
    w.grant(w.other, "USE", "", "storage_credential", uuid_of(&second)?)
        .await?;
    assert_eq!(w.patch(w.other, &path, body.clone()).await?.status, 403);
    w.let_locate(w.other, &second).await?;
    let moved = w.patch(w.other, &path, body).await?;
    assert_eq!(moved.status, 200, "{}", moved.body);
    assert_eq!(moved.body["credential_id"], id_of(&second)?);
    Ok(())
}

#[tokio::test]
async fn a_change_is_of_the_version_that_was_read() -> TestResult {
    let w = world().await?;
    let (credential, location) = w.made().await?;
    for path in [&credential, &location] {
        let first = w.get(w.maker, path).await?.tag.ok_or("no ETag")?;
        let name = |name: &str| Some(json!({ "name": name }));
        let changed = w
            .send(w.maker, "PATCH", path, Some(&first), name("a"))
            .await?;
        assert_eq!(changed.status, 200, "{}", changed.body);
        assert_ne!(changed.tag.as_ref(), Some(&first));
        for (method, body) in [("PATCH", name("b")), ("DELETE", None)] {
            let stale = w.send(w.maker, method, path, Some(&first), body).await?;
            assert_eq!(stale.status, 412, "{method} {path}: {}", stale.body);
        }
    }
    Ok(())
}

#[tokio::test]
async fn what_is_in_use_is_not_deleted_or_moved() -> TestResult {
    let w = world().await?;
    let (credential, path) = w.made().await?;
    w.let_locate(w.boss, &credential).await?;
    let hidden = w
        .location(w.boss, "theirs", "s3://boss/x", id_of(&credential)?)
        .await?;
    assert_eq!(hidden.status, 201, "{}", hidden.body);
    let refused = w.delete(w.maker, &credential).await?;
    let text = refused.body.to_string();
    assert_eq!(refused.status, 409, "{text}");
    assert!(text.contains("KRISHIV_OBJECT_IN_USE"), "{text}");
    assert!(text.contains(r#"["raw"]"#), "{text}");
    assert!(text.contains(r#""others":true"#), "{text}");
    assert!(!text.contains("theirs"), "{text}");

    w.catalog_at(&path, "mine", w.maker).await?;
    w.catalog_at(&path, "secretive", w.boss).await?;
    let deleted = w.delete(w.maker, &path).await?;
    let moved = w
        .patch(w.maker, &path, json!({"url": "s3://acme/new"}))
        .await?;
    for refused in [deleted, moved] {
        let text = refused.body.to_string();
        assert_eq!(refused.status, 409, "{text}");
        assert!(text.contains("KRISHIV_OBJECT_IN_USE"), "{text}");
        assert!(text.contains(r#"["mine"]"#), "{text}");
        assert!(text.contains(r#""others":true"#), "{text}");
        assert!(!text.contains("secretive"), "{text}");
    }
    let renamed = w.patch(w.maker, &path, json!({"name": "landing"})).await?;
    assert_eq!(renamed.status, 200, "{}", renamed.body);
    Ok(())
}

#[tokio::test]
async fn a_credential_and_a_location_on_it_at_the_same_time_leave_no_orphan() -> TestResult {
    let w = world().await?;
    let path = w.made_credential().await?;
    let tag = w.get(w.maker, &path).await?.tag.ok_or("no ETag")?;
    let (deleted, made) = tokio::join!(
        w.send(w.maker, "DELETE", &path, Some(&tag), None),
        w.location(w.maker, "raw", "s3://acme/raw", id_of(&path)?),
    );
    let answers = (deleted?.status, made?.status);
    assert!([(204, 400), (409, 201)].contains(&answers), "{answers:?}");
    Ok(())
}

#[tokio::test]
async fn grants_on_them_work_and_go_with_them() -> TestResult {
    let w = world().await?;
    let (credential, location) = w.made().await?;
    // The location first: its credential is in use until it is gone.
    for (kind, path) in [
        ("external_location", &location),
        ("storage_credential", &credential),
    ] {
        let body = json!({
            "object": format!("{kind}/{}", id_of(path)?),
            "verbs": ["USE"],
            "grantee": PersonId::from_uuid(w.other).to_string(),
        });
        let refused = w
            .send(w.other, "POST", "grants", None, Some(body.clone()))
            .await?;
        assert_eq!(refused.status, 404, "{}", refused.body);
        let granted = w.send(w.maker, "POST", "grants", None, Some(body)).await?;
        assert!(granted.status < 300, "{}", granted.body);
        assert_eq!(w.get(w.other, path).await?.status, 200);

        let on = "SELECT count(*) FROM grants WHERE object_id = $1";
        let id = uuid_of(path)?.to_string();
        assert_eq!(w.count(on, &id).await?, 1);
        let deleted = w.delete(w.maker, path).await?;
        assert_eq!((deleted.status, deleted.body), (204, Value::Null));
        assert_eq!(w.count(on, &id).await?, 0);
        assert_eq!(w.get(w.maker, path).await?.status, 404);
        assert_eq!(w.outcomes(&format!("{kind}.delete")).await?, ["allowed"]);
    }
    Ok(())
}

/// A person who leaves hands their storage objects over: `/org/people/{p}/owned` and `:deactivate` read and move the
/// kinds that the catalog registers.
#[tokio::test]
async fn they_move_to_the_new_owner_of_a_persons_objects() -> TestResult {
    let w = world().await?;
    let (credential, location) = w.made().await?;
    let kinds: Vec<_> = krishiv_platform_catalog::OWNED_KINDS
        .iter()
        .filter(|k| ["storage_credentials", "external_locations"].contains(&k.table))
        .copied()
        .collect();
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let held = owned::owned(&mut tx, &kinds, w.org, w.ws, w.maker).await?;
    let found: Vec<_> = held.iter().map(|o| (o.kind.as_str(), o.id)).collect();
    assert_eq!(
        found,
        [
            ("external_location", uuid_of(&location)?),
            ("storage_credential", uuid_of(&credential)?),
        ]
    );
    let moved = owned::reassign(&mut tx, &kinds, w.org, w.ws, w.maker, w.other).await?;
    assert_eq!(moved.len(), 2, "both move: {moved:?}");
    tx.commit().await?;
    for path in [&credential, &location] {
        let seen = w.get(w.other, path).await?;
        assert_eq!(seen.status, 200, "the new owner reads it: {}", seen.body);
        assert_eq!(seen.tag.as_deref(), Some("\"2\""), "a new version");
    }
    Ok(())
}
