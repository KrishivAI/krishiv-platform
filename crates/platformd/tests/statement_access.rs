// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The statement routes' access decision in `platformd serve` (queue row J6-C): `POST /api/v1/w/{ws}/statements` asks
//! ID1-6's decision for `RUN` on the compute. A workspace admin or `viewer`, the compute's owner and a member holding
//! a `RUN` grant on the compute, directly or through a team, get past it (`200`, a `pending` statement on the stopped
//! compute). A member with none of these does not see the compute (`404`, no chain, no compute id); an organization
//! admin without a workspace role sees it and is refused `403` with the chain, whose missing link is `RUN` on
//! `compute/cmp_…`. The `403` alone leaves a `compute.run` `denied` audit record (queue row J6-C-AU), with the
//! caller, the compute, `RUN` and the chain the answer carries; identical refusals past 10 in a minute are only
//! counted.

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
use krishiv_platform_types::{ComputeId, PersonId, PlatformId, WorkspaceId};
use platformd::serve::{ServeConfig, start};
use platformd::settings_file::{JobSettings, MailSettings};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// Waits, when fewer than 15 s of the current minute are left, until the next minute starts.
async fn room_in_the_minute() {
    let second = jiff::Timestamp::now().as_second().rem_euclid(60);
    if second >= 45 {
        let left = u64::try_from(60 - second).unwrap_or(15);
        tokio::time::sleep(std::time::Duration::from_millis(left * 1000 + 100)).await;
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

/// A stopped compute named `name` in `ws`, owned by `owner`.
async fn compute(
    db: &TestDb,
    org: Uuid,
    ws: Uuid,
    name: &str,
    owner: Uuid,
) -> Result<Uuid, Box<dyn Error>> {
    let id = Uuid::now_v7();
    let mut tx = db.store.workspace(org, ws).await?;
    sqlx::query(
        "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
         backend, spark_version, owner_principal, created_by) \
         VALUES ($1, $2, $3, $4, $4, $5, 'shared', 'small', 'sql', 'local', '4.1', $6, $6)",
    )
    .bind(org)
    .bind(ws)
    .bind(id)
    .bind(name)
    .bind(format!("{:a<26}", name).chars().take(26).collect::<String>())
    .bind(owner)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO compute_claims (org_id, workspace_id, compute_id) VALUES ($1, $2, $3)",
    )
    .bind(org)
    .bind(ws)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

/// A second person of `org`, a member of `ws` with no workspace or organization role, and a `write` token of theirs.
async fn plain_member(
    db: &TestDb,
    org: Uuid,
    ws: Uuid,
    added_by: Uuid,
) -> Result<(Uuid, String), Box<dyn Error>> {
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
    .bind(added_by)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((member, created.text.expose().to_owned()))
}

/// One statement in a workspace transaction of `org`'s `ws`, with `binds` in order.
async fn exec(db: &TestDb, org: Uuid, ws: Uuid, sql: &'static str, binds: &[Uuid]) -> TestResult {
    let mut tx = db.store.workspace(org, ws).await?;
    let mut query = sqlx::query(sql);
    for bind in binds {
        query = query.bind(*bind);
    }
    query.execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

/// Whether an answer got past the access decision and the start gate: `200` with a `pending` statement (the
/// compute is stopped and its start waits on the reconcile loop; no engine is reached yet).
/// The `compute.run` audit records of the workspace: (principal, principal kind, object, privilege, outcome,
/// reason, compute, chain), oldest first. The object is its kind alone when the record holds no id.
type RunRecord = (
    String,
    String,
    String,
    String,
    String,
    String,
    Option<String>,
    serde_json::Value,
);

async fn run_records(db: &TestDb, ws: Uuid) -> Result<Vec<RunRecord>, Box<dyn Error>> {
    let mut admin = db.connect_admin().await?;
    let rows = sqlx::query_as(
        "SELECT principal_id, principal_kind, concat_ws('/', object_kind, object_id), privilege, outcome, reason_class, \
         compute_id, coalesce(chain, 'null'::jsonb) FROM audit_records WHERE workspace_id = $1 AND action = 'compute.run' ORDER BY at, id",
    )
    .bind(ws)
    .fetch_all(&mut admin)
    .await?;
    Ok(rows)
}

/// The objects of the refused records of a token route's `action`, oldest first.
async fn denied_tokens(db: &TestDb, ws: Uuid, action: &str) -> Result<Vec<String>, Box<dyn Error>> {
    let mut admin = db.connect_admin().await?;
    let rows = sqlx::query_scalar(
        "SELECT concat_ws('/', object_kind, object_id) FROM audit_records \
         WHERE workspace_id = $1 AND action = $2 AND outcome = 'denied' ORDER BY at, id",
    )
    .bind(ws)
    .bind(action)
    .fetch_all(&mut admin)
    .await?;
    Ok(rows)
}

fn past_access(status: u16, body: &str) -> bool {
    status == 200
        && serde_json::from_str::<serde_json::Value>(body)
            .is_ok_and(|answer| answer["state"] == "pending")
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one setup, then each caller's answer in order"
)]
async fn statements_need_run_on_the_compute() -> TestResult {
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
    let (org, person) = (made.org_id, made.principal_id);
    let ws = made
        .workspace_id
        .ok_or("setup makes the default workspace")?;
    made.tx.commit().await?;

    // Owned by someone else (the creator of the setup), so the person's rights come from roles and grants only.
    let other = Uuid::now_v7();
    let mut tx = db.store.organization(org).await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key, state) \
         VALUES ($1, $2, 'person', 'Ravi', 'ravi', 'ravi@example.com', 'ravi@example.com', 'active')",
    )
    .bind(org)
    .bind(other)
    .execute(&mut *tx)
    .await?;
    let created = token::create(
        &mut tx,
        org,
        &NewRow {
            kind: TokenKind::Personal,
            principal_id: person,
            name: "cli",
            scope: TokenScope::Write,
            expiry: Expiry::Longest,
            workspaces: &[],
        },
    )
    .await?
    .map_err(|r| format!("the token is made: {r:?}"))?;
    tx.commit().await?;
    let bearer = created.text.expose().to_owned();
    let etl = compute(&db, org, ws, "etl", other).await?;
    let own = compute(&db, org, ws, "mine", person).await?;

    let (stop, stopped) = oneshot::channel::<()>();
    let started = start(&config(&db)?).await?;
    let public = started.public_addr()?;
    let task = tokio::spawn(started.run(async move {
        let _ = stopped.await;
    }));
    let path = format!("/api/v1/w/{}/statements", WorkspaceId::from_uuid(ws));
    let body =
        |compute: &str| format!(r#"{{"text":"SELECT 1","compute":"{compute}","wait_timeout":0}}"#);

    // The workspace admin (setup's role): past the decision.
    let (status, answer) = post(public, &path, &bearer, &body("etl")).await?;
    assert!(
        past_access(status, &answer),
        "an admin runs: {status} {answer}"
    );

    // A member with no workspace role and no organization role holds nothing on the compute: it is not visible, so
    // the answer is the absent one, with no chain and no compute id.
    let (member, member_bearer) = plain_member(&db, org, ws, person).await?;
    let (status, answer) = post(public, &path, &member_bearer, &body("etl")).await?;
    assert_eq!(
        status, 404,
        "a plain member does not see the compute: {answer}"
    );
    assert!(!answer.contains("chain"), "no chain when hidden: {answer}");
    assert!(
        !answer.contains(&ComputeId::from_uuid(etl).to_string()),
        "no compute id when hidden: {answer}"
    );

    // The workspace's trail holds the refusal of the name, without the compute's id.
    let cmp = ComputeId::from_uuid(etl).to_string();
    let hidden = run_records(&db, ws).await?;
    assert_eq!(hidden.len(), 1, "{hidden:?}");
    let (who, _, object, privilege, outcome, reason, recorded_compute, chain) = &hidden[0];
    assert_eq!(
        (
            who.as_str(),
            object.as_str(),
            privilege.as_str(),
            outcome.as_str(),
            reason.as_str()
        ),
        (
            PersonId::from_uuid(member).to_string().as_str(),
            "compute",
            "RUN",
            "denied",
            "permission_denied",
        )
    );
    assert_eq!((recorded_compute, chain), (&None, &serde_json::Value::Null));
    // A name that names nothing leaves the same record.
    let (status, absent) = post(public, &path, &member_bearer, &body("nothing")).await?;
    assert_eq!(status, 404, "{absent}");
    let both = run_records(&db, ws).await?;
    assert_eq!(both, [hidden[0].clone(), hidden[0].clone()]);
    // The route takes a name only, so an id is a name that names nothing.
    let (status, by_id) = post(public, &path, &member_bearer, &body(&cmp)).await?;
    assert_eq!(status, 404, "{by_id}");
    let hidden = run_records(&db, ws).await?;
    assert_eq!(hidden.len(), 3, "{hidden:?}");
    assert_eq!(hidden[2], hidden[0]);

    // The token route asks the same decision (this `serve` has no signer, so past it the answer is `503`).
    let tokens = format!(
        "/api/v1/w/{}/computes/etl/tokens",
        WorkspaceId::from_uuid(ws)
    );
    let (status, answer) = post(public, &tokens, &bearer, "").await?;
    assert_eq!(status, 503, "an admin is past the decision: {answer}");
    let (status, answer) = post(public, &tokens, &member_bearer, "").await?;
    assert_eq!(status, 404, "a plain member gets no token: {answer}");
    // Hidden by the token route: its own action's record, none of a run.
    assert_eq!(denied_tokens(&db, ws, "token.compute").await?, ["compute"]);
    // A name that names nothing: the same answer and the same record.
    let nothing = tokens.replace("/etl/", "/nothing/");
    let (status, absent) = post(public, &nothing, &member_bearer, "").await?;
    assert_eq!(status, 404, "{absent}");
    let told = |answer: &str| -> Result<serde_json::Value, serde_json::Error> {
        let mut answer: serde_json::Value = serde_json::from_str(answer)?;
        answer["error"]["support_id"] = serde_json::Value::Null;
        Ok(answer)
    };
    assert_eq!(told(&absent)?, told(&answer)?);
    assert_eq!(
        denied_tokens(&db, ws, "token.compute").await?,
        ["compute", "compute"]
    );
    assert_eq!(run_records(&db, ws).await?, hidden);

    // The same member as a workspace `viewer`: the role gives `RUN` on a compute.
    exec(
        &db,
        org,
        ws,
        "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
         VALUES ($1, $2, $3, 'viewer', $4)",
        &[org, ws, member, person],
    )
    .await?;
    let (status, answer) = post(public, &path, &member_bearer, &body("etl")).await?;
    assert!(
        past_access(status, &answer),
        "a viewer runs: {status} {answer}"
    );
    exec(
        &db,
        org,
        ws,
        "DELETE FROM role_bindings WHERE workspace_id = $1 AND principal_id = $2",
        &[ws, member],
    )
    .await?;

    // `RUN` held through a team: the grant names the team, the member is in it.
    let team = Uuid::now_v7();
    let mut tx = db.store.organization(org).await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES ($1, $2, 'team', 'Analysts', 'analysts')",
    )
    .bind(org)
    .bind(team)
    .execute(&mut *tx)
    .await?;
    sqlx::query("INSERT INTO team_members (org_id, team_id, principal_id) VALUES ($1, $2, $3)")
        .bind(org)
        .bind(team)
        .bind(member)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let mut tx = db.store.workspace(org, ws).await?;
    sqlx::query(
        "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) \
         VALUES ($1, $2, $3, 'compute', $4, 'RUN', '', $5, $6)",
    )
    .bind(org)
    .bind(ws)
    .bind(Uuid::now_v7())
    .bind(etl.to_string())
    .bind(team)
    .bind(person)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let (status, answer) = post(public, &path, &member_bearer, &body("etl")).await?;
    assert!(
        past_access(status, &answer),
        "RUN through a team runs: {status} {answer}"
    );
    // No workspace role, only the grant on this one compute: the route's own check must not refuse it.
    let (status, answer) = post(public, &tokens, &member_bearer, "").await?;
    assert_eq!(
        status, 503,
        "RUN through a team is past the decision: {answer}"
    );

    // Setup's person with the workspace `admin` role revoked stays the organization admin, whose `MANAGE` shows the
    // compute but gives no data right: refused, and the refusal names the missing `RUN`.
    exec(
        &db,
        org,
        ws,
        "DELETE FROM role_bindings WHERE workspace_id = $1 AND principal_id = $2",
        &[ws, person],
    )
    .await?;
    // No allowed run left a `compute.run` record (a run is its history row).
    assert_eq!(run_records(&db, ws).await?, hidden);
    // `count_denial` counts in serve's minute (its system clock, which a test cannot pin): start the twelve refusals
    // below with at least 15 s of the minute left, so they share one minute's counters.
    room_in_the_minute().await;
    let (status, answer) = post(public, &path, &bearer, &body("etl")).await?;
    assert_eq!(
        status, 403,
        "an organization admin without a workspace role is refused: {answer}"
    );
    let refused: serde_json::Value = serde_json::from_str(&answer)?;
    let chain = refused["error"]["chain"]
        .as_array()
        .ok_or_else(|| format!("the refusal carries the chain: {answer}"))?;
    let last = chain.last().ok_or("the chain has links")?;
    assert_eq!(last["verb"], "RUN", "{answer}");
    assert_eq!(last["held_by"], "missing", "{answer}");
    assert_eq!(
        last["object"],
        format!("compute/{}", ComputeId::from_uuid(etl)),
        "{answer}"
    );
    // The refusal's record: the caller, the compute, `RUN` and the answer's own chain.
    let records = run_records(&db, ws).await?.split_off(hidden.len());
    assert_eq!(
        records,
        vec![(
            PersonId::from_uuid(person).to_string(),
            "person".to_owned(),
            format!("compute/{cmp}"),
            "RUN".to_owned(),
            "denied".to_owned(),
            "permission_denied".to_owned(),
            Some(cmp.clone()),
            refused["error"]["chain"].clone(),
        )]
    );
    // It carries the answer's support id, so the person's report finds its row.
    let support = refused["error"]["support_id"]
        .as_str()
        .ok_or_else(|| format!("the refusal carries a support id: {answer}"))?;
    let mut admin = db.connect_admin().await?;
    let recorded: (Option<String>, Option<String>, Option<String>, bool) = sqlx::query_as(
        "SELECT support_id, token_id, client, client_ip IS NOT NULL FROM audit_records \
         WHERE workspace_id = $1 AND action = 'compute.run' ORDER BY at DESC LIMIT 1",
    )
    .bind(ws)
    .fetch_one(&mut admin)
    .await?;
    // And the token that asked, its client and its address, as every record of a request does.
    let token = created.id.to_string();
    assert_eq!(
        recorded,
        (
            Some(support.to_owned()),
            Some(token),
            Some("api".to_owned()),
            true
        )
    );
    // The same refusal repeated in the (frozen) minute: 10 records, the rest only counted.
    for _ in 0..11 {
        let (status, answer) = post(public, &path, &bearer, &body("etl")).await?;
        assert_eq!(status, 403, "{answer}");
    }
    assert_eq!(run_records(&db, ws).await?.len(), hidden.len() + 10);
    // The two past the cap are counted, not lost.
    let counted: (i64, i64) = sqlx::query_as(
        "SELECT count, rows_written FROM audit_denial_counts \
         WHERE workspace_id = $1 AND action = 'compute.run' AND key_level = 'identical' AND principal_id = $2",
    )
    .bind(ws)
    .bind(PersonId::from_uuid(person).to_string())
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(counted, (12, 10));

    // `serve` records the access check's own refusals too, not only the run decision's.
    let computes = format!("/api/v1/w/{}/computes", WorkspaceId::from_uuid(ws));
    let (status, answer) = post(public, &computes, &bearer, "{}").await?;
    assert_eq!(status, 403, "{answer}");
    let created: Vec<(String, String)> = sqlx::query_as(
        "SELECT outcome, object_kind || ' ' || object_id FROM audit_records \
         WHERE workspace_id = $1 AND action = 'compute.create'",
    )
    .bind(ws)
    .fetch_all(&mut admin)
    .await?;
    assert_eq!(
        created,
        vec![(
            "denied".to_owned(),
            format!("workspace {}", WorkspaceId::from_uuid(ws))
        )]
    );

    // A refusal waiting its turn on the caller's counter row holds no lock on the compute's row: the reconcile
    // loop's update of that compute goes through meanwhile.
    let mut counter = db.connect_admin().await?;
    sqlx::query("BEGIN").execute(&mut counter).await?;
    sqlx::query(
        "SELECT 1 FROM org_audit_denial_counts WHERE org_id = $1 AND key_level = 'principal' FOR UPDATE",
    )
    .bind(org)
    .fetch_all(&mut counter)
    .await?;
    let refused_run = body("etl");
    let refusal = post(public, &path, &bearer, &refused_run);
    let update = async {
        // The wait and the update; the counter rows are released after them whatever they answer, so a failure
        // ends the test at once instead of leaving the refusal queued until the client's read timeout.
        let checked = async {
            // Wait until the refusal queues on the counter row, in this test's database only.
            let mut waited = 0;
            loop {
                let waiting: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() \
                     AND wait_event_type = 'Lock' AND query LIKE '%denial_counts%'",
                )
                .fetch_one(&mut admin)
                .await?;
                if waiting > 0 {
                    break;
                }
                waited += 1;
                if waited > 200 {
                    return Err::<(), Box<dyn Error>>(
                        "the refusal never queued on the counter row".into(),
                    );
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            sqlx::query("SET lock_timeout = '5s'")
                .execute(&mut admin)
                .await?;
            sqlx::query("UPDATE computes SET owner_principal = owner_principal WHERE id = $1")
                .bind(etl)
                .execute(&mut admin)
                .await?;
            Ok(())
        }
        .await;
        sqlx::query("ROLLBACK").execute(&mut counter).await?;
        checked
    };
    let (refused, updated) = tokio::join!(refusal, update);
    updated?;
    let (status, answer) = refused?;
    assert_eq!(status, 403, "{answer}");
    let (status, answer) = post(public, &tokens, &bearer, "").await?;
    assert_eq!(status, 403, "no token without `RUN`: {answer}");
    assert!(answer.contains("chain"), "{answer}");
    // The decision recorded it, so the access gate leaves no second record.
    assert_eq!(denied_tokens(&db, ws, "token.compute").await?.len(), 2);

    // The statement token's route too: one record of the refusal, the run decision's. On a compute of its own, as
    // the refusals on `etl` are past the number written in a minute.
    let theirs = ComputeId::from_uuid(compute(&db, org, ws, "theirs", other).await?).to_string();
    let statement_tokens = format!(
        "/api/v1/w/{}/computes/{theirs}/statement-tokens",
        WorkspaceId::from_uuid(ws)
    );
    let before = run_records(&db, ws).await?.len();
    let (status, answer) = post(public, &statement_tokens, &bearer, "").await?;
    assert_eq!(status, 403, "no statement token without `RUN`: {answer}");
    assert!(answer.contains("chain"), "{answer}");
    let after = run_records(&db, ws).await?;
    assert_eq!(after.len(), before + 1, "{after:?}");
    assert!(
        after
            .iter()
            .any(|r| r.2 == format!("compute/{theirs}") && r.4 == "denied"),
        "{after:?}"
    );
    assert_eq!(
        denied_tokens(&db, ws, "token.statement").await?,
        Vec::<String>::new()
    );

    // Its own compute: the owner holds `RUN`.
    let (status, answer) = post(public, &path, &bearer, &body("mine")).await?;
    assert!(
        past_access(status, &answer),
        "the owner runs: {status} {answer} ({own})"
    );

    // A `RUN` grant on the compute, held directly: past the decision again.
    let mut tx = db.store.workspace(org, ws).await?;
    sqlx::query(
        "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) \
         VALUES ($1, $2, $3, 'compute', $4, 'RUN', '', $5, $6)",
    )
    .bind(org)
    .bind(ws)
    .bind(Uuid::now_v7())
    .bind(etl.to_string())
    .bind(person)
    .bind(other)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let (status, answer) = post(public, &path, &bearer, &body("etl")).await?;
    assert!(
        past_access(status, &answer),
        "a RUN grant runs: {status} {answer}"
    );

    let _ = stop.send(());
    tokio::time::timeout(Duration::from_secs(30), task).await???;

    // `etl` and `mine` wait for a start slot; a server set to one waiting start per workspace refuses a third.
    compute(&db, org, ws, "third", person).await?;
    let mut tight = config(&db)?;
    tight.admission.queue_max_per_workspace = 1;
    let (stop, stopped) = oneshot::channel::<()>();
    let started = start(&tight).await?;
    let public = started.public_addr()?;
    let task = tokio::spawn(started.run(async move {
        let _ = stopped.await;
    }));
    let (status, answer) = post(public, &path, &bearer, &body("third")).await?;
    assert_eq!(status, 429, "{answer}");
    assert!(
        answer.contains("KRISHIV_COMPUTE_START_QUEUE_FULL"),
        "{answer}"
    );
    let _ = stop.send(());
    tokio::time::timeout(Duration::from_secs(30), task).await???;
    Ok(())
}
