// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A plug-in of its own crate on a real Postgres: it upgrades a database of the open platform that holds rows, its
//! routes keep the workspaces apart, and a restore and a purge treat its table as declared. A sign-in method of the
//! same crate signs a person in, and its directory adds people and teams.

mod method;
mod notes;
mod people;

use std::error::Error;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use jiff::{Timestamp, ToSpan as _};
use krishiv_platform_api::limits::RequestLimits;
use krishiv_platform_computes::admission::Admission;
use krishiv_platform_http::openapi::{Surface, document};
use krishiv_platform_identity::secret_ref::EnvOrFile;
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::sign_in_provider::{self, NewSignInProvider};
use krishiv_platform_identity::token::{self, Expiry, NewRow};
use krishiv_platform_identity::{TokenKind, TokenScope};
use krishiv_platform_outbound::Egress;
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_store::queue::housekeeping::{Step, Work as _};
use krishiv_platform_store::restore::{self, Restored};
use krishiv_platform_store::roles::Role;
use krishiv_platform_tenancy::purge::{Kinds, WorkspacePurge};
use krishiv_platform_testkit::{TestDb, catalog};
use krishiv_platform_types::{PersonId, PlatformId as _, TeamId, WorkspaceId};
use platformd::Extensions;
use platformd::ext::plugin_suite;
use platformd::serve::{ServeConfig, ServeError, start_with};
use platformd::settings_file::JobSettings;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use uuid::Uuid;

use method::{METHOD, PROVIDER, Posted};
use notes::{LIST_NOTES, Notes, SET, SET_NOTE, TABLE};
use people::SYNC_PERSON;

type TestResult = Result<(), Box<dyn Error>>;

fn with_notes() -> Extensions {
    Extensions {
        plugins: vec![Arc::new(Notes::default())],
        ..Extensions::open()
    }
}

fn config(db: &TestDb) -> Result<ServeConfig, Box<dyn Error>> {
    let any: SocketAddr = "127.0.0.1:0".parse()?;
    Ok(ServeConfig {
        app: db.options(Role::App),
        cross_org: db.options(Role::CrossOrg),
        position: db.options(Role::Position),
        housekeeping: db.options(Role::Housekeeping),
        public: any,
        ops: any,
        object_store: None,
        console_dir: None,
        forwarded: None,
        console_url: "https://console.krishiv.test".to_owned(),
        programs_socket: None,
        compute_internal: None,
        programs_tls: None,
        router: None,
        authority_dir: None,
        root_key: None,
        computes: None,
        storage_root: None,
        samples_dir: None,
        mcp_spool_dir: None,
        sandboxes: None,
        admission: Admission::default(),
        backup: platformd::backup::targets::BackupSettings::default(),
        limits: RequestLimits::default(),
        jobs: JobSettings::default(),
        compute: Default::default(),
        egress: Egress::default(),
        oidc_secrets: EnvOrFile::env_only(),
    })
}

/// An organization with two workspaces and a member of each.
struct Tenants {
    org: Uuid,
    /// Each workspace with its member's token.
    workspaces: [(Uuid, String); 2],
}

impl Tenants {
    async fn new(db: &TestDb) -> Result<Self, Box<dyn Error>> {
        let org = Uuid::new_v4();
        let mut tx = db.store.organization(org).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
            .bind(org)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        let one = Self::workspace(db, org, "one").await?;
        let two = Self::workspace(db, org, "two").await?;
        Ok(Self {
            org,
            workspaces: [one, two],
        })
    }

    async fn workspace(
        db: &TestDb,
        org: Uuid,
        name: &str,
    ) -> Result<(Uuid, String), Box<dyn Error>> {
        let (ws, person) = (Uuid::now_v7(), Uuid::new_v4());
        let mut tx = db.store.workspace(org, ws).await?;
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
            .bind(name)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region, state) \
             VALUES ($1, $2, $3, $3, $3, 'local', 'active')",
        )
        .bind(org)
        .bind(ws)
        .bind(name)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             VALUES ($1, $2, 'person', $3, $3, $3 || '@o.invalid', $3 || '@o.invalid')",
        )
        .bind(org)
        .bind(person)
        .bind(name)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) \
             VALUES ($1, $2, $3, $3)",
        )
        .bind(org)
        .bind(ws)
        .bind(person)
        .execute(&mut *tx)
        .await?;
        let row = NewRow {
            kind: TokenKind::Personal,
            principal_id: person,
            name: "test",
            scope: TokenScope::Write,
            expiry: Expiry::Longest,
            workspaces: &[],
        };
        let made = token::create(&mut tx, org, &row)
            .await?
            .map_err(|refused| format!("{refused:?}"))?;
        tx.commit().await?;
        Ok((ws, made.text.expose().to_owned()))
    }

    /// Writes a note in each workspace, past the routes.
    async fn fill(&self, db: &TestDb) -> TestResult {
        for (ws, _) in &self.workspaces {
            let mut tx = db.store.workspace(self.org, *ws).await?;
            sqlx::query(
                "INSERT INTO ext_test_notes (org_id, workspace_id, id, text) VALUES ($1, $2, $3, 'a')",
            )
            .bind(self.org)
            .bind(ws)
            .bind(Uuid::new_v4())
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
        }
        Ok(())
    }
}

/// How many notes each workspace that has any holds, over all of them.
async fn held(db: &TestDb) -> Result<Vec<Uuid>, Box<dyn Error>> {
    let mut admin = db.connect_admin().await?;
    let found = sqlx::query_scalar("SELECT workspace_id FROM ext_test_notes ORDER BY 1");
    Ok(found.fetch_all(&mut admin).await?)
}

/// A running copy.
struct Server {
    public: SocketAddr,
    stop: oneshot::Sender<()>,
    task: JoinHandle<Result<(), ServeError>>,
}

impl Server {
    async fn start(db: &TestDb, ext: &Extensions) -> Result<Self, Box<dyn Error>> {
        let started = start_with(&config(db)?, ext).await?;
        let public = started.public_addr()?;
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(started.run(async move {
            let _ = stopped.await;
        }));
        Ok(Self { public, stop, task })
    }

    async fn stop(self) -> TestResult {
        drop(self.stop);
        self.task.await??;
        Ok(())
    }

    /// The status and body of a request below `ws`'s notes.
    async fn call(
        &self,
        (method, ws, rest): (&str, Uuid, &str),
        token: &str,
        body: &str,
    ) -> Result<(u16, String), Box<dyn Error>> {
        let target = format!(
            "{method} /api/v1/w/{}/test-notes{rest}",
            WorkspaceId::from_uuid(ws)
        );
        let headers =
            format!("authorization: Bearer {token}\r\ncontent-type: application/json\r\n");
        let (status, _, body) = self.send(&target, &headers, body).await?;
        Ok((status, body))
    }

    /// The status, head and body of the answer to `target`, a method and a path.
    async fn send(
        &self,
        target: &str,
        headers: &str,
        body: &str,
    ) -> Result<(u16, String, String), Box<dyn Error>> {
        let mut stream = TcpStream::connect(self.public).await?;
        let request = format!(
            "{target} HTTP/1.1\r\nhost: console.krishiv.test\r\n{headers}\
             content-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len(),
        );
        stream.write_all(request.as_bytes()).await?;
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await?;
        let (head, body) = answer.split_once("\r\n\r\n").ok_or("no end of the head")?;
        let status = head.split(' ').nth(1).ok_or("no status")?.parse()?;
        Ok((status, head.to_owned(), body.to_owned()))
    }
}

#[tokio::test]
async fn the_plugin_passes_the_suite() -> TestResult {
    let db = TestDb::new().await?;
    platformd::migrate::run_with(&db.options(Role::Owner), &with_notes()).await?;
    plugin_suite(&config(&db)?, with_notes).await?;
    Ok(())
}

/// [`TestDb::new`] is the open platform's database; the tenants are in it before the plug-in is.
#[tokio::test]
async fn a_database_in_use_gains_the_table_and_the_routes_keep_workspaces_apart() -> TestResult {
    let db = TestDb::new().await?;
    let tenants = Tenants::new(&db).await?;
    let [(one, first), (two, second)] = &tenants.workspaces;
    let notes = Notes::default();
    let counted = Arc::clone(&notes.counted);
    let ext = Extensions {
        plugins: vec![Arc::new(notes)],
        ..Extensions::open()
    };

    let refused = start_with(&config(&db)?, &ext).await.err();
    let refused = refused.map(|e| e.to_string()).unwrap_or_default();
    assert!(
        refused.contains("the plug-in `test`") && refused.contains("platformd migrate"),
        "a start before `migrate`: {refused}"
    );

    let owner = db.options(Role::Owner);
    platformd::migrate::run_with(&owner, &ext).await?;
    platformd::migrate::run_with(&owner, &ext).await?;
    let mut admin = db.connect_admin().await?;
    assert_eq!(catalog::check(&mut admin).await?, Vec::<String>::new());

    let server = Server::start(&db, &ext).await?;
    let note = format!("/{}", Uuid::new_v4());
    for (ws, token, text) in [(*one, first, "of one"), (*two, second, "of two")] {
        let body = format!(r#"{{"text":"{text}"}}"#);
        // The same id in both workspaces: two notes.
        let (status, answer) = server.call(("PUT", ws, &note), token, &body).await?;
        assert_eq!((status, answer), (200, body));
    }
    for (ws, token, text) in [(*one, first, "of one"), (*two, second, "of two")] {
        let (status, answer) = server.call(("GET", ws, ""), token, "").await?;
        assert_eq!(status, 200);
        assert_eq!(answer, format!(r#"{{"texts":["{text}"]}}"#));
    }
    for (method, rest, body) in [("GET", "", ""), ("PUT", note.as_str(), r#"{"text":"x"}"#)] {
        let (status, _) = server.call((method, *two, rest), first, body).await?;
        assert_eq!(status, 404, "{method} of another's");
    }
    // The housekeeping loop runs the plug-in's work with the platform's own.
    let mut waits = 0;
    while !counted.load(Ordering::Relaxed) {
        assert!(waits < 300, "the plug-in's work did not run");
        waits += 1;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let records: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT workspace_id, outcome FROM audit_records WHERE action = $1 AND outcome = 'allowed' \
         ORDER BY workspace_id",
    )
    .bind(SET)
    .fetch_all(&mut admin)
    .await?;
    let mut expected = vec![(*one, "allowed".to_owned()), (*two, "allowed".to_owned())];
    expected.sort();
    assert_eq!(records, expected);

    // A refused call of the plug-in's route names its object.
    let named: Vec<(String, String)> = sqlx::query_as(
        "SELECT object_kind, object_id FROM audit_records WHERE action = $1 AND outcome <> 'allowed'",
    )
    .bind(SET)
    .fetch_all(&mut admin)
    .await?;
    assert_eq!(
        named,
        [(
            "test_note".to_owned(),
            note.trim_start_matches('/').to_owned()
        )]
    );

    // The binary without the plug-in serves the same database.
    server.stop().await?;
    let open = Server::start(&db, &Extensions::open()).await?;
    let (status, _) = open.call(("GET", *one, ""), first, "").await?;
    assert_eq!(status, 404);
    open.stop().await?;
    platformd::migrate::run(&owner).await?;
    assert_eq!(held(&db).await?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn a_restore_and_a_purge_treat_the_table_as_declared() -> TestResult {
    let db = TestDb::new().await?;
    let tenants = Tenants::new(&db).await?;
    let ext = with_notes();
    platformd::migrate::run_with(&db.options(Role::Owner), &ext).await?;
    tenants.fill(&db).await?;
    let [(one, _), (two, _)] = &tenants.workspaces;

    let mut admin = db.connect_admin().await?;
    sqlx::query(
        "UPDATE workspaces SET state = 'deleting', deleted_at = now() - interval '8 days', \
         purge_after = now() - interval '1 day' WHERE id = $1",
    )
    .bind(one)
    .execute(&mut admin)
    .await?;
    let schemas = ext.schemas();
    let tables = || schemas.iter().flat_map(|schema| schema.tables);
    let kinds = Kinds {
        rows_only: &[],
        hard: &[],
    };
    let purge = WorkspacePurge::new(kinds, 0, Arc::new(|_: &str| {}))
        .with_tables(tables().map(|table| table.rule.table));
    let mut done = false;
    for _ in 0..200 {
        let mut tx = db.store.cross_organization().await?;
        let step = purge.run(&mut tx, Timestamp::now()).await?;
        tx.commit().await?;
        if step == Step::Done {
            done = true;
            break;
        }
    }
    assert!(done, "the purge did not finish");
    assert_eq!(held(&db).await?, [*two]);

    let restored_at = Timestamp::from_microsecond(Timestamp::now().as_microsecond())?;
    let restored = Restored {
        taken_at: restored_at.checked_sub(1.hour())?,
        restored_at,
        keep_tokens: false,
    };
    let rules: Vec<_> = tables().map(|table| table.rule).collect();
    let mut owner = db.connect(Role::Owner).await?;
    // The binary without the plug-in does not know which of the rows must go.
    assert_eq!(
        restore::unlinked(&mut owner, &rules).await?,
        Vec::<String>::new()
    );
    assert_eq!(restore::unlinked(&mut owner, &[]).await?, [TABLE]);
    let refused = restore::begin(&mut owner, restored).await.err();
    let refused = refused.map(|e| e.to_string()).unwrap_or_default();
    assert!(refused.contains(TABLE), "{refused}");
    assert!(!restore::held(&mut owner).await?, "a refused restore holds");
    let changed = restore::begin_with(&mut owner, restored, &rules).await?;
    let rows = changed.iter().find(|c| c.table == TABLE).map(|c| c.rows);
    assert_eq!(rows, Some(1));
    assert_eq!(held(&db).await?, Vec::<Uuid>::new());

    // Asked to, it goes on without them.
    tenants.fill(&db).await?;
    assert_eq!(restore::empty_unlinked(&mut owner, &[]).await?, [TABLE]);
    assert_eq!(held(&db).await?, Vec::<Uuid>::new());
    let again = Restored {
        restored_at: restored_at.checked_add(1.second())?,
        ..restored
    };
    restore::begin(&mut owner, again).await?;
    assert_eq!(catalog::check(&mut admin).await?, Vec::<String>::new());
    Ok(())
}

#[test]
fn the_document_has_the_plugins_operations_and_the_open_one_has_not() -> TestResult {
    let paths = |ext: &Extensions| -> Result<Vec<String>, Box<dyn Error>> {
        let table = platformd::route_table_with(ext).map_err(|p| format!("{p:?}"))?;
        let document = document(&table, Surface::Public).map_err(|p| format!("{p:?}"))?;
        let paths = document["paths"].as_object().ok_or("no paths")?;
        Ok(paths.keys().cloned().collect())
    };
    let mut open = paths(&Extensions::open())?;
    let own = [LIST_NOTES.path, SET_NOTE.path, SYNC_PERSON.path];
    assert!(!open.iter().any(|path| own.contains(&path.as_str())));
    open.extend(own.map(str::to_owned));
    open.sort();
    let mut with = paths(&with_notes())?;
    with.sort();
    assert_eq!(with, open);
    Ok(())
}

#[tokio::test]
async fn a_sign_in_method_of_the_build_signs_a_person_in() -> TestResult {
    let db = TestDb::new().await?;
    let mut tx = db.store.cross_organization().await?;
    let identity = init_identity(&mut tx, Uuid::new_v4(), Some("local"), None).await?;
    let link = mint_link(&mut tx, identity.org_id, LinkKind::Setup).await?;
    tx.commit().await?;
    let setup = SetupRequest {
        code: &link.secret,
        organization: Some("Acme"),
        name: "Asha Rao",
        email: "asha@example.com",
        password: "a long enough password",
    };
    let made = redeem(&db.store, &setup).await?;
    let org = made.org_id;
    made.tx.commit().await?;
    let mut tx = db.store.organization(org).await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key, state) \
         VALUES ($1, $2, 'person', 'Bo', 'bo', 'bo@example.com', 'bo@example.com', 'pending')",
    )
    .bind(org)
    .bind(Uuid::new_v4())
    .execute(&mut *tx)
    .await?;
    let new = NewSignInProvider {
        method: METHOD,
        issuer: "urn:test:idp",
        name: "Test",
        owns_email_domains: false,
    };
    let provider = sign_in_provider::create(&mut tx, org, &new).await??.id;
    tx.commit().await?;

    let ext = Extensions {
        sign_in: vec![Arc::new(Posted)],
        ..Extensions::open()
    };
    let offered = format!(r#""providers":[{{"id":"{provider}","name":"Test","method":"test"}}]"#);
    let begin = format!("POST /api/v1/auth/providers/{provider}:begin");
    let server = Server::start(&db, &ext).await?;
    let (status, _, body) = server.send("GET /api/v1/auth/methods", "", "").await?;
    assert_eq!(status, 200);
    assert!(body.contains(&offered), "{body}");

    let (status, head, body) = server.send(&begin, "", "").await?;
    assert_eq!(status, 200, "{body}");
    let reference = body
        .split_once(PROVIDER)
        .and_then(|(_, rest)| rest.split('"').next())
        .ok_or("no reference")?;
    let cookie = head
        .split_once("__Host-krishiv_sign_in=")
        .and_then(|(_, rest)| rest.split(';').next())
        .ok_or("no cookie")?;
    let (status, head, _) = server
        .send(
            &format!("POST /api/v1/auth/providers/{provider}/callback"),
            &format!(
                "origin: https://idp.example.com\r\ncookie: __Host-krishiv_sign_in={cookie}\r\n\
                 content-type: application/x-www-form-urlencoded\r\n"
            ),
            &format!("reference={reference}&email=bo%40example.com"),
        )
        .await?;
    assert_eq!(status, 303);
    assert!(!head.contains("error="), "{head}");
    let mut admin = db.connect_admin().await?;
    let state: String =
        sqlx::query_scalar("SELECT state FROM principals WHERE email_key = 'bo@example.com'")
            .fetch_one(&mut admin)
            .await?;
    assert_eq!(state, "active");
    server.stop().await?;

    // The binary without the method offers nothing of it.
    let open = Server::start(&db, &Extensions::open()).await?;
    let (_, _, body) = open.send("GET /api/v1/auth/methods", "", "").await?;
    assert!(body.contains(r#""providers":[]"#), "{body}");
    let (status, _, _) = open.send(&begin, "", "").await?;
    assert_eq!(status, 404);
    open.stop().await?;
    Ok(())
}

#[tokio::test]
async fn the_plugins_directory_adds_people_and_teams() -> TestResult {
    let db = TestDb::new().await?;
    let mut tx = db.store.cross_organization().await?;
    let identity = init_identity(&mut tx, Uuid::new_v4(), Some("local"), None).await?;
    let link = mint_link(&mut tx, identity.org_id, LinkKind::Setup).await?;
    tx.commit().await?;
    let setup = SetupRequest {
        code: &link.secret,
        organization: Some("Acme"),
        name: "Asha Rao",
        email: "asha@example.com",
        password: "a long enough password",
    };
    let mut made = redeem(&db.store, &setup).await?;
    let row = NewRow {
        kind: TokenKind::Personal,
        principal_id: made.principal_id,
        name: "test",
        scope: TokenScope::Write,
        expiry: Expiry::Longest,
        workspaces: &[],
    };
    let token = token::create(&mut made.tx, made.org_id, &row)
        .await?
        .map_err(|refused| format!("{refused:?}"))?;
    made.tx.commit().await?;
    platformd::migrate::run_with(&db.options(Role::Owner), &with_notes()).await?;

    let server = Server::start(&db, &with_notes()).await?;
    let headers = format!(
        "authorization: Bearer {}\r\ncontent-type: application/json\r\n",
        token.text.expose()
    );
    // The second call finds the person and renames them.
    for name in ["Bo", "Bo Li"] {
        let body = format!(
            r#"{{"external_id":"u-1","name":"{name}","email":"bo@example.com","team":"data"}}"#
        );
        let (status, _, answer) = server
            .send("PUT /api/v1/org/test-people", &headers, &body)
            .await?;
        assert_eq!(status, 200, "{answer}");
    }
    let mut admin = db.connect_admin().await?;
    let member: (String, String, String) = sqlx::query_as(
        "SELECT p.name, p.state, t.name FROM team_members m \
         JOIN principals p ON p.org_id = m.org_id AND p.id = m.principal_id \
         JOIN principals t ON t.org_id = m.org_id AND t.id = m.team_id",
    )
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(
        member,
        ("Bo Li".to_owned(), "pending".to_owned(), "data".to_owned())
    );
    let (team, person): (Uuid, Uuid) = sqlx::query_as(
        "SELECT (SELECT principal_id FROM directory_links WHERE kind = 'team'), \
                (SELECT principal_id FROM directory_links WHERE kind = 'person')",
    )
    .fetch_one(&mut admin)
    .await?;
    let change = [
        format!("PATCH /api/v1/org/teams/{}", TeamId::from_uuid(team)),
        format!("PATCH /api/v1/org/people/{}", PersonId::from_uuid(person)),
    ];
    for target in &change {
        let (status, _, answer) = server.send(target, &headers, r#"{"name":"other"}"#).await?;
        assert_eq!(status, 409, "{target}: {answer}");
        assert!(answer.contains("KRISHIV_MANAGED_BY_DIRECTORY"), "{answer}");
    }
    server.stop().await?;

    // Without the plug-in they are the admins' again.
    let open = Server::start(&db, &Extensions::open()).await?;
    for target in &change {
        let (status, _, answer) = open.send(target, &headers, r#"{"name":"other"}"#).await?;
        assert_eq!(status, 200, "{target}: {answer}");
    }
    open.stop().await?;
    Ok(())
}
