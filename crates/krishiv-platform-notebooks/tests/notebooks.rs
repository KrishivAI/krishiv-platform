// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The notebook routes against a test database: whose rows they are, how long a session lives, who gets a ticket.

use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::sync::{Arc, Mutex, PoisonError};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::access::{AccessCheck, CheckFuture, HoldsCheck, HoldsFuture};
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::internal::{InternalAuth, InternalCaller, Program, ProgramCaller};
use krishiv_platform_api::sandboxes::{
    CreateSandbox, SandboxFuture, SandboxKey, SandboxService, SandboxState, SandboxView, StopReason,
};
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteEntry, RouteTable};
use krishiv_platform_notebooks::routes::{entries, mount_notebooks};
use krishiv_platform_notebooks::seams::{
    ComputeFacts, ComputePick, Computes, Contents, ContentsRead, FileFacts, Files, GitCopies,
    Presented, Save, SaveHandle, SeamFuture, TicketClaims, TicketMint, TicketSubject, Upload,
    UploadUrl,
};
use krishiv_platform_notebooks::{Notebooks, internal};
use krishiv_platform_sandbox_backend::Image;
use krishiv_platform_store::{Store, TenantTx};
use krishiv_platform_testkit::{ManualClock, TestDb};
use krishiv_platform_types::{
    ApiError, ErrorCode, FileId, GitCopyId, KernelId, NotebookSessionId, PersonId, PlatformId,
    SandboxId, WorkspaceId,
};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

mod route;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

/// What the catalog, the computes and the signer answer and were asked.
#[derive(Default)]
struct Around {
    /// The path of each file.
    paths: HashMap<Uuid, String>,
    /// Who may not read any file.
    strangers: HashSet<Uuid>,
    /// Who may read but not write.
    readers: HashSet<Uuid>,
    computes: HashMap<String, Uuid>,
    /// The last handle of a take over is still saving.
    saving: bool,
    voided: Vec<(Uuid, i64)>,
    /// Whose Git copy it is and whether it merges.
    copies: HashMap<Uuid, (Uuid, bool)>,
    /// The signer has no key yet.
    keyless: bool,
    /// The object store signs no upload URL.
    unsigned: bool,
    /// Another save got there first.
    stale: bool,
    minted: Vec<TicketClaims>,
    /// The tickets the signer accepts.
    presented: HashMap<String, Presented>,
    /// Each read URL handed out: who asked, the file and how long it lives.
    read: Vec<(Uuid, Uuid, u32)>,
    /// Each save handle cut: its base, the editing generation and how long it lives.
    cut: Vec<(Uuid, i64, u32)>,
    /// Where a commit's transaction comes from.
    store: Option<(Uuid, Store)>,
}

#[derive(Clone, Default)]
struct Fakes(Arc<Mutex<Around>>);

impl Fakes {
    fn with<T>(&self, f: impl FnOnce(&mut Around) -> T) -> T {
        f(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl Files for Fakes {
    fn files<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        caller: &'a Caller,
        _workspace: Uuid,
        files: &'a [Uuid],
    ) -> SeamFuture<'a, Vec<FileFacts>> {
        let who = caller.principal_id;
        let found = self.with(|around| {
            files
                .iter()
                .filter(|_| !around.strangers.contains(&who))
                .filter_map(|id| {
                    around.paths.get(id).map(|path| FileFacts {
                        id: *id,
                        volume: Uuid::nil(),
                        path: path.clone(),
                        volume_name: "main.default.notes".to_owned(),
                        may_write: !around.readers.contains(&who),
                    })
                })
                .collect()
        });
        Box::pin(async move { Ok(found) })
    }

    fn void_saves<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        file: Uuid,
        generation: i64,
    ) -> SeamFuture<'a, ()> {
        self.with(|around| around.voided.push((file, generation)));
        Box::pin(async { Ok(()) })
    }

    fn save_open<'a>(&'a self, _tx: &'a mut TenantTx, _handle: Uuid) -> SeamFuture<'a, bool> {
        let saving = self.with(|around| around.saving);
        Box::pin(async move { Ok(saving) })
    }
}

impl Computes for Fakes {
    fn compute<'a>(
        &'a self,
        _caller: &'a Caller,
        _workspace: Uuid,
        pick: ComputePick<'a>,
    ) -> SeamFuture<'a, Option<ComputeFacts>> {
        let found = self.with(|around| {
            around
                .computes
                .iter()
                .find(|(name, id)| match pick {
                    ComputePick::Name(asked) => asked == name.as_str(),
                    ComputePick::Id(asked) => asked == **id,
                    ComputePick::Default => name.as_str() == "default",
                })
                .map(|(name, id)| ComputeFacts {
                    id: *id,
                    name: name.clone(),
                })
        });
        Box::pin(async move { Ok(found) })
    }
}

impl GitCopies for Fakes {
    fn merging<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        caller: &'a Caller,
        copy: Uuid,
    ) -> SeamFuture<'a, Option<bool>> {
        let found = self.with(|around| around.copies.get(&copy).copied());
        let person = caller.principal_id;
        Box::pin(async move {
            Ok(found.and_then(|(owner, merging)| (owner == person).then_some(merging)))
        })
    }
}

impl TicketMint for Fakes {
    fn mint(&self, claims: &TicketClaims) -> Result<String, ApiError> {
        self.with(|around| around.minted.push(claims.clone()));
        Ok("ticket".to_owned())
    }

    fn key_set(&self) -> Result<String, ApiError> {
        if self.with(|around| around.keyless) {
            return Err(ApiError::new(ErrorCode::Unavailable, "no signing key yet"));
        }
        Ok(json!({ "keys": [fake_key()] }).to_string())
    }

    fn verify(&self, ticket: &str, _now: Timestamp) -> Result<Presented, ApiError> {
        self.with(|around| around.presented.get(ticket).copied())
            .ok_or_else(|| ApiError::new(ErrorCode::PermissionDenied, "Not a ticket."))
    }
}

/// The public half of the key the fake signer holds, as a JSON Web Key.
fn fake_key() -> Value {
    json!({
        "kid": "one", "kty": "EC", "crv": "P-256", "alg": "ES256", "use": "sig",
        "x": "the-x-coordinate",
        "y": "the-y-coordinate",
    })
}

impl Contents for Fakes {
    fn cut_save<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _caller: &'a Caller,
        save: Save<'a>,
    ) -> SeamFuture<'a, SaveHandle> {
        self.with(|around| around.cut.push((save.base, save.generation, save.seconds)));
        Box::pin(async {
            Ok(SaveHandle {
                id: Uuid::new_v4(),
                staging_key: "staging/one".to_owned(),
            })
        })
    }

    fn upload_url<'a>(
        &'a self,
        _caller: &'a Caller,
        _workspace: Uuid,
        _file: &'a FileFacts,
        _handle: &'a SaveHandle,
        _upload: Upload<'a>,
    ) -> SeamFuture<'a, UploadUrl> {
        let unsigned = self.with(|around| around.unsigned);
        Box::pin(async move {
            if unsigned {
                return Err(ApiError::new(ErrorCode::NotReady, "no URL"));
            }
            Ok(UploadUrl {
                url: "https://bucket.example/upload".to_owned(),
                headers: vec![("x-check".to_owned(), "sum".to_owned())],
            })
        })
    }

    fn commit_save<'a>(
        &'a self,
        _caller: &'a Caller,
        workspace: Uuid,
        _file: &'a FileFacts,
        _handle: Uuid,
    ) -> SeamFuture<'a, (TenantTx, Uuid)> {
        let (store, stale) = self.with(|around| (around.store.clone(), around.stale));
        Box::pin(async move {
            if stale {
                return Err(ApiError::new(ErrorCode::Conflict, "saved by another"));
            }
            let (org, store) =
                store.ok_or_else(|| ApiError::new(ErrorCode::Internal, "no store"))?;
            let tx = store
                .workspace(org, workspace)
                .await
                .map_err(|_| ApiError::new(ErrorCode::Internal, "no transaction"))?;
            Ok((tx, Uuid::nil()))
        })
    }

    fn read_url<'a>(
        &'a self,
        caller: &'a Caller,
        _workspace: Uuid,
        file: &'a FileFacts,
        seconds: u32,
        _recorder: &'a Recorder,
    ) -> SeamFuture<'a, ContentsRead> {
        self.with(|around| around.read.push((caller.principal_id, file.id, seconds)));
        Box::pin(async {
            Ok(ContentsRead {
                url: Some("https://bucket.example/notebook".to_owned()),
                etag: Some("\"e1\"".to_owned()),
                path: "a.ipynb".to_owned(),
                size: 17,
                version: "v1".to_owned(),
                modified_at: "2026-12-30T00:00:00Z".to_owned(),
                modified_by: None,
            })
        })
    }

    fn current<'a>(
        &'a self,
        _caller: &'a Caller,
        _workspace: Uuid,
        _file: &'a FileFacts,
    ) -> SeamFuture<'a, ContentsRead> {
        Box::pin(async {
            Ok(ContentsRead {
                url: None,
                etag: None,
                path: "a.ipynb".to_owned(),
                size: 17,
                version: "v1".to_owned(),
                modified_at: "2026-12-30T00:00:00Z".to_owned(),
                modified_by: None,
            })
        })
    }
}

/// Everybody but `removed` may use the workspace; `admin` manages it.
#[derive(Clone, Copy)]
struct Access {
    admin: Uuid,
    removed: Uuid,
}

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

impl HoldsCheck for Access {
    fn holds<'a>(
        &'a self,
        caller: &'a Caller,
        verb: &'static str,
        resource_kind: &'static str,
        params: &'a [(String, String)],
    ) -> HoldsFuture<'a> {
        let held = params.iter().any(|(name, _)| name == "ws")
            && match (verb, resource_kind) {
                ("use", "workspace") => caller.principal_id != self.removed,
                ("manage", "workspace") => caller.principal_id == self.admin,
                _ => false,
            };
        Box::pin(async move { Ok(held) })
    }
}

struct World {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    ann: Uuid,
    bob: Uuid,
    /// Manages the workspace.
    cat: Uuid,
    /// No longer holds `use` on the workspace.
    dan: Uuid,
    file: Uuid,
    fakes: Fakes,
    clock: Arc<ManualClock>,
    notebooks: Notebooks,
}

async fn world() -> TestResult<World> {
    let db = TestDb::new().await?;
    let [org, ws, ann, bob, cat, dan, file, small, large] = std::array::from_fn(|_| Uuid::new_v4());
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
    for (id, name) in [(ann, "ann"), (bob, "bob"), (cat, "cat")] {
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
    // The rows a session's compute name is read from.
    let mut tx = db.store.workspace(org, ws).await?;
    for (id, name) in [(small, "default"), (large, "big")] {
        sqlx::query(
            "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
             backend, spark_version, owner_principal, created_by) \
             VALUES ($1, $2, $3, $4, $4, rpad($4, 26, 'a'), 'shared', 'small', 'sql', 'local', '4.1', $5, $5)",
        )
        .bind(org)
        .bind(ws)
        .bind(id)
        .bind(name)
        .bind(cat)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;

    let fakes = Fakes::default();
    fakes.with(|around| around.store = Some((org, db.store.clone())));
    fakes.with(|around| {
        around
            .paths
            .insert(file, "/Volumes/main/default/notes/a.ipynb".to_owned());
        around.computes = HashMap::from([("default".to_owned(), small), ("big".to_owned(), large)]);
    });
    let clock = Arc::new(ManualClock::at("2026-12-18T10:00:00Z".parse()?));
    let notebooks = Notebooks::new(
        db.store.clone(),
        Arc::new(Access {
            admin: cat,
            removed: dan,
        }),
        Arc::new(fakes.clone()),
        Arc::new(fakes.clone()),
        Arc::new(fakes.clone()),
        Arc::new(fakes.clone()),
        clock.clone(),
    )
    .with_contents(Arc::new(fakes.clone()));
    Ok(World {
        db,
        org,
        ws,
        ann,
        bob,
        cat,
        dan,
        file,
        fakes,
        clock,
        notebooks,
    })
}

impl World {
    /// The routes as `person` sees them.
    fn app(&self, person: Uuid) -> TestResult<Router> {
        let table = RouteTable::new(entries()).map_err(|problem| format!("{problem:?}"))?;
        let router = ApiRouter::new(table, Listener::Public)
            .access(Arc::new(Access {
                admin: self.cat,
                removed: self.dan,
            }))
            .authenticate(Extension(Caller {
                org_id: self.org,
                principal_id: person,
            }));
        Ok(mount_notebooks(router, &self.notebooks)?.finish((), FrameConfig::default())?)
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
            .uri(format!("/api/v1/w/{ws}/{path}"))
            .header("user-agent", "notebook-tests");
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

    fn file_id(&self) -> String {
        FileId::from_uuid(self.file).to_string()
    }

    async fn open(&self, person: Uuid) -> TestResult<(StatusCode, Value)> {
        let body = json!({ "file_id": self.file_id() });
        self.call(person, "POST", "notebook-sessions", Some(body))
            .await
    }

    async fn ticket(&self, person: Uuid, right: &str) -> TestResult<(StatusCode, Value)> {
        let body = json!({ "file_id": self.file_id(), "right": right });
        self.call(person, "POST", "notebook-tickets", Some(body))
            .await
    }

    async fn take_over(&self, person: Uuid) -> TestResult<(StatusCode, Value)> {
        let body = json!({ "file_id": self.file_id(), "right": "edit", "take_over": true });
        self.call(person, "POST", "notebook-tickets", Some(body))
            .await
    }

    /// The internal routes as the program `role` calls them.
    fn internal(&self, program: Program, role: &'static str) -> TestResult<Router> {
        let table = RouteTable::new(internal::entries()).map_err(|p| format!("{p:?}"))?;
        let router = ApiRouter::internal(
            table,
            Listener::ProgramInternal,
            Arc::new(AsProgram(program, role)),
        )?;
        Ok(internal::mount(router, &self.notebooks)?.finish((), FrameConfig::default())?)
    }

    /// The relay asks to read `file` with `ticket`.
    async fn read(
        &self,
        role: &'static str,
        file: Uuid,
        ticket: &str,
    ) -> TestResult<(StatusCode, Value)> {
        self.authorize(role, "read", file, ticket).await
    }

    /// The relay asks `verb` of `file` with `ticket`.
    async fn authorize(
        &self,
        role: &'static str,
        verb: &str,
        file: Uuid,
        ticket: &str,
    ) -> TestResult<(StatusCode, Value)> {
        let body = json!({
            "file_id": FileId::from_uuid(file).to_string(),
            "verb": verb,
            "ticket": ticket,
        });
        let request = Request::post("/internal/v1/notebook-files:authorize")
            .header("user-agent", "notebook-tests")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))?;
        let response = self
            .internal(Program::Dataplane, role)?
            .oneshot(request)
            .await?;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 16).await?;
        Ok((status, serde_json::from_slice(&bytes)?))
    }

    /// A ticket the signer accepts as `person`'s for `file`.
    fn present(&self, ticket: &str, person: Uuid, file: Uuid) {
        let presented = Presented {
            org: self.org,
            workspace: self.ws,
            file,
            person,
            generation: None,
            run: false,
        };
        self.fakes
            .with(|around| around.presented.insert(ticket.to_owned(), presented));
    }

    /// Gives `person` the edit of the notebook and a ticket the signer accepts as theirs.
    async fn edits(&self, ticket: &str, person: Uuid) -> TestResult<i64> {
        let (status, answer) = self.take_over(person).await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
        let generation = self
            .fakes
            .with(|around| around.minted.last().and_then(|claims| claims.generation))
            .ok_or("an edit ticket has a generation")?;
        self.present(ticket, person, self.file);
        self.fakes.with(|around| {
            if let Some(presented) = around.presented.get_mut(ticket) {
                presented.generation = Some(generation);
            }
        });
        Ok(generation)
    }

    /// The relay posts `body` to the internal route `path`.
    async fn relay(&self, path: &str, body: Value) -> TestResult<(StatusCode, Value)> {
        let request = Request::post(format!("/internal/v1/{path}"))
            .header("user-agent", "notebook-tests")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))?;
        let response = self
            .internal(Program::Dataplane, "relay")?
            .oneshot(request)
            .await?;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 16).await?;
        Ok((status, serde_json::from_slice(&bytes)?))
    }

    async fn save(&self, ticket: &str, base: Uuid) -> TestResult<(StatusCode, Value)> {
        let body = json!({
            "file_id": self.file_id(),
            "verb": "write",
            "ticket": ticket,
            "base_version": base.to_string(),
            "size": 17,
            "checksum_sha256": SHA256,
        });
        self.relay("notebook-files:authorize", body).await
    }

    /// A live kernel of `person`'s session, as a start will write it.
    async fn kernel(&self, person: Uuid, session: &str) -> TestResult<Uuid> {
        let id = Uuid::new_v4();
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO notebook_kernels \
             (org_id, workspace_id, id, session_id, file_id, person_id, language, kernel_no, state) \
             VALUES ($1, $2, $3, $4, $5, $6, 'python', 1, 'ready')",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(id)
        .bind(session.parse::<NotebookSessionId>()?.as_uuid())
        .bind(self.file)
        .bind(person)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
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

/// Proves one fixed program caller.
#[derive(Debug)]
struct AsProgram(Program, &'static str);

impl InternalAuth for AsProgram {
    fn caller(&self, _request: &axum::extract::Request) -> Result<InternalCaller, ApiError> {
        Ok(InternalCaller::Program(ProgramCaller {
            program: self.0,
            role: self.1.to_owned(),
            install_id: Uuid::nil(),
        }))
    }
}

#[tokio::test]
async fn only_the_relay_reads_the_ticket_keys() -> TestResult {
    let world = world().await?;
    let asked = || Request::get("/internal/v1/notebook-ticket-keys").body(Body::empty());
    let cases = [
        (Program::Dataplane, "relay", StatusCode::OK),
        (Program::Platformd, "platform-mcp", StatusCode::OK),
        (Program::Dataplane, "default", StatusCode::FORBIDDEN),
        (Program::Dataplane, "files", StatusCode::FORBIDDEN),
        (Program::Platformd, "statements", StatusCode::FORBIDDEN),
        (Program::Router, "default", StatusCode::FORBIDDEN),
    ];
    for (program, role, expected) in cases {
        let response = world.internal(program, role)?.oneshot(asked()?).await?;
        assert_eq!(response.status(), expected, "{program:?} {role}");
        if expected == StatusCode::OK {
            let bytes = to_bytes(response.into_body(), 1 << 16).await?;
            let keys: Value = serde_json::from_slice(&bytes)?;
            assert_eq!(keys, json!({ "keys": [fake_key()] }), "{program:?} {role}");
        }
    }
    world.fakes.with(|around| around.keyless = true);
    let router = world.internal(Program::Dataplane, "relay")?;
    let response = router.oneshot(asked()?).await?;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    Ok(())
}

/// The SHA-256 of 17 zero bytes, as the store takes it.
const SHA256: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

#[tokio::test]
async fn only_who_holds_the_edit_saves() -> TestResult {
    let world = world().await?;
    let (ann, bob, base) = (world.ann, world.bob, Uuid::new_v4());
    let first = world.edits("anns", ann).await?;

    let (status, answer) = world.save("anns", base).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["url"], "https://bucket.example/upload");
    assert_eq!(answer["headers"], json!([["x-check", "sum"]]));
    text(&answer, "handle_id")?;
    assert_eq!(world.fakes.with(|a| a.cut.clone()), [(base, first, 300)]);

    // A ticket that only reads saves nothing.
    world.present("reads", ann, world.file);
    let (status, answer) = world.save("reads", base).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");

    // A checksum that is no SHA-256 cuts no handle.
    let body = json!({
        "file_id": world.file_id(),
        "verb": "write",
        "ticket": "anns",
        "base_version": base.to_string(),
        "size": 17,
        "checksum_sha256": "sum",
    });
    let (status, answer) = world
        .relay("notebook-files:authorize", body.clone())
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert_eq!(world.fakes.with(|a| a.cut.len()), 1);

    // A version token that is none of ours names no version: the notebook was changed, which is not a retry.
    let mut foreign = body;
    foreign["base_version"] = json!("v7");
    foreign["checksum_sha256"] = json!(SHA256);
    let (status, answer) = world.relay("notebook-files:authorize", foreign).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(
        answer["error"]["class"], "KRISHIV_NOTEBOOK_CHANGED",
        "{answer}"
    );

    // Bob asks to take over: Ann gets one last save, on a short handle.
    let (status, answer) = world.take_over(bob).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{answer}");
    // A save that got no URL is not that last one, also where signing took so long that its handle ended.
    world.fakes.with(|around| around.unsigned = true);
    let (status, answer) = world.save("anns", base).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(answer["error"]["code"], "not_ready", "{answer}");
    world.fakes.with(|around| around.unsigned = false);
    // A handle just cut is open.
    world.fakes.with(|around| around.saving = true);
    let (status, answer) = world.save("anns", base).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(world.fakes.with(|a| a.cut.last().map(|c| c.2)), Some(5));
    let (status, answer) = world.save("anns", base).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");

    // Once that save has ended the edit is Bob's, and Ann's ticket is of an old generation.
    world.fakes.with(|around| around.saving = false);
    world.edits("bobs", bob).await?;
    let (status, answer) = world.save("anns", base).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    let (status, answer) = world.save("bobs", base).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    Ok(())
}

#[tokio::test]
async fn a_commit_is_recorded_and_needs_the_right_to_write() -> TestResult {
    let world = world().await?;
    let ann = world.ann;
    world.edits("anns", ann).await?;
    let body = json!({
        "file_id": world.file_id(),
        "handle_id": Uuid::new_v4().to_string(),
        "ticket": "anns",
    });

    let (status, answer) = world.relay("notebook-files:commit", body.clone()).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["version"], Uuid::nil().to_string());
    let recorded = world
        .count("SELECT count(*) FROM audit_records WHERE action = 'file.commit'")
        .await?;
    assert_eq!(recorded, 1);

    // A commit that was allowed and fails is recorded too.
    world.fakes.with(|around| around.stale = true);
    let (status, answer) = world.relay("notebook-files:commit", body.clone()).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    let failed = world
        .count("SELECT count(*) FROM audit_records WHERE action = 'file.commit' AND outcome = 'failed'")
        .await?;
    assert_eq!(failed, 1);

    world.fakes.with(|around| around.readers.insert(ann));
    let (status, answer) = world.relay("notebook-files:commit", body).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    Ok(())
}

#[tokio::test]
async fn a_ticket_reads_its_notebook_only_while_its_person_may() -> TestResult {
    let world = world().await?;
    let (ann, file) = (world.ann, world.file);
    world.present("anns", ann, file);
    world.present("dans", world.dan, file);
    world.present("elsewhere", ann, Uuid::new_v4());

    let (status, answer) = world.read("relay", file, "anns").await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["url"], "https://bucket.example/notebook");
    assert_eq!(answer["etag"], "\"e1\"");
    assert_eq!(answer["volume"], "main.default.notes");
    assert_eq!(answer["path"], "a.ipynb");
    assert_eq!(answer["version"], "v1");
    assert_eq!(answer["size"], 17);
    // The check after the bytes hands out no URL and is no download.
    let reads = world.fakes.with(|around| around.read.len());
    let (status, checked) = world.authorize("relay", "check", file, "anns").await?;
    assert_eq!(status, StatusCode::OK, "{checked}");
    assert_eq!(checked["url"], Value::Null);
    assert_eq!(checked["version"], "v1");
    assert_eq!(world.fakes.with(|around| around.read.len()), reads);
    let (status, _) = world.authorize("relay", "check", file, "dans").await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(world.fakes.with(|a| a.read.clone()), [(ann, file, 300)]);

    for (role, ticket, expected) in [
        ("files", "anns", StatusCode::FORBIDDEN),
        ("relay", "forged", StatusCode::FORBIDDEN),
        ("relay", "elsewhere", StatusCode::FORBIDDEN),
        ("relay", "dans", StatusCode::NOT_FOUND),
    ] {
        let (status, answer) = world.read(role, file, ticket).await?;
        assert_eq!(status, expected, "{role} {ticket}: {answer}");
    }

    // The right to the file is asked again on each call, not taken from the ticket.
    world.fakes.with(|around| around.strangers.insert(ann));
    let (status, answer) = world.read("relay", file, "anns").await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");

    assert_eq!(world.fakes.with(|a| a.read.len()), 1);
    Ok(())
}

/// The sandbox manager of the kernel tests: what it was asked, and which sandboxes still run.
#[derive(Default)]
struct Boxes {
    running: HashSet<SandboxId>,
    created: Vec<SandboxId>,
    stops: Vec<StopReason>,
    /// The next create fails.
    refuses: bool,
}

#[derive(Default)]
struct Sandboxes(Mutex<Boxes>);

impl std::fmt::Debug for Sandboxes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Sandboxes")
    }
}

impl Sandboxes {
    fn lock(&self) -> std::sync::MutexGuard<'_, Boxes> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn running(id: SandboxId) -> SandboxView {
    SandboxView {
        id,
        state: SandboxState::Running,
        endpoint: None,
        end: None,
        stop: None,
        problem: None,
        finished_at: None,
        results: Vec::new(),
    }
}

fn unknown() -> ApiError {
    ApiError::new(ErrorCode::NotFound, "no such sandbox")
}

impl SandboxService for Sandboxes {
    fn create(&self, create: CreateSandbox) -> SandboxFuture<'_, SandboxView> {
        Box::pin(async move {
            let mut boxes = self.lock();
            if boxes.refuses {
                return Err(ApiError::new(ErrorCode::Unavailable, "no room"));
            }
            boxes.created.push(create.id);
            boxes.running.insert(create.id);
            Ok(running(create.id))
        })
    }

    fn keep(&self, _: SandboxKey) -> SandboxFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }

    fn get(&self, key: SandboxKey) -> SandboxFuture<'_, SandboxView> {
        Box::pin(async move {
            let known = self.lock().running.contains(&key.id);
            known.then(|| running(key.id)).ok_or_else(unknown)
        })
    }

    fn set_compute(
        &self,
        _: SandboxKey,
        _: krishiv_platform_types::ComputeId,
    ) -> SandboxFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }

    fn stop(&self, key: SandboxKey, reason: StopReason) -> SandboxFuture<'_, ()> {
        Box::pin(async move {
            let mut boxes = self.lock();
            if !boxes.running.remove(&key.id) {
                return Err(unknown());
            }
            boxes.stops.push(reason);
            Ok(())
        })
    }
}

/// The world with kernels, Ann's session of the notebook, and her ticket `anns-run`.
async fn kernel_world() -> TestResult<(World, Arc<Sandboxes>, String)> {
    let mut world = world().await?;
    let sandboxes = Arc::new(Sandboxes::default());
    world.notebooks = world
        .notebooks
        .clone()
        .with_kernels(sandboxes.clone(), Image::Host);
    let (status, answer) = world.open(world.ann).await?;
    assert!(status.is_success(), "{answer}");
    let session = text(&answer, "id")?.to_owned();
    world.runs("anns-run", world.ann);
    Ok((world, sandboxes, session))
}

impl World {
    /// A ticket to run that the signer accepts as `person`'s.
    fn runs(&self, ticket: &str, person: Uuid) {
        self.present(ticket, person, self.file);
        self.fakes.with(|around| {
            if let Some(presented) = around.presented.get_mut(ticket) {
                presented.run = true;
            }
        });
    }

    async fn start(&self, ticket: &str, session: &str) -> TestResult<(StatusCode, Value)> {
        let body = json!({ "ticket": ticket, "session_id": session });
        self.relay("kernels:start", body).await
    }

    async fn live_kernels(&self) -> TestResult<i64> {
        self.count("SELECT count(*) FROM notebook_kernels WHERE state <> 'stopped'")
            .await
    }
}

#[tokio::test]
async fn one_kernel_starts_for_the_tickets_person_and_only_them() -> TestResult {
    let (world, sandboxes, session) = kernel_world().await?;
    world.present("anns-read", world.ann, world.file);
    world.runs("bobs-run", world.bob);
    for (ticket, expected) in [
        ("anns-read", StatusCode::FORBIDDEN),
        ("forged", StatusCode::FORBIDDEN),
        ("bobs-run", StatusCode::NOT_FOUND),
    ] {
        let (status, answer) = world.start(ticket, &session).await?;
        assert_eq!(status, expected, "{ticket}: {answer}");
    }
    assert!(sandboxes.lock().created.is_empty());

    let (first, second) = tokio::join!(
        world.start("anns-run", &session),
        world.start("anns-run", &session)
    );
    let (first, second) = (first?, second?);
    assert_eq!(first.0, StatusCode::OK, "{}", first.1);
    assert_eq!(second.0, StatusCode::OK, "{}", second.1);
    assert_eq!(first.1["id"], second.1["id"]);
    assert_eq!(sandboxes.lock().created.len(), 1);

    world.notebooks.keep_kernels(false).await?;
    let (_, answer) = world.start("anns-run", &session).await?;
    assert_eq!(answer["state"], "ready", "{answer}");

    let kernel = text(&answer, "id")?.to_owned();
    let stop = format!("notebook-sessions/{session}/kernels/{kernel}:stop");
    let (status, answer) = world.call(world.bob, "POST", &stop, None).await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");
    assert_eq!(sandboxes.lock().running.len(), 1);
    let (status, answer) = world.call(world.ann, "POST", &stop, None).await?;
    assert!(status.is_success(), "{answer}");
    assert!(sandboxes.lock().running.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_kernel_ends_with_the_right_or_the_session_it_ran_for() -> TestResult {
    for lost_right in [true, false] {
        let (world, sandboxes, session) = kernel_world().await?;
        let (status, answer) = world.start("anns-run", &session).await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
        world.notebooks.keep_kernels(true).await?;
        assert_eq!(world.live_kernels().await?, 1);

        if lost_right {
            world
                .fakes
                .with(|around| around.strangers.insert(world.ann));
        } else {
            let path = format!("notebook-sessions/{session}");
            let (status, answer) = world.call(world.ann, "DELETE", &path, None).await?;
            assert!(status.is_success(), "{answer}");
        }
        world.notebooks.keep_kernels(true).await?;
        assert_eq!(world.live_kernels().await?, 0, "lost right: {lost_right}");
        assert!(
            sandboxes.lock().running.is_empty(),
            "lost right: {lost_right}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_start_that_fails_or_is_cut_off_leaves_no_live_kernel() -> TestResult {
    let (world, sandboxes, session) = kernel_world().await?;
    sandboxes.lock().refuses = true;
    let (status, answer) = world.start("anns-run", &session).await?;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{answer}");
    assert_eq!(world.live_kernels().await?, 0);

    // As after a `platformd` that ended between the row and the sandbox: the manager does not know it.
    sandboxes.lock().refuses = false;
    let (status, answer) = world.start("anns-run", &session).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    sandboxes.lock().running.clear();
    world.clock.advance(SignedDuration::from_mins(2));
    world.notebooks.keep_kernels(true).await?;
    assert_eq!(world.live_kernels().await?, 0);
    Ok(())
}
