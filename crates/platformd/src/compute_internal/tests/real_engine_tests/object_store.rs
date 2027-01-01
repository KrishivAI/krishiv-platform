// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Managed tables in an object store, on a real engine and a real MinIO: every statement goes the statement path, its
//! member exchanges the signed assertion for a statement token and gets a short-lived key per person and table.
//!
//! Between the engine and MinIO stands a [`Wire`] of the test: it is the store's address in the member's settings, it
//! keeps what the engine asked the store for and with which key, and it can make reads slow.

use std::collections::BTreeSet;
use std::time::Instant;

use krishiv_platform_api::internal::Program;
use krishiv_platform_computes::statement_api::ActAs;
use krishiv_platform_engine_client::load::{LoadPlan, Misfit};
use krishiv_platform_ext::storage::VendedKey;
use krishiv_platform_ext::storage::policy::PolicyDialect;
use krishiv_platform_ext::storage::sigv4::Method as StoreMethod;
use krishiv_platform_ext_tests::minio::{ENDPOINT_VAR, Minio, REGION, ROOT};
use krishiv_platform_identity::compute_token::SignerSlot;
use krishiv_platform_store::rights_session;
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_types::{PersonId, PlatformId as _, TableId};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{TcpListener as Listener, TcpStream};

use super::loads::{file, into_t};
use super::rights::read_on_t;
use super::writes::failure;
use super::*;
use crate::compute_internal::{Parts, router_at};
use crate::object_store::{ObjectStoreConfig, StoreKeys, StsSettings};
use crate::program_engine::{Assertions, Signing};

/// How long a cut key lives.
const KEY_LIFE: Duration = Duration::from_secs(900);
/// How long a slow read waits on the [`Wire`]; below the engine's request timeout.
const SLOW: Duration = Duration::from_secs(20);
/// How long reads stay slow: longer than a key that is cut soon after they became slow.
const SLOW_FOR: Duration = Duration::from_secs(1050);

/// A request the engine sent to the store.
#[derive(Debug, Clone)]
struct Asked {
    method: String,
    /// The path, without the query.
    path: String,
    /// The access key id it was signed with.
    key: Option<String>,
}

impl Asked {
    fn of(head: &str) -> Self {
        let mut first = head.lines().next().unwrap_or_default().split(' ');
        let method = first.next().unwrap_or_default().to_owned();
        let target = first.next().unwrap_or_default();
        let key = head
            .split_once("Credential=")
            .and_then(|(_, rest)| rest.split('/').next())
            .map(str::to_owned);
        Self {
            method,
            path: target.split('?').next().unwrap_or_default().to_owned(),
            key,
        }
    }

    fn reads_data(&self) -> bool {
        self.method == "GET" && self.path.ends_with(".parquet")
    }
}

/// A TCP relay in front of MinIO. The request passes as it is, its `Host` with it, so the signature holds.
#[derive(Clone)]
struct Wire {
    address: SocketAddr,
    asked: Arc<Mutex<Vec<Asked>>>,
    slow_since: Arc<Mutex<Option<Instant>>>,
}

impl Wire {
    /// In front of `store`, a `host:port`.
    async fn before(store: String) -> std::io::Result<Self> {
        let listener = Listener::bind("127.0.0.1:0").await?;
        let wire = Self {
            address: listener.local_addr()?,
            asked: Arc::default(),
            slow_since: Arc::default(),
        };
        let relay = wire.clone();
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let (relay, store) = (relay.clone(), store.clone());
                tokio::spawn(async move {
                    let _ = relay.carry(client, &store).await;
                });
            }
        });
        Ok(wire)
    }

    async fn carry(&self, client: TcpStream, store: &str) -> std::io::Result<()> {
        let (from_client, mut to_client) = client.into_split();
        let (mut from_store, mut to_store) = TcpStream::connect(store).await?.into_split();
        let back = async { tokio::io::copy(&mut from_store, &mut to_client).await };
        let forth = async {
            let mut requests = BufReader::new(from_client);
            while let Some(head) = head(&mut requests).await? {
                let asked = Asked::of(&head);
                let wait = asked.reads_data() && self.is_slow();
                self.asked
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(asked);
                if wait {
                    tokio::time::sleep(SLOW).await;
                }
                to_store.write_all(head.as_bytes()).await?;
                let length = body_length(&head)?;
                tokio::io::copy(&mut (&mut requests).take(length), &mut to_store).await?;
            }
            Ok::<_, std::io::Error>(())
        };
        // Either side that is done ends the connection.
        tokio::select! {
            end = back => end.map(drop),
            end = forth => end,
        }
    }

    fn is_slow(&self) -> bool {
        self.slow_since
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some_and(|since| since.elapsed() < SLOW_FOR)
    }

    /// Reads of data files are slow from now on, for [`SLOW_FOR`].
    fn slow_down(&self) {
        *self
            .slow_since
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
    }

    fn count(&self) -> usize {
        self.asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    /// What was asked after the first `n` requests.
    fn since(&self, n: usize) -> Vec<Asked> {
        self.asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(n..)
            .unwrap_or_default()
            .to_vec()
    }
}

/// The next request's head with its empty line; `None` when the client is done.
async fn head(
    requests: &mut BufReader<tokio::net::tcp::OwnedReadHalf>,
) -> std::io::Result<Option<String>> {
    let mut head = String::new();
    loop {
        let before = head.len();
        if requests.read_line(&mut head).await? == 0 {
            return Ok(None);
        }
        if head.get(before..) == Some("\r\n") {
            return Ok(Some(head));
        }
    }
}

/// The length of the body after `head`. A body without one is an error: the relay could not find the next request.
fn body_length(head: &str) -> std::io::Result<u64> {
    let header = |name: &str| {
        head.lines()
            .skip(1)
            .filter_map(|line| line.split_once(':'))
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.trim())
    };
    if header("transfer-encoding").is_some() {
        return Err(std::io::Error::other("a chunked request body"));
    }
    header("content-length").map_or(Ok(0), |n| n.parse().map_err(std::io::Error::other))
}

/// The access key ids `asked` were signed with.
fn keys_of(asked: &[Asked]) -> BTreeSet<String> {
    asked.iter().filter_map(|a| a.key.clone()).collect()
}

/// A workspace whose managed tables lie in a bucket, on the statement path. Its catalog `lab` holds the schema `n` with
/// the empty tables `t (a BIGINT)` and `other (a BIGINT)`.
struct S3Lab {
    lab: Lab,
    minio: Minio,
    wire: Wire,
    engine: ConnectEngine,
    signer: Arc<Signer>,
}

impl S3Lab {
    /// With the member settings `extra` too, and the people `names`, who may use the catalog and the schema and hold no
    /// right on a table.
    async fn new<const N: usize>(
        names: [&str; N],
        extra: &[(&str, &str)],
    ) -> Result<(Self, [Uuid; N]), Box<dyn Error>> {
        let minio = Minio::new().await.map_err(|e| e.to_string())?;
        let endpoint = std::env::var(ENDPOINT_VAR)?;
        let host = endpoint
            .strip_prefix("http://")
            .ok_or("the MinIO endpoint is http://host:port")?
            .trim_end_matches('/');
        let wire = Wire::before(host.to_owned()).await?;

        let db = krishiv_platform_testkit::TestDb::new().await?;
        let [org, ws, asha, member] = [(); 4].map(|()| Uuid::new_v4());
        world(&db, org, ws, asha, member, true).await?;
        let ids = managed_catalogs(&db, org, ws, asha, &["lab"]).await?;
        let base = Folder(std::env::temp_dir().join(format!("krishiv-e5-{}", Uuid::new_v4())));
        let (lake, engine_dir) = (base.0.join("lake"), base.0.join("engine"));
        std::fs::create_dir_all(&engine_dir)?;

        let root = StorageRoot::parse(&format!("s3://{}/{ROOT}", minio.bucket()))?
            .with_local(&format!("file://{}", lake.display()))?;
        root.prepare()?;
        let store = format!("http://{host}");
        let config = ObjectStoreConfig {
            endpoint: store.clone(),
            public_endpoint: None,
            bucket: minio.bucket().to_owned(),
            make_bucket: false,
            region: REGION.to_owned(),
            keys: StoreKeys::Sts(StsSettings {
                endpoint: store,
                role_arn: None,
                dialect: PolicyDialect::Minio,
            }),
            access_key_id: minio.root_key().access_key_id.clone(),
            secret_access_key: minio.root_key().secret_access_key.clone(),
        };
        let commits =
            ManagedCommits::open(&root, Some(&config), "http://localhost:8080", &db.store)?;
        let mut ready = commits.answers().await;
        for _ in 0..100 {
            if ready.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            ready = commits.answers().await;
        }
        ready?;

        let (signer, keys) = signer_in(&base)?;
        let signer = Arc::new(signer);
        let token = signer.compute_internal_token(org, ws, member, SystemTime::now())?;
        let slot = SignerSlot::default();
        slot.put(Arc::clone(&signer));
        let assertions = Assertions::new(slot.clone());
        let (refusals, knobs) = (Refusals::default(), writes::Knobs::default());
        let metrics = Arc::new(Metrics::new());
        // The exchange names the listener's address, so it is bound first.
        let listener = Listener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let router = router_at(
            address,
            Parts {
                state: iceberg_state(db.store.clone(), Arc::new(knobs.over(commits))),
                access: SessionAccess::new(
                    db.store.clone(),
                    Arc::new(SystemClock),
                    None,
                    Arc::clone(&metrics),
                ),
                ingest: &IngestService::new(db.store.clone(), Arc::default()),
                store: db.store.clone(),
                keys,
                signer: slot,
                assertions: &assertions,
                metrics,
            },
        )?;
        serve(listener, router.clone(), &refusals, &knobs);

        let folder = workspace_folder(root.local_folder().ok_or("a local folder")?, org, ws)?;
        let made = catalog_settings(&CatalogInputs {
            iceberg_root: &format!("http://{address}{ICEBERG_ROOT}/"),
            workspace_name: "w",
            catalogs: &["lab".to_owned()],
            storage: CatalogStorage::Vended {
                local_folder: Some(&folder),
                endpoint: &format!("http://{}", wire.address),
                region: REGION,
            },
            auth: CatalogAuth::Statement {
                listener_root: &format!("http://{address}"),
                member,
            },
            metric_views_url: None,
        })?;
        let compute = compute_of(&db, org, ws).await?;
        let mut settings = made.settings.clone();
        settings.push(("krishiv.compute.id".to_owned(), compute.to_string()));
        settings.extend(
            extra
                .iter()
                .map(|&(key, value)| (key.to_owned(), value.to_owned())),
        );
        let authority = Authority::create("e5-test", SystemTime::now())?;
        let server = start(&authority, &engine_dir, settings, &token).await?;

        let program = authority.issue_program(ROLE_STATEMENTS, SystemTime::now())?;
        let tls = TlsMaterial {
            ca_pem: authority.root_pem().to_owned(),
            cert_pem: program.chain_pem.clone(),
            key_pem: program.key_pem.clone(),
            domain: MEMBER.to_owned(),
        };
        let signing = Signing {
            assertions,
            actor: authority.program_uri(Program::Platformd, ROLE_STATEMENTS),
        };
        let engine = ConnectEngine::signing(
            Arc::new(move |_| Ok(tls.clone())),
            Arc::new(signing),
            Duration::from_secs(1),
        );
        let catalog_id = *ids.first().ok_or("no catalog")?;
        let lab = Lab {
            org,
            ws,
            asha,
            member,
            lake,
            router,
            token,
            prefix: Prefix {
                workspace_id: ws,
                catalog_id,
                branch_id: None,
            }
            .encode(),
            refusals,
            knobs,
            authority,
            server,
            settings: made.settings,
            base,
            db,
        };

        // Made with the member's own token, which the listener takes until the member is on the statement path.
        lab.post("/namespaces", &serde_json::json!({"namespace": ["n"]}))
            .await?;
        for name in ["t", "other"] {
            lab.post(
                "/namespaces/n/tables",
                &serde_json::json!({"name": name, "schema": {"type": "struct", "schema-id": 0, "fields": [
                    {"id": 1, "name": "a", "required": false, "type": "long"}]}}),
            )
            .await?;
        }
        let mut people = [Uuid::nil(); N];
        for (person, name) in people.iter_mut().zip(names) {
            *person = lab.person(name).await?;
            lab.grant(*person, "USE", "catalog", "lab").await?;
            lab.grant(*person, "USE", "schema", "n").await?;
        }
        let mut tx = lab.db.store.workspace(org, ws).await?;
        sqlx::query(
            "INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, state, start_cause, \
             accepts_new, address, act_as_path) \
             VALUES ($1, $2, $3, $4, 'small', 'running', 'start', true, $5, 'statement')",
        )
        .bind(org)
        .bind(ws)
        .bind(member)
        .bind(compute)
        .bind(lab.server.address.to_string())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let s3 = Self {
            lab,
            minio,
            wire,
            engine,
            signer,
        };
        Ok((s3, people))
    }

    /// An open statement of `who` on the member.
    async fn open(&self, who: Uuid, writes: bool) -> Result<Uuid, Box<dyn Error>> {
        let lab = &self.lab;
        let id = Uuid::new_v4();
        let compute = lab.compute().await?;
        let mut tx = lab.db.store.workspace(lab.org, lab.ws).await?;
        sqlx::query(
            "INSERT INTO console_statements (org_id, workspace_id, id, owner_principal, origin, compute_id, \
             member_id, session_id, operation_id, idempotency_key, request_hash, state, writes, submitted_at, \
             expires_at) \
             VALUES ($1, $2, $3, $4, 'console', $5, $6, gen_random_uuid(), gen_random_uuid(), $3::text, \
             sha256('r'::bytea), 'running', $7, now(), now() + interval '1 hour')",
        )
        .bind(lab.org)
        .bind(lab.ws)
        .bind(id)
        .bind(who)
        .bind(compute)
        .bind(lab.member)
        .bind(writes)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// A new statement of `who`, in a session as the statement route opens it.
    async fn target(&self, who: Uuid, mode: SessionMode) -> Result<Target, Box<dyn Error>> {
        let lab = &self.lab;
        let statement_id = self.open(who, mode != SessionMode::Read).await?;
        Ok(Target {
            member_id: lab.member,
            address: lab.server.address.to_string(),
            principal: who,
            session_id: rights_session::new(&lab.db.store, lab.org, lab.ws, who).await?,
            operation_id: Uuid::new_v4(),
            mode,
            engine_handle: None,
            act_as: Some(ActAs {
                statement_id,
                submitted: SystemTime::now(),
            }),
        })
    }

    /// The end of what was `submitted`, however long it takes.
    async fn end(&self, target: &Target, submitted: Submitted) -> Result<Outcome, Box<dyn Error>> {
        match submitted {
            Submitted::Accepted { .. } => loop {
                let now = self.engine.progress(target, LONG).await?;
                if !matches!(now, Progress::Running) {
                    return Ok(Outcome::Ended(now));
                }
            },
            Submitted::Refused(failure) => Ok(Outcome::Refused(failure)),
            other => Err(format!("unexpected submit answer: {other:?}\n{}", self.lab.log()).into()),
        }
    }

    /// The end of `text` as `who`.
    async fn run(
        &self,
        who: Uuid,
        mode: SessionMode,
        text: &str,
    ) -> Result<Outcome, Box<dyn Error>> {
        let submission = Submission {
            target: self.target(who, mode).await?,
            text: text.to_owned(),
            catalog: None,
            schema: None,
            parameters: Default::default(),
            trace: None,
        };
        let submitted = self.engine.submit(&submission).await?;
        self.end(&submission.target, submitted).await
    }

    /// `text` as `who` succeeds.
    async fn succeeds(&self, who: Uuid, mode: SessionMode, text: &str) -> TestResult {
        let end = self.run(who, mode, text).await?;
        self.succeeded(text, &end)
    }

    fn succeeded(&self, what: &str, end: &Outcome) -> TestResult {
        if matches!(end, Outcome::Ended(Progress::Succeeded { .. })) {
            return Ok(());
        }
        let said = match end {
            Outcome::Refused(f) | Outcome::Ended(Progress::Failed(f)) => f.message.as_str(),
            Outcome::Ended(_) => "",
        };
        Err(format!("{what}: {end:?} {said}\n{}", self.lab.log()).into())
    }

    /// `table` of `lab.n` holds exactly `values`, as `who` reads it.
    async fn holds(&self, who: Uuid, table: &str, values: &[i64]) -> TestResult {
        let list: Vec<String> = values.iter().map(|v| format!("{v}L")).collect();
        let text = format!(
            "SELECT assert_true(sort_array(collect_list(a)) = array({})) FROM lab.n.{table}",
            list.join(", ")
        );
        self.succeeds(who, SessionMode::Read, &text).await
    }

    /// Runs `load` as `who`, on the statement path as the load route does.
    async fn load(&self, who: Uuid, load: LoadPlan) -> TestResult {
        let target = self.target(who, SessionMode::Load(load.step())).await?;
        let submitted = self.engine.submit_load(&target, load).await?;
        let end = self.end(&target, submitted).await?;
        self.succeeded("the load", &end)
    }

    /// How many keys to read `lab.n.t` were cut for `who`.
    async fn read_keys(&self, who: Uuid) -> Result<i64, Box<dyn Error>> {
        let lab = &self.lab;
        let mut tx = lab.db.store.workspace(lab.org, lab.ws).await?;
        let table: Uuid =
            sqlx::query_scalar("SELECT id FROM objects WHERE workspace_id = $1 AND name = 't'")
                .bind(lab.ws)
                .fetch_one(&mut *tx)
                .await?;
        tx.rollback().await?;
        let mut tx = lab.db.store.organization(lab.org).await?;
        let keys = sqlx::query_scalar(
            "SELECT count(*) FROM vended_keys WHERE principal_id = $1 AND object_id = $2 AND mode = 'read'",
        )
        .bind(PersonId::from_uuid(who).to_string())
        .bind(TableId::from_uuid(table).to_string())
        .fetch_one(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(keys)
    }

    /// The key a statement of `who` on the member is given for `table`, `access` being `read` or `write`, and the
    /// folder it is for, as a key in the bucket's [`ROOT`].
    async fn key(
        &self,
        who: Uuid,
        table: &str,
        access: &str,
    ) -> Result<(VendedKey, String), Box<dyn Error>> {
        let lab = &self.lab;
        let statement = self.open(who, access == "write").await?;
        let token = self.signer.act_as_token(
            lab.org,
            lab.ws,
            lab.member,
            statement,
            who,
            SystemTime::now(),
        )?;
        let request = Request::builder()
            .uri(format!(
                "{ICEBERG_ROOT}/v1/{}/namespaces/n/tables/{table}/credentials",
                lab.prefix
            ))
            .header("authorization", format!("Bearer {token}"))
            .header("x-krishiv-access", access)
            .body(axum::body::Body::empty())?;
        let answer = lab.router.clone().oneshot(request).await?;
        let status = answer.status();
        let body = axum::body::to_bytes(answer.into_body(), 1 << 20).await?;
        if !status.is_success() {
            return Err(format!("{table}: {status} {}", String::from_utf8_lossy(&body)).into());
        }
        let answer: serde_json::Value = serde_json::from_slice(&body)?;
        let given = &answer["storage-credentials"][0];
        let text = |value: &serde_json::Value| value.as_str().map(str::to_owned).ok_or("no text");
        let root = format!("s3://{}/{ROOT}", self.minio.bucket());
        let folder = text(&given["prefix"])?
            .strip_prefix(&root)
            .ok_or("the key is for a place outside the root")?
            .to_owned();
        let key = VendedKey {
            access_key_id: text(&given["config"]["s3.access-key-id"])?,
            secret_access_key: text(&given["config"]["s3.secret-access-key"])?,
            session_token: Some(text(&given["config"]["s3.session-token"])?),
            expires_at: None,
        };
        Ok((key, folder))
    }

    /// The bucket's list of what lies under `folder`, as the platform sees it.
    async fn listed(&self, folder: &str) -> Result<BTreeSet<String>, Box<dyn Error>> {
        let prefix = format!("{ROOT}{folder}");
        let answer = self
            .minio
            .send(
                self.minio.root_key(),
                StoreMethod::Get,
                "",
                Vec::new(),
                &[("list-type", "2"), ("prefix", &prefix)],
                &[],
            )
            .await
            .map_err(|e| e.to_string())?;
        assert_eq!(answer.status, 200);
        let text = String::from_utf8(answer.body)?;
        Ok(text
            .split("<Key>")
            .skip(1)
            .filter_map(|rest| rest.split("</Key>").next())
            .map(str::to_owned)
            .collect())
    }

    /// What refuses `text` as `who`, without one request to the store.
    async fn refused_unasked(
        &self,
        who: Uuid,
        mode: SessionMode,
        text: &str,
    ) -> Result<EngineFailure, Box<dyn Error>> {
        let before = self.wire.count();
        let end = self.run(who, mode, text).await?;
        let refused = failure(end).map_err(|e| format!("{text}: {e}"))?;
        let asked = self.wire.since(before);
        assert!(
            asked.is_empty(),
            "{text}: {refused:?}, and asked: {asked:?}"
        );
        Ok(refused)
    }
}

/// The engine holds a key of ben's and the blocks it read with it; eve, on the same compute, gets nothing from either.
#[tokio::test]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE) and MinIO"]
async fn a_person_without_read_gets_nothing_from_another_s_key() -> TestResult {
    const READ_T: &str = "SELECT sum(a) FROM lab.n.t";
    let (s3, [ben, eve]) = S3Lab::new(["ben", "eve"], &[]).await?;
    s3.succeeds(
        s3.lab.asha,
        SessionMode::Write,
        "INSERT INTO lab.n.t VALUES (1), (2)",
    )
    .await?;
    read_on_t(&s3.lab, ben, true).await?;
    let before = s3.wire.count();
    s3.holds(ben, "t", &[1, 2]).await?;
    let bens = keys_of(&s3.wire.since(before));
    assert!(!bens.is_empty(), "the engine reads through the wire");
    assert!(s3.read_keys(ben).await? >= 1);

    s3.refused_unasked(eve, SessionMode::Read, READ_T).await?;
    assert_eq!(s3.read_keys(eve).await?, 0, "no key was cut for eve");

    // With the right, eve reads with a key of their own.
    read_on_t(&s3.lab, eve, true).await?;
    let before = s3.wire.count();
    s3.holds(eve, "t", &[1, 2]).await?;
    let asked = s3.wire.since(before);
    let eves = keys_of(&asked);
    assert!(
        asked.iter().any(Asked::reads_data),
        "the blocks read for ben are not eve's: {asked:?}"
    );
    assert!(eves.is_disjoint(&bens), "{eves:?} {bens:?}");
    assert!(s3.read_keys(eve).await? >= 1);

    // Without it again, neither their own key nor ben's helps, and ben reads on.
    read_on_t(&s3.lab, eve, false).await?;
    s3.refused_unasked(eve, SessionMode::Read, READ_T).await?;
    s3.holds(ben, "t", &[1, 2]).await
}

/// The files under `dir` that hold `text`.
fn files_with(dir: &Path, text: &str) -> Result<Vec<PathBuf>, Box<dyn Error>> {
    let (mut found, mut folders) = (Vec::new(), vec![dir.to_owned()]);
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                folders.push(entry.path());
            } else if kind.is_file() && contains(&std::fs::read(entry.path())?, text) {
                found.push(entry.path());
            }
        }
    }
    Ok(found)
}

fn contains(bytes: &[u8], text: &str) -> bool {
    bytes.windows(text.len()).any(|w| w == text.as_bytes())
}

/// After reads, writes and a load, the bucket's own key is nowhere a member could take it from.
#[tokio::test]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE) and MinIO"]
async fn the_bucket_s_own_key_is_nowhere_in_a_member() -> TestResult {
    let (s3, []) = S3Lab::new([], &[]).await?;
    let asha = s3.lab.asha;
    s3.succeeds(asha, SessionMode::Write, "INSERT INTO lab.n.t VALUES (1)")
        .await?;
    let source = file(&s3.lab, "a\n2\n")?;
    s3.load(asha, into_t(&source, Misfit::Fail, "k1")?).await?;
    s3.holds(asha, "t", &[1, 2]).await?;

    let engine_dir = s3.lab.base.0.join("engine");
    // The search finds what is there: the member's own token.
    assert_eq!(
        files_with(&engine_dir, &s3.lab.token)?,
        [engine_dir.join("member-token")]
    );
    let proc = PathBuf::from(format!("/proc/{}", s3.lab.server.child.id()));
    let environment = std::fs::read(proc.join("environ"))?;
    let arguments = std::fs::read(proc.join("cmdline"))?;
    assert!(contains(&environment, "KRISHIV_LOG=json"));
    assert!(contains(&arguments, "fs.s3a.endpoint"));

    let root = s3.minio.root_key();
    for (what, text) in [
        ("id", &root.access_key_id),
        ("secret", &root.secret_access_key),
    ] {
        for dir in [&engine_dir, &s3.lab.lake] {
            let found = files_with(dir, text)?;
            assert!(found.is_empty(), "the key's {what} is in {found:?}");
        }
        assert!(
            !contains(&environment, text),
            "the key's {what} is in the environment"
        );
        assert!(
            !contains(&arguments, text),
            "the key's {what} is in the arguments"
        );
    }
    let asked = s3.wire.since(0);
    assert!(asked.iter().any(Asked::reads_data), "{asked:?}");
    assert!(asked.iter().any(|a| a.method == "PUT"), "{asked:?}");
    assert!(
        asked.iter().all(|a| a.key.is_some()),
        "a request without a key: {asked:?}"
    );
    assert!(!keys_of(&asked).contains(&root.access_key_id));
    Ok(())
}

#[tokio::test]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE) and MinIO"]
async fn a_table_in_a_bucket_is_read_written_overwritten_and_loaded() -> TestResult {
    let (s3, [ben]) = S3Lab::new(["ben"], &[]).await?;
    read_on_t(&s3.lab, ben, true).await?;
    s3.holds(ben, "t", &[]).await?;
    let insert = "INSERT INTO lab.n.t VALUES (1), (2)";
    let refused = failure(s3.run(ben, SessionMode::Write, insert).await?)?;
    assert!(
        refused.message.contains("403"),
        "{refused:?} {}",
        refused.message
    );
    s3.lab.grant(ben, "WRITE", "table", "t").await?;
    s3.succeeds(ben, SessionMode::Write, insert).await?;
    s3.holds(ben, "t", &[1, 2]).await?;
    // The new rows come from the table itself: read before they are replaced.
    s3.succeeds(
        ben,
        SessionMode::Write,
        "INSERT OVERWRITE lab.n.t SELECT a + 10 FROM lab.n.t WHERE a > 1",
    )
    .await?;
    s3.holds(ben, "t", &[12]).await?;
    let source = file(&s3.lab, "a\n3\n4\n")?;
    s3.load(ben, into_t(&source, Misfit::Fail, "k1")?).await?;
    s3.holds(ben, "t", &[3, 4, 12]).await?;
    // The tables' files are in the bucket; the local folder holds only what was loaded from.
    assert!(parquet_under(&s3.lab.lake).is_err());
    Ok(())
}

/// One read that lasts longer than a key: ben's goes on with a new key, eve's, whose right is taken away after it
/// began, ends no later than the key it holds. About 20 minutes: a store cuts no shorter key.
#[tokio::test]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE) and MinIO; 20 minutes"]
async fn a_long_statement_outlives_its_key_and_ends_with_a_right_taken_away() -> TestResult {
    /// One file each. Read one at a time, [`SLOW`] each, they take longer than [`SLOW_FOR`].
    const FILES: i64 = 60;
    let (s3, [ben, eve]) = S3Lab::new(
        ["ben", "eve"],
        &[
            ("krishiv.io.maxConcurrentRequests", "1"),
            ("krishiv.io.requestTimeout", "120s"),
        ],
    )
    .await?;
    for value in 1..=FILES {
        let text = format!("INSERT INTO lab.n.t VALUES ({value})");
        s3.succeeds(s3.lab.asha, SessionMode::Write, &text).await?;
    }
    read_on_t(&s3.lab, ben, true).await?;
    read_on_t(&s3.lab, eve, true).await?;
    let sum = FILES * (FILES + 1) / 2;
    let text = format!("SELECT assert_true(sum(a) = {sum}) FROM lab.n.t");

    s3.wire.slow_down();
    let before = s3.wire.count();
    let eve_reads = async {
        let end = s3.run(eve, SessionMode::Read, &text).await?;
        Ok::<_, Box<dyn Error>>((end, Instant::now()))
    };
    // Ben begins when eve's first read of a data file is on its way, and eve's right goes then.
    let ben_reads = async {
        let begun = async {
            while !s3.wire.since(before).iter().any(Asked::reads_data) {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        };
        tokio::time::timeout(LONG * 2, begun).await?;
        read_on_t(&s3.lab, eve, false).await?;
        let revoked = Instant::now();
        let end = s3.run(ben, SessionMode::Read, &text).await?;
        Ok::<_, Box<dyn Error>>((end, revoked, revoked.elapsed()))
    };
    let both = async { tokio::join!(eve_reads, ben_reads) };
    let (eves, bens) = tokio::time::timeout(SLOW_FOR + LONG * 10, both).await?;
    let (bens, revoked, lasted) = bens?;
    s3.succeeded("ben's long read", &bens)?;
    assert!(
        lasted > KEY_LIFE,
        "ben's read took {lasted:?}, less than a key's life"
    );
    let keys = s3.read_keys(ben).await?;
    assert!(keys >= 2, "ben's read used {keys} keys");

    let (eves, ended) = eves?;
    failure(eves).map_err(|e| format!("eve's read after the right was gone: {e}"))?;
    let after = ended.saturating_duration_since(revoked);
    // The margin: one slow read each of both, and the engine's end of the statement.
    assert!(
        after < KEY_LIFE + LONG * 2,
        "eve's read ended {after:?} after the right was gone"
    );
    assert_eq!(
        s3.read_keys(eve).await?,
        1,
        "no key was cut after the right was gone"
    );
    Ok(())
}

/// A writer's key opens the folder of its table and no other, and a table cannot send the engine elsewhere.
#[tokio::test]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE) and MinIO"]
async fn a_write_outside_the_table_s_folder_is_refused() -> TestResult {
    let (s3, [ben]) = S3Lab::new(["ben"], &[]).await?;
    read_on_t(&s3.lab, ben, true).await?;
    s3.lab.grant(ben, "WRITE", "table", "t").await?;
    let (write, own) = s3.key(ben, "t", "write").await?;
    let (read, _) = s3.key(ben, "t", "read").await?;
    let (_, other) = s3.key(s3.lab.asha, "other", "write").await?;
    assert_ne!(own, other);
    assert!(
        s3.key(ben, "other", "read").await.is_err(),
        "ben has no right on the other table"
    );

    let status = async |key: &VendedKey, name: String| {
        let put = s3.minio.put_if_absent(key, &name, b"x").await;
        put.map_err(|e| e.to_string())
    };
    assert_eq!(status(&write, format!("{own}data/mine")).await?, 200);
    assert_eq!(status(&write, format!("{other}data/mine")).await?, 403);
    assert_eq!(status(&write, "mine".to_owned()).await?, 403);
    assert_eq!(status(&read, format!("{own}data/more")).await?, 403);
    let held = s3.listed(&other).await?;
    let metadata = held
        .first()
        .and_then(|k| k.strip_prefix(ROOT))
        .ok_or("the other table has no file")?;
    for key in [&write, &read] {
        let got = s3.minio.get(key, metadata).await;
        assert_eq!(got.map_err(|e| e.to_string())?, 403);
        let listed = s3.minio.list(key, &other).await;
        assert_eq!(listed.map_err(|e| e.to_string())?, 403);
    }

    // Through the engine: the property is refused, or the write under it is.
    let elsewhere = format!("s3://{}/{ROOT}{other}data", s3.minio.bucket());
    let set = format!("ALTER TABLE lab.n.t SET TBLPROPERTIES ('write.data.path' = '{elsewhere}')");
    let end = s3.run(ben, SessionMode::Write, &set).await?;
    if matches!(end, Outcome::Ended(Progress::Succeeded { .. })) {
        let insert = "INSERT INTO lab.n.t VALUES (1)";
        failure(s3.run(ben, SessionMode::Write, insert).await?)?;
    } else {
        failure(end)?;
    }
    assert_eq!(
        s3.listed(&other).await?,
        held,
        "nothing was written beside the other table's files"
    );
    s3.holds(ben, "t", &[]).await
}

/// Who names an address gets nothing, whatever they may do with the tables: not the bucket, and no other host.
#[tokio::test]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE) and MinIO"]
async fn a_path_in_the_bucket_or_on_another_host_is_refused() -> TestResult {
    let (s3, []) = S3Lab::new([], &[]).await?;
    let asha = s3.lab.asha;
    s3.succeeds(asha, SessionMode::Write, "INSERT INTO lab.n.t VALUES (1)")
        .await?;
    // The engine holds a key for this very folder.
    s3.holds(asha, "t", &[1]).await?;
    let (_, folder) = s3.key(asha, "t", "read").await?;
    let listed = s3.listed(&folder).await?;
    let data = listed
        .iter()
        .find(|k| k.ends_with(".parquet"))
        .ok_or("the table has no data file")?;
    let bucket = s3.minio.bucket();

    // A service of the machine that no statement may reach.
    let trap = Listener::bind("127.0.0.1:0").await?;
    let host = trap.local_addr()?;
    let reached = Arc::new(Mutex::new(0_u32));
    let count = Arc::clone(&reached);
    tokio::spawn(async move {
        while trap.accept().await.is_ok() {
            *count.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        }
    });

    for text in [
        format!("SELECT * FROM parquet.`s3://{bucket}/{data}`"),
        format!("SELECT * FROM parquet.`s3a://{bucket}/{data}`"),
        format!("SELECT * FROM parquet.`s3://{bucket}/{ROOT}{folder}`"),
        format!("SELECT * FROM parquet.`s3://{bucket}/{ROOT}`"),
        format!("SELECT * FROM text.`http://{host}/latest/meta-data/`"),
        format!("SELECT * FROM json.`http://{host}/keys`"),
    ] {
        for mode in [SessionMode::Read, SessionMode::Write] {
            s3.refused_unasked(asha, mode, &text).await?;
        }
    }
    for text in [
        format!("INSERT INTO lab.n.t SELECT a FROM parquet.`s3://{bucket}/{data}`"),
        format!(
            "INSERT OVERWRITE DIRECTORY 's3://{bucket}/{ROOT}{folder}' USING parquet SELECT 1 AS a"
        ),
        format!("SET fs.s3a.endpoint=http://{host}"),
        format!("SET spark.hadoop.fs.s3a.endpoint=http://{host}"),
    ] {
        s3.refused_unasked(asha, SessionMode::Write, &text).await?;
    }
    assert_eq!(*reached.lock().unwrap_or_else(PoisonError::into_inner), 0);
    assert_eq!(s3.listed(&folder).await?, listed);
    s3.holds(asha, "t", &[1]).await
}
