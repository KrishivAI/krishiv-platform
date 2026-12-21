// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The governed-tag routes (`/api/v1/w/{ws}/tags`, row ID2-3a) through the frame with `DecisionCheck`, against a
//! test database: who makes, sees, changes and deletes a tag; the records of each change and of each refusal, with
//! the privilege the caller lacked; the `409`s; the list's paging over hidden tags; and a tag as a grant's object.

use std::error::Error;
use std::sync::{Arc, OnceLock};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use krishiv_platform_access::cache::Cache;
use krishiv_platform_access::check::DecisionCheck;
use krishiv_platform_access::decision::Kind;
use krishiv_platform_access::grant_routes::{GrantRoutes, mount_grants};
use krishiv_platform_access::tag_routes::{
    TAG_EXISTS, TAG_VALUE_IN_USE, TagObject, TagRoutes, mount_tags,
};
use krishiv_platform_access::{grants, tags};
use krishiv_platform_api::denials::Denials;
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteTable};
use krishiv_platform_testkit::{ManualClock, TestDb};
use krishiv_platform_types::{PersonId, PlatformId, ServicePrincipalId, TagId, WorkspaceId};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// One minute for every denial of a test, so none splits across two minutes' counters.
fn denial_clock() -> Arc<dyn krishiv_platform_types::clock::Clock> {
    static START: OnceLock<jiff::Timestamp> = OnceLock::new();
    Arc::new(ManualClock::at(*START.get_or_init(jiff::Timestamp::now)))
}

/// One organization and workspace: `admin` (person, role admin), `viewer` (person, member, role viewer), `sp`
/// (service principal, member, no role), `stranger` (person, not a member).
struct World {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    admin: Uuid,
    viewer: Uuid,
    sp: Uuid,
    stranger: Uuid,
}

async fn exec(
    db: &TestDb,
    org: Uuid,
    ws: Option<Uuid>,
    sql: &'static str,
    binds: &[Uuid],
) -> TestResult {
    let mut tx = match ws {
        Some(ws) => db.store.workspace(org, ws).await?,
        None => db.store.organization(org).await?,
    };
    let mut query = sqlx::query(sql);
    for b in binds {
        query = query.bind(*b);
    }
    query.execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

async fn world() -> Result<World, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let (org, ws) = (Uuid::new_v4(), Uuid::new_v4());
    let label = format!("l{}", org.simple());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(&label)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'a', 'a', $3, 'local')",
    )
    .bind(org)
    .bind(ws)
    .bind(&label)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let (admin, viewer, sp, stranger) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    exec(
        &db,
        org,
        None,
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) VALUES \
         ($1, $2, 'person', 'Admin', 'admin', 'admin@example.com', 'admin@example.com'), \
         ($1, $3, 'person', 'Viewer', 'viewer', 'viewer@example.com', 'viewer@example.com'), \
         ($1, $4, 'service', 'Sp', 'sp', NULL, NULL), \
         ($1, $5, 'person', 'Stranger', 'stranger', 'stranger@example.com', 'stranger@example.com')",
        &[org, admin, viewer, sp, stranger],
    )
    .await?;
    exec(
        &db,
        org,
        Some(ws),
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES \
         ($1, $2, $3, $3), ($1, $2, $4, $3), ($1, $2, $5, $3)",
        &[org, ws, admin, viewer, sp],
    )
    .await?;
    exec(
        &db,
        org,
        Some(ws),
        "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) VALUES \
         ($1, $2, $3, 'admin', $3), ($1, $2, $4, 'viewer', $3)",
        &[org, ws, admin, viewer],
    )
    .await?;
    Ok(World {
        db,
        org,
        ws,
        admin,
        viewer,
        sp,
        stranger,
    })
}

/// `(action, outcome, privilege, object_kind)` of a record.
type Record = (String, String, Option<String>, Option<String>);

impl World {
    fn app(&self, who: Uuid) -> Result<Router, Box<dyn Error>> {
        let entries = vec![
            &tags::TAGS,
            &tags::TAG_CREATE,
            &tags::TAG,
            &tags::TAG_UPDATE,
            &tags::TAG_DELETE,
            &grants::GRANTS,
            &grants::GRANT_ADD,
            &grants::GRANT_REMOVE,
        ];
        let table = RouteTable::new(entries).map_err(|p| format!("{p:?}"))?;
        let check = DecisionCheck::new(self.db.store.clone(), Arc::new(Cache::default()));
        let router = ApiRouter::new(table, Listener::Public)
            .access(Arc::new(check))
            .denials(Denials::new(self.db.store.clone(), denial_clock()))
            .authenticate(Extension(Caller {
                org_id: self.org,
                principal_id: who,
            }));
        let grant_routes = GrantRoutes::new(self.db.store.clone())
            .with_clock(denial_clock())
            .with(Kind::Tag, Arc::new(TagObject));
        let router = mount_grants(router, &grant_routes)?;
        let router = mount_tags(
            router,
            &TagRoutes::new(self.db.store.clone()).with_clock(denial_clock()),
        )?;
        Ok(router.finish((), FrameConfig::default())?)
    }

    fn base(&self) -> String {
        format!("/api/v1/w/{}/tags", WorkspaceId::from_uuid(self.ws))
    }

    async fn send(
        &self,
        who: Uuid,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header("user-agent", "tag-routes-test/1");
        let body = match body {
            Some(b) => {
                request = request.header("content-type", "application/json");
                Body::from(b.to_string())
            }
            None => Body::empty(),
        };
        let response = self.app(who)?.oneshot(request.body(body)?).await?;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 20).await?;
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        Ok((status, value))
    }

    async fn create(&self, who: Uuid, body: Value) -> Result<(StatusCode, Value), Box<dyn Error>> {
        self.send(who, "POST", &self.base(), Some(body)).await
    }

    /// Makes a tag as the admin: its wire id.
    async fn made(&self, key: &str, values: &[&str]) -> Result<String, Box<dyn Error>> {
        let (status, answer) = self
            .create(self.admin, json!({"key": key, "allowed_values": values}))
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{answer}");
        Ok(answer["id"].as_str().unwrap_or_default().to_owned())
    }

    async fn one(&self, who: Uuid, tag: &str) -> Result<(StatusCode, Value), Box<dyn Error>> {
        self.send(who, "GET", &format!("{}/{tag}", self.base()), None)
            .await
    }

    async fn patch(
        &self,
        who: Uuid,
        tag: &str,
        body: Value,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        self.send(who, "PATCH", &format!("{}/{tag}", self.base()), Some(body))
            .await
    }

    async fn delete(&self, who: Uuid, tag: &str) -> Result<(StatusCode, Value), Box<dyn Error>> {
        self.send(who, "DELETE", &format!("{}/{tag}", self.base()), None)
            .await
    }

    /// The keys of every page of the list as `who`, `size` a page.
    async fn keys(&self, who: Uuid, size: u32) -> Result<Vec<String>, Box<dyn Error>> {
        let mut keys = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let mut uri = format!("{}?page_size={size}", self.base());
            if let Some(t) = &token {
                uri.push_str(&format!("&page_token={t}"));
            }
            let (status, answer) = self.send(who, "GET", &uri, None).await?;
            assert_eq!(status, StatusCode::OK, "{answer}");
            let items = answer["items"].as_array().cloned().unwrap_or_default();
            assert!(items.len() <= size as usize);
            keys.extend(
                items
                    .iter()
                    .map(|i| i["key"].as_str().unwrap_or_default().to_owned()),
            );
            match answer["next_page_token"].as_str() {
                Some(t) => token = Some(t.to_owned()),
                None => return Ok(keys),
            }
        }
    }

    async fn grant(&self, tag: &str, grantee: &str, verbs: &[&str]) -> TestResult {
        let uri = format!("/api/v1/w/{}/grants", WorkspaceId::from_uuid(self.ws));
        let body = json!({"object": format!("tag/{tag}"), "grantee": grantee, "verbs": verbs});
        let (status, answer) = self.send(self.admin, "POST", &uri, Some(body)).await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
        Ok(())
    }

    async fn records(&self) -> Result<Vec<Record>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let rows = sqlx::query_as(
            "SELECT action, outcome, privilege, object_kind FROM audit_records \
             WHERE action LIKE 'tag.%' ORDER BY at, id",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(rows)
    }

    async fn count(&self, sql: &'static str, tag: Uuid) -> Result<i64, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let n = sqlx::query_scalar(sql)
            .bind(tag)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(n)
    }

    async fn assign(&self, tag: Uuid, value: &str) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO tag_assignments (org_id, workspace_id, id, tag_id, object_type, object_id, value, \
                                          assigned_by) \
             VALUES ($1, $2, gen_random_uuid(), $3, 'table', $4, $5, $6)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(tag)
        .bind(Uuid::new_v4().to_string())
        .bind(value)
        .bind(self.admin)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

fn uuid_of(wire: &str) -> Result<Uuid, Box<dyn Error>> {
    Ok(wire.parse::<TagId>()?.as_uuid())
}

fn class(answer: &Value) -> &str {
    answer["error"]["class"].as_str().unwrap_or_default()
}

fn rec(action: &str, outcome: &str, privilege: Option<&str>, kind: &str) -> Record {
    (
        action.to_owned(),
        outcome.to_owned(),
        privilege.map(str::to_owned),
        Some(kind.to_owned()),
    )
}

#[tokio::test]
async fn an_admin_makes_reads_and_lists_a_tag_owned_by_them() -> TestResult {
    let w = world().await?;
    let (status, made) = w
        .create(
            w.admin,
            json!({"key": "pii", "allowed_values": ["email", "phone"], "description": "Personal data"}),
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let id = made["id"].as_str().unwrap_or_default();
    assert!(id.starts_with("tag_"), "{made}");
    assert_eq!(made["key"], "pii");
    assert_eq!(made["allowed_values"], json!(["email", "phone"]));
    assert_eq!(
        made["owner"]["id"],
        PersonId::from_uuid(w.admin).to_string()
    );
    assert_eq!(made["created_by"]["id"], made["owner"]["id"]);
    let (status, read) = w.one(w.admin, id).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(read, made);
    assert_eq!(w.keys(w.admin, 50).await?, vec!["pii".to_owned()]);
    assert_eq!(
        w.records().await?,
        vec![rec("tag.create", "allowed", None, "tag")]
    );
    Ok(())
}

#[tokio::test]
async fn a_key_in_use_is_409_compared_as_names_are_and_bad_fields_are_400() -> TestResult {
    let w = world().await?;
    w.made("Cost Center", &[]).await?;
    let (status, answer) = w.create(w.admin, json!({"key": "cost center"})).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(class(&answer), TAG_EXISTS);
    for bad in [
        json!({"key": ""}),
        json!({"key": " pii"}),
        json!({"key": "a=b"}),
        json!({"key": "a/b"}),
        json!({"key": "x".repeat(256)}),
        json!({"key": "k", "allowed_values": ["a", "a"]}),
        json!({"key": "k", "allowed_values": [""]}),
        json!({"key": "k", "allowed_values": (0..101).map(|i| i.to_string()).collect::<Vec<_>>()}),
        json!({"key": "k", "description": "d".repeat(2001)}),
    ] {
        let (status, answer) = w.create(w.admin, bad.clone()).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {answer}");
    }
    // The 409 wrote one failed record; the 400s none.
    let outcomes: Vec<String> = w.records().await?.into_iter().map(|r| r.1).collect();
    assert_eq!(outcomes, vec!["allowed".to_owned(), "failed".to_owned()]);
    Ok(())
}

#[tokio::test]
async fn a_member_without_create_tag_is_refused_once_with_the_privilege_and_a_stranger_gets_404()
-> TestResult {
    let w = world().await?;
    let (status, answer) = w.create(w.viewer, json!({"key": "pii"})).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    let (status, _) = w.create(w.stranger, json!({"key": "pii"})).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let records = w.records().await?;
    assert_eq!(
        records.first(),
        Some(&rec(
            "tag.create",
            "denied",
            Some("CREATE TAG"),
            "workspace"
        ))
    );
    // The viewer's refusal is one record, not one from the route and one from the access check.
    assert_eq!(
        records
            .iter()
            .filter(|r| r.2.as_deref() == Some("CREATE TAG"))
            .count(),
        1,
        "{records:?}"
    );
    Ok(())
}

#[tokio::test]
async fn use_shows_a_tag_manage_changes_it_and_others_get_404_or_403() -> TestResult {
    let w = world().await?;
    let tag = w.made("pii", &["email"]).await?;
    let sp_wire = ServicePrincipalId::from_uuid(w.sp).to_string();
    // No grant: the tag is not there for the service principal.
    let (status, _) = w.one(w.sp, &tag).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(w.keys(w.sp, 50).await?.is_empty());
    let (status, _) = w.patch(w.sp, &tag, json!({"description": "x"})).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // USE shows it, and is not MANAGE.
    w.grant(&tag, &sp_wire, &["USE"]).await?;
    let (status, _) = w.one(w.sp, &tag).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(w.keys(w.sp, 50).await?, vec!["pii".to_owned()]);
    let (status, answer) = w.patch(w.sp, &tag, json!({"description": "x"})).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    let (status, _) = w.delete(w.sp, &tag).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // MANAGE changes it.
    w.grant(&tag, &sp_wire, &["MANAGE"]).await?;
    let (status, answer) = w.patch(w.sp, &tag, json!({"description": "x"})).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["description"], "x");
    let records = w.records().await?;
    assert_eq!(
        records,
        vec![
            rec("tag.create", "allowed", None, "tag"),
            // The hidden 404, recorded by the access check.
            rec("tag.update", "denied", Some("MANAGE"), "tag"),
            rec("tag.update", "denied", Some("MANAGE"), "tag"),
            rec("tag.delete", "denied", Some("MANAGE"), "tag"),
            rec("tag.update", "allowed", None, "tag"),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn the_owner_manages_their_tag_without_a_grant() -> TestResult {
    let w = world().await?;
    let tag = w.made("pii", &[]).await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query("UPDATE tags SET owner_id = $1")
        .bind(w.sp)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let (status, answer) = w
        .patch(w.sp, &tag, json!({"allowed_values": ["a"]}))
        .await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let (status, _) = w.delete(w.sp, &tag).await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    Ok(())
}

#[tokio::test]
async fn a_value_in_use_stays_and_a_change_of_nothing_writes_nothing() -> TestResult {
    let w = world().await?;
    let tag = w.made("pii", &["email", "phone"]).await?;
    let id = uuid_of(&tag)?;
    w.assign(id, "email").await?;
    let (status, answer) = w
        .patch(w.admin, &tag, json!({"allowed_values": ["phone"]}))
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(class(&answer), TAG_VALUE_IN_USE);
    let version = "SELECT version FROM tags WHERE id = $1";
    let before = w.count(version, id).await?;
    let (status, _) = w
        .patch(w.admin, &tag, json!({"allowed_values": ["email", "phone"]}))
        .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(w.count(version, id).await?, before);
    let (status, answer) = w
        .patch(w.admin, &tag, json!({"allowed_values": ["email"]}))
        .await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["allowed_values"], json!(["email"]));
    assert_eq!(w.count(version, id).await?, before + 1);
    let outcomes: Vec<(String, String)> =
        w.records().await?.into_iter().map(|r| (r.0, r.1)).collect();
    assert_eq!(
        outcomes,
        vec![
            ("tag.create".to_owned(), "allowed".to_owned()),
            ("tag.update".to_owned(), "failed".to_owned()),
            ("tag.update".to_owned(), "allowed".to_owned()),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn deleting_a_tag_takes_its_assignments_and_grants_and_records_the_counts() -> TestResult {
    let w = world().await?;
    let tag = w.made("pii", &["email"]).await?;
    let id = uuid_of(&tag)?;
    w.assign(id, "email").await?;
    w.grant(
        &tag,
        &ServicePrincipalId::from_uuid(w.sp).to_string(),
        &["USE"],
    )
    .await?;
    let (status, _) = w.delete(w.admin, &tag).await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = w.one(w.admin, &tag).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        w.count("SELECT count(*) FROM tag_assignments WHERE tag_id = $1", id)
            .await?,
        0
    );
    assert_eq!(
        w.count(
            "SELECT count(*) FROM grants WHERE object_type = 'tag' AND object_id = $1::text",
            id
        )
        .await?,
        0
    );
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let details: Value = sqlx::query_scalar(
        "SELECT details FROM audit_records WHERE action = 'tag.delete' AND outcome = 'allowed'",
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    assert_eq!(details["assignments"], "1", "{details}");
    assert_eq!(details["grants"], "1", "{details}");
    Ok(())
}

#[tokio::test]
async fn pages_walk_the_tags_one_sees_with_hidden_ones_between() -> TestResult {
    let w = world().await?;
    let mut seen = Vec::new();
    for (i, key) in ["a", "b", "c", "d", "e", "f", "g"].into_iter().enumerate() {
        let tag = w.made(key, &[]).await?;
        if i % 3 == 0 {
            w.grant(
                &tag,
                &ServicePrincipalId::from_uuid(w.sp).to_string(),
                &["USE"],
            )
            .await?;
            seen.push(key.to_owned());
        }
    }
    let all: Vec<String> = ["a", "b", "c", "d", "e", "f", "g"]
        .map(str::to_owned)
        .to_vec();
    for size in [1, 2, 3, 50] {
        assert_eq!(w.keys(w.admin, size).await?, all, "admin, {size}");
        assert_eq!(w.keys(w.sp, size).await?, seen, "sp, {size}");
    }
    Ok(())
}

#[tokio::test]
async fn an_id_that_is_no_tag_is_404() -> TestResult {
    let w = world().await?;
    for id in ["nope", &TagId::from_uuid(Uuid::new_v4()).to_string()] {
        let (status, _) = w.one(w.admin, id).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{id}");
        let (status, _) = w.delete(w.admin, id).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{id}");
    }
    Ok(())
}
