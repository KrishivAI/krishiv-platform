// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The Git routes against a test database: whose copies they are, what refuses an operation, how a merge is settled.

use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::sync::{Arc, Mutex, PoisonError};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use jiff::Timestamp;
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteEntry, RouteTable};
use krishiv_platform_git::Git;
use krishiv_platform_git::housekeeping::AgedOperations;
use krishiv_platform_git::routes::{entries, mount_git};
use krishiv_platform_git::seams::{
    Folders, QueuedOperation, Runner, SeamFuture, SecretFacts, Secrets, Sides, TakenSide, Work,
};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::queue::housekeeping::Work as _;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{ApiError, ErrorCode, GitCopyId, PlatformId, WorkspaceId};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

mod route;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

/// What the other modules know and were asked.
#[derive(Default)]
struct Around {
    secrets: HashMap<String, SecretFacts>,
    /// Secrets nobody may read any more.
    taken_away: HashSet<Uuid>,
    /// Folders with files in them.
    full: HashSet<String>,
    /// `side absent folder path` of each side that was taken.
    taken: Vec<String>,
    forgotten: Vec<Uuid>,
    queued: Vec<QueuedOperation>,
    runner_fails: bool,
}

#[derive(Clone, Default)]
struct Fakes(Arc<Mutex<Around>>);

impl Fakes {
    fn with<T>(&self, work: impl FnOnce(&mut Around) -> T) -> T {
        work(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl Secrets for Fakes {
    fn named<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _caller: &'a Caller,
        _workspace: Uuid,
        secret: &'a str,
    ) -> SeamFuture<'a, Option<SecretFacts>> {
        let found = self.with(|around| around.secrets.get(secret).cloned());
        Box::pin(async move { Ok(found) })
    }

    fn readable<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _caller: &'a Caller,
        _workspace: Uuid,
        secrets: &'a [Uuid],
    ) -> SeamFuture<'a, Vec<SecretFacts>> {
        let found = self.with(|around| {
            around
                .secrets
                .values()
                .filter(|facts| secrets.contains(&facts.id))
                .filter(|facts| !around.taken_away.contains(&facts.id))
                .cloned()
                .collect()
        });
        Box::pin(async move { Ok(found) })
    }
}

impl Folders for Fakes {
    fn is_empty<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _caller: &'a Caller,
        _workspace: Uuid,
        folder: &'a str,
    ) -> SeamFuture<'a, bool> {
        let empty = self.with(|around| !around.full.contains(folder));
        Box::pin(async move { Ok(empty) })
    }
}

impl Sides for Fakes {
    fn take<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _caller: &'a Caller,
        _workspace: Uuid,
        taken: TakenSide<'a>,
    ) -> SeamFuture<'a, ()> {
        let TakenSide {
            side,
            absent,
            folder,
            path,
            ..
        } = taken;
        self.with(|around| {
            around
                .taken
                .push(format!("{side} {absent} {folder} {path}"));
        });
        Box::pin(async { Ok(()) })
    }

    fn forget<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _caller: &'a Caller,
        _workspace: Uuid,
        copy: Uuid,
    ) -> SeamFuture<'a, ()> {
        self.with(|around| around.forgotten.push(copy));
        Box::pin(async { Ok(()) })
    }
}

impl Runner for Fakes {
    fn start(&self, queued: QueuedOperation) -> SeamFuture<'_, ()> {
        let fails = self.with(|around| {
            around.queued.push(queued);
            around.runner_fails
        });
        Box::pin(async move {
            if fails {
                return Err(ApiError::new(ErrorCode::Unavailable, "No room."));
            }
            Ok(())
        })
    }
}

/// Everybody may use the workspace.
#[derive(Clone, Copy)]
struct Access;

impl AccessCheck for Access {
    fn check<'a>(
        &'a self,
        _caller: &'a Caller,
        verb: &'static str,
        resource_kind: &'static str,
        _entry: &'static RouteEntry,
        _params: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        let allowed = (verb, resource_kind) == ("use", "workspace");
        Box::pin(async move { allowed.then_some(()).ok_or_else(ApiError::not_found) })
    }
}

const REPO: &str = "https://git.example.com/team/reports.git";

struct World {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    ann: Uuid,
    bob: Uuid,
    /// The id of the secret `token`.
    token: Uuid,
    fakes: Fakes,
    git: Git,
}

async fn world() -> TestResult<World> {
    let db = TestDb::new().await?;
    let [org, ws, ann, bob, token] = std::array::from_fn(|_| Uuid::new_v4());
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
    for (id, name) in [(ann, "ann"), (bob, "bob")] {
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             VALUES ($1, $2, 'person', $3, $3, $4, $4)",
        )
        .bind(org)
        .bind(id)
        .bind(name)
        .bind(format!("{name}@example.com"))
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;

    let fakes = Fakes::default();
    fakes.with(|around| {
        for (name, id, host) in [
            ("token", token, Some("git.example.com")),
            ("elsewhere", Uuid::new_v4(), Some("other.example.com")),
            ("password", Uuid::new_v4(), None),
        ] {
            let facts = SecretFacts {
                id,
                public_id: format!("secret-{name}"),
                name: name.to_owned(),
                git_host: host.map(str::to_owned),
            };
            around.secrets.insert(name.to_owned(), facts);
        }
    });
    let git = Git::new(
        db.store.clone(),
        Arc::new(fakes.clone()),
        Arc::new(fakes.clone()),
        Arc::new(fakes.clone()),
        Arc::new(fakes.clone()),
    );
    Ok(World {
        db,
        org,
        ws,
        ann,
        bob,
        token,
        fakes,
        git,
    })
}

impl World {
    /// The routes as `person` sees them.
    fn app(&self, person: Uuid) -> TestResult<Router> {
        let table = RouteTable::new(entries()).map_err(|problem| format!("{problem:?}"))?;
        let router = ApiRouter::new(table, Listener::Public)
            .access(Arc::new(Access))
            .authenticate(Extension(Caller {
                org_id: self.org,
                principal_id: person,
            }));
        Ok(mount_git(router, &self.git)?.finish((), FrameConfig::default())?)
    }

    /// One call by `person`; `path` starts after the workspace.
    async fn call(
        &self,
        person: Uuid,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> TestResult<(StatusCode, Value)> {
        let ws = WorkspaceId::from_uuid(self.ws);
        let mut request = Request::builder()
            .method(method)
            .uri(format!("/api/v1/w/{ws}/{path}"));
        let body = match body {
            Some(body) => {
                request = request.header("content-type", "application/json");
                Body::from(body.to_string())
            }
            None => Body::empty(),
        };
        let response = self.app(person)?.oneshot(request.body(body)?).await?;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 20).await?;
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        Ok((status, value))
    }

    async fn ann(&self, method: &str, path: &str, body: Option<Value>) -> TestResult<(u16, Value)> {
        let (status, answer) = self.call(self.ann, method, path, body).await?;
        Ok((status.as_u16(), answer))
    }

    /// Ann's clone into `folder`, still queued.
    async fn clone_into(&self, folder: &str) -> TestResult<(u16, Value)> {
        let body =
            json!({ "repo_url": REPO, "branch": "main", "secret": "token", "folder": folder });
        self.ann("POST", "git-copies", Some(body)).await
    }

    /// The public id of a copy of Ann's whose clone is done, with one changed file.
    async fn filled(&self) -> TestResult<String> {
        let (status, answer) = self.clone_into("reports").await?;
        assert_eq!(status, 202, "{answer}");
        let id = text(&answer, "id")?.to_owned();
        self.end_operations().await?;
        self.on_copy(
            &id,
            "UPDATE git_copies SET repository_key = 'r.pack', head = repeat('a', 40), changes_total = 1, \
             changes = '[{\"path\": \"a.ipynb\", \"change\": \"modified\"}]' WHERE id = $1",
        )
        .await?;
        Ok(id)
    }

    /// `filled`, and a pull that left two conflicts: both sides changed `a.ipynb`, theirs deleted `dir/b c.py`.
    async fn merging(&self) -> TestResult<String> {
        let id = self.filled().await?;
        self.on_copy(
            &id,
            "UPDATE git_copies SET merge_operation_id = gen_random_uuid(), theirs = repeat('b', 40), \
             pre_pull_head = head WHERE id = $1",
        )
        .await?;
        self.on_copy(
            &id,
            "INSERT INTO git_conflicts (org_id, workspace_id, copy_id, n, path, mine_size, mine_hash, theirs_size, \
             theirs_hash) \
             SELECT org_id, workspace_id, id, 1, 'a.ipynb', 3, sha256('one'), 4, sha256('four') \
             FROM git_copies WHERE id = $1",
        )
        .await?;
        self.on_copy(
            &id,
            "INSERT INTO git_conflicts (org_id, workspace_id, copy_id, n, path, mine_size, mine_hash) \
             SELECT org_id, workspace_id, id, 2, 'dir/b c.py', 3, sha256('two') FROM git_copies WHERE id = $1",
        )
        .await?;
        Ok(id)
    }

    /// Runs `sql` with the copy's id as `$1`.
    async fn on_copy(&self, copy: &str, sql: &'static str) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(sql)
            .bind(copy.parse::<GitCopyId>()?.as_uuid())
            .execute(&mut *tx)
            .await?;
        Ok(tx.commit().await?)
    }

    /// Every live operation ends well, as the sandbox will report it.
    async fn end_operations(&self) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "UPDATE git_operations SET state = 'done', ended_at = now() WHERE state IN ('queued', 'running')",
        )
        .execute(&mut *tx)
        .await?;
        Ok(tx.commit().await?)
    }

    async fn count(&self, sql: &'static str) -> TestResult<i64> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        Ok(sqlx::query_scalar(sql).fetch_one(&mut *tx).await?)
    }
}

/// The text at `name` in an answer.
fn text<'a>(value: &'a Value, name: &str) -> TestResult<&'a str> {
    value
        .get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("no text {name} in {value}").into())
}

/// Status and class of a refusal.
fn refusal((status, answer): &(u16, Value)) -> (u16, &str) {
    let class = answer.pointer("/error/class").and_then(Value::as_str);
    (*status, class.unwrap_or_default())
}

#[tokio::test]
async fn an_open_merge_keeps_its_pull_past_the_time_ended_operations_are_kept() -> TestResult {
    let w = world().await?;
    let id = w.merging().await?;
    // The pull of the open merge, and one more operation, both ended long ago.
    w.on_copy(
        &id,
        "INSERT INTO git_operations (org_id, workspace_id, id, copy_id, kind, state, ended_at) \
         SELECT org_id, workspace_id, merge_operation_id, id, 'pull', 'done', now() - interval '31 days' \
         FROM git_copies WHERE id = $1",
    )
    .await?;
    w.on_copy(
        &id,
        "INSERT INTO git_operations (org_id, workspace_id, id, copy_id, kind, state, ended_at) \
         SELECT org_id, workspace_id, gen_random_uuid(), id, 'status', 'done', now() - interval '31 days' \
         FROM git_copies WHERE id = $1",
    )
    .await?;
    let work = AgedOperations::new(w.db.store.clone());
    let mut tx = w.db.store.cross_organization().await?;
    work.run(&mut tx, Timestamp::now()).await?;
    tx.commit().await?;
    let old = "SELECT count(*) FROM git_operations WHERE ended_at < now() - interval '30 days'";
    assert_eq!(w.count(old).await?, 1);
    let pull =
        "SELECT count(*) FROM git_operations o JOIN git_copies c ON c.merge_operation_id = o.id";
    assert_eq!(w.count(pull).await?, 1);
    Ok(())
}
