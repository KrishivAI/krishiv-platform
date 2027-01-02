// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Hidden means absent on every resource kind (section 8's row "Hidden means absent"; queue row ID1-7): through
//! [`DecisionCheck`], for each [`Kind`], a principal that holds `MANAGE` on an object but misses a `USE` above
//! it, a stranger, and a caller asking for an object that does not exist all get the same `404`; and the absent
//! object costs one decision, as the hidden one does.

use std::collections::HashMap;
use std::error::Error;
use std::sync::Arc;

use krishiv_platform_access::cache::Cache;
use krishiv_platform_access::check::{DecisionCheck, Resolve, ResolveFuture, workspace_node};
use krishiv_platform_access::decision::{Kind, Node};
use krishiv_platform_api::access::AccessCheck;
use krishiv_platform_api::{Audit, Caller, Credential, Method, RouteEntry};
use krishiv_platform_store::Store;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{ApiError, PlatformId, WorkspaceId};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// The objects the test made, by the path parameter `obj`: each one's path from the workspace down.
struct Tree(HashMap<String, Vec<Node>>);

impl Resolve for Tree {
    fn resolve<'a>(
        &'a self,
        _store: &'a Store,
        _org: Uuid,
        _workspace: Uuid,
        params: &'a [(String, String)],
    ) -> ResolveFuture<'a> {
        Box::pin(async move {
            Ok(params
                .iter()
                .find(|(name, _)| name == "obj")
                .and_then(|(_, id)| self.0.get(id).cloned()))
        })
    }
}

fn node(kind: Kind, id: Uuid) -> Node {
    Node {
        kind,
        id: id.to_string(),
        owner: None,
    }
}

/// Where a kind sits in the access model's tree: under a schema, under a catalog, or under the workspace.
fn depth(kind: Kind) -> usize {
    match kind {
        Kind::Workspace => 0,
        Kind::Catalog
        | Kind::ForeignCatalog
        | Kind::Secret
        | Kind::Connection
        | Kind::StorageCredential
        | Kind::ExternalLocation
        | Kind::Compute
        | Kind::Job
        | Kind::Pipeline
        | Kind::Deployment
        | Kind::Alert
        | Kind::App
        | Kind::Project
        | Kind::Branch
        | Kind::SavedQuery
        | Kind::Dashboard
        | Kind::Tag => 1,
        Kind::Schema => 2,
        Kind::Table
        | Kind::View
        | Kind::MetricView
        | Kind::MaterializedView
        | Kind::StreamingTable
        | Kind::Volume
        | Kind::Function => 3,
        Kind::VolumePath => 4,
    }
}

/// A `GET` route asking `use` on `kind` at `/api/v1/w/{ws}/<kind>/{obj}`, made once per kind.
fn route(kind: Kind) -> &'static RouteEntry {
    let path: &'static str = Box::leak(format!("/api/v1/w/{{ws}}/{}/{{obj}}", kind.word()).into());
    Box::leak(Box::new(RouteEntry::new(
        Method::Get,
        path,
        Credential::Needs {
            verb: "use",
            resource_kind: kind.word(),
        },
        Audit::ReadNotRecorded,
    )))
}

/// One organization and workspace, a catalog `c` with a schema `s`, and per kind one object (`objects[kind]`,
/// at the kind's depth; the workspace's is the workspace). `holder`, `seen` and `gap` have `MANAGE` on every
/// object but the workspace (a workspace row flows to everything in it); `holder` has no `USE` anywhere above;
/// `seen` has `USE` on the workspace, `c` and `s`; `gap` has `USE` on the workspace only (a row on `c` would
/// flow to `s`), so it misses the `USE` in the middle of a data object's path; `stranger` holds nothing.
struct World {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    holder: Uuid,
    seen: Uuid,
    gap: Uuid,
    stranger: Uuid,
    objects: HashMap<&'static str, Uuid>,
    tree: HashMap<String, Vec<Node>>,
}

async fn grant(
    db: &TestDb,
    org: Uuid,
    ws: Uuid,
    kind: Kind,
    id: Uuid,
    verb: &str,
    to: Uuid,
) -> TestResult {
    let mut tx = db.store.workspace(org, ws).await?;
    sqlx::query(
        "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) \
         VALUES ($1, $2, gen_random_uuid(), $3, $4, $5, '', $6, $6)",
    )
    .bind(org)
    .bind(ws)
    .bind(kind.word())
    .bind(id.to_string())
    .bind(verb)
    .bind(to)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn world() -> Result<World, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let (org, ws) = (Uuid::new_v4(), Uuid::new_v4());
    let label = format!("l{}", org.simple());
    let (holder, seen, gap, stranger) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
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
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES \
         ($1, $2, 'service', $2::text, $2::text), ($1, $3, 'service', $3::text, $3::text), \
         ($1, $4, 'service', $4::text, $4::text), ($1, $5, 'service', $5::text, $5::text)",
    )
    .bind(org)
    .bind(holder)
    .bind(seen)
    .bind(gap)
    .bind(stranger)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let (c, s) = (Uuid::new_v4(), Uuid::new_v4());
    let above = [
        workspace_node(ws),
        node(Kind::Catalog, c),
        node(Kind::Schema, s),
        node(Kind::Volume, Uuid::new_v4()),
    ];
    let mut objects = HashMap::new();
    let mut tree = HashMap::new();
    for kind in Kind::ALL {
        let id = if kind == Kind::Workspace {
            ws
        } else {
            Uuid::new_v4()
        };
        let d = depth(kind);
        let mut path = above[..d].to_vec();
        path.push(if d == 0 {
            workspace_node(ws)
        } else {
            node(kind, id)
        });
        tree.insert(id.to_string(), path);
        objects.insert(kind.word(), id);
        if kind != Kind::Workspace {
            for who in [holder, seen, gap] {
                grant(&db, org, ws, kind, id, "MANAGE", who).await?;
            }
        }
    }
    grant(&db, org, ws, Kind::Workspace, ws, "USE", seen).await?;
    grant(&db, org, ws, Kind::Catalog, c, "USE", seen).await?;
    grant(&db, org, ws, Kind::Schema, s, "USE", seen).await?;
    grant(&db, org, ws, Kind::Workspace, ws, "USE", gap).await?;
    Ok(World {
        db,
        org,
        ws,
        holder,
        seen,
        gap,
        stranger,
        objects,
        tree,
    })
}

impl World {
    fn check(&self, cache: Arc<Cache>) -> DecisionCheck {
        let tree = Arc::new(Tree(self.tree.clone()));
        let mut check = DecisionCheck::new(self.db.store.clone(), cache);
        for kind in Kind::ALL {
            if kind != Kind::Workspace {
                check = check.with(kind.word(), tree.clone());
            }
        }
        check
    }

    async fn ask(
        &self,
        check: &DecisionCheck,
        who: Uuid,
        kind: Kind,
        entry: &'static RouteEntry,
        obj: &str,
    ) -> Result<(), ApiError> {
        let caller = Caller {
            org_id: self.org,
            principal_id: who,
        };
        let params = vec![
            ("ws".to_owned(), WorkspaceId::from_uuid(self.ws).to_string()),
            ("obj".to_owned(), obj.to_owned()),
        ];
        check
            .check(&caller, "use", kind.word(), entry, &params)
            .await
    }
}

#[tokio::test]
async fn every_kind_answers_a_hidden_object_as_an_absent_one() -> TestResult {
    let w = world().await?;
    let check = w.check(Arc::new(Cache::default()));
    let absent = Uuid::new_v4().to_string();
    for kind in Kind::ALL {
        let entry = route(kind);
        let id = w.objects[kind.word()].to_string();
        let k = kind.word();
        // Visible: `MANAGE` on the object (`USE` on the workspace's own) and `USE` on everything above it.
        assert_eq!(w.ask(&check, w.seen, kind, entry, &id).await, Ok(()), "{k}");
        let missing = if kind == Kind::Workspace {
            // The workspace's own route: an unknown workspace id is the absent case.
            let other = WorkspaceId::from_uuid(Uuid::new_v4()).to_string();
            let caller = Caller {
                org_id: w.org,
                principal_id: w.seen,
            };
            let params = vec![("ws".to_owned(), other), ("obj".to_owned(), id.clone())];
            check.check(&caller, "use", k, entry, &params).await
        } else {
            w.ask(&check, w.seen, kind, entry, &absent).await
        };
        let missing = missing
            .err()
            .ok_or(format!("{k}: an absent object was allowed"))?;
        // A grant on the object without `USE` above it gives nothing; a stranger likewise: both are the absent
        // object's answer, field for field.
        let hidden = w.ask(&check, w.holder, kind, entry, &id).await;
        assert_eq!(
            hidden,
            Err(missing.clone()),
            "{k}: holder without USE above"
        );
        let stranger = w.ask(&check, w.stranger, kind, entry, &id).await;
        assert_eq!(stranger, Err(missing.clone()), "{k}: stranger");
        // Only the mark inside the platform tells them apart, for the audit record of the refusal. A workspace that is
        // not there has it too: the record's writer looks.
        let marked =
            |answer: Result<(), ApiError>| answer.err().is_some_and(|e| e.hides().is_some());
        assert_eq!(missing.hides().is_some(), kind == Kind::Workspace, "{k}");
        assert!(marked(hidden) && marked(stranger), "{k}");
        // The missing `USE` in the middle of the path (on the catalog) hides every object below it.
        if depth(kind) >= 2 {
            let gap = w.ask(&check, w.gap, kind, entry, &id).await;
            assert_eq!(gap, Err(missing.clone()), "{k}: gap at the catalog");
        } else {
            assert_eq!(
                w.ask(&check, w.gap, kind, entry, &id).await,
                Ok(()),
                "{k}: gap"
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn an_absent_object_costs_one_decision_as_a_hidden_one_does() -> TestResult {
    let w = world().await?;
    let kind = Kind::Table;
    let entry = route(kind);
    let id = w.objects[kind.word()].to_string();

    let hidden_cache = Arc::new(Cache::default());
    let hidden = w
        .ask(&w.check(hidden_cache.clone()), w.holder, kind, entry, &id)
        .await;
    let absent_cache = Arc::new(Cache::default());
    let absent = w
        .ask(
            &w.check(absent_cache.clone()),
            w.holder,
            kind,
            entry,
            &Uuid::new_v4().to_string(),
        )
        .await;
    assert!(hidden.is_err());
    assert_eq!(hidden, absent);
    // `use` is cached (only `MANAGE` is not), so one entry each: the absent object was decided too.
    assert_eq!(hidden_cache.len(), 1);
    assert_eq!(absent_cache.len(), 1);
    Ok(())
}

/// One shared cache: a made-up id asked first does not make the next made-up id, or a hidden one, a cache hit.
/// Each costs its own store read (the cache grows by one per ask), so timing cannot tell them apart.
#[tokio::test]
async fn a_made_up_id_does_not_warm_the_cache_for_the_next_one() -> TestResult {
    let w = world().await?;
    let kind = Kind::Table;
    let entry = route(kind);
    let cache = Arc::new(Cache::default());
    let check = w.check(cache.clone());

    let first = w
        .ask(&check, w.holder, kind, entry, &Uuid::new_v4().to_string())
        .await;
    assert_eq!(cache.len(), 1);
    let second = w
        .ask(&check, w.holder, kind, entry, &Uuid::new_v4().to_string())
        .await;
    assert_eq!(cache.len(), 2);
    let hidden = w
        .ask(
            &check,
            w.holder,
            kind,
            entry,
            &w.objects[kind.word()].to_string(),
        )
        .await;
    assert_eq!(cache.len(), 3);
    assert!(hidden.is_err());
    assert_eq!(first, hidden);
    assert_eq!(second, hidden);
    Ok(())
}
