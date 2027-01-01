// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The notebook routes in `platformd serve`, over the real grants, computes and file rows: a member opens a session
//! and takes a lease on a file only with `READ FILES` and `WRITE FILES` on its volume, a file of a volume the member
//! can't read is `404`, and a ticket asked for before the compute loop has read the signer is `503`.

use std::error::Error;
use std::net::SocketAddr;
use std::time::Duration;

use krishiv_platform_api::limits::RequestLimits;
use krishiv_platform_computes::admission::Admission;
use krishiv_platform_identity::secret_ref::EnvOrFile;
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::token::{self, Expiry, NewRow};
use krishiv_platform_identity::{TokenKind, TokenScope};
use krishiv_platform_outbound::Egress;
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{FileId, PlatformId, WorkspaceId};
use platformd::serve::{ServeConfig, start};
use platformd::settings_file::{JobSettings, MailSettings};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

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
        programs_tls: None,
        router: None,
        external_uid: None,
        compute_internal: None,
        sandboxes: None,
        authority_dir: None,
        root_key: None,
        computes: None,
        storage_root: None,
        samples_dir: None,
        mcp_spool_dir: None,
        admission: Admission::default(),
        backup: platformd::backup::targets::BackupSettings::default(),
        limits: RequestLimits::default(),
        jobs: JobSettings::default(),
        mail: MailSettings::default(),
        compute: Default::default(),
        egress: Egress::default(),
        oidc_secrets: EnvOrFile::env_only(),
    })
}

/// One `POST` with a bearer token and a JSON body over a fresh connection: the status and the body.
async fn post(
    addr: SocketAddr,
    path: &str,
    bearer: &str,
    body: &str,
) -> Result<(u16, String), Box<dyn Error>> {
    let mut stream = TcpStream::connect(addr).await?;
    stream
        .write_all(
            format!(
                "POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n\
                 Authorization: Bearer {bearer}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .await?;
    let mut answer = String::new();
    tokio::time::timeout(Duration::from_secs(30), stream.read_to_string(&mut answer)).await??;
    let (head, body) = answer.split_once("\r\n\r\n").ok_or("no head")?;
    let status = head.split(' ').nth(1).ok_or("no status line")?.parse()?;
    Ok((status, body.to_owned()))
}

/// What the test needs of one installation: the setup's admin and a plain member with a `write` token.
struct Setup {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    admin: Uuid,
    member: Uuid,
    bearer: String,
}

async fn setup() -> Result<Setup, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let mut tx = db.store.cross_organization().await?;
    let identity = init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
    let link = mint_link(&mut tx, identity.org_id, LinkKind::Setup).await?;
    tx.commit().await?;
    let made = redeem(
        &db.store,
        &SetupRequest {
            code: &link.secret,
            organization: Some("Acme"),
            name: "Asha Rao",
            email: "asha@example.com",
            password: "a long enough password",
        },
    )
    .await?;
    let (org, admin) = (made.org_id, made.principal_id);
    let ws = made
        .workspace_id
        .ok_or("setup makes the default workspace")?;
    made.tx.commit().await?;

    let member = Uuid::now_v7();
    let mut tx = db.store.organization(org).await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key, state) \
         VALUES ($1, $2, 'person', 'Mira', 'mira', 'mira@example.com', 'mira@example.com', 'active')",
    )
    .bind(org)
    .bind(member)
    .execute(&mut *tx)
    .await?;
    let created = token::create(
        &mut tx,
        org,
        &NewRow {
            kind: TokenKind::Personal,
            principal_id: member,
            name: "cli",
            scope: TokenScope::Write,
            expiry: Expiry::Longest,
            workspaces: &[],
        },
    )
    .await?
    .map_err(|r| format!("the member's token is made: {r:?}"))?;
    tx.commit().await?;
    let mut tx = db.store.workspace(org, ws).await?;
    sqlx::query(
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $4)",
    )
    .bind(org)
    .bind(ws)
    .bind(member)
    .bind(admin)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
         backend, spark_version, owner_principal, created_by) \
         VALUES ($1, $2, gen_random_uuid(), 'etl', 'etl', rpad('etl', 26, 'a'), 'shared', 'small', 'sql', 'local', \
         '4.1', $3, $3)",
    )
    .bind(org)
    .bind(ws)
    .bind(admin)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Setup {
        db,
        org,
        ws,
        admin,
        member,
        bearer: created.text.expose().to_owned(),
    })
}

/// A volume's path from the catalog down, with one notebook file in it.
struct Volume {
    catalog: Uuid,
    schema: Uuid,
    volume: Uuid,
    file: Uuid,
}

impl Setup {
    /// A catalog, a schema, a volume named `notes` and its file `a.ipynb`, all the admin's.
    async fn volume(&self) -> Result<Volume, Box<dyn Error>> {
        let made = Volume {
            catalog: Uuid::now_v7(),
            schema: Uuid::now_v7(),
            volume: Uuid::now_v7(),
            file: Uuid::now_v7(),
        };
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        for (sql, id, parent) in [
            (
                "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
                 SELECT $1, $2, $3, 'nb', 'nb', 'managed', $5, $5 WHERE $4::uuid IS NOT NULL",
                made.catalog,
                self.ws,
            ),
            (
                "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
                 VALUES ($1, $2, $3, $4, 's', 's', $5, $5)",
                made.schema,
                made.catalog,
            ),
            (
                "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                 created_by) VALUES ($1, $2, $3, $4, 'volume', 'volume', 'notes', 'notes', $5, $5)",
                made.volume,
                made.schema,
            ),
            (
                "INSERT INTO volumes (org_id, workspace_id, object_id, kind, location, versions, created_by) \
                 SELECT $1, $2, $3, 'managed', 'w/v/1/', true, $5 WHERE $4::uuid IS NOT NULL",
                made.volume,
                made.schema,
            ),
            (
                "INSERT INTO volume_files (org_id, workspace_id, id, volume_id, path, version_token, version_seq, \
                 head_object, size, created_by) \
                 VALUES ($1, $2, $3, $4, 'a.ipynb', gen_random_uuid(), 1, 'w/v/1/a', 2, $5)",
                made.file,
                made.volume,
            ),
        ] {
            sqlx::query(sql)
                .bind(self.org)
                .bind(self.ws)
                .bind(id)
                .bind(parent)
                .bind(self.admin)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(made)
    }

    async fn grant(&self, object_type: &str, object: Uuid, verb: &str) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, \
             granted_by) VALUES ($1, $2, gen_random_uuid(), $3, $4, $5, '', $6, $7)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(object_type)
        .bind(object.to_string())
        .bind(verb)
        .bind(self.member)
        .bind(self.admin)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

#[tokio::test]
async fn a_notebook_opens_by_the_grants_on_its_volume() -> TestResult {
    let s = setup().await?;
    let volume = s.volume().await?;
    let (stop, stopped) = oneshot::channel::<()>();
    let started = start(&config(&s.db)?).await?;
    let public = started.public_addr()?;
    let task = tokio::spawn(started.run(async move {
        let _ = stopped.await;
    }));
    let root = format!("/api/v1/w/{}", WorkspaceId::from_uuid(s.ws));
    let (sessions, tickets) = (
        format!("{root}/notebook-sessions"),
        format!("{root}/notebook-tickets"),
    );
    let file = FileId::from_uuid(volume.file).to_string();
    let open = json!({ "file_id": file, "compute": "etl" }).to_string();
    let ticket = |right: &str| json!({ "file_id": file, "right": right }).to_string();

    // No grant: the file is absent for the member, on either route.
    let (status, answer) = post(public, &sessions, &s.bearer, &open).await?;
    assert_eq!(status, 404, "{answer}");
    let (status, answer) = post(public, &tickets, &s.bearer, &ticket("read")).await?;
    assert_eq!(status, 404, "{answer}");

    // `READ` on the volume, with `USE` down to it, opens the session on the named compute; one that isn't there is
    // refused. (With a session open, the create answers that session, whatever compute it names.)
    s.grant("catalog", volume.catalog, "USE").await?;
    s.grant("schema", volume.schema, "USE").await?;
    s.grant("volume", volume.volume, "READ").await?;
    let absent = json!({ "file_id": file, "compute": "nope" }).to_string();
    let (status, answer) = post(public, &sessions, &s.bearer, &absent).await?;
    assert!((400..500).contains(&status), "{status} {answer}");
    let (status, answer) = post(public, &sessions, &s.bearer, &open).await?;
    assert!(matches!(status, 200 | 201), "{status} {answer}");
    let session: Value = serde_json::from_str(&answer)?;
    assert_eq!(session["compute"], "etl", "{answer}");

    // Reading gives no right to edit.
    let (status, answer) = post(public, &tickets, &s.bearer, &ticket("edit")).await?;
    assert_eq!(status, 403, "{answer}");

    // This installation runs no compute loop, so no signer is there: the right is decided first, then `503`.
    s.grant("volume", volume.volume, "WRITE").await?;
    for right in ["read", "edit"] {
        let (status, answer) = post(public, &tickets, &s.bearer, &ticket(right)).await?;
        assert_eq!(status, 503, "{right}: {answer}");
    }

    // A deleted file is absent again.
    let mut tx = s.db.store.workspace(s.org, s.ws).await?;
    sqlx::query("UPDATE volume_files SET deleted_at = now() WHERE id = $1")
        .bind(volume.file)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let (status, answer) = post(public, &sessions, &s.bearer, &open).await?;
    assert_eq!(status, 404, "{answer}");

    let _ = stop.send(());
    tokio::time::timeout(Duration::from_secs(30), task).await???;
    Ok(())
}
