// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The governed-tag routes (`/api/v1/w/{ws}/tags`, row ID2-3a) through the frame with `DecisionCheck`, against a
//! test database: who makes, sees, changes and deletes a tag; the records of each change and of each refusal, with
//! the privilege the caller lacked; the `409`s; the list's paging over hidden tags; and a tag as a grant's object.
//! Then the assignments (`…/objects/{type}/{id}/tags/{tag}`, `…/tags/{tag}/assignments`) on two fake tables:
//! `WRITE` on the tag and `MANAGE` on the object, the order of their `404`s and `403`s, the values a tag takes, and
//! the list holding only the objects one sees. Last, `READ` on a tag (design/platform-id2-governed-tags.md section 5): it
//! reads the tables that carry the tag, or one value of it, and nothing else. And the tag's policies
//! (`…/tags/{tag}/policies`, section 7 step 3): who makes and sees them, what one may hold, and what they come to
//! for a table that carries the tag.

use std::error::Error;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use krishiv_platform_access::cache::Cache;
use krishiv_platform_access::certification_routes::{CertificationRoutes, mount_certifications};
use krishiv_platform_access::certifications::{self, CERTIFICATION_TAG};
use krishiv_platform_access::check::DecisionCheck;
use krishiv_platform_access::decision::{Kind, Node};
use krishiv_platform_access::explain::mount_explain;
use krishiv_platform_access::grant_read::Named;
use krishiv_platform_access::grant_routes::{
    GrantRoutes, Listed, ListedFuture, ObjectPath, PathFuture, mount_grants, workspace_named,
};
use krishiv_platform_access::policy::dependents::{leaving, placed};
use krishiv_platform_access::policy::{Outcome, Refused, RowColumnPolicy, read};
use krishiv_platform_access::policy_block_routes::{
    AFFECTED_VIEWS, POLICY_BLOCK_RELEASE, POLICY_BLOCKS, PolicyBlockRoutes, mount_policy_blocks,
};
use krishiv_platform_access::policy_routes::{TagPolicyRoutes, mount_tag_policies};
use krishiv_platform_access::purge::purge_grants;
use krishiv_platform_access::tag_assignment_routes::{TagAssignmentRoutes, mount_tag_assignments};
use krishiv_platform_access::tag_routes::{
    TAG_EXISTS, TAG_VALUE_IN_USE, TagObject, TagRoutes, mount_tags,
};
use krishiv_platform_access::{grants, tags};
use krishiv_platform_api::denials::Denials;
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteTable};
use krishiv_platform_store::Store;
use krishiv_platform_testkit::{ManualClock, TestDb};
use krishiv_platform_types::{
    PersonId, PlatformId, ServicePrincipalId, TableId, TagId, TagPolicyId, TeamId, WorkspaceId,
};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// One minute for every denial of a test, so none splits across two minutes' counters.
fn denial_clock() -> Arc<dyn krishiv_platform_types::clock::Clock> {
    static START: OnceLock<jiff::Timestamp> = OnceLock::new();
    Arc::new(ManualClock::at(*START.get_or_init(jiff::Timestamp::now)))
}

/// Two tables, `t1` and `t2`, owned by nobody, named by their uuid.
struct TableObject {
    tables: [Uuid; 2],
}

impl ObjectPath for TableObject {
    fn path<'a>(
        &'a self,
        _store: &'a Store,
        _org: Uuid,
        workspace: Uuid,
        id: &'a str,
    ) -> PathFuture<'a> {
        Box::pin(async move {
            let id = id
                .parse::<TableId>()
                .map(|id| id.as_uuid())
                .ok()
                .or_else(|| id.parse::<Uuid>().ok())
                .filter(|id| self.tables.contains(id));
            Ok(id.map(|id| {
                vec![
                    workspace_named(workspace),
                    Named {
                        node: Node {
                            kind: Kind::Table,
                            id: id.to_string(),
                            owner: None,
                        },
                        wire: id.to_string(),
                    },
                ]
            }))
        })
    }

    fn listed<'a>(
        &'a self,
        store: &'a Store,
        org: Uuid,
        workspace: Uuid,
        ids: &'a [String],
    ) -> ListedFuture<'a> {
        Box::pin(async move {
            let mut out = Vec::with_capacity(ids.len());
            for id in ids {
                let path = self.path(store, org, workspace, id).await?;
                out.push(path.map(|path| Listed {
                    path,
                    name: format!("t{}", 1 + usize::from(self.tables[1].to_string() == *id)),
                }));
            }
            Ok(out)
        })
    }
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
    tables: [Uuid; 2],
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
    // The two tables as rows, in a catalog and schema of their own: a grant locks its object's row.
    let tables = [Uuid::new_v4(), Uuid::new_v4()];
    let (catalog, schema) = (Uuid::new_v4(), Uuid::new_v4());
    exec(
        &db,
        org,
        Some(ws),
        "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
         VALUES ($1, $2, $3, 'c', 'c', 'managed', $4, $4)",
        &[org, ws, catalog, admin],
    )
    .await?;
    exec(
        &db,
        org,
        Some(ws),
        "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
         VALUES ($1, $2, $3, $4, 's', 's', $5, $5)",
        &[org, ws, schema, catalog, admin],
    )
    .await?;
    exec(
        &db,
        org,
        Some(ws),
        "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                              created_by) \
         VALUES ($1, $2, $3, $5, 'table', 'relation', 't1', 't1', $6, $6), \
                ($1, $2, $4, $5, 'table', 'relation', 't2', 't2', $6, $6)",
        &[org, ws, tables[0], tables[1], schema, admin],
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
        tables,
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
            &tags::TAG_ASSIGN,
            &tags::TAG_UNASSIGN,
            &tags::TAG_ASSIGNMENTS,
            &tags::TAG_POLICIES,
            &tags::TAG_POLICY_CREATE,
            &tags::TAG_POLICY_DELETE,
            &AFFECTED_VIEWS,
            &POLICY_BLOCKS,
            &POLICY_BLOCK_RELEASE,
            &grants::GRANTS,
            &grants::GRANT_ADD,
            &grants::GRANT_REMOVE,
            &grants::EXPLAIN,
            &certifications::CERTIFICATION_SET,
            &certifications::CERTIFICATION_REMOVE,
            &certifications::CERTIFICATIONS,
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
            .with(Kind::Tag, Arc::new(TagObject))
            .with(
                Kind::Table,
                Arc::new(TableObject {
                    tables: self.tables,
                }),
            );
        let router = mount_explain(mount_grants(router, &grant_routes)?, &grant_routes)?;
        let tag_routes = TagRoutes::new(self.db.store.clone()).with_clock(denial_clock());
        let router = mount_tags(router, &tag_routes)?;
        let router = mount_tag_policies(router, &TagPolicyRoutes::new(tag_routes.clone()))?;
        let certification_routes =
            CertificationRoutes::new(tag_routes.clone(), grant_routes.clone());
        let router = mount_certifications(router, &certification_routes)?;
        let assignments = TagAssignmentRoutes::new(tag_routes, grant_routes);
        let router = mount_tag_assignments(router, &assignments)?;
        let router = mount_policy_blocks(router, &PolicyBlockRoutes::new(assignments))?;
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
        let (status, _, answer) = self.sent(who, method, uri, None, body).await?;
        Ok((status, answer))
    }

    /// Sends a request about one tag, with `If-Match` when given: the status, the answer's `ETag` and its body.
    async fn tagged(
        &self,
        who: Uuid,
        method: &str,
        tag: &str,
        if_match: Option<&str>,
        body: Option<Value>,
    ) -> Result<(StatusCode, Option<String>, Value), Box<dyn Error>> {
        let uri = format!("{}/{tag}", self.base());
        self.sent(who, method, &uri, if_match, body).await
    }

    async fn sent(
        &self,
        who: Uuid,
        method: &str,
        uri: &str,
        if_match: Option<&str>,
        body: Option<Value>,
    ) -> Result<(StatusCode, Option<String>, Value), Box<dyn Error>> {
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header("user-agent", "tag-routes-test/1");
        if let Some(version) = if_match {
            request = request.header("if-match", version);
        }
        let body = match body {
            Some(b) => {
                request = request.header("content-type", "application/json");
                Body::from(b.to_string())
            }
            None => Body::empty(),
        };
        let response = self.app(who)?.oneshot(request.body(body)?).await?;
        let status = response.status();
        let etag = response.headers().get("etag");
        let etag = etag.map(|v| v.to_str().map(str::to_owned)).transpose()?;
        let bytes = to_bytes(response.into_body(), 1 << 20).await?;
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        Ok((status, etag, value))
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

    /// The keys of every page of the list as `who`, `size` a page, without the reserved tag the list makes.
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
                    .map(|i| i["key"].as_str().unwrap_or_default().to_owned())
                    .filter(|key| key != CERTIFICATION_TAG),
            );
            match answer["next_page_token"].as_str() {
                Some(t) => token = Some(t.to_owned()),
                None => return Ok(keys),
            }
        }
    }

    async fn grant(&self, tag: &str, grantee: &str, verbs: &[&str]) -> TestResult {
        self.grant_on(&format!("tag/{tag}"), grantee, verbs).await
    }

    async fn grant_on(&self, object: &str, grantee: &str, verbs: &[&str]) -> TestResult {
        let uri = format!("/api/v1/w/{}/grants", WorkspaceId::from_uuid(self.ws));
        let body = json!({"object": object, "grantee": grantee, "verbs": verbs});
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

impl World {
    /// `…/objects/{type}/{id}/tags/{tag}`.
    fn on(&self, kind: &str, id: &str, tag: &str) -> String {
        format!(
            "/api/v1/w/{}/objects/{kind}/{id}/tags/{tag}",
            WorkspaceId::from_uuid(self.ws)
        )
    }

    fn table(&self, at: usize) -> String {
        self.tables[at].to_string()
    }

    async fn put(
        &self,
        who: Uuid,
        table: usize,
        tag: &str,
        body: Value,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        self.send(
            who,
            "PUT",
            &self.on("table", &self.table(table), tag),
            Some(body),
        )
        .await
    }

    /// The `(object, column, value)` of every page of the tag's assignments as `who`, `size` a page.
    async fn assigned(
        &self,
        who: Uuid,
        tag: &str,
        size: u32,
    ) -> Result<Vec<(String, Value, Value)>, Box<dyn Error>> {
        let mut out = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let mut uri = format!("{}/{tag}/assignments?page_size={size}", self.base());
            if let Some(t) = &token {
                uri.push_str(&format!("&page_token={t}"));
            }
            let (status, answer) = self.send(who, "GET", &uri, None).await?;
            assert_eq!(status, StatusCode::OK, "{answer}");
            let items = answer["items"].as_array().cloned().unwrap_or_default();
            assert!(items.len() <= size as usize);
            // `truncated` is left out when false.
            assert_eq!(answer.get("truncated"), None, "{answer}");
            out.extend(items.iter().map(|i| {
                (
                    i["object"].as_str().unwrap_or_default().to_owned(),
                    i["column"].clone(),
                    i["value"].clone(),
                )
            }));
            match answer["next_page_token"].as_str() {
                Some(t) => token = Some(t.to_owned()),
                None => return Ok(out),
            }
        }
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
        json!({"key": "k", "description": "a\0b"}),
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
async fn of_two_changes_from_one_read_the_second_is_told() -> TestResult {
    let w = world().await?;
    let tag = w.made("pii", &["email"]).await?;
    let (status, etag, read) = w.tagged(w.admin, "GET", &tag, None, None).await?;
    assert_eq!(status, StatusCode::OK, "{read}");
    assert_eq!(etag.as_deref(), Some("\"1\""));
    assert_eq!(read["version"], 1);
    // The first save moves the version, and answers the new one.
    let first = json!({"allowed_values": ["email", "phone"]});
    let (status, etag, answer) = w
        .tagged(w.admin, "PATCH", &tag, Some("\"1\""), Some(first))
        .await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(etag.as_deref(), Some("\"2\""));
    assert_eq!(answer["version"], 2);
    // The second, from the same read, would drop `phone`.
    let second = json!({"allowed_values": ["email", "address"]});
    let (status, _, answer) = w
        .tagged(w.admin, "PATCH", &tag, Some("\"1\""), Some(second.clone()))
        .await?;
    assert_eq!(status, StatusCode::PRECONDITION_FAILED, "{answer}");
    // A stale change of nothing is stale too.
    let (status, _, answer) = w
        .tagged(w.admin, "PATCH", &tag, Some("\"1\""), Some(json!({})))
        .await?;
    assert_eq!(status, StatusCode::PRECONDITION_FAILED, "{answer}");
    let (_, now) = w.one(w.admin, &tag).await?;
    assert_eq!(now["allowed_values"], json!(["email", "phone"]));
    assert_eq!(now["version"], 2);
    // A change of nothing from the current version keeps it.
    let (status, etag, _) = w
        .tagged(w.admin, "PATCH", &tag, Some("\"2\""), Some(json!({})))
        .await?;
    assert_eq!((status, etag.as_deref()), (StatusCode::OK, Some("\"2\"")));
    // Without `If-Match` the last write wins.
    let (status, etag, answer) = w.tagged(w.admin, "PATCH", &tag, None, Some(second)).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(etag.as_deref(), Some("\"3\""));
    // One who does not see the tag learns nothing of its version.
    let (status, _, answer) = w
        .tagged(w.stranger, "PATCH", &tag, Some("\"1\""), Some(json!({})))
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");
    let outcomes: Vec<(String, String)> =
        w.records().await?.into_iter().map(|r| (r.0, r.1)).collect();
    let update = |outcome: &str| ("tag.update".to_owned(), outcome.to_owned());
    assert_eq!(
        outcomes,
        vec![
            ("tag.create".to_owned(), "allowed".to_owned()),
            update("allowed"),
            update("failed"),
            update("failed"),
            update("allowed"),
            update("denied"),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_tag_with_assignments_of_no_value_takes_no_values() -> TestResult {
    let w = world().await?;
    let tag = w.made("pii", &[]).await?;
    let id = uuid_of(&tag)?;
    w.assign(id, "").await?;
    let (status, answer) = w
        .patch(w.admin, &tag, json!({"allowed_values": ["email"]}))
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(class(&answer), TAG_VALUE_IN_USE);
    assert!(
        answer.to_string().contains("1 assignments have no value"),
        "{answer}"
    );
    // Another change of the tag is free, and so is the first value of a tag that is on nothing.
    let (status, answer) = w.patch(w.admin, &tag, json!({"description": "x"})).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let unused = w.made("cost", &[]).await?;
    let (status, answer) = w
        .patch(w.admin, &unused, json!({"allowed_values": ["a"]}))
        .await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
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
async fn a_delete_from_an_old_read_deletes_nothing() -> TestResult {
    let w = world().await?;
    let tag = w.made("pii", &["email"]).await?;
    let id = uuid_of(&tag)?;
    let more = json!({"allowed_values": ["email", "phone"]});
    let (status, _, answer) = w
        .tagged(w.admin, "PATCH", &tag, Some("\"1\""), Some(more))
        .await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    w.assign(id, "phone").await?;
    // The caller read version 1, before `phone` was allowed and assigned.
    let (status, _, answer) = w
        .tagged(w.admin, "DELETE", &tag, Some("\"1\""), None)
        .await?;
    assert_eq!(status, StatusCode::PRECONDITION_FAILED, "{answer}");
    let (status, now) = w.one(w.admin, &tag).await?;
    assert_eq!(status, StatusCode::OK, "{now}");
    assert_eq!(now["version"], 2);
    let assigned = "SELECT count(*) FROM tag_assignments WHERE tag_id = $1";
    assert_eq!(w.count(assigned, id).await?, 1);
    // One who does not see the tag learns nothing of its version.
    let (status, _, answer) = w
        .tagged(w.stranger, "DELETE", &tag, Some("\"1\""), None)
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");
    let (status, _, answer) = w
        .tagged(w.admin, "DELETE", &tag, Some("\"2\""), None)
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
    assert_eq!(w.count(assigned, id).await?, 0);
    let outcomes: Vec<String> = w
        .records()
        .await?
        .into_iter()
        .filter(|r| r.0 == "tag.delete")
        .map(|r| r.1)
        .collect();
    assert_eq!(outcomes, ["failed", "denied", "allowed"]);
    // The refused delete names the tag and counts nothing: it took nothing along.
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let details: Value = sqlx::query_scalar(
        "SELECT details FROM audit_records WHERE action = 'tag.delete' AND outcome = 'failed'",
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    assert_eq!(details["key"], "pii", "{details}");
    assert_eq!(details.get("assignments"), None, "{details}");
    assert_eq!(details.get("grants"), None, "{details}");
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

#[tokio::test]
async fn an_assignment_is_put_changed_left_and_taken_off_with_one_record_per_change() -> TestResult
{
    let w = world().await?;
    let tag = w.made("pii", &["email", "phone"]).await?;
    let (status, put) = w.put(w.admin, 0, &tag, json!({"value": "email"})).await?;
    assert_eq!(status, StatusCode::OK, "{put}");
    assert!(
        put["id"].as_str().unwrap_or_default().starts_with("tga_"),
        "{put}"
    );
    assert_eq!(put["tag"], tag.as_str());
    assert_eq!(put["key"], "pii");
    assert_eq!(put["object"], format!("table/{}", w.table(0)));
    assert_eq!(put["value"], "email");
    assert_eq!(put["column"], Value::Null);
    assert_eq!(
        put["assigned_by"]["id"],
        PersonId::from_uuid(w.admin).to_string()
    );
    // The same again writes nothing; a new value keeps the id.
    let (status, again) = w.put(w.admin, 0, &tag, json!({"value": "email"})).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again, put);
    let (status, changed) = w.put(w.admin, 0, &tag, json!({"value": "phone"})).await?;
    assert_eq!(status, StatusCode::OK, "{changed}");
    assert_eq!(changed["id"], put["id"]);
    assert_eq!(changed["value"], "phone");
    // A column is an assignment of its own.
    let (status, column) = w
        .put(
            w.admin,
            0,
            &tag,
            json!({"column": "mail", "value": "email"}),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{column}");
    assert_ne!(column["id"], put["id"]);
    assert_eq!(column["column"], "mail");
    let object = format!("table/{}", w.table(0));
    assert_eq!(
        w.assigned(w.admin, &tag, 50).await?,
        vec![
            (object.clone(), Value::Null, json!("phone")),
            (object.clone(), json!("mail"), json!("email")),
        ]
    );
    let uri = format!("{}?column=mail", w.on("table", &w.table(0), &tag));
    let (status, _) = w.send(w.admin, "DELETE", &uri, None).await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    // Nothing left to take off: 404, and no record (an absent row leaves none).
    let (status, _) = w.send(w.admin, "DELETE", &uri, None).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        w.assigned(w.admin, &tag, 50).await?,
        vec![(object, Value::Null, json!("phone"))]
    );
    let outcomes: Vec<(String, String)> =
        w.records().await?.into_iter().map(|r| (r.0, r.1)).collect();
    let pair = |a: &str, o: &str| (a.to_owned(), o.to_owned());
    assert_eq!(
        outcomes,
        vec![
            pair("tag.create", "allowed"),
            pair("tag.assign", "allowed"),
            pair("tag.assign", "allowed"),
            pair("tag.assign", "allowed"),
            pair("tag.unassign", "allowed"),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn assigning_needs_write_on_the_tag_and_manage_on_the_object_in_that_order() -> TestResult {
    let w = world().await?;
    let tag = w.made("pii", &[]).await?;
    let sp = ServicePrincipalId::from_uuid(w.sp).to_string();
    let table = format!("table/{}", w.table(0));
    let put = || w.put(w.sp, 0, &tag, json!({}));
    // Neither seen: the tag's 404.
    let (status, answer) = put().await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");
    // The tag seen, not the table: the table's 404.
    w.grant(&tag, &sp, &["USE"]).await?;
    let (status, answer) = put().await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");
    // Both seen, no WRITE on the tag: 403 naming WRITE.
    w.grant_on(&table, &sp, &["READ"]).await?;
    let (status, answer) = put().await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    // WRITE on the tag, no MANAGE on the table: 403 naming MANAGE.
    w.grant(&tag, &sp, &["WRITE"]).await?;
    let (status, answer) = put().await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    let (status, _) = w
        .send(w.sp, "DELETE", &w.on("table", &w.table(0), &tag), None)
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    w.grant_on(&table, &sp, &["MANAGE"]).await?;
    let (status, answer) = put().await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let denied: Vec<Record> = w
        .records()
        .await?
        .into_iter()
        .filter(|r| r.1 == "denied")
        .collect();
    assert_eq!(
        denied,
        vec![
            rec("tag.assign", "denied", Some("WRITE"), "tag"),
            rec("tag.assign", "denied", Some("MANAGE"), "table"),
            rec("tag.assign", "denied", Some("WRITE"), "tag"),
            rec("tag.assign", "denied", Some("MANAGE"), "table"),
            rec("tag.unassign", "denied", Some("MANAGE"), "table"),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_tag_takes_its_values_on_the_kinds_it_goes_on_and_a_column_only_where_there_are_columns()
-> TestResult {
    let w = world().await?;
    let valued = w.made("pii", &["email"]).await?;
    let bare = w.made("gold", &[]).await?;
    for (tag, body) in [
        (&valued, json!({})),
        (&valued, json!({"value": "phone"})),
        (&bare, json!({"value": "email"})),
        (&bare, json!({"value": "x".repeat(256)})),
        (&bare, json!({"column": ""})),
        (&bare, json!({"column": "a\u{7}b"})),
        (&bare, json!({"column": "c".repeat(256)})),
    ] {
        let (status, answer) = w.put(w.admin, 0, tag, body.clone()).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {answer}");
    }
    let ws = WorkspaceId::from_uuid(w.ws).to_string();
    for (kind, id, body) in [
        ("compute", w.table(0), json!({})),
        ("nonsense", w.table(0), json!({})),
        ("catalog", w.table(0), json!({"column": "c"})),
    ] {
        let (status, answer) = w
            .send(w.admin, "PUT", &w.on(kind, &id, &bare), Some(body))
            .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{kind}: {answer}");
    }
    // A kind with no resolver, an object that is not there, a tag that is not there: 404.
    for uri in [
        w.on("workspace", &ws, &bare),
        w.on("catalog", &w.table(0), &bare),
        w.on("table", &Uuid::new_v4().to_string(), &bare),
        w.on(
            "table",
            &w.table(0),
            &TagId::from_uuid(Uuid::new_v4()).to_string(),
        ),
    ] {
        let (status, answer) = w.send(w.admin, "PUT", &uri, Some(json!({}))).await?;
        assert!(
            matches!(status, StatusCode::NOT_FOUND | StatusCode::BAD_REQUEST),
            "{uri}: {answer}"
        );
    }
    let (status, answer) = w.put(w.admin, 0, &bare, json!({"column": "c"})).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let (status, answer) = w
        .put(w.admin, 0, &valued, json!({"value": "email"}))
        .await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    Ok(())
}

#[tokio::test]
async fn the_list_holds_only_the_objects_one_sees_and_needs_use_on_the_tag() -> TestResult {
    let w = world().await?;
    let tag = w.made("gold", &[]).await?;
    for at in [0, 1] {
        for column in ["a", "b"] {
            let (status, answer) = w.put(w.admin, at, &tag, json!({"column": column})).await?;
            assert_eq!(status, StatusCode::OK, "{answer}");
        }
    }
    let sp = ServicePrincipalId::from_uuid(w.sp).to_string();
    let (status, _) = w
        .send(
            w.sp,
            "GET",
            &format!("{}/{tag}/assignments", w.base()),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    w.grant(&tag, &sp, &["USE"]).await?;
    w.grant_on(&format!("table/{}", w.table(1)), &sp, &["READ"])
        .await?;
    for size in [1, 2, 3, 50] {
        let all = w.assigned(w.admin, &tag, size).await?;
        assert_eq!(all.len(), 4, "{size}");
        let seen = w.assigned(w.sp, &tag, size).await?;
        let second = format!("table/{}", w.table(1));
        assert_eq!(
            seen,
            vec![
                (second.clone(), json!("a"), Value::Null),
                (second, json!("b"), Value::Null),
            ],
            "{size}"
        );
    }
    let (status, page) = w
        .send(
            w.admin,
            "GET",
            &format!("{}/{tag}/assignments", w.base()),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["items"][0]["name"], "t1", "{page}");
    Ok(())
}

/// Governance through a tag (section 5 of the design; steps 3, 4, 6 and 7 of its journey J16).
impl World {
    /// A team with `sp` in it, by its wire id.
    async fn team(&self) -> Result<String, Box<dyn Error>> {
        let team = Uuid::new_v4();
        exec(
            &self.db,
            self.org,
            None,
            "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES ($1, $2, 'team', 'Team', 'team')",
            &[self.org, team],
        )
        .await?;
        exec(
            &self.db,
            self.org,
            None,
            "INSERT INTO team_members (org_id, team_id, principal_id) VALUES ($1, $2, $3)",
            &[self.org, team, self.sp],
        )
        .await?;
        Ok(TeamId::from_uuid(team).to_string())
    }

    /// `access:explain`, asked by `admin`, for `sp` on a table.
    async fn why(&self, table: usize, verb: &str) -> Result<Value, Box<dyn Error>> {
        let uri = format!(
            "/api/v1/w/{}/access:explain",
            WorkspaceId::from_uuid(self.ws)
        );
        let body = json!({
            "principal": ServicePrincipalId::from_uuid(self.sp).to_string(),
            "verb": verb,
            "object": format!("table/{}", self.table(table)),
        });
        let (status, answer) = self.send(self.admin, "POST", &uri, Some(body)).await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
        Ok(answer)
    }

    async fn reads(&self, table: usize) -> Result<bool, Box<dyn Error>> {
        Ok(self.why(table, "READ").await?["allowed"] == json!(true))
    }

    /// The status of a grant (`POST`) or its removal (`DELETE`) by `admin`, and the answer.
    async fn try_grant(
        &self,
        method: &str,
        object: &str,
        grantee: &str,
        verbs: &[&str],
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let uri = format!("/api/v1/w/{}/grants", WorkspaceId::from_uuid(self.ws));
        let body = json!({"object": object, "grantee": grantee, "verbs": verbs});
        self.send(self.admin, method, &uri, Some(body)).await
    }

    /// `(type, sequence)` of the workspace's `tag.*` events, oldest first.
    async fn tag_events(&self) -> Result<Vec<(String, i64)>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let rows = sqlx::query_as(
            "SELECT type, seq FROM outbox WHERE type LIKE 'tag.%' AND subject_type = 'workspace_permissions' \
             ORDER BY insert_order",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(rows)
    }
}

#[tokio::test]
async fn read_on_a_tag_reads_the_tables_that_carry_it_until_it_is_taken_off() -> TestResult {
    let w = world().await?;
    let tag = w.made("pii", &[]).await?;
    let team = w.team().await?;
    w.grant(&tag, &team, &["READ"]).await?;
    assert!(!w.reads(0).await?, "nothing carries the tag yet");
    let (status, answer) = w.put(w.admin, 0, &tag, json!({})).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");

    let why = w.why(0, "READ").await?;
    assert_eq!(why["allowed"], true, "{why}");
    let link = why["chain"]
        .as_array()
        .and_then(|c| c.last())
        .cloned()
        .unwrap_or_default();
    assert_eq!(link["object"], format!("table/{}", w.table(0)), "{why}");
    assert_eq!(link["verb"], "READ", "{why}");
    assert_eq!(link["held_by"], "tag", "{why}");
    assert_eq!(link["tag"], tag.as_str(), "{why}");
    assert_eq!(link["through"], team.as_str(), "{why}");

    // Only the table that carries it, and only `READ`.
    assert!(!w.reads(1).await?);
    for verb in ["WRITE", "MANAGE"] {
        let why = w.why(0, verb).await?;
        assert_eq!(why["allowed"], false, "{verb}: {why}");
    }
    // The other table too, once it carries it.
    let (status, _) = w.put(w.admin, 1, &tag, json!({})).await?;
    assert_eq!(status, StatusCode::OK);
    assert!(w.reads(1).await?);

    let uri = w.on("table", &w.table(0), &tag);
    let (status, _) = w.send(w.admin, "DELETE", &uri, None).await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(!w.reads(0).await?, "the next read is refused");
    assert!(w.reads(1).await?);

    let (status, _) = w.delete(w.admin, &tag).await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(!w.reads(1).await?);

    // Each change told the caches, under a permission version of its own.
    let events = w.tag_events().await?;
    let kinds: Vec<&str> = events.iter().map(|e| e.0.as_str()).collect();
    assert_eq!(
        kinds,
        [
            "tag.assignment_changed",
            "tag.assignment_changed",
            "tag.assignment_changed",
            "tag.deleted"
        ]
    );
    assert!(events.windows(2).all(|e| e[0].1 < e[1].1), "{events:?}");
    Ok(())
}

#[tokio::test]
async fn use_and_manage_on_a_tag_give_nothing_on_what_carries_it() -> TestResult {
    let w = world().await?;
    let tag = w.made("pii", &[]).await?;
    let sp = ServicePrincipalId::from_uuid(w.sp).to_string();
    w.grant(&tag, &sp, &["USE", "MANAGE"]).await?;
    let (status, _) = w.put(w.admin, 0, &tag, json!({})).await?;
    assert_eq!(status, StatusCode::OK);
    for verb in ["READ", "WRITE", "MANAGE"] {
        let why = w.why(0, verb).await?;
        assert_eq!(why["allowed"], false, "{verb}: {why}");
    }
    Ok(())
}

#[tokio::test]
async fn a_tag_on_a_column_does_not_give_the_table() -> TestResult {
    let w = world().await?;
    let tag = w.made("pii", &[]).await?;
    let sp = ServicePrincipalId::from_uuid(w.sp).to_string();
    w.grant(&tag, &sp, &["READ"]).await?;
    let (status, answer) = w.put(w.admin, 0, &tag, json!({"column": "mail"})).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert!(!w.reads(0).await?);
    Ok(())
}

#[tokio::test]
async fn read_on_a_value_reads_the_tables_with_that_value_and_keeps_the_value() -> TestResult {
    let w = world().await?;
    let tag = w.made("pii", &["email", "phone"]).await?;
    let sp = ServicePrincipalId::from_uuid(w.sp).to_string();
    let email = format!("tag/{tag}=email");
    for (table, value) in [(0, "email"), (1, "phone")] {
        let (status, answer) = w.put(w.admin, table, &tag, json!({"value": value})).await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
    }
    // A value takes `READ` only, and must be one the tag takes.
    let (status, answer) = w.try_grant("POST", &email, &sp, &["USE"]).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    for object in [format!("tag/{tag}=fax"), format!("tag/{tag}=")] {
        let (status, answer) = w.try_grant("POST", &object, &sp, &["READ"]).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{object}: {answer}");
    }
    assert!(!w.reads(0).await?);

    w.grant_on(&email, &sp, &["READ"]).await?;
    assert!(w.reads(0).await?);
    assert!(!w.reads(1).await?);

    // While the grant names it, the value stays, even when nothing carries it any more.
    let (status, _) = w.put(w.admin, 0, &tag, json!({"value": "phone"})).await?;
    assert_eq!(status, StatusCode::OK);
    assert!(!w.reads(0).await?, "the table has another value now");
    let only_phone = json!({"allowed_values": ["phone"]});
    let (status, answer) = w.patch(w.admin, &tag, only_phone.clone()).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(class(&answer), TAG_VALUE_IN_USE);
    let (status, answer) = w.try_grant("DELETE", &email, &sp, &["READ"]).await?;
    assert!(status.is_success(), "{answer}");
    let (status, answer) = w.patch(w.admin, &tag, only_phone).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    Ok(())
}

/// A value is stored composed; a grant may name it decomposed.
#[tokio::test]
async fn a_grant_on_a_value_finds_it_composed() -> TestResult {
    let w = world().await?;
    let tag = w.made("place", &["z\u{fc}rich"]).await?;
    let sp = ServicePrincipalId::from_uuid(w.sp).to_string();
    let (status, answer) = w
        .put(w.admin, 0, &tag, json!({"value": "z\u{fc}rich"}))
        .await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let decomposed = format!("tag/{tag}=zu\u{308}rich");
    w.grant_on(&decomposed, &sp, &["READ"]).await?;
    assert!(w.reads(0).await?);
    let (status, answer) = w.try_grant("DELETE", &decomposed, &sp, &["READ"]).await?;
    assert!(status.is_success(), "{answer}");
    assert!(!w.reads(0).await?);
    Ok(())
}

#[tokio::test]
async fn deleting_a_tag_takes_the_grants_on_its_values() -> TestResult {
    let w = world().await?;
    let tag = w.made("pii", &["email"]).await?;
    let sp = ServicePrincipalId::from_uuid(w.sp).to_string();
    w.grant_on(&format!("tag/{tag}=email"), &sp, &["READ"])
        .await?;
    let (status, _) = w.delete(w.admin, &tag).await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let left =
        "SELECT count(*) FROM grants WHERE object_type = 'tag' AND object_id LIKE $1::text || '%'";
    assert_eq!(w.count(left, uuid_of(&tag)?).await?, 0);
    Ok(())
}

#[tokio::test]
async fn the_grants_of_a_table_list_what_its_tags_give() -> TestResult {
    let w = world().await?;
    let tag = w.made("pii", &["email"]).await?;
    let sp = ServicePrincipalId::from_uuid(w.sp).to_string();
    let value = format!("tag/{tag}=email");
    w.grant(&tag, &sp, &["READ"]).await?;
    w.grant_on(&value, &sp, &["READ"]).await?;
    let (status, _) = w.put(w.admin, 0, &tag, json!({"value": "email"})).await?;
    assert_eq!(status, StatusCode::OK);
    let list = |table: usize| {
        format!(
            "/api/v1/w/{}/grants?object=table/{}",
            WorkspaceId::from_uuid(w.ws),
            w.table(table)
        )
    };
    let (status, answer) = w.send(w.admin, "GET", &list(0), None).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let answer = answer.to_string();
    for object in [format!("tag/{tag}"), value] {
        let from = json!({"inherited_from": object}).to_string();
        assert!(answer.contains(&from), "{from}: {answer}");
    }
    let (status, answer) = w.send(w.admin, "GET", &list(1), None).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert!(!answer.to_string().contains(&tag), "{answer}");
    Ok(())
}

#[tokio::test]
async fn a_purged_table_loses_its_tags_and_the_tag_stays() -> TestResult {
    let w = world().await?;
    let tag = w.made("pii", &[]).await?;
    for table in [0, 1] {
        let (status, _) = w.put(w.admin, table, &tag, json!({})).await?;
        assert_eq!(status, StatusCode::OK);
    }
    // A value only the purged table uses.
    let valued = w.made("class", &["email", "phone"]).await?;
    let (status, _) = w
        .put(w.admin, 0, &valued, json!({"value": "phone"}))
        .await?;
    assert_eq!(status, StatusCode::OK);
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    purge_grants(&mut tx, w.org, w.ws, w.tables[0]).await?;
    tx.commit().await?;
    let narrower = json!({"allowed_values": ["email"]});
    let (status, answer) = w.patch(w.admin, &valued, narrower).await?;
    assert_eq!(
        status,
        StatusCode::OK,
        "a purged table's value is free: {answer}"
    );
    let left = w.assigned(w.admin, &tag, 10).await?;
    let objects: Vec<&str> = left.iter().map(|a| a.0.as_str()).collect();
    assert_eq!(objects, [format!("table/{}", w.table(1))]);
    Ok(())
}

/// Waits until a connection of this database waits for a lock.
async fn blocked_writer(w: &World) -> TestResult {
    let mut admin = w.db.connect_admin().await?;
    for _ in 0..500 {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .fetch_one(&mut admin)
        .await?;
        if waiting > 0 {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Err("no writer waited for a lock".into())
}

/// The table was resolved, then a purge holding its row commits: the assignment waits for it and writes nothing.
#[tokio::test]
async fn an_assignment_waits_for_a_purge_of_its_table_and_is_then_404() -> TestResult {
    let w = world().await?;
    let tag = w.made("pii", &[]).await?;
    let mut purging = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query("SELECT id FROM objects WHERE id = $1 FOR UPDATE")
        .bind(w.tables[0])
        .execute(&mut *purging)
        .await?;
    let purge = async {
        blocked_writer(&w).await?;
        purge_grants(&mut purging, w.org, w.ws, w.tables[0]).await?;
        sqlx::query("DELETE FROM objects WHERE id = $1")
            .bind(w.tables[0])
            .execute(&mut *purging)
            .await?;
        purging.commit().await?;
        TestResult::Ok(())
    };
    let (put, purged) = tokio::join!(w.put(w.admin, 0, &tag, json!({})), purge);
    purged?;
    let (status, answer) = put?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");
    let rows = w
        .count(
            "SELECT count(*) FROM tag_assignments WHERE tag_id = $1",
            uuid_of(&tag)?,
        )
        .await?;
    assert_eq!(rows, 0);
    Ok(())
}

/// A purge deletes a table's tags without the tag's lock, so it can deadlock with the tag's `DELETE`: the `DELETE` then
/// changes nothing and says to send it again.
#[tokio::test]
async fn deleting_a_tag_in_a_deadlock_with_a_purge_is_503_and_can_be_sent_again() -> TestResult {
    let w = world().await?;
    let tag = w.made("pii", &[]).await?;
    let (status, _) = w.put(w.admin, 0, &tag, json!({})).await?;
    assert_eq!(status, StatusCode::OK);
    let id = uuid_of(&tag)?;
    let mut purging = w.db.store.workspace(w.org, w.ws).await?;
    purge_grants(&mut purging, w.org, w.ws, w.tables[0]).await?;
    let purge = async {
        blocked_writer(&w).await?;
        // The tag's `DELETE` waits for the assignment above and holds the tag: this closes the circle.
        sqlx::query("SELECT id FROM tags WHERE id = $1 FOR UPDATE")
            .bind(id)
            .execute(&mut *purging)
            .await?;
        purging.commit().await?;
        TestResult::Ok(())
    };
    let (deleted, purged) = tokio::join!(w.delete(w.admin, &tag), purge);
    purged?;
    let (status, answer) = deleted?;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{answer}");
    let (status, answer) = w.one(w.admin, &tag).await?;
    assert_eq!(status, StatusCode::OK, "nothing was changed: {answer}");
    let (status, answer) = w.delete(w.admin, &tag).await?;
    assert!(status.is_success(), "{answer}");
    Ok(())
}

/// A table in the trash since it was resolved takes no tag.
#[tokio::test]
async fn an_assignment_on_a_dropped_table_is_404() -> TestResult {
    let w = world().await?;
    let tag = w.made("pii", &[]).await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query("UPDATE objects SET deleted_at = now(), purge_after = now() + interval '7 days' WHERE id = $1")
        .bind(w.tables[0])
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let (status, answer) = w.put(w.admin, 0, &tag, json!({})).await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");
    Ok(())
}

/// A value is counted as it is stored: composed.
#[tokio::test]
async fn a_values_length_is_counted_composed() -> TestResult {
    let w = world().await?;
    let stored = "\u{e9}".repeat(200);
    let tag = w.made("class", &[&stored]).await?;
    let sent = "e\u{301}".repeat(200);
    let (status, answer) = w.put(w.admin, 0, &tag, json!({"value": sent})).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["value"], json!(stored));
    let long = "\u{e9}".repeat(256);
    let (status, _) = w.put(w.admin, 0, &tag, json!({"value": long})).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    Ok(())
}

/// The rows of a query on `audit_records` or `outbox`, as text.
async fn texts(w: &World, sql: &'static str) -> Result<Vec<String>, Box<dyn Error>> {
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let rows = sqlx::query_scalar(sql).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(rows)
}

impl World {
    async fn add_policy(
        &self,
        who: Uuid,
        tag: &str,
        body: Value,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let uri = format!("{}/{tag}/policies", self.base());
        self.send(who, "POST", &uri, Some(body)).await
    }

    /// Adds a policy as the admin: its id.
    async fn policy(&self, tag: &str, body: Value) -> Result<Uuid, Box<dyn Error>> {
        let (status, made) = self.add_policy(self.admin, tag, body).await?;
        assert_eq!(status, StatusCode::CREATED, "{made}");
        let id = made["id"].as_str().unwrap_or_default();
        Ok(id.parse::<TagPolicyId>()?.as_uuid())
    }

    async fn drop_policy(
        &self,
        who: Uuid,
        tag: &str,
        policy: Uuid,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let id = TagPolicyId::from_uuid(policy);
        let uri = format!("{}/{tag}/policies/{id}", self.base());
        self.send(who, "DELETE", &uri, None).await
    }

    async fn policies(&self, who: Uuid, tag: &str) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let uri = format!("{}/{tag}/policies", self.base());
        self.send(who, "GET", &uri, None).await
    }

    /// What `who`'s read of a table comes to, with the ids of the policies that apply.
    async fn outcome(
        &self,
        who: Uuid,
        table: usize,
    ) -> Result<(Outcome, Vec<Uuid>), Box<dyn Error>> {
        self.outcome_of(who, self.tables[table]).await
    }

    /// As [`Self::outcome`], for the table with the id `table`.
    async fn outcome_of(
        &self,
        who: Uuid,
        table: Uuid,
    ) -> Result<(Outcome, Vec<Uuid>), Box<dyn Error>> {
        let node = |kind, id| Node {
            kind,
            id,
            owner: None,
        };
        let path = [
            node(Kind::Workspace, self.ws.to_string()),
            node(Kind::Table, table.to_string()),
        ];
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let outcome = read::decide(&mut tx, self.ws, who, &path).await?;
        let applied = read::applied(&mut tx, self.ws, who, &path).await?;
        tx.commit().await?;
        Ok((outcome, applied))
    }

    /// The policies on `table`, whoever is excepted.
    async fn reaching(&self, table: usize) -> Result<Vec<Uuid>, Box<dyn Error>> {
        let path = [Node {
            kind: Kind::Table,
            id: self.table(table),
            owner: None,
        }];
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        Ok(read::reaching(&mut tx, self.ws, &path).await?)
    }

    async fn tag_table(&self, table: usize, tag: &str, body: Value) -> TestResult {
        let (status, answer) = self.put(self.admin, table, tag, body).await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
        Ok(())
    }
}

#[tokio::test]
async fn a_policy_is_made_listed_and_deleted_by_who_manages_the_tag() -> TestResult {
    let w = world().await?;
    let tag = w.made("pii", &["email"]).await?;
    let sp = ServicePrincipalId::from_uuid(w.sp).to_string();
    let team = w.team().await?;
    let mask = json!({"value": "email", "kind": "mask", "expression": "sha2(pii, 256)", "except_teams": [team]});
    // Hidden, then seen, then managed.
    let (status, _) = w.add_policy(w.sp, &tag, mask.clone()).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(w.policies(w.sp, &tag).await?.0, StatusCode::NOT_FOUND);
    w.grant(&tag, &sp, &["USE"]).await?;
    assert_eq!(w.policies(w.sp, &tag).await?.0, StatusCode::OK);
    let (status, answer) = w.add_policy(w.sp, &tag, mask.clone()).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    let (status, made) = w.add_policy(w.admin, &tag, mask).await?;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    assert_eq!(made["tag"], json!(tag), "{made}");
    assert_eq!(made["key"], "pii");
    assert_eq!(made["value"], "email");
    assert_eq!(made["kind"], "mask");
    assert_eq!(made["expression"], "sha2(pii, 256)");
    assert_eq!(made["except_teams"][0]["id"], json!(team), "{made}");
    let id = made["id"]
        .as_str()
        .unwrap_or_default()
        .parse::<TagPolicyId>()?
        .as_uuid();
    let (_, list) = w.policies(w.sp, &tag).await?;
    assert_eq!(list["items"], json!([made]), "{list}");
    let (status, _) = w.drop_policy(w.sp, &tag, id).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // Another tag's path does not reach it.
    let other = w.made("region", &[]).await?;
    let (status, _) = w.drop_policy(w.admin, &other, id).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    w.grant(&tag, &sp, &["MANAGE"]).await?;
    let (status, answer) = w.drop_policy(w.sp, &tag, id).await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
    let (status, _) = w.drop_policy(w.sp, &tag, id).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(w.policies(w.sp, &tag).await?.1["items"], json!([]));

    let allowed = texts(
        &w,
        "SELECT action || ' ' || object_kind || ' ' || coalesce(details->>'expression', '-') \
         FROM audit_records WHERE action LIKE 'policy.%' AND outcome = 'allowed' ORDER BY at, id",
    )
    .await?;
    assert_eq!(
        allowed,
        ["policy.create tag sha2(pii, 256)", "policy.delete tag -"]
    );
    let events = texts(
        &w,
        "SELECT type || ' ' || (data->>'policy_id') FROM outbox WHERE type LIKE 'policy.%' ORDER BY insert_order",
    )
    .await?;
    let id = TagPolicyId::from_uuid(id);
    assert_eq!(
        events,
        [
            format!("policy.created {id}"),
            format!("policy.deleted {id}")
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_policy_that_is_not_good_is_400_and_leaves_nothing() -> TestResult {
    let w = world().await?;
    let tag = w.made("pii", &["email"]).await?;
    let nobody = TeamId::from_uuid(Uuid::new_v4()).to_string();
    for (body, field) in [
        (
            json!({"value": "phone", "kind": "mask", "expression": "NULL"}),
            "value",
        ),
        (
            json!({"kind": "mask", "expression": "(SELECT 1)"}),
            "expression",
        ),
        (
            json!({"kind": "row_filter", "expression": ""}),
            "expression",
        ),
        (
            json!({"kind": "mask", "expression": "NULL", "except_teams": [nobody]}),
            "except_teams",
        ),
        (
            json!({"kind": "mask", "expression": "NULL", "except_teams": ["Team"]}),
            "except_teams",
        ),
    ] {
        let (status, answer) = w.add_policy(w.admin, &tag, body.clone()).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {answer}");
        assert!(answer.to_string().contains(field), "{body}: {answer}");
    }
    let n = w
        .count(
            "SELECT count(*) FROM tag_policies WHERE tag_id = $1",
            uuid_of(&tag)?,
        )
        .await?;
    assert_eq!(n, 0);
    Ok(())
}

#[tokio::test]
async fn a_tag_holds_100_policies() -> TestResult {
    let w = world().await?;
    let tag = w.made("pii", &[]).await?;
    w.count(
        "WITH made AS (INSERT INTO tag_policies (org_id, workspace_id, id, tag_id, kind, expression, created_by) \
                       SELECT org_id, workspace_id, gen_random_uuid(), id, 'mask', 'NULL', owner_id \
                       FROM tags, generate_series(1, 99) WHERE id = $1 RETURNING 1) SELECT count(*) FROM made",
        uuid_of(&tag)?,
    )
    .await?;
    let mask = json!({"kind": "mask", "expression": "NULL"});
    w.policy(&tag, mask.clone()).await?;
    let (status, answer) = w.add_policy(w.admin, &tag, mask).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    Ok(())
}

#[tokio::test]
async fn a_value_a_policy_names_stays_and_deleting_the_tag_counts_its_policies() -> TestResult {
    let w = world().await?;
    let tag = w.made("pii", &["email", "phone"]).await?;
    let mask = json!({"value": "email", "kind": "mask", "expression": "NULL"});
    w.policy(&tag, mask).await?;
    let (status, answer) = w
        .patch(w.admin, &tag, json!({"allowed_values": ["phone"]}))
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(class(&answer), TAG_VALUE_IN_USE);
    let (status, answer) = w
        .patch(w.admin, &tag, json!({"allowed_values": ["email"]}))
        .await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(w.delete(w.admin, &tag).await?.0, StatusCode::NO_CONTENT);
    let counted = texts(
        &w,
        "SELECT details->>'policies' FROM audit_records WHERE action = 'tag.delete' AND outcome = 'allowed'",
    )
    .await?;
    assert_eq!(counted, ["1"]);
    let n = w
        .count(
            "SELECT count(*) FROM tag_policies WHERE tag_id = $1",
            uuid_of(&tag)?,
        )
        .await?;
    assert_eq!(n, 0);
    Ok(())
}

/// A row filter comes with a tag on the table, a mask with a tag on a column, each for its value; a team the policy
/// leaves out reads the table as it is, and an admin does not.
#[tokio::test]
async fn a_tags_policies_apply_to_what_carries_it_but_not_to_the_teams_left_out() -> TestResult {
    let w = world().await?;
    let team = w.team().await?;
    let region = w.made("region", &["eu", "us"]).await?;
    let filter = json!({"value": "eu", "kind": "row_filter", "expression": "region = 'eu'", "except_teams": [team]});
    let filter = w.policy(&region, filter).await?;
    assert_eq!(w.outcome(w.admin, 0).await?, (Outcome::Allow, vec![]));
    w.tag_table(0, &region, json!({"value": "eu"})).await?;
    w.tag_table(1, &region, json!({"value": "us"})).await?;
    let (outcome, applied) = w.outcome(w.admin, 0).await?;
    assert_eq!(applied, [filter]);
    let Outcome::AllowWith(RowColumnPolicy {
        row_filter: Some(sql),
        column_masks,
    }) = outcome
    else {
        return Err(format!("{outcome:?}").into());
    };
    assert!(sql.contains("region = 'eu'"), "{sql}");
    assert!(column_masks.is_empty());
    assert_eq!(w.outcome(w.sp, 0).await?, (Outcome::Allow, vec![]));
    assert_eq!(w.outcome(w.admin, 1).await?, (Outcome::Allow, vec![]));
    // The policy is on the table for a copy of it, whoever is excepted.
    assert_eq!(w.reaching(0).await?, [filter]);
    assert!(w.reaching(1).await?.is_empty());

    // Two masks on one column refuse the read, and both are named.
    let pii = w.made("pii", &[]).await?;
    let mask = json!({"kind": "mask", "expression": "NULL"});
    let first = w.policy(&pii, mask.clone()).await?;
    w.tag_table(1, &pii, json!({"column": "mail"})).await?;
    let (outcome, applied) = w.outcome(w.sp, 1).await?;
    assert_eq!(applied, [first]);
    let Outcome::AllowWith(with) = outcome else {
        return Err(format!("{outcome:?}").into());
    };
    assert_eq!(with.row_filter, None);
    assert_eq!(with.column_masks.keys().collect::<Vec<_>>(), ["mail"]);
    let mut both = vec![first, w.policy(&pii, mask).await?];
    both.sort();
    let refused = Refused::TwoMasks {
        column: "mail".to_owned(),
        policies: both.clone(),
    };
    assert_eq!(
        w.outcome(w.sp, 1).await?,
        (Outcome::Deny(refused), both.clone())
    );
    // A policy's end is seen at once.
    assert_eq!(
        w.drop_policy(w.admin, &pii, both[0]).await?.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(w.outcome(w.sp, 1).await?.1, [both[1]]);
    Ok(())
}

impl World {
    fn certification(&self, table: usize) -> String {
        format!(
            "/api/v1/w/{}/objects/table/{}/certification",
            WorkspaceId::from_uuid(self.ws),
            self.table(table)
        )
    }

    async fn certify(
        &self,
        who: Uuid,
        table: usize,
        body: Value,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        self.send(who, "PUT", &self.certification(table), Some(body))
            .await
    }

    async fn uncertify(
        &self,
        who: Uuid,
        table: usize,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        self.send(who, "DELETE", &self.certification(table), None)
            .await
    }

    /// The items of the certification list as `who`.
    async fn certified(&self, who: Uuid, query: &str) -> Result<Vec<Value>, Box<dyn Error>> {
        let ws = WorkspaceId::from_uuid(self.ws);
        let uri = format!("/api/v1/w/{ws}/certifications{query}");
        let (status, answer) = self.send(who, "GET", &uri, None).await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
        Ok(answer["items"].as_array().cloned().unwrap_or_default())
    }

    /// The reserved tag's wire id, as the admin's list shows it.
    async fn certification_tag(&self) -> Result<String, Box<dyn Error>> {
        let (status, answer) = self.send(self.admin, "GET", &self.base(), None).await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
        let id = answer["items"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|i| i["key"] == CERTIFICATION_TAG)
            .and_then(|i| i["id"].as_str());
        Ok(id.ok_or("no reserved tag")?.to_owned())
    }

    async fn certification_records(&self) -> Result<Vec<Record>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let rows = sqlx::query_as(
            "SELECT action, outcome, privilege, object_kind FROM audit_records \
             WHERE action LIKE 'certification.%' ORDER BY at, id",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(rows)
    }
}

fn mark(status: &str, note: &str) -> Value {
    json!({"status": status, "note": note})
}

#[tokio::test]
async fn a_person_certifies_marks_again_and_takes_the_mark_off() -> TestResult {
    let w = world().await?;
    assert_eq!(w.uncertify(w.admin, 0).await?.0, StatusCode::NOT_FOUND);
    let (status, made) = w.certify(w.admin, 0, mark("certified", "checked")).await?;
    assert_eq!(status, StatusCode::OK, "{made}");
    assert_eq!(made["object"], format!("table/{}", w.table(0)));
    assert_eq!(made["status"], "certified");
    // The same mark again changes nothing.
    let (status, again) = w.certify(w.admin, 0, mark("certified", "checked")).await?;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["certified_at"], made["certified_at"]);
    let replaced = json!({"status": "deprecated", "note": "old",
                          "replacement": format!("table/{}", w.table(1))});
    let (status, marked) = w.certify(w.admin, 0, replaced).await?;
    assert_eq!(status, StatusCode::OK, "{marked}");
    let listed = w.certified(w.admin, "?status=deprecated").await?;
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0]["name"], "t1");
    assert_eq!(listed[0]["replacement"], format!("table/{}", w.table(1)));
    assert!(w.certified(w.admin, "?status=certified").await?.is_empty());
    assert_eq!(w.uncertify(w.admin, 0).await?.0, StatusCode::NO_CONTENT);
    assert!(w.certified(w.admin, "").await?.is_empty());
    assert_eq!(
        w.certification_records().await?,
        vec![
            rec("certification.set", "allowed", None, "table"),
            rec("certification.set", "allowed", None, "table"),
            rec("certification.remove", "allowed", None, "table"),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_bad_note_kind_or_replacement_is_400() -> TestResult {
    let w = world().await?;
    let itself = format!("table/{}", w.table(0));
    let gone = format!("table/{}", Uuid::new_v4());
    for body in [
        mark("certified", ""),
        mark("certified", &"n".repeat(2001)),
        mark("certified", "a\u{7}b"),
        mark("checked", "n"),
        json!({"status": "deprecated", "note": "n", "replacement": itself}),
        json!({"status": "deprecated", "note": "n", "replacement": gone}),
        json!({"status": "deprecated", "note": "n", "replacement": "catalog/c"}),
    ] {
        let (status, answer) = w.certify(w.admin, 0, body.clone()).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {answer}");
    }
    let longest = mark("certified", &"n".repeat(2000));
    assert_eq!(w.certify(w.admin, 0, longest).await?.0, StatusCode::OK);
    Ok(())
}

#[tokio::test]
async fn certifying_needs_a_person_who_reads_the_object_and_writes_the_tag() -> TestResult {
    let w = world().await?;
    let tag = w.certification_tag().await?;
    let table = format!("table/{}", w.table(0));
    let viewer = PersonId::from_uuid(w.viewer).to_string();
    let sp = ServicePrincipalId::from_uuid(w.sp).to_string();
    // The table unseen: 404, whoever asks.
    let (status, answer) = w.certify(w.sp, 0, mark("certified", "n")).await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");
    w.grant_on(&table, &viewer, &["READ"]).await?;
    w.grant_on(&table, &sp, &["READ"]).await?;
    let (status, answer) = w.certify(w.viewer, 0, mark("certified", "n")).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    // A service principal is refused whatever it holds.
    w.grant(&tag, &sp, &["WRITE"]).await?;
    let (status, answer) = w.certify(w.sp, 0, mark("certified", "n")).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    assert_eq!(class(&answer), "KRISHIV_CERTIFY_PERSON_REQUIRED");
    assert_eq!(w.uncertify(w.sp, 0).await?.0, StatusCode::FORBIDDEN);
    w.grant(&tag, &viewer, &["WRITE"]).await?;
    let (status, answer) = w.certify(w.viewer, 0, mark("certified", "n")).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    Ok(())
}

#[tokio::test]
async fn the_list_holds_what_one_sees_and_leaves_out_a_hidden_replacement() -> TestResult {
    let w = world().await?;
    let body = json!({"status": "deprecated", "note": "old",
                      "replacement": format!("table/{}", w.table(1))});
    assert_eq!(w.certify(w.admin, 0, body).await?.0, StatusCode::OK);
    assert_eq!(
        w.certify(w.admin, 1, mark("certified", "n")).await?.0,
        StatusCode::OK
    );
    assert!(w.certified(w.sp, "").await?.is_empty());
    let sp = ServicePrincipalId::from_uuid(w.sp).to_string();
    w.grant_on(&format!("table/{}", w.table(0)), &sp, &["READ"])
        .await?;
    let seen = w.certified(w.sp, "").await?;
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0].get("replacement"), None, "{seen:?}");
    assert_eq!(w.certified(w.admin, "?page_size=1").await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_new_owner_marks_the_table_changed_and_a_purge_takes_the_mark() -> TestResult {
    let w = world().await?;
    for table in [0, 1] {
        let (status, answer) = w.certify(w.admin, table, mark("certified", "n")).await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
    }
    exec(
        &w.db,
        w.org,
        Some(w.ws),
        "UPDATE objects SET owner_id = $1 WHERE id = $2",
        &[w.viewer, w.tables[0]],
    )
    .await?;
    let changed = w.certified(w.admin, "?changed=true").await?;
    assert_eq!(changed.len(), 1, "{changed:?}");
    assert_eq!(changed[0]["object"], format!("table/{}", w.table(0)));
    // Certifying again clears it.
    let (status, answer) = w.certify(w.admin, 0, mark("certified", "n")).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert!(w.certified(w.admin, "?changed=true").await?.is_empty());
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    purge_grants(&mut tx, w.org, w.ws, w.tables[0]).await?;
    tx.commit().await?;
    let left = w.certified(w.admin, "").await?;
    assert_eq!(left.len(), 1, "{left:?}");
    assert_eq!(left[0]["object"], format!("table/{}", w.table(1)));
    Ok(())
}

#[tokio::test]
async fn the_reserved_tag_is_not_made_changed_assigned_or_given_a_policy() -> TestResult {
    let w = world().await?;
    let tag = w.certification_tag().await?;
    let (status, answer) = w.create(w.admin, json!({"key": "Krishiv.mine"})).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    for (status, answer) in [
        w.patch(w.admin, &tag, json!({"description": "x"})).await?,
        w.delete(w.admin, &tag).await?,
        w.put(w.admin, 0, &tag, json!({})).await?,
        w.add_policy(
            w.admin,
            &tag,
            json!({"value": "email", "kind": "mask", "expression": "sha2(pii, 256)", "except_teams": []}),
        )
        .await?,
    ] {
        assert_eq!(status, StatusCode::CONFLICT, "{answer}");
        assert_eq!(class(&answer), "KRISHIV_TAG_RESERVED");
    }
    Ok(())
}

/// What a dataset reads in a test.
enum From<'a> {
    /// A table of the world.
    Table(usize),
    /// A folder.
    Path(&'a str),
    /// A table by its id.
    Id(Uuid),
}

impl World {
    /// A pipeline with one dataset that reads `from` and fills the table `into`; `retired` when it no longer reads it.
    /// The dataset's id.
    async fn dataset(
        &self,
        from: From<'_>,
        into: Option<Uuid>,
        retired: bool,
    ) -> Result<Uuid, Box<dyn Error>> {
        let (pipeline, dataset) = (Uuid::now_v7(), Uuid::now_v7());
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "WITH p AS (INSERT INTO pipelines (org_id, workspace_id, id, name, name_key, owner_principal, storage_uri, \
                                               current_version_id, created_by, sources_complete) \
                        VALUES ($1, $2, $3, $3::text, $3::text, $4, 's3://b/p/' || $3::text, $3, $4, true) \
                        RETURNING id) \
             INSERT INTO pipeline_versions (org_id, workspace_id, id, pipeline_id, number, files, source, created_by) \
             SELECT $1, $2, id, id, 1, '[]', 'api', $4 FROM p",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(pipeline)
        .bind(self.admin)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO pipeline_datasets (org_id, workspace_id, id, pipeline_id, name, kind, table_id) \
             VALUES ($1, $2, $3, $4, 'd', 'materialized_view', $5)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(dataset)
        .bind(pipeline)
        .bind(into)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        self.source(pipeline, dataset, from, into, retired).await?;
        Ok(dataset)
    }

    /// Says that `dataset` reads `from`, without a row of the dataset itself.
    async fn source(
        &self,
        pipeline: Uuid,
        dataset: Uuid,
        from: From<'_>,
        into: Option<Uuid>,
        retired: bool,
    ) -> TestResult {
        let (table, path) = match from {
            From::Table(at) => (Some(self.tables[at]), None),
            From::Id(id) => (Some(id), None),
            From::Path(path) => (None, Some(path)),
        };
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO dataset_sources (org_id, workspace_id, id, pipeline_id, dataset_id, dataset_name, \
                                          target_table_id, source_table_id, source_name, source_path, version, \
                                          retired_at) \
             VALUES ($1, $2, gen_random_uuid(), $3, $4, 'd', $5, $6, 's', $7, 1, CASE WHEN $8 THEN now() END)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(pipeline)
        .bind(dataset)
        .bind(into)
        .bind(table)
        .bind(path)
        .bind(retired)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The open blocks, `(dataset, policy, source)`, in order.
    async fn blocks(&self) -> Result<Vec<(Uuid, Uuid, Uuid)>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let rows = sqlx::query_as(
            "SELECT d.id, (e->>'policy')::uuid, (e->>'source')::uuid \
             FROM pipeline_datasets d CROSS JOIN LATERAL jsonb_array_elements(d.policy_block) e \
             WHERE e->>'released_at' IS NULL ORDER BY 1, 2, 3",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(rows)
    }

    /// The datasets with an open block, in order.
    async fn blocked(&self) -> Result<Vec<Uuid>, Box<dyn Error>> {
        let mut ids: Vec<Uuid> = self.blocks().await?.into_iter().map(|b| b.0).collect();
        ids.dedup();
        Ok(ids)
    }

    /// The id of the open block of `policy` on `dataset` for the source `source`; an id of none when it has none.
    async fn block_id(
        &self,
        dataset: Uuid,
        source: Uuid,
        policy: Uuid,
    ) -> Result<Uuid, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let id: Option<Uuid> = sqlx::query_scalar(
            "SELECT (e->>'id')::uuid FROM pipeline_datasets d CROSS JOIN LATERAL jsonb_array_elements(d.policy_block) e \
             WHERE d.id = $1 AND e->>'source' = $2::text AND e->>'policy' = $3::text AND e->>'released_at' IS NULL",
        )
        .bind(dataset)
        .bind(source)
        .bind(policy)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id.unwrap_or_else(Uuid::now_v7))
    }

    /// `POST …/policy-blocks:release` of the open block of `policy` for the source `table`.
    async fn release(
        &self,
        who: Uuid,
        dataset: Uuid,
        table: usize,
        policy: Uuid,
        reason: &str,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let block = self.block_id(dataset, self.tables[table], policy).await?;
        self.release_block(who, dataset, table, block, reason).await
    }

    /// `POST …/policy-blocks:release` of the block `block`.
    async fn release_block(
        &self,
        who: Uuid,
        dataset: Uuid,
        table: usize,
        block: Uuid,
        reason: &str,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let uri = format!(
            "/api/v1/w/{}/policy-blocks:release",
            WorkspaceId::from_uuid(self.ws)
        );
        let body = json!({
            "dataset_id": dataset.to_string(),
            "source": TableId::from_uuid(self.tables[table]).to_string(),
            "block_id": block.to_string(),
            "reason": reason,
        });
        self.send(who, "POST", &uri, Some(body)).await
    }

    /// `GET …/policy-blocks?source=`.
    async fn listed_blocks(
        &self,
        who: Uuid,
        table: usize,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let uri = format!(
            "/api/v1/w/{}/policy-blocks?source={}",
            WorkspaceId::from_uuid(self.ws),
            TableId::from_uuid(self.tables[table])
        );
        self.send(who, "GET", &uri, None).await
    }

    /// Gives `sp` `USE` on the catalog and the schema of the tables.
    async fn enter(&self) -> TestResult {
        exec(
            &self.db,
            self.org,
            Some(self.ws),
            "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) \
             SELECT org_id, workspace_id, gen_random_uuid(), 'catalog', id::text, 'USE', '', $1, $2 FROM catalogs \
             UNION ALL \
             SELECT org_id, workspace_id, gen_random_uuid(), 'schema', id::text, 'USE', '', $1, $2 FROM schemas",
            &[self.sp, self.admin],
        )
        .await
    }

    /// `POST …/tags/{tag}/affected-views`.
    async fn affected(
        &self,
        who: Uuid,
        tag: &str,
        body: Value,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let uri = format!("{}/{tag}/affected-views", self.base());
        self.send(who, "POST", &uri, Some(body)).await
    }

    /// A tag `region` that filters every table that carries it, for all but `except`: the tag and its policy.
    async fn filtering(&self, except: &[&str]) -> Result<(String, Uuid), Box<dyn Error>> {
        let tag = self.made("region", &[]).await?;
        let filter = json!({"kind": "row_filter", "expression": FILTER, "except_teams": except});
        let policy = self.policy(&tag, filter).await?;
        Ok((tag, policy))
    }
}

const FILTER: &str = "region = 'eu'";

/// The refusal of a read that `policy` blocks.
fn blocked_by(policy: Uuid) -> Outcome {
    Outcome::Deny(Refused::Blocked { policy })
}

#[tokio::test]
async fn a_policy_blocks_the_datasets_that_hold_rows_of_a_table_it_reaches() -> TestResult {
    let w = world().await?;
    let tag = w.made("region", &["eu", "us"]).await?;
    w.tag_table(0, &tag, json!({"value": "eu"})).await?;
    let view = w.dataset(From::Table(0), Some(w.tables[1]), false).await?;
    // A source that is no longer read still has its rows in the dataset.
    let old = w.dataset(From::Table(0), None, true).await?;
    let filter = |value: &str| json!({"value": value, "kind": "row_filter", "expression": FILTER});
    // The table does not carry the other value, and a mask is for columns.
    w.policy(&tag, filter("us")).await?;
    w.policy(
        &tag,
        json!({"value": "eu", "kind": "mask", "expression": "NULL"}),
    )
    .await?;
    assert_eq!(w.blocks().await?, []);
    assert_eq!(w.outcome(w.admin, 1).await?.0, Outcome::Allow);

    let policy = w.policy(&tag, filter("eu")).await?;
    let source = w.tables[0];
    assert_eq!(
        w.blocks().await?,
        [(view, policy, source), (old, policy, source)]
    );
    // Its owner does not read it, and a copy of it is not made.
    assert_eq!(
        w.outcome(w.admin, 1).await?,
        (blocked_by(policy), vec![policy])
    );
    assert_eq!(w.reaching(1).await?, [policy]);
    let records = texts(
        &w,
        "SELECT action || ' ' || outcome FROM audit_records WHERE action LIKE 'view.%'",
    )
    .await?;
    assert_eq!(records, ["view.policy_blocked allowed"; 2]);
    // The end of the policy does not open the view: that takes a release.
    assert_eq!(
        w.drop_policy(w.admin, &tag, policy).await?.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(w.blocks().await?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn a_dataset_with_a_table_and_no_row_to_block_refuses_the_policy() -> TestResult {
    let w = world().await?;
    let tag = w.made("region", &[]).await?;
    w.tag_table(0, &tag, json!({})).await?;
    let (pipeline, dataset) = (Uuid::now_v7(), Uuid::now_v7());
    // A temporary view has no table: what reads through it has a row of its own.
    w.source(pipeline, Uuid::now_v7(), From::Table(0), None, false)
        .await?;
    let filter = json!({"kind": "row_filter", "expression": FILTER});
    let first = w.policy(&tag, filter.clone()).await?;
    w.source(pipeline, dataset, From::Table(0), Some(w.tables[1]), false)
        .await?;
    let (status, answer) = w.add_policy(w.admin, &tag, filter).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(class(&answer), "KRISHIV_POLICY_HAS_DEPENDENT_DATASETS");
    assert!(
        answer.to_string().contains("1 pipeline dataset holds"),
        "{answer}"
    );
    assert_eq!(
        texts(&w, "SELECT id::text FROM tag_policies").await?,
        [first.to_string()]
    );
    Ok(())
}

#[tokio::test]
async fn a_tag_with_a_policy_blocks_the_datasets_of_the_table_it_is_put_on() -> TestResult {
    let w = world().await?;
    let tag = w.made("region", &["eu", "us"]).await?;
    let filter = json!({"value": "eu", "kind": "row_filter", "expression": FILTER});
    let filter = w.policy(&tag, filter).await?;
    let view = w.dataset(From::Table(0), None, false).await?;
    // The other value has no policy, and a filter is not for a column.
    w.tag_table(0, &tag, json!({"value": "us"})).await?;
    w.tag_table(0, &tag, json!({"column": "r", "value": "eu"}))
        .await?;
    // Nothing copied the second table.
    w.tag_table(1, &tag, json!({"value": "eu"})).await?;
    assert_eq!(w.blocks().await?, []);
    w.tag_table(0, &tag, json!({"value": "eu"})).await?;
    assert_eq!(w.blocks().await?, [(view, filter, w.tables[0])]);

    // A tag that carries a mask, put on a column.
    let pii = w.made("pii", &[]).await?;
    let mask = json!({"kind": "mask", "expression": "NULL"});
    let mask = w.policy(&pii, mask).await?;
    w.tag_table(0, &pii, json!({})).await?;
    assert_eq!(w.blocks().await?.len(), 1);
    w.tag_table(0, &pii, json!({"column": "mail"})).await?;
    let mut both = vec![(view, filter, w.tables[0]), (view, mask, w.tables[0])];
    both.sort();
    assert_eq!(w.blocks().await?, both);
    // The mask on one more column of the source is the same source and policy.
    w.tag_table(0, &pii, json!({"column": "phone"})).await?;
    assert_eq!(w.blocks().await?, both);
    Ok(())
}

#[tokio::test]
async fn a_source_read_by_its_path_counts_at_above_and_below_the_tables_location() -> TestResult {
    let w = world().await?;
    exec(
        &w.db,
        w.org,
        Some(w.ws),
        "INSERT INTO tables (org_id, workspace_id, object_id, format, location, managed, created_by) \
         VALUES ($1, $2, $3, 'iceberg', 's3://b/lake/t1/', true, $5), \
                ($1, $2, $4, 'iceberg', 's3://b/lake/t2', true, $5)",
        &[w.org, w.ws, w.tables[0], w.tables[1], w.admin],
    )
    .await?;
    let (tag, _) = w.filtering(&[]).await?;
    // A folder whose name only starts the same is another folder.
    w.dataset(From::Path("s3://b/lake/t10"), None, false)
        .await?;
    let mut hit = Vec::new();
    for path in ["s3://b/lake/t1", "s3://b/lake/t1/data/p=1", "s3://b/lake/"] {
        hit.push(w.dataset(From::Path(path), None, false).await?);
    }
    w.tag_table(0, &tag, json!({})).await?;
    assert_eq!(w.blocked().await?, hit);
    // The last path is above the second table too.
    w.tag_table(1, &tag, json!({})).await?;
    let second: Vec<Uuid> = w
        .blocks()
        .await?
        .into_iter()
        .filter(|b| b.2 == w.tables[1])
        .map(|b| b.0)
        .collect();
    assert_eq!(second, [hit[2]]);
    Ok(())
}

#[tokio::test]
async fn taking_a_tag_off_blocks_when_the_schemas_value_then_filters_a_copied_table() -> TestResult
{
    let w = world().await?;
    let tag = w.made("region", &["eu", "us"]).await?;
    let filter = json!({"value": "eu", "kind": "row_filter", "expression": FILTER});
    let filter = w.policy(&tag, filter).await?;
    w.tag_table(0, &tag, json!({"value": "us"})).await?;
    w.tag_table(1, &tag, json!({"value": "us"})).await?;
    exec(
        &w.db,
        w.org,
        Some(w.ws),
        "INSERT INTO tag_assignments (org_id, workspace_id, id, tag_id, object_type, object_id, value, assigned_by) \
         SELECT $1, $2, gen_random_uuid(), t.id, 'schema', s.id::text, 'eu', $3 FROM tags t, schemas s",
        &[w.org, w.ws, w.admin],
    )
    .await?;
    let view = w.dataset(From::Table(0), None, false).await?;
    // Nothing copied the second table.
    for (table, blocks) in [(1, vec![]), (0, vec![(view, filter, w.tables[0])])] {
        let uri = w.on("table", &w.table(table), &tag);
        let (status, answer) = w.send(w.admin, "DELETE", &uri, None).await?;
        assert!(status.is_success(), "{answer}");
        assert_eq!(w.blocks().await?, blocks);
    }
    Ok(())
}

#[tokio::test]
async fn a_view_on_a_view_is_blocked_with_it() -> TestResult {
    let w = world().await?;
    let (tag, policy) = w.filtering(&[]).await?;
    let first = w.dataset(From::Table(0), Some(w.tables[1]), false).await?;
    let second_table = Uuid::now_v7();
    let second = w.dataset(From::Table(1), Some(second_table), false).await?;
    let third = w.dataset(From::Id(second_table), None, false).await?;
    w.dataset(From::Id(Uuid::now_v7()), None, false).await?;
    w.tag_table(0, &tag, json!({})).await?;
    let source = w.tables[0];
    assert_eq!(
        w.blocks().await?,
        [
            (first, policy, source),
            (second, policy, source),
            (third, policy, source)
        ]
    );
    // Each is released for itself.
    let (status, answer) = w.release(w.admin, first, 0, policy, "no names").await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
    assert_eq!(w.blocked().await?, [second, third]);
    Ok(())
}

#[tokio::test]
async fn a_view_on_a_blocked_view_stays_closed_until_that_view_opens() -> TestResult {
    let w = world().await?;
    let (tag, policy) = w.filtering(&[]).await?;
    let first = w.dataset(From::Table(0), Some(w.tables[1]), false).await?;
    w.tag_table(0, &tag, json!({})).await?;
    // The second view was made when the first was blocked, so its one block is of a policy on the first.
    let other = w.made("other", &[]).await?;
    let own = json!({"kind": "row_filter", "expression": FILTER});
    let own = w.policy(&other, own).await?;
    let second = Uuid::now_v7();
    let view = w.dataset(From::Table(1), Some(second), false).await?;
    w.tag_table(1, &other, json!({})).await?;
    assert_eq!(w.outcome_of(w.admin, second).await?.0, blocked_by(own));
    // They read the first view but not its source.
    let sp = ServicePrincipalId::from_uuid(w.sp).to_string();
    w.grant_on(&format!("table/{}", w.table(1)), &sp, &["READ"])
        .await?;
    w.enter().await?;

    // The source of the second view is filtered no more, and is blocked itself.
    let assigned = w.on("table", &w.table(1), &other);
    let (status, _) = w.send(w.admin, "DELETE", &assigned, None).await?;
    assert!(status.is_success());
    assert_eq!(w.outcome(w.sp, 1).await?.0, blocked_by(policy));
    assert_eq!(w.outcome_of(w.sp, second).await?.0, blocked_by(own));

    let (status, answer) = w.release(w.admin, first, 0, policy, "only sums").await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
    assert_eq!(w.outcome(w.sp, 1).await?.0, Outcome::Allow);
    // Now they read all of the source of the second view too.
    assert_eq!(w.outcome_of(w.sp, second).await?.0, Outcome::Allow);
    let (status, answer) = w.release(w.admin, view, 1, own, "only sums").await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
    assert_eq!(w.outcome_of(w.sp, second).await?, (Outcome::Allow, vec![]));
    Ok(())
}

#[tokio::test]
async fn views_that_read_each_other_end_the_search() -> TestResult {
    let w = world().await?;
    let (tag, policy) = w.filtering(&[]).await?;
    w.dataset(From::Table(0), Some(w.tables[1]), false).await?;
    w.dataset(From::Table(1), Some(w.tables[0]), false).await?;
    w.tag_table(0, &tag, json!({})).await?;
    for table in [0, 1] {
        assert_eq!(w.outcome(w.admin, table).await?.0, blocked_by(policy));
    }
    // Nothing filters the source now, and it is blocked for what comes from itself: who reads all of it reads on.
    let uri = w.on("table", &w.table(0), &tag);
    let (status, _) = w.send(w.admin, "DELETE", &uri, None).await?;
    assert!(status.is_success());
    for table in [0, 1] {
        assert_eq!(w.outcome(w.admin, table).await?.0, Outcome::Allow);
        assert_eq!(w.outcome(w.sp, table).await?.0, blocked_by(policy));
    }
    Ok(())
}

#[tokio::test]
async fn a_release_opens_the_block_it_names_and_no_later_one() -> TestResult {
    let w = world().await?;
    let (tag, policy) = w.filtering(&[]).await?;
    let view = w.dataset(From::Table(0), Some(w.tables[1]), false).await?;
    w.tag_table(0, &tag, json!({})).await?;
    let seen = w.block_id(view, w.tables[0], policy).await?;
    let (_, answer) = w.listed_blocks(w.admin, 0).await?;
    assert_eq!(answer["items"][0]["block_id"], json!(seen.to_string()));
    let (status, _) = w
        .release_block(w.admin, view, 0, Uuid::now_v7(), "another")
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, answer) = w.release_block(w.admin, view, 0, seen, "only sums").await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");

    // The same policy reaches the source again. Who still has the first block on their page does not open the second.
    let uri = w.on("table", &w.table(0), &tag);
    let (status, _) = w.send(w.admin, "DELETE", &uri, None).await?;
    assert!(status.is_success());
    w.tag_table(0, &tag, json!({})).await?;
    let again = w.block_id(view, w.tables[0], policy).await?;
    assert_ne!(again, seen);
    let (status, _) = w.release_block(w.admin, view, 0, seen, "only sums").await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(w.blocks().await?, [(view, policy, w.tables[0])]);
    Ok(())
}

#[tokio::test]
async fn a_pipeline_without_all_its_sources_recorded_refuses_the_policy_and_the_question()
-> TestResult {
    let w = world().await?;
    let tag = w.made("region", &[]).await?;
    w.tag_table(0, &tag, json!({})).await?;
    let filter = json!({"kind": "row_filter", "expression": FILTER});
    let create = json!({"change": "create_policy", "policy": filter.clone()});
    // A dataset that fills a table, and a temporary view that reads the source; that the one reads the other is not known.
    let view = w.dataset(From::Table(1), None, false).await?;
    let pipeline: Uuid = texts(&w, "SELECT id::text FROM pipelines").await?[0].parse()?;
    w.source(pipeline, Uuid::now_v7(), From::Table(0), None, false)
        .await?;
    let recorded = |complete: bool| {
        let statement = if complete {
            "UPDATE pipelines SET sources_complete = true"
        } else {
            "UPDATE pipelines SET sources_complete = false"
        };
        exec(&w.db, w.org, Some(w.ws), statement, &[])
    };
    recorded(false).await?;
    let (status, answer) = w.add_policy(w.admin, &tag, filter.clone()).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(class(&answer), "KRISHIV_POLICY_HAS_DEPENDENT_DATASETS");
    let (status, answer) = w.affected(w.admin, &tag, create.clone()).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(w.blocks().await?, []);
    assert!(
        texts(&w, "SELECT id::text FROM tag_policies")
            .await?
            .is_empty()
    );

    // A pipeline that recorded it from the start: the dataset reads the source through the view, no longer the other.
    exec(
        &w.db,
        w.org,
        Some(w.ws),
        "UPDATE dataset_sources SET retired_at = now() WHERE dataset_id = $1",
        &[view],
    )
    .await?;
    w.source(pipeline, view, From::Table(0), None, false)
        .await?;
    recorded(true).await?;
    let (status, answer) = w.affected(w.admin, &tag, create).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    // The temporary view is no view that people read.
    assert_eq!(answer["count"], json!(1));
    let policy = w.policy(&tag, filter).await?;
    assert_eq!(w.blocks().await?, [(view, policy, w.tables[0])]);
    Ok(())
}

#[tokio::test]
async fn a_policy_on_the_table_of_such_a_pipeline_is_refused_when_it_has_another_dataset()
-> TestResult {
    let w = world().await?;
    let (tag, policy) = w.filtering(&[]).await?;
    w.dataset(From::Id(Uuid::now_v7()), Some(w.tables[0]), false)
        .await?;
    let pipeline: Uuid = texts(&w, "SELECT id::text FROM pipelines").await?[0].parse()?;
    exec(
        &w.db,
        w.org,
        Some(w.ws),
        "INSERT INTO pipeline_datasets (org_id, workspace_id, id, pipeline_id, name, kind) \
         VALUES ($1, $2, $3, $4, 'e', 'materialized_view')",
        &[w.org, w.ws, Uuid::now_v7(), pipeline],
    )
    .await?;
    exec(
        &w.db,
        w.org,
        Some(w.ws),
        "UPDATE pipelines SET sources_complete = false",
        &[],
    )
    .await?;
    let uri = w.on("table", &w.table(0), &tag);
    let (status, answer) = w.send(w.admin, "PUT", &uri, Some(json!({}))).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    exec(
        &w.db,
        w.org,
        Some(w.ws),
        "UPDATE pipelines SET sources_complete = true",
        &[],
    )
    .await?;
    w.tag_table(0, &tag, json!({})).await?;
    // The other dataset is known not to read it, and the table's own dataset is no copy of it.
    assert_eq!(w.blocks().await?, []);
    assert_eq!(w.reaching(0).await?, [policy]);
    Ok(())
}

impl World {
    async fn run(&self, statement: &'static str, binds: &[Uuid]) -> TestResult {
        exec(&self.db, self.org, Some(self.ws), statement, binds).await
    }

    async fn pipeline_of(&self, dataset: Uuid) -> Result<Uuid, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let id = sqlx::query_scalar("SELECT pipeline_id FROM pipeline_datasets WHERE id = $1")
            .bind(dataset)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// A deleted pipeline of before all sources were recorded. Its dataset fills `into`, and a temporary view of it reads
    /// the first table: that the dataset reads the view is not recorded. The pipeline's id and the dataset's.
    async fn older(&self, into: Uuid) -> Result<(Uuid, Uuid), Box<dyn Error>> {
        let dataset = self
            .dataset(From::Id(Uuid::now_v7()), Some(into), false)
            .await?;
        let pipeline = self.pipeline_of(dataset).await?;
        self.source(pipeline, Uuid::now_v7(), From::Table(0), None, false)
            .await?;
        self.run(
            "UPDATE pipelines SET sources_complete = false, deleted_at = now() WHERE id = $1",
            &[pipeline],
        )
        .await?;
        Ok((pipeline, dataset))
    }

    /// Another table of the world's schema, by its id.
    async fn another_table(&self) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::new_v4();
        self.run(
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                                  created_by) \
             SELECT org_id, workspace_id, $1, id, 'table', 'relation', $1::text, $1::text, owner_id, owner_id \
             FROM schemas",
            &[id],
        )
        .await?;
        Ok(id)
    }

    /// The table is gone for good.
    async fn gone(&self, table: Uuid) -> TestResult {
        self.run("DELETE FROM objects WHERE id = $1", &[table])
            .await
    }

    /// Puts `tag` on the first table: the status.
    async fn tagging(&self, tag: &str) -> Result<StatusCode, Box<dyn Error>> {
        let uri = self.on("table", &self.table(0), tag);
        let (status, answer) = self.send(self.admin, "PUT", &uri, Some(json!({}))).await?;
        if status == StatusCode::CONFLICT {
            assert_eq!(class(&answer), "KRISHIV_POLICY_HAS_DEPENDENT_DATASETS");
        }
        Ok(status)
    }
}

#[tokio::test]
async fn an_older_pipeline_refuses_until_it_is_deleted_and_its_tables_are_gone() -> TestResult {
    let w = world().await?;
    let (tag, _) = w.filtering(&[]).await?;
    let table = w.another_table().await?;
    let former = w.another_table().await?;
    let (pipeline, dataset) = w.older(table).await?;
    w.run(
        "UPDATE pipeline_datasets SET former_table_ids = ARRAY[$2] WHERE id = $1",
        &[dataset, former],
    )
    .await?;
    assert_eq!(w.tagging(&tag).await?, StatusCode::CONFLICT);
    w.gone(table).await?;
    assert_eq!(w.tagging(&tag).await?, StatusCode::CONFLICT, "the former");
    w.run(
        "UPDATE objects SET deleted_at = now(), purge_after = now() + interval '7 days' WHERE id = $1",
        &[former],
    )
    .await?;
    assert_eq!(w.tagging(&tag).await?, StatusCode::CONFLICT, "in the trash");
    w.gone(former).await?;
    // It can be taken back and run, and then nobody knows what it reads.
    w.run(
        "UPDATE pipelines SET deleted_at = NULL WHERE id = $1",
        &[pipeline],
    )
    .await?;
    assert_eq!(w.tagging(&tag).await?, StatusCode::CONFLICT, "not deleted");
    w.run(
        "UPDATE pipelines SET deleted_at = now() WHERE id = $1",
        &[pipeline],
    )
    .await?;
    assert!(w.tagging(&tag).await?.is_success());
    Ok(())
}

/// A dataset of which only the sources are left has no row for a block; it refuses as long as its table is there.
#[tokio::test]
async fn a_dataset_without_a_row_refuses_until_its_table_is_gone() -> TestResult {
    let w = world().await?;
    let (tag, _) = w.filtering(&[]).await?;
    let table = w.another_table().await?;
    let (pipeline, _) = w.older(Uuid::now_v7()).await?;
    w.source(pipeline, Uuid::now_v7(), From::Table(0), Some(table), true)
        .await?;
    assert_eq!(w.tagging(&tag).await?, StatusCode::CONFLICT);
    w.gone(table).await?;
    assert!(w.tagging(&tag).await?.is_success());
    Ok(())
}

/// Nothing recorded leads from the source to a copy that another pipeline made of the older one's table.
#[tokio::test]
async fn an_older_pipeline_refuses_while_another_has_a_copy_of_its_table() -> TestResult {
    let w = world().await?;
    let (tag, _) = w.filtering(&[]).await?;
    let (table, copy, copy_of_copy) = (
        w.another_table().await?,
        w.another_table().await?,
        w.another_table().await?,
    );
    w.older(table).await?;
    w.dataset(From::Id(table), Some(copy), true).await?;
    w.dataset(From::Id(copy), Some(copy_of_copy), false).await?;
    w.gone(table).await?;
    assert_eq!(w.tagging(&tag).await?, StatusCode::CONFLICT);
    w.gone(copy).await?;
    assert_eq!(w.tagging(&tag).await?, StatusCode::CONFLICT, "at any depth");
    w.gone(copy_of_copy).await?;
    assert!(w.tagging(&tag).await?.is_success());
    assert_eq!(w.blocks().await?, []);
    Ok(())
}

/// A table that was renamed between two datasets, and made again under its name, before former tables were recorded.
#[tokio::test]
async fn an_older_pipeline_refuses_while_a_renamed_table_of_it_is_there() -> TestResult {
    let w = world().await?;
    let (tag, _) = w.filtering(&[]).await?;
    let (table, renamed) = (w.another_table().await?, w.another_table().await?);
    w.older(table).await?;
    w.run(
        "INSERT INTO lineage_edges (org_id, workspace_id, source_node, target_node, kind, source_kind, source_id, \
                                    target_kind, target_id, target_name, first_seen_at, last_seen_at, event_count, \
                                    last_event_id, last_principal_id) \
         VALUES ($1, $2, 's', 't', 'pipeline', 'table', $2, 'table', $3, 'd', now(), now(), 1, $2, 'x')",
        &[w.org, w.ws, renamed],
    )
    .await?;
    w.gone(table).await?;
    assert_eq!(w.tagging(&tag).await?, StatusCode::CONFLICT);

    // Once a new pipeline is known to fill it, it is that one's.
    let again = w.dataset(From::Table(0), Some(renamed), false).await?;
    assert!(w.tagging(&tag).await?.is_success());
    assert_eq!(w.blocked().await?, [again]);
    Ok(())
}

#[tokio::test]
async fn an_older_pipeline_refuses_while_a_table_with_the_name_of_its_dataset_is_there()
-> TestResult {
    let w = world().await?;
    let (tag, _) = w.filtering(&[]).await?;
    let (_, dataset) = w.older(Uuid::now_v7()).await?;
    w.run(
        "UPDATE pipeline_datasets SET name = 'C.s.T2' WHERE id = $1",
        &[dataset],
    )
    .await?;
    assert_eq!(w.tagging(&tag).await?, StatusCode::CONFLICT);
    w.gone(w.tables[1]).await?;
    assert!(w.tagging(&tag).await?.is_success());
    Ok(())
}

/// An older pipeline whose datasets read each other: the table between them was renamed, and the second one still
/// counts as a copy of the source.
#[tokio::test]
async fn an_older_pipeline_refuses_after_the_table_between_its_datasets_was_renamed() -> TestResult
{
    let w = world().await?;
    let (tag, _) = w.filtering(&[]).await?;
    let (between, last) = (w.another_table().await?, w.another_table().await?);
    let first = w.dataset(From::Table(0), Some(between), false).await?;
    let pipeline = w.pipeline_of(first).await?;
    // The second dataset read the renamed table, of which its pipeline has no record.
    let renamed = Uuid::now_v7();
    w.source(
        pipeline,
        Uuid::now_v7(),
        From::Id(renamed),
        Some(last),
        false,
    )
    .await?;
    w.run(
        "UPDATE pipelines SET sources_complete = false WHERE id = $1",
        &[pipeline],
    )
    .await?;
    assert_eq!(w.tagging(&tag).await?, StatusCode::CONFLICT);
    w.run(
        "UPDATE pipelines SET deleted_at = now() WHERE id = $1",
        &[pipeline],
    )
    .await?;
    w.gone(between).await?;
    assert_eq!(w.tagging(&tag).await?, StatusCode::CONFLICT, "the second");
    w.gone(last).await?;
    assert!(w.tagging(&tag).await?.is_success());
    Ok(())
}

#[tokio::test]
async fn a_table_known_only_from_its_dataset_is_named_among_the_views() -> TestResult {
    let w = world().await?;
    let (tag, _) = w.filtering(&[]).await?;
    let view = w.dataset(From::Table(0), None, false).await?;
    // The table was made after the sources were written, so only the dataset's own row names it.
    exec(
        &w.db,
        w.org,
        Some(w.ws),
        "UPDATE pipeline_datasets SET table_id = $1 WHERE id = $2",
        &[w.tables[1], view],
    )
    .await?;
    let object = format!("table/{}", w.table(0));
    let assign = json!({"change": "assign", "object": object});
    let (status, answer) = w.affected(w.admin, &tag, assign).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["count"], json!(1));
    assert_eq!(answer["views"][0]["name"], json!("c.s.t2"), "{answer}");
    Ok(())
}

#[tokio::test]
async fn a_release_decides_on_where_the_source_is_after_a_move_that_runs() -> TestResult {
    let w = world().await?;
    let (tag, policy) = w.filtering(&[]).await?;
    let view = w.dataset(From::Table(0), Some(w.tables[1]), false).await?;
    w.tag_table(0, &tag, json!({})).await?;
    let block = w.block_id(view, w.tables[0], policy).await?;
    // They manage the source through its schema, and nothing on the table itself.
    w.enter().await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) \
         SELECT org_id, workspace_id, gen_random_uuid(), 'schema', id::text, 'MANAGE', '', $1, $2 FROM schemas",
    )
    .bind(w.sp)
    .bind(w.admin)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    assert_eq!(w.listed_blocks(w.sp, 0).await?.0, StatusCode::OK);

    let mut mover = w.db.store.workspace(w.org, w.ws).await?;
    let schema = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
         SELECT org_id, workspace_id, $1, catalog_id, 'f', 'f', owner_id, created_by FROM schemas LIMIT 1",
    )
    .bind(schema)
    .execute(&mut *mover)
    .await?;
    sqlx::query("UPDATE objects SET schema_id = $1 WHERE id = $2")
        .bind(schema)
        .bind(w.tables[0])
        .execute(&mut *mover)
        .await?;
    let asked = w.release_block(w.sp, view, 0, block, "only sums");
    tokio::pin!(asked);
    // It waits for the move.
    tokio::select! {
        answer = &mut asked => return Err(format!("did not wait: {answer:?}").into()),
        () = tokio::time::sleep(std::time::Duration::from_millis(700)) => {}
    }
    mover.commit().await?;
    let (status, answer) = asked.await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");
    assert_eq!(w.blocks().await?, [(view, policy, w.tables[0])]);
    Ok(())
}

#[tokio::test]
async fn a_view_opens_when_the_last_of_its_blocks_is_released() -> TestResult {
    let w = world().await?;
    let tag = w.made("region", &[]).await?;
    w.tag_table(0, &tag, json!({})).await?;
    let view = w.dataset(From::Table(0), Some(w.tables[1]), false).await?;
    let filter = json!({"kind": "row_filter", "expression": FILTER});
    let first = w.policy(&tag, filter.clone()).await?;
    let second = w.policy(&tag, filter).await?;
    for reason in ["", "  ", &"x".repeat(1001)] {
        let (status, _) = w.release(w.admin, view, 0, first, reason).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    // The view is not the source.
    let (status, _) = w.release(w.admin, view, 1, first, "ok").await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(w.blocks().await?.len(), 2);

    let (status, answer) = w.release(w.admin, view, 0, first, " only sums ").await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
    assert_eq!(
        w.outcome(w.admin, 1).await?,
        (blocked_by(second), vec![second])
    );
    // It is released once.
    let (status, _) = w.release(w.admin, view, 0, first, "again").await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, answer) = w.release(w.admin, view, 0, second, "only sums").await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
    assert_eq!(w.outcome(w.admin, 1).await?, (Outcome::Allow, vec![]));
    assert!(w.reaching(1).await?.is_empty());

    // Who released it and why stay with the view and in the audit log, and caches of access are told.
    let kept = texts(
        &w,
        "SELECT (e->>'released_by') || ' ' || (e->>'reason') FROM pipeline_datasets, \
         jsonb_array_elements(policy_block) e",
    )
    .await?;
    assert_eq!(kept, vec![format!("{} only sums", w.admin); 2]);
    let released = texts(
        &w,
        "SELECT outcome FROM audit_records WHERE action = 'view.policy_released' AND outcome = 'allowed'",
    )
    .await?;
    assert_eq!(released.len(), 2);
    let events = texts(
        &w,
        "SELECT type FROM outbox WHERE type = 'policy.block_released'",
    )
    .await?;
    assert_eq!(events.len(), 2);

    // A policy that reaches the source again blocks again.
    let uri = w.on("table", &w.table(0), &tag);
    let (status, _) = w.send(w.admin, "DELETE", &uri, None).await?;
    assert!(status.is_success());
    assert_eq!(w.blocks().await?, []);
    w.tag_table(0, &tag, json!({})).await?;
    assert_eq!(w.blocks().await?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn a_blocked_view_is_read_only_by_who_reads_all_of_its_source() -> TestResult {
    let w = world().await?;
    let team = w.team().await?;
    let (tag, policy) = w.filtering(&[&team]).await?;
    w.dataset(From::Table(0), Some(w.tables[1]), false).await?;
    w.tag_table(0, &tag, json!({})).await?;
    // The view's owner, who is not in the team.
    exec(
        &w.db,
        w.org,
        Some(w.ws),
        "UPDATE objects SET owner_id = $1 WHERE id = $2",
        &[w.viewer, w.tables[1]],
    )
    .await?;
    for who in [w.admin, w.viewer] {
        assert_eq!(w.outcome(who, 1).await?.0, blocked_by(policy));
    }
    // The team is left out of the policy, which alone gives nothing on the source.
    assert_eq!(w.outcome(w.sp, 1).await?.0, blocked_by(policy));
    let sp = ServicePrincipalId::from_uuid(w.sp).to_string();
    w.grant_on(&format!("table/{}", w.table(0)), &sp, &["READ"])
        .await?;
    // Without `USE` on the schema and the catalog they do not read the source, so the view stays blocked.
    assert_eq!(w.outcome(w.sp, 1).await?.0, blocked_by(policy));
    w.enter().await?;
    assert_eq!(w.outcome(w.sp, 1).await?, (Outcome::Allow, vec![]));
    // A copy of the view would be read by others.
    assert_eq!(w.reaching(1).await?, [policy]);
    Ok(())
}

#[tokio::test]
async fn blocks_are_seen_and_released_by_who_manages_the_source() -> TestResult {
    let w = world().await?;
    let (tag, policy) = w.filtering(&[]).await?;
    let view = w.dataset(From::Table(0), Some(w.tables[1]), false).await?;
    w.tag_table(0, &tag, json!({})).await?;
    let sp = ServicePrincipalId::from_uuid(w.sp).to_string();
    // The source is hidden from them, whatever they have on the view.
    w.grant_on(&format!("table/{}", w.table(1)), &sp, &["MANAGE"])
        .await?;
    let (status, _) = w.release(w.sp, view, 0, policy, "mine").await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(w.listed_blocks(w.sp, 0).await?.0, StatusCode::NOT_FOUND);
    // Nor is it seen with a right on it alone, which takes `USE` on its schema and catalog too.
    w.grant_on(&format!("table/{}", w.table(0)), &sp, &["READ"])
        .await?;
    let (status, _) = w.release(w.sp, view, 0, policy, "mine").await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // To read it is not to manage it; the refusal is on record.
    w.enter().await?;
    let (status, _) = w.release(w.sp, view, 0, policy, "mine").await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(w.listed_blocks(w.sp, 0).await?.0, StatusCode::FORBIDDEN);
    let refused = texts(
        &w,
        "SELECT privilege FROM audit_records WHERE action = 'view.policy_released' AND outcome = 'denied'",
    )
    .await?;
    // Two of the source that is hidden from them, one of the source they only read.
    assert_eq!(refused, ["MANAGE", "MANAGE", "MANAGE"]);
    assert_eq!(w.blocks().await?.len(), 1);

    w.grant_on(&format!("table/{}", w.table(0)), &sp, &["MANAGE"])
        .await?;
    exec(
        &w.db,
        w.org,
        Some(w.ws),
        "DELETE FROM grants WHERE object_id = $1::uuid::text",
        &[w.tables[1]],
    )
    .await?;
    let (status, answer) = w.listed_blocks(w.sp, 0).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["items"][0]["dataset_id"], json!(view.to_string()));
    // The view is named only to who sees it.
    assert_eq!(answer["items"][0].get("view"), None, "{answer}");
    w.grant_on(&format!("table/{}", w.table(1)), &sp, &["READ"])
        .await?;
    let (_, answer) = w.listed_blocks(w.sp, 0).await?;
    assert_eq!(answer["items"][0]["view"]["name"], json!("c.s.t2"));
    assert_eq!(
        answer["items"][0]["policy"],
        json!(TagPolicyId::from_uuid(policy).to_string())
    );
    let (status, answer) = w.release(w.sp, view, 0, policy, "sums").await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
    assert_eq!(w.listed_blocks(w.sp, 0).await?.1["items"], json!([]));
    Ok(())
}

#[tokio::test]
async fn asking_what_a_change_would_block_counts_all_names_the_seen_and_changes_nothing()
-> TestResult {
    let w = world().await?;
    let tag = w.made("region", &[]).await?;
    w.dataset(From::Table(0), Some(w.tables[1]), false).await?;
    w.dataset(From::Table(0), None, false).await?;
    let object = format!("table/{}", w.table(0));
    let assign = json!({"change": "assign", "object": object});
    // No policy, nothing to block.
    let (status, answer) = w.affected(w.admin, &tag, assign.clone()).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["count"], json!(0));

    let filter = json!({"kind": "row_filter", "expression": FILTER});
    w.policy(&tag, filter.clone()).await?;
    let (status, answer) = w.affected(w.admin, &tag, assign).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["count"], json!(2));
    assert_eq!(answer["views"][0]["name"], json!("c.s.t2"));
    assert_eq!(answer["credentials_valid_seconds"], json!(900));
    assert_eq!(w.blocks().await?, []);
    assert_eq!(w.assigned(w.admin, &tag, 10).await?, vec![]);

    w.tag_table(0, &tag, json!({})).await?;
    let create = json!({"change": "create_policy", "policy": filter});
    let (status, answer) = w.affected(w.admin, &tag, create.clone()).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["count"], json!(2));
    assert_eq!(
        texts(&w, "SELECT id::text FROM tag_policies").await?.len(),
        1
    );
    // It needs what the change needs.
    let sp = ServicePrincipalId::from_uuid(w.sp).to_string();
    w.grant(&tag, &sp, &["USE"]).await?;
    let (status, _) = w.affected(w.sp, &tag, create.clone()).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // Who manages the tag and sees neither view is told how many there are, and no names.
    w.grant(&tag, &sp, &["MANAGE"]).await?;
    let (status, answer) = w.affected(w.sp, &tag, create).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["count"], json!(2));
    assert_eq!(answer["views"], json!([]));
    for bad in [
        json!({"change": "assign"}),
        json!({"change": "create_policy"}),
        json!({"change": "unassign", "object": "table/x", "value": "eu"}),
    ] {
        let (status, _) = w.affected(w.admin, &tag, bad).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    Ok(())
}

#[tokio::test]
async fn a_table_that_moves_to_a_place_with_a_policy_blocks_its_copies() -> TestResult {
    let w = world().await?;
    let (_, policy) = w.filtering(&[]).await?;
    let view = w.dataset(From::Table(0), None, false).await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let before = leaving(&mut tx, w.tables[0]).await?;
    assert!(before.is_empty());
    // The table's new schema carries the tag.
    let schema = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
         SELECT org_id, workspace_id, $1, catalog_id, 'f', 'f', owner_id, created_by FROM schemas",
    )
    .bind(schema)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO tag_assignments (org_id, workspace_id, id, tag_id, object_type, object_id, assigned_by) \
         SELECT org_id, workspace_id, gen_random_uuid(), id, 'schema', $1, $2 FROM tags",
    )
    .bind(schema.to_string())
    .bind(w.admin)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE objects SET schema_id = $1 WHERE id = $2")
        .bind(schema)
        .bind(w.tables[0])
        .execute(&mut *tx)
        .await?;
    placed(&mut tx, w.admin, w.tables[0], &before).await?;
    tx.commit().await?;
    assert_eq!(w.blocks().await?, [(view, policy, w.tables[0])]);
    // A move that leaves the policy as it was writes nothing new.
    let (status, answer) = w.release(w.admin, view, 0, policy, "sums").await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let before = leaving(&mut tx, w.tables[0]).await?;
    assert_eq!(before, [policy]);
    placed(&mut tx, w.admin, w.tables[0], &before).await?;
    tx.commit().await?;
    assert_eq!(w.blocks().await?, []);
    Ok(())
}
