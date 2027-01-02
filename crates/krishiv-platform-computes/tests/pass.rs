// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The reconcile pass (CM-T4) against a migrated Postgres and a scripted backend: a member's whole life, a crash
//! restart and its billing, a failed start, the crash loop, the delete bound, and a pass that lost its claim
//! writing nothing, a resize as stop then start; the loop driver (`serve`): passes until idle, a notification,
//! the timer and a shutdown during a pass.

use std::collections::HashMap;
use std::error::Error;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::operation::{self, ResourceRef, Scope};
use krishiv_platform_computes::admission::Admission;
use krishiv_platform_computes::backend::{
    BackendCaps, BackendError, BackendRef, ClientEndpoints, ComputeBackend, EngineArtifact,
    InstallId, MemberId, MemberSize, MemberSpec, MemberToken, Observed, ObservedState,
    TrustMaterial, WriterLost,
};
use krishiv_platform_computes::claims::{self, ComputeKey, ComputeRow, MemberRow, StartCause};
use krishiv_platform_computes::customer_code::ActAsPath;
use krishiv_platform_computes::local::users::UserRange;
use krishiv_platform_computes::pass::{Activity, Executor, Outcome, Specs};
use krishiv_platform_computes::reconcile::Policy;
use krishiv_platform_computes::refusal::RefusalCauses;
use krishiv_platform_computes::resource_groups::MemberGroups;
use krishiv_platform_computes::start::{self, Asked, AskedStart, Outside};
use krishiv_platform_computes::start_queue::EndedAs;
use krishiv_platform_computes::statements::{self, NotRun, Waiting};
use krishiv_platform_store::StoreError;
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{AdminTrust, ComputeId, OperationId, PlatformId};
use serde_json::{Map, Value};
use tokio::sync::{Mutex, Notify};
use tracing_subscriber::layer::SubscriberExt as _;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

#[derive(Default)]
struct State {
    /// Members that answer ready and report no member id.
    reports_nobody: std::collections::HashSet<Uuid>,
    objects: HashMap<Uuid, ObservedState>,
    /// The members whose observation reports their log writer's loss.
    writer_lost: HashMap<Uuid, WriterLost>,
    /// The user each object was created as; a create of an existing object with another is `Invalid`, as the
    /// `local` backend's.
    run_as: HashMap<Uuid, Option<u32>>,
    /// What every observation reports as the member's last output.
    last_output: Option<String>,
    create_error: Option<BackendError>,
    start_error: Option<BackendError>,
    delete_error: Option<BackendError>,
    create_delay: Option<Duration>,
    stops: Vec<(Uuid, Duration)>,
    stop_keeps_alive: bool,
    signals: Vec<Uuid>,
    signal_error_once: Option<BackendError>,
    /// Answered by every stop with no grace (the kill), which then leaves the object as it is.
    kill_error: Option<BackendError>,
    /// The tokens written, in order.
    tokens: Vec<(Uuid, String)>,
    token_error: Option<BackendError>,
    /// The trust material written by `update_trust`, in order: the member, the certificate and the token.
    trusts: Vec<(Uuid, String, String)>,
    trust_error: Option<BackendError>,
    /// The members `delete_member` was asked for, in order; it answers `delete_error` as `delete` does.
    member_deletes: Vec<Uuid>,
}

/// A backend whose objects the test moves by hand. With a gate, the first `create` waits for it after saying it
/// entered.
#[derive(Default)]
struct Fake {
    state: Mutex<State>,
    gate: Mutex<Option<(Arc<Notify>, Arc<Notify>)>>,
    metrics: Metrics,
}

fn member_of(r: &BackendRef) -> Result<Uuid, BackendError> {
    r.get("member")
        .and_then(Value::as_str)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| BackendError::ForeignRef {
            reason: "no member".into(),
        })
}

impl Fake {
    async fn set(&self, id: Uuid, s: ObservedState) {
        self.state.lock().await.objects.insert(id, s);
    }
}

impl ComputeBackend for Fake {
    fn kind(&self) -> &'static str {
        "fake"
    }

    fn capabilities(&self) -> BackendCaps {
        BackendCaps {
            start_stop: true,
            ..BackendCaps::default()
        }
    }

    async fn validate(&self, _spec: &MemberSpec) -> Result<(), BackendError> {
        Ok(())
    }

    async fn create(&self, spec: &MemberSpec) -> Result<BackendRef, BackendError> {
        let gate = self.gate.lock().await.take();
        if let Some((entered, open)) = gate {
            entered.notify_one();
            open.notified().await;
        }
        let delay = self.state.lock().await.create_delay;
        if let Some(d) = delay {
            tokio::time::sleep(d).await;
        }
        let mut s = self.state.lock().await;
        if let Some(e) = s.create_error.clone() {
            return Err(e);
        }
        if let Some(had) = s.run_as.get(&spec.member_id.0)
            && *had != spec.run_as
        {
            return Err(BackendError::Invalid {
                reason: format!("created as user {had:?}, not {:?}", spec.run_as),
            });
        }
        s.run_as.insert(spec.member_id.0, spec.run_as);
        s.objects.insert(spec.member_id.0, ObservedState::Created);
        let mut m = Map::new();
        m.insert("member".into(), Value::from(spec.member_id.0.to_string()));
        Ok(BackendRef::from_object(m))
    }

    async fn start(&self, r: &BackendRef) -> Result<(), BackendError> {
        let id = member_of(r)?;
        let mut s = self.state.lock().await;
        if let Some(e) = s.start_error.clone() {
            return Err(e);
        }
        s.objects.insert(id, ObservedState::Starting);
        Ok(())
    }

    async fn signal_stop(&self, r: &BackendRef) -> Result<(), BackendError> {
        let id = member_of(r)?;
        let mut s = self.state.lock().await;
        if let Some(e) = s.signal_error_once.take() {
            return Err(e);
        }
        s.signals.push(id);
        if !s.stop_keeps_alive
            && let Some(o) = s.objects.get_mut(&id)
        {
            *o = ObservedState::Exited { code: Some(0) };
        }
        Ok(())
    }

    async fn stop(&self, r: &BackendRef, grace: Duration) -> Result<(), BackendError> {
        let id = member_of(r)?;
        let mut s = self.state.lock().await;
        s.stops.push((id, grace));
        if grace.is_zero()
            && let Some(e) = s.kill_error.clone()
        {
            return Err(e);
        }
        if s.stop_keeps_alive && !grace.is_zero() {
            return Ok(());
        }
        if let Some(o) = s.objects.get_mut(&id) {
            *o = ObservedState::Exited { code: Some(0) };
        }
        Ok(())
    }

    async fn delete_member(&self, m: &MemberId) -> Result<(), BackendError> {
        let mut s = self.state.lock().await;
        s.member_deletes.push(m.0);
        if let Some(e) = s.delete_error.clone() {
            return Err(e);
        }
        s.objects.remove(&m.0);
        // The object is gone, so a create of that member may name another user.
        s.run_as.remove(&m.0);
        Ok(())
    }

    async fn delete(&self, r: &BackendRef) -> Result<(), BackendError> {
        let id = member_of(r)?;
        let mut s = self.state.lock().await;
        if let Some(e) = s.delete_error.clone() {
            return Err(e);
        }
        s.objects.remove(&id);
        s.run_as.remove(&id);
        Ok(())
    }

    async fn observe(&self, r: &BackendRef) -> Result<Observed, BackendError> {
        let id = member_of(r)?;
        let s = self.state.lock().await;
        let state = *s
            .objects
            .get(&id)
            .ok_or(BackendError::NotFound(MemberId(id)))?;
        Ok(Observed {
            state,
            address: state.is_alive().then(|| "127.0.0.1:15002".to_owned()),
            client_endpoints: ClientEndpoints::default(),
            ready_at: None,
            finished_at: None,
            reported_member: (!s.reports_nobody.contains(&id)).then_some(MemberId(id)),
            writer_lost: s.writer_lost.get(&id).copied(),
            last_output: s.last_output.clone(),
        })
    }

    async fn list(&self, _owner: &InstallId) -> Result<Vec<(MemberId, BackendRef)>, BackendError> {
        Ok(Vec::new())
    }

    async fn update_trust(&self, r: &BackendRef, t: &TrustMaterial) -> Result<(), BackendError> {
        let id = member_of(r)?;
        let mut s = self.state.lock().await;
        if let Some(e) = s.trust_error.clone() {
            return Err(e);
        }
        s.trusts.push((
            id,
            t.certificate_pem.clone(),
            t.member_token.expose().to_owned(),
        ));
        Ok(())
    }

    async fn renew_token(&self, r: &BackendRef, token: &MemberToken) -> Result<(), BackendError> {
        let id = member_of(r)?;
        let mut s = self.state.lock().await;
        if let Some(e) = s.token_error.clone() {
            return Err(e);
        }
        s.tokens.push((id, token.expose().to_owned()));
        Ok(())
    }
}

/// The specs of every test; `idle` is the activity the member reports (busy unless a test says otherwise), with
/// `session` (microseconds, 0 for none) as its newest session; `fail` makes the poll an error and `stall` makes it
/// never answer. `token` is the token it mints, after `mint_gate` if there is one (which it takes, once it said it
/// entered); `mint_fail` makes the mint an error. `poll_gate`, if there is one, is taken the same way by the next
/// activity poll. `cert` numbers the member certificate the issuer holds now (in
/// the spec and in [`Specs::member_trust`]); `trust_fail` makes both trust calls an error, and `trust_asks` counts
/// [`Specs::member_trust`] calls; `spec_unavailable` makes [`Specs::member_spec`] a retryable error. `groups`
/// numbers the group document [`Specs::resource_groups`] gives (0 for none) and
/// `groups_unread` makes that call an error; `groups_fail` makes [`Specs::apply_groups`] an error, and `groups_writes` counts its calls. `statement` makes
/// [`Specs::act_as_path`] the statement path, and `statement_specs` counts the specs made for a member on it.
struct FixedSpecs {
    idle: AtomicBool,
    session: AtomicI64,
    fail: AtomicBool,
    stall: AtomicBool,
    token: &'static str,
    mint_fail: AtomicBool,
    mint_gate: Mutex<Option<(Arc<Notify>, Arc<Notify>)>>,
    poll_gate: Mutex<Option<(Arc<Notify>, Arc<Notify>)>>,
    cert: AtomicI64,
    trust_fail: AtomicBool,
    trust_asks: AtomicI64,
    spec_unavailable: AtomicBool,
    groups: AtomicI64,
    groups_unread: AtomicBool,
    groups_fail: AtomicBool,
    groups_writes: AtomicI64,
    statement: AtomicBool,
    statement_specs: AtomicI64,
    /// What [`Specs::admin_trust`] answers: 0 for none, 1 for `Both`, else `Manager`.
    admin_trust: AtomicI64,
    /// What [`Specs::wanted_catalogs`] answers and a member's spec declares.
    catalogs: Mutex<Option<Vec<String>>>,
    /// What [`Specs::open_work`] answers.
    open: AtomicBool,
    /// Whether [`Specs::open_work`] was asked after the last [`Specs::activity`].
    open_read_last: AtomicBool,
}

impl FixedSpecs {
    const fn busy() -> Self {
        Self {
            idle: AtomicBool::new(false),
            session: AtomicI64::new(0),
            fail: AtomicBool::new(false),
            stall: AtomicBool::new(false),
            token: "fresh",
            mint_fail: AtomicBool::new(false),
            mint_gate: Mutex::const_new(None),
            poll_gate: Mutex::const_new(None),
            cert: AtomicI64::new(1),
            trust_fail: AtomicBool::new(false),
            trust_asks: AtomicI64::new(0),
            spec_unavailable: AtomicBool::new(false),
            groups: AtomicI64::new(0),
            groups_unread: AtomicBool::new(false),
            groups_fail: AtomicBool::new(false),
            groups_writes: AtomicI64::new(0),
            statement: AtomicBool::new(false),
            statement_specs: AtomicI64::new(0),
            admin_trust: AtomicI64::new(0),
            catalogs: Mutex::const_new(None),
            open: AtomicBool::new(false),
            open_read_last: AtomicBool::new(false),
        }
    }

    async fn declare(&self, names: &[&str]) {
        *self.catalogs.lock().await = Some(names.iter().map(|&n| n.to_owned()).collect());
    }

    fn material(&self, token: &str) -> TrustMaterial {
        TrustMaterial {
            verification_keys: "{}".into(),
            certificate_pem: format!("CERT-{}", self.cert.load(Ordering::SeqCst)),
            private_key_pem: String::new(),
            client_ca_pem: String::new(),
            member_token: MemberToken::new(token.to_owned()),
        }
    }
}

/// The specs of the tests that never idle.
static BUSY: FixedSpecs = FixedSpecs::busy();

impl Specs for FixedSpecs {
    async fn member_spec(
        &self,
        key: &ComputeKey,
        compute: &ComputeRow,
        member: &MemberRow,
    ) -> Result<MemberSpec, BackendError> {
        if self.spec_unavailable.load(Ordering::SeqCst) {
            return Err(BackendError::Unavailable {
                reason: "the spec is not resolvable now".into(),
            });
        }
        if member.act_as_path == ActAsPath::Statement {
            self.statement_specs.fetch_add(1, Ordering::SeqCst);
        }
        Ok(MemberSpec {
            member_id: MemberId(member.id),
            org_id: key.org_id,
            workspace_id: key.workspace_id,
            compute_id: key.compute_id,
            owner_id: compute.owner_principal,
            size: MemberSize {
                name: member.size.clone(),
                cpu_millis: 1000,
                memory_bytes: 1 << 30,
            },
            engine_version: "0.3.1".to_owned(),
            engine: EngineArtifact::Binary("/bin/true".into()),
            spark_version: compute.spark_version.clone(),
            engine_config: self
                .catalogs
                .lock()
                .await
                .iter()
                .flatten()
                .map(|c| {
                    (
                        format!("krishiv.catalog.{c}.type"),
                        "iceberg-rest".to_owned(),
                    )
                })
                .collect(),
            resource_groups: None,
            environment_ref: None,
            run_as: None,
            trust: self.material(""),
        })
    }

    fn act_as_path(&self) -> ActAsPath {
        if self.statement.load(Ordering::SeqCst) {
            ActAsPath::Statement
        } else {
            ActAsPath::MemberToken
        }
    }

    fn admin_trust(&self) -> Option<AdminTrust> {
        match self.admin_trust.load(Ordering::SeqCst) {
            0 => None,
            1 => Some(AdminTrust::Both),
            _ => Some(AdminTrust::Manager),
        }
    }

    async fn wanted_catalogs(
        &self,
        _key: &ComputeKey,
    ) -> Result<Option<Vec<String>>, BackendError> {
        Ok(self.catalogs.lock().await.clone())
    }

    async fn open_work(
        &self,
        _key: &ComputeKey,
        _member: &MemberRow,
    ) -> Result<bool, BackendError> {
        self.open_read_last.store(true, Ordering::SeqCst);
        Ok(self.open.load(Ordering::SeqCst))
    }

    async fn refusal_causes(&self, _key: &ComputeKey) -> Result<RefusalCauses, StoreError> {
        Ok(RefusalCauses {
            org_certificate_issued: true,
            ..RefusalCauses::default()
        })
    }

    async fn activity(
        &self,
        _key: &ComputeKey,
        _compute: &ComputeRow,
        _member: &MemberRow,
    ) -> Result<Activity, BackendError> {
        self.open_read_last.store(false, Ordering::SeqCst);
        let gate = self.poll_gate.lock().await.take();
        if let Some((entered, open)) = gate {
            entered.notify_one();
            open.notified().await;
        }
        if self.stall.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        if self.fail.load(Ordering::SeqCst) {
            return Err(BackendError::Unavailable {
                reason: "no answer".into(),
            });
        }
        Ok(if self.idle.load(Ordering::SeqCst) {
            let at = self.session.load(Ordering::SeqCst);
            Activity::Idle {
                newest_session: (at != 0)
                    .then(|| Timestamp::from_microsecond(at))
                    .transpose()
                    .map_err(|e| BackendError::Unavailable {
                        reason: e.to_string(),
                    })?,
            }
        } else {
            Activity::Busy
        })
    }

    async fn member_token(
        &self,
        _key: &ComputeKey,
        _compute: &ComputeRow,
        _member: &MemberRow,
    ) -> Result<MemberToken, BackendError> {
        let gate = self.mint_gate.lock().await.take();
        if let Some((entered, open)) = gate {
            entered.notify_one();
            open.notified().await;
        }
        if self.mint_fail.load(Ordering::SeqCst) {
            return Err(refused());
        }
        Ok(MemberToken::new(self.token.to_owned()))
    }

    async fn trust_version(
        &self,
        _key: &ComputeKey,
        _compute: &ComputeRow,
        _member: &MemberRow,
    ) -> Result<String, BackendError> {
        if self.trust_fail.load(Ordering::SeqCst) {
            return Err(refused());
        }
        Ok(self.material("").version())
    }

    async fn resource_groups(
        &self,
        _key: &ComputeKey,
        _compute: &ComputeRow,
        _member: &MemberRow,
    ) -> Result<Option<MemberGroups>, BackendError> {
        if self.groups_unread.load(Ordering::SeqCst) {
            return Err(refused());
        }
        let n = self.groups.load(Ordering::SeqCst);
        Ok((n != 0).then(|| member_groups(n)))
    }

    async fn apply_groups(
        &self,
        _key: &ComputeKey,
        _compute: &ComputeRow,
        _member: &MemberRow,
        _document: &Value,
    ) -> Result<(), BackendError> {
        self.groups_writes.fetch_add(1, Ordering::SeqCst);
        if self.groups_fail.load(Ordering::SeqCst) {
            return Err(refused());
        }
        Ok(())
    }

    async fn member_trust(
        &self,
        _key: &ComputeKey,
        _compute: &ComputeRow,
        _member: &MemberRow,
    ) -> Result<TrustMaterial, BackendError> {
        self.trust_asks.fetch_add(1, Ordering::SeqCst);
        if self.trust_fail.load(Ordering::SeqCst) {
            return Err(refused());
        }
        Ok(self.material("trusted"))
    }
}

/// How far [`Clock`] starts ahead of real time.
const AHEAD_OF_THE_DATABASE_US: i64 = 3_600 * 1_000_000;

/// A clock that moves only when the test moves it: its creation time plus the seconds advanced. A stalled test
/// sees no time pass, so nothing comes due before the test expects it (Fable 2b2abed nit). It starts an hour ahead
/// of real time, so it is never behind the database's `now()`, which writes a claim's `due_at` (the create default,
/// the start path's "due at once"): a slow test that spends more real seconds than it advances would otherwise
/// see that `due_at` still ahead of its clock and the pass answer `Idle`. Every time a pass compares is the clock's
/// (the member's `created_at` and `updated_at` included), so the hour is not seen elsewhere.
#[derive(Clone)]
struct Clock {
    start_us: i64,
    advanced: Arc<AtomicI64>,
    /// Set only by [`Clock::following_real_time`].
    real_since: Option<std::time::Instant>,
}

impl Default for Clock {
    fn default() -> Self {
        Self {
            start_us: Timestamp::now().as_microsecond() + AHEAD_OF_THE_DATABASE_US,
            advanced: Arc::default(),
            real_since: None,
        }
    }
}

impl Clock {
    /// A clock that also moves with real time, for the one test that measures the lease renewal's timer (a tokio
    /// timer, which no advance moves).
    fn following_real_time() -> Self {
        Self {
            real_since: Some(std::time::Instant::now()),
            ..Self::default()
        }
    }

    fn advance(&self, secs: i64) {
        self.advanced.fetch_add(secs, Ordering::SeqCst);
    }

    fn now(&self) -> Timestamp {
        let real_us = self.real_since.map_or(0, |t| {
            i64::try_from(t.elapsed().as_micros()).unwrap_or(i64::MAX)
        });
        let us = self.start_us + self.advanced.load(Ordering::SeqCst) * 1_000_000 + real_us;
        Timestamp::from_microsecond(us).unwrap_or(Timestamp::UNIX_EPOCH)
    }
}

fn executor<'a>(
    db: &'a TestDb,
    fake: &'a Fake,
    clock: &Clock,
    policy: Policy,
) -> Executor<'a, Fake, FixedSpecs, impl Fn() -> Timestamp + Send + Sync + use<>> {
    executor_with(db, fake, clock, policy, &BUSY)
}

fn executor_with<'a>(
    db: &'a TestDb,
    fake: &'a Fake,
    clock: &Clock,
    policy: Policy,
    specs: &'a FixedSpecs,
) -> Executor<'a, Fake, FixedSpecs, impl Fn() -> Timestamp + Send + Sync + use<>> {
    let c = clock.clone();
    Executor {
        store: &db.store,
        holder: Uuid::new_v4(),
        backend: fake,
        specs,
        clock: move || c.now(),
        policy,
        local_users: None,
        on_failure: |_| {},
        metrics: &fake.metrics,
    }
}

/// An organization, workspace, compute and claim row; the compute's `desired_state` as given.
async fn compute(db: &TestDb, label: &str, running: bool) -> Result<ComputeKey, Box<dyn Error>> {
    let (org, ws, id) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(label)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'w', 'w', $3, 'local')",
    )
    .bind(org)
    .bind(ws)
    .bind(label)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut tx = db.store.workspace(org, ws).await?;
    sqlx::query(
        "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, backend, \
         spark_version, owner_principal, created_by, idle_timeout, desired_state) \
         VALUES ($1, $2, $3, 'etl', 'etl', 'abcdefghijklmnopqrstuvwxyz', 'shared', 'small', 'sql', 'local', '4.1', \
         $4, $4, 600, $5)",
    )
    .bind(org)
    .bind(ws)
    .bind(id)
    .bind(Uuid::new_v4())
    .bind(if running { "running" } else { "stopped" })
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
    Ok(ComputeKey {
        org_id: org,
        workspace_id: ws,
        compute_id: id,
    })
}

async fn stop_by_person(db: &TestDb, key: ComputeKey) -> TestResult {
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    sqlx::query(
        "UPDATE computes SET desired_state = 'stopped', stop_reason = 'Spec', start_refusal = 'stopped_by_user', \
         generation = generation + 1 WHERE id = $1",
    )
    .bind(key.compute_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// A member as the test reads it: id, state, state_reason, start_cause, whether it holds an object reference.
type Member = (Uuid, String, Option<String>, String, bool);

async fn members(db: &TestDb, key: ComputeKey) -> Result<Vec<Member>, Box<dyn Error>> {
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    let rows: Vec<Member> = sqlx::query_as(
        "SELECT id, state, state_reason, start_cause, backend_ref IS NOT NULL FROM compute_members \
         WHERE compute_id = $1 ORDER BY created_at, id",
    )
    .bind(key.compute_id)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(rows)
}

/// The intervals: open, stop_reason, billable, bill_reason, start_kind, start_path.
type Interval = (
    bool,
    Option<String>,
    bool,
    String,
    Option<String>,
    Option<String>,
);

async fn intervals(db: &TestDb, key: ComputeKey) -> Result<Vec<Interval>, Box<dyn Error>> {
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    let rows: Vec<Interval> = sqlx::query_as(
        "SELECT stopped_at IS NULL, stop_reason, billable, bill_reason, start_kind, start_path \
         FROM compute_intervals WHERE compute_id = $1 ORDER BY started_at",
    )
    .bind(key.compute_id)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(rows)
}

async fn events(db: &TestDb, key: ComputeKey) -> Result<Vec<(String, String)>, Box<dyn Error>> {
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT reason, message FROM compute_events WHERE compute_id = $1 ORDER BY seq",
    )
    .bind(key.compute_id)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(rows)
}

/// Moves the clock past the plan's due time, then runs one pass, which must be over `key`.
async fn pass<C: Fn() -> Timestamp + Send + Sync>(
    exec: &Executor<'_, Fake, FixedSpecs, C>,
    clock: &Clock,
    key: ComputeKey,
    secs: i64,
) -> TestResult {
    clock.advance(secs);
    assert_eq!(exec.run().await?, Outcome::Done(key));
    Ok(())
}

/// Runs passes until the one over `key`, for a test of more than one compute.
async fn pass_over<C: Fn() -> Timestamp + Send + Sync>(
    exec: &Executor<'_, Fake, FixedSpecs, C>,
    clock: &Clock,
    key: ComputeKey,
    secs: i64,
) -> TestResult {
    clock.advance(secs);
    for _ in 0..10 {
        match exec.run().await? {
            Outcome::Done(k) if k == key => return Ok(()),
            Outcome::Done(_) => {}
            other => return Err(format!("no pass over the compute: {other:?}").into()),
        }
    }
    Err("no pass over the compute".into())
}

fn one(rows: &[Member]) -> Result<&Member, Box<dyn Error>> {
    match rows {
        [m] => Ok(m),
        _ => Err(format!("one member expected: {rows:?}").into()),
    }
}

#[tokio::test]
async fn a_member_lives_from_insert_to_removal() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "p1", true).await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let exec = executor(&db, &fake, &clock, Policy::default());

    pass(&exec, &clock, key, 1).await?;
    let rows = members(&db, key).await?;
    let (id, state, _, cause, has_ref) = one(&rows)?.clone();
    assert_eq!(
        (state.as_str(), cause.as_str(), has_ref),
        ("pending", "start", false)
    );

    pass(&exec, &clock, key, 2).await?;
    let rows = members(&db, key).await?;
    assert_eq!((one(&rows)?.1.as_str(), one(&rows)?.4), ("starting", true));
    assert_eq!(
        fake.state.lock().await.objects.get(&id),
        Some(&ObservedState::Starting)
    );

    // Not ready yet: the pass only looks.
    pass(&exec, &clock, key, 2).await?;
    assert_eq!(one(&members(&db, key).await?)?.1, "starting");

    fake.set(id, ObservedState::Running).await;
    pass(&exec, &clock, key, 2).await?;
    assert_eq!(one(&members(&db, key).await?)?.1, "running");
    assert_eq!(
        intervals(&db, key).await?,
        vec![(
            true,
            None,
            true,
            "normal".into(),
            Some("person".into()),
            Some("cold".into())
        )]
    );
    // Running and alive: nothing changes.
    pass(&exec, &clock, key, 11).await?;
    assert_eq!(one(&members(&db, key).await?)?.1, "running");

    stop_by_person(&db, key).await?;
    pass(&exec, &clock, key, 11).await?;
    let rows = members(&db, key).await?;
    assert_eq!(
        (one(&rows)?.1.as_str(), one(&rows)?.2.as_deref()),
        ("draining", Some("stop_sent"))
    );
    assert_eq!(fake.state.lock().await.signals, vec![id]);
    // The drain's end is seen on the timer.
    pass(&exec, &clock, key, 11).await?;
    let rows = members(&db, key).await?;
    assert_eq!(
        (
            one(&rows)?.1.as_str(),
            one(&rows)?.2.as_deref(),
            one(&rows)?.4
        ),
        ("stopped", Some("stopped"), true)
    );
    assert!(
        fake.state.lock().await.stops.is_empty(),
        "no stop with a grace"
    );
    let iv = intervals(&db, key).await?;
    assert_eq!(
        (iv.len(), iv[0].0, iv[0].1.as_deref()),
        (1, false, Some("Spec"))
    );

    pass(&exec, &clock, key, 2).await?;
    assert!(
        !one(&members(&db, key).await?)?.4,
        "the reference is forgotten"
    );
    assert!(
        fake.state.lock().await.objects.is_empty(),
        "the object is deleted"
    );

    let words: Vec<String> = events(&db, key).await?.into_iter().map(|e| e.0).collect();
    assert_eq!(
        words,
        [
            "MemberCreated",
            "MemberStarting",
            "MemberRunning",
            "MemberDraining",
            "MemberStopped"
        ]
    );
    // Nothing left to do: the compute is due on the timer and the next pass changes nothing.
    pass(&exec, &clock, key, 11).await?;
    assert_eq!(events(&db, key).await?.len(), 5);
    Ok(())
}

#[tokio::test]
async fn a_crash_restart_continues_the_bill() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "p2", true).await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let exec = executor(&db, &fake, &clock, Policy::default());
    pass(&exec, &clock, key, 1).await?;
    pass(&exec, &clock, key, 2).await?;
    let first = one(&members(&db, key).await?)?.0;
    fake.set(first, ObservedState::Running).await;
    pass(&exec, &clock, key, 2).await?;
    let ready_seen = last_seen(&db, key, first).await?.ok_or("seen at ready")?;
    // A quiet pass over the running member moves `last_seen_at`, and only that.
    let words = events(&db, key).await?.len();
    pass(&exec, &clock, key, 11).await?;
    let seen = last_seen(&db, key, first).await?.ok_or("seen")?;
    assert!(seen > ready_seen + 10_000_000, "{seen} after {ready_seen}");
    assert_eq!(events(&db, key).await?.len(), words);

    fake.set(first, ObservedState::Exited { code: Some(137) })
        .await;
    pass(&exec, &clock, key, 11).await?;
    assert_eq!(
        last_seen(&db, key, first).await?,
        Some(seen),
        "a dead observation is not a sighting"
    );
    assert_eq!(
        stopped_at(&db, key, first).await?,
        Some(seen),
        "a crash closes at last_seen_at"
    );
    let ev = events(&db, key).await?;
    assert_eq!(
        ev.last(),
        Some(&(
            "MemberCrashed".to_owned(),
            "exited with status 137".to_owned()
        ))
    );
    let rows = members(&db, key).await?;
    assert_eq!(
        (one(&rows)?.1.as_str(), one(&rows)?.2.as_deref()),
        ("failed", Some("crashed"))
    );
    assert_eq!(intervals(&db, key).await?[0].1.as_deref(), Some("crashed"));

    // The old object goes, and after the backoff a crash restart starts.
    pass(&exec, &clock, key, 2).await?;
    pass(&exec, &clock, key, 2).await?;
    let rows = members(&db, key).await?;
    assert_eq!(rows.len(), 2, "{rows:?}");
    let second = &rows[1];
    assert_eq!(
        (second.1.as_str(), second.3.as_str()),
        ("starting", "crash_restart")
    );
    fake.set(second.0, ObservedState::Running).await;
    pass(&exec, &clock, key, 2).await?;
    let iv = intervals(&db, key).await?;
    assert_eq!(
        iv[1],
        (
            true,
            None,
            true,
            "crash_restart".into(),
            Some("crash".into()),
            Some("cold".into())
        )
    );
    Ok(())
}

/// : a member ended by its log writer's loss is `failed` with `log_writer_lost` and its own event, closes at
/// `last_seen_at`, is started again at once as a `crash_restart` (no backoff, outside the crash count), and the
/// third loss in 10 minutes stops the compute with `CrashLoop` naming the writer.
#[tokio::test]
async fn a_writer_loss_restarts_at_once_and_three_stop_the_compute_naming_the_writer() -> TestResult
{
    let db = TestDb::new().await?;
    let key = compute(&db, "p2w", true).await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let exec = executor(&db, &fake, &clock, Policy::default());
    pass(&exec, &clock, key, 1).await?;
    for n in 0..3 {
        pass(&exec, &clock, key, 1).await?;
        let rows = members(&db, key).await?;
        let id = rows.last().ok_or("no member")?.0;
        assert_eq!(rows.last().map(|m| m.1.as_str()), Some("starting"), "{n}");
        fake.set(id, ObservedState::Running).await;
        pass(&exec, &clock, key, 1).await?;
        let seen = last_seen(&db, key, id).await?.ok_or("seen at ready")?;
        fake.set(id, ObservedState::Exited { code: None }).await;
        fake.state.lock().await.writer_lost.insert(
            id,
            WriterLost {
                exit_status: (n == 0).then_some(137),
            },
        );
        pass(&exec, &clock, key, 1).await?;
        let rows = members(&db, key).await?;
        let m = rows.last().ok_or("no member")?;
        assert_eq!(
            (m.1.as_str(), m.2.as_deref()),
            ("failed", Some("log_writer_lost")),
            "{n}"
        );
        assert_eq!(stopped_at(&db, key, id).await?, Some(seen), "{n}");
        assert_eq!(
            intervals(&db, key).await?[n].1.as_deref(),
            Some("log_writer_lost")
        );
        let ev = events(&db, key).await?;
        let (word, text) = ev.last().ok_or("no event")?;
        assert_eq!(word, "compute.log_writer_lost");
        assert!(text.contains(&id.to_string()), "{text}");
        let status = if n == 0 {
            "exited with status 137"
        } else {
            "exit status unknown"
        };
        assert!(text.contains(status), "{text}");
        if n < 2 {
            // The old object goes and the new member is inserted in the same pass, with no backoff.
            pass(&exec, &clock, key, 0).await?;
            let rows = members(&db, key).await?;
            assert_eq!(rows.len(), n + 2);
            assert_eq!(rows.last().map(|m| m.3.as_str()), Some("crash_restart"));
        }
    }
    pass(&exec, &clock, key, 0).await?;
    assert_eq!(members(&db, key).await?.len(), 3, "no fourth member");
    let ev = events(&db, key).await?;
    let (word, text) = ev.last().ok_or("no event")?;
    assert_eq!(word, "CrashLoop");
    assert!(text.contains("log writer"), "{text}");
    Ok(())
}

/// Fable 11fded480, finding 3: a draining member that `observe` ended because its writer was gone is a writer
/// loss, not a clean drain: `failed` with `log_writer_lost`, its own event, its interval closed at `last_seen_at`;
/// the stopped compute is not started again.
#[tokio::test]
async fn a_draining_member_ended_by_its_writers_loss_is_a_writer_loss_not_a_drain() -> TestResult {
    let db = TestDb::new().await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let exec = executor(&db, &fake, &clock, Policy::default());
    let (key, id) = draining_member(&db, &fake, &exec, &clock, "p2wd").await?;
    pass(&exec, &clock, key, 11).await?;
    let rows = members(&db, key).await?;
    assert_eq!(
        (one(&rows)?.1.as_str(), one(&rows)?.2.as_deref()),
        ("draining", Some("stop_sent"))
    );
    let seen = last_seen(&db, key, id)
        .await?
        .ok_or("seen while draining")?;
    fake.set(id, ObservedState::Exited { code: None }).await;
    fake.state
        .lock()
        .await
        .writer_lost
        .insert(id, WriterLost { exit_status: None });
    pass(&exec, &clock, key, 11).await?;
    let rows = members(&db, key).await?;
    assert_eq!(
        (one(&rows)?.1.as_str(), one(&rows)?.2.as_deref()),
        ("failed", Some("log_writer_lost"))
    );
    assert_eq!(stopped_at(&db, key, id).await?, Some(seen));
    assert_eq!(
        intervals(&db, key)
            .await?
            .last()
            .and_then(|i| i.1.as_deref()),
        Some("log_writer_lost")
    );
    let ev = events(&db, key).await?;
    let (word, text) = ev.last().ok_or("no event")?;
    assert_eq!(word, "compute.log_writer_lost");
    assert!(text.contains(&id.to_string()), "{text}");
    // A stopped compute: the loss starts nothing.
    pass(&exec, &clock, key, 0).await?;
    pass(&exec, &clock, key, 11).await?;
    assert_eq!(members(&db, key).await?.len(), 1, "no new member");
    Ok(())
}

#[tokio::test]
async fn a_refused_create_fails_the_start_and_the_crash_policy_ends_in_a_crash_loop() -> TestResult
{
    let db = TestDb::new().await?;
    let key = compute(&db, "p3", true).await?;
    let fake = Fake::default();
    fake.state.lock().await.create_error = Some(BackendError::Invalid {
        reason: "size too large".into(),
    });
    let clock = Clock::default();
    let policy = Policy {
        crash_backoff: [SignedDuration::ZERO; 3],
        ..Policy::default()
    };
    let exec = executor(&db, &fake, &clock, policy);
    pass(&exec, &clock, key, 1).await?;
    pass(&exec, &clock, key, 2).await?;
    let rows = members(&db, key).await?;
    assert_eq!(
        (one(&rows)?.1.as_str(), one(&rows)?.2.as_deref()),
        ("failed", Some("start_failed"))
    );
    let ev = events(&db, key).await?;
    assert!(
        ev.iter()
            .any(|(w, m)| w == "MemberFailed" && m.contains("size too large")),
        "{ev:?}"
    );

    // Three crash restarts fail the same way, then the compute stops.
    for _ in 0..6 {
        pass(&exec, &clock, key, 2).await?;
    }
    assert_eq!(members(&db, key).await?.len(), 4);
    let before = router_version(&db).await?;
    pass(&exec, &clock, key, 2).await?;
    assert_eq!(
        router_version(&db).await?,
        before + 3,
        "the crash-loop stop moves all three router rows, one version each"
    );
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    let row: (String, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT desired_state, stop_reason, start_refusal FROM computes WHERE id = $1",
    )
    .bind(key.compute_id)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    assert_eq!(
        row,
        (
            "stopped".into(),
            Some("CrashLoop".into()),
            Some("crash_loop".into())
        )
    );
    assert_eq!(
        events(&db, key).await?.last().map(|e| e.0.as_str()),
        Some("CrashLoop")
    );
    Ok(())
}

#[tokio::test]
async fn an_object_that_does_not_delete_is_orphaned_after_the_bound() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "p4", true).await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let exec = executor(&db, &fake, &clock, Policy::default());
    pass(&exec, &clock, key, 1).await?;
    // Starting, never ready; a person stops it, so its object is stopped with no grace.
    pass(&exec, &clock, key, 2).await?;
    let id = one(&members(&db, key).await?)?.0;
    stop_by_person(&db, key).await?;
    fake.state.lock().await.delete_error = Some(BackendError::Unavailable {
        reason: "api down".into(),
    });
    pass(&exec, &clock, key, 2).await?;
    let rows = members(&db, key).await?;
    assert_eq!((one(&rows)?.1.as_str(), one(&rows)?.4), ("stopped", true));
    assert_eq!(
        fake.state.lock().await.stops.first(),
        Some(&(id, Duration::ZERO))
    );

    pass(&exec, &clock, key, 2).await?;
    assert!(
        one(&members(&db, key).await?)?.4,
        "a failed delete keeps the reference"
    );

    pass(&exec, &clock, key, 3700).await?;
    assert!(
        !one(&members(&db, key).await?)?.4,
        "past the bound the reference is forgotten"
    );
    let ev = events(&db, key).await?;
    let (word, message) = ev.last().ok_or("event")?;
    assert_eq!(word, "MemberObjectOrphaned");
    assert!(message.contains(&id.to_string()), "{message}");
    Ok(())
}

#[tokio::test]
async fn a_ready_member_with_no_id_times_out_saying_so() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "p-noid", true).await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let exec = executor(&db, &fake, &clock, Policy::default());
    pass(&exec, &clock, key, 1).await?;
    pass(&exec, &clock, key, 2).await?;
    let id = one(&members(&db, key).await?)?.0;
    fake.state.lock().await.reports_nobody.insert(id);
    fake.set(id, ObservedState::Running).await;
    pass(&exec, &clock, key, 121).await?;
    let ev = events(&db, key).await?;
    assert!(
        ev.iter().any(|(word, message)| word == "MemberFailed"
            && message.contains("answers ready but reports no member id")),
        "{ev:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_start_that_is_never_ready_times_out() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "p5", true).await?;
    let fake = Fake::default();
    fake.state.lock().await.last_output = Some("waiting for the catalog".into());
    let clock = Clock::default();
    let exec = executor(&db, &fake, &clock, Policy::default());
    pass(&exec, &clock, key, 1).await?;
    pass(&exec, &clock, key, 2).await?;
    let id = one(&members(&db, key).await?)?.0;
    pass(&exec, &clock, key, 121).await?;
    assert!(events(&db, key).await?.contains(&(
        "MemberFailed".into(),
        "not ready within 120 s: waiting for the catalog".into()
    )));
    let rows = members(&db, key).await?;
    assert_eq!(
        (one(&rows)?.1.as_str(), one(&rows)?.2.as_deref()),
        ("failed", Some("start_timeout"))
    );
    assert_eq!(fake.state.lock().await.stops, vec![(id, Duration::ZERO)]);
    Ok(())
}

/// A start that is put off writes what it waits for once, not at every try, and again when the words change; the
/// start timeout then ends with the last of them.
#[tokio::test]
async fn a_start_that_is_put_off_records_why_once_and_its_timeout_says_it() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "p38", true).await?;
    let (fake, clock) = (Fake::default(), Clock::default());
    let exec = executor(&db, &fake, &clock, Policy::default());
    let busy = |reason: &str| {
        Some(BackendError::Unavailable {
            reason: reason.into(),
        })
    };
    fake.state.lock().await.start_error = busy("ports taken");
    for n in 1..=4 {
        pass(&exec, &clock, key, n).await?;
    }
    fake.state.lock().await.start_error = busy("disk full");
    pass(&exec, &clock, key, 5).await?;
    let waits: Vec<String> = events(&db, key)
        .await?
        .into_iter()
        .filter(|(reason, _)| reason == "MemberStartWaiting")
        .map(|(_, message)| message)
        .collect();
    assert_eq!(
        waits,
        [
            "the backend is unavailable: ports taken",
            "the backend is unavailable: disk full"
        ]
    );
    pass(&exec, &clock, key, 200).await?;
    assert_eq!(one(&members(&db, key).await?)?.1, "failed");
    let text = "not ready within 120 s: the backend is unavailable: disk full";
    assert!(
        events(&db, key)
            .await?
            .contains(&("MemberFailed".into(), text.into())),
        "{:?}",
        events(&db, key).await?
    );
    Ok(())
}

/// The failures `on_failure` was told, as `<reason>: <message>` of each compute.
static TOLD: std::sync::Mutex<Vec<(Uuid, String)>> = std::sync::Mutex::new(Vec::new());

/// An engine that ends at its start (a setting it does not know) is told with its status and what it wrote, once,
/// and a start that is tried again is told too.
#[tokio::test]
async fn an_engine_that_ends_at_start_is_told_with_its_last_output() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "p5o", true).await?;
    let fake = Fake::default();
    fake.state.lock().await.last_output = Some("no such config".into());
    fake.state.lock().await.start_error = Some(BackendError::Unavailable {
        reason: "ports taken".into(),
    });
    let clock = Clock::default();
    let mut exec = executor(&db, &fake, &clock, Policy::default());
    exec.on_failure = |f| {
        if let Ok(mut told) = TOLD.lock() {
            told.push((f.key.compute_id, format!("{}: {}", f.reason, f.message)));
        }
    };
    pass(&exec, &clock, key, 1).await?;
    pass(&exec, &clock, key, 2).await?;
    fake.state.lock().await.start_error = None;
    pass(&exec, &clock, key, 3).await?;
    let id = one(&members(&db, key).await?)?.0;
    fake.set(id, ObservedState::Exited { code: Some(1) }).await;
    pass(&exec, &clock, key, 4).await?;
    let text = "exited with status 1: no such config";
    assert!(
        events(&db, key)
            .await?
            .contains(&("MemberFailed".into(), text.into()))
    );
    let told: Vec<String> = TOLD
        .lock()
        .map_err(|e| e.to_string())?
        .iter()
        .filter(|(c, _)| *c == key.compute_id)
        .map(|(_, t)| t.clone())
        .collect();
    assert_eq!(told.len(), 2, "{told:?}");
    assert!(told[0].starts_with("start_retried: ") && told[0].contains("ports taken"));
    assert_eq!(told[1], format!("start_failed: {text}"));
    Ok(())
}

async fn act_as_path_of(db: &TestDb, key: ComputeKey, id: Uuid) -> Result<String, Box<dyn Error>> {
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    let (path,): (String,) =
        sqlx::query_as("SELECT act_as_path FROM compute_members WHERE compute_id = $1 AND id = $2")
            .bind(key.compute_id)
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
    tx.commit().await?;
    Ok(path)
}

#[tokio::test]
async fn a_member_takes_the_act_as_path_of_its_create_and_keeps_it() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "p-act-as", true).await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let specs = FixedSpecs::busy();
    specs.statement.store(true, Ordering::SeqCst);
    let exec = executor_with(&db, &fake, &clock, Policy::default(), &specs);
    pass(&exec, &clock, key, 1).await?;
    let id = one(&members(&db, key).await?)?.0;
    assert_eq!(
        act_as_path_of(&db, key, id).await?,
        "member_token",
        "a member with no object yet has the column's default"
    );
    pass(&exec, &clock, key, 2).await?;
    assert!(one(&members(&db, key).await?)?.4, "the object is made");
    assert_eq!(act_as_path_of(&db, key, id).await?, "statement");
    assert_eq!(
        specs.statement_specs.load(Ordering::SeqCst),
        1,
        "the spec is made on the chosen path"
    );

    // A platformd configured otherwise later leaves the member on the path its engine was started with.
    specs.statement.store(false, Ordering::SeqCst);
    fake.set(id, ObservedState::Running).await;
    pass(&exec, &clock, key, 2).await?;
    assert_eq!(one(&members(&db, key).await?)?.1, "running");
    assert_eq!(act_as_path_of(&db, key, id).await?, "statement");
    Ok(())
}

#[tokio::test]
async fn a_member_of_the_default_specs_is_on_the_member_token_path() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "p-act-as-default", true).await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let exec = executor(&db, &fake, &clock, Policy::default());
    pass(&exec, &clock, key, 1).await?;
    pass(&exec, &clock, key, 2).await?;
    let (id, _, _, _, has_ref) = one(&members(&db, key).await?)?.clone();
    assert!(has_ref);
    assert_eq!(act_as_path_of(&db, key, id).await?, "member_token");
    Ok(())
}

#[tokio::test]
async fn a_refused_start_fails_the_member_and_its_object_is_removed() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "p6", true).await?;
    let fake = Fake::default();
    fake.state.lock().await.start_error = Some(BackendError::Invalid {
        reason: "binary missing".into(),
    });
    let clock = Clock::default();
    let exec = executor(&db, &fake, &clock, Policy::default());
    pass(&exec, &clock, key, 1).await?;
    pass(&exec, &clock, key, 2).await?;
    let rows = members(&db, key).await?;
    assert_eq!((one(&rows)?.1.as_str(), one(&rows)?.4), ("failed", true));
    stop_by_person(&db, key).await?;
    pass(&exec, &clock, key, 2).await?;
    assert!(!one(&members(&db, key).await?)?.4);
    assert!(fake.state.lock().await.objects.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_pass_that_lost_its_claim_writes_nothing_more() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "p7", true).await?;
    let (entered, open) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let fake = Fake {
        gate: Mutex::new(Some((entered.clone(), open.clone()))),
        ..Fake::default()
    };
    let clock = Clock::default();
    let exec = executor(&db, &fake, &clock, Policy::default());
    pass(&exec, &clock, key, 1).await?;
    clock.advance(2);
    let other = executor(&db, &fake, &clock, Policy::default());
    let take_over = async {
        entered.notified().await;
        // The first holder stalls in `create` past its lease: another loop claims the compute.
        clock.advance(40);
        let r = other.run().await;
        open.notify_one();
        r
    };
    let (first, second) = tokio::join!(exec.run(), take_over);
    assert_eq!(first?, Outcome::Lost(key));
    // The second holder launched the member; the first, back from its create, wrote nothing.
    assert_eq!(second?, Outcome::Done(key));
    let rows = members(&db, key).await?;
    assert_eq!(one(&rows)?.1, "starting");
    Ok(())
}

#[tokio::test]
async fn nothing_due_is_idle_and_a_stopped_compute_with_nothing_live_stays_quiet() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "p8", false).await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let exec = executor(&db, &fake, &clock, Policy::default());
    pass(&exec, &clock, key, 1).await?;
    assert!(members(&db, key).await?.is_empty());
    assert_eq!(
        exec.run().await?,
        Outcome::Idle,
        "due again only on the timer"
    );
    Ok(())
}

async fn lease_until(db: &TestDb, key: ComputeKey) -> Result<Option<i64>, Box<dyn Error>> {
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    let (us,): (Option<i64>,) = sqlx::query_as(
        "SELECT (extract(epoch FROM lease_until) * 1000000)::bigint FROM compute_claims WHERE compute_id = $1",
    )
    .bind(key.compute_id)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(us)
}

#[tokio::test]
async fn a_backend_call_longer_than_the_timer_keeps_the_claim() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "p9", true).await?;
    let fake = Fake::default();
    let clock = Clock::following_real_time();
    let exec = executor(&db, &fake, &clock, Policy::default());
    pass(&exec, &clock, key, 1).await?;
    fake.state.lock().await.create_delay = Some(Duration::from_secs(11));
    clock.advance(2);
    let started = clock.now().as_microsecond();
    // The renewal is due 10 s into the 11 s call: the watch reads the lease all through the call and keeps the
    // latest it saw, so a renewal that a loaded machine runs late is still seen (one read at 10.5 s was not).
    let done = std::sync::atomic::AtomicBool::new(false);
    let run = async {
        let outcome = exec.run().await;
        done.store(true, Ordering::SeqCst);
        outcome
    };
    let watch = async {
        let mut latest = None;
        while !done.load(Ordering::SeqCst) {
            latest = latest.max(lease_until(&db, key).await?);
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Ok::<_, Box<dyn Error>>(latest)
    };
    let (outcome, lease) = tokio::join!(run, watch);
    assert_eq!(outcome?, Outcome::Done(key));
    let renewed = lease?.ok_or("held during the call")?;
    assert!(
        renewed > started + 35_000_000,
        "renewed after 10 s: {renewed} vs {started}"
    );
    assert_eq!(one(&members(&db, key).await?)?.1, "starting");
    Ok(())
}

#[tokio::test]
async fn a_renewal_refused_during_a_backend_call_ends_the_pass() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "p10", true).await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let exec = executor(&db, &fake, &clock, Policy::default());
    pass(&exec, &clock, key, 1).await?;
    fake.state.lock().await.create_delay = Some(Duration::from_secs(11));
    let (entered, open) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    *fake.gate.lock().await = Some((Arc::clone(&entered), Arc::clone(&open)));
    clock.advance(2);
    // The lease lapses only once the pass holds it and is inside the backend call: a fixed sleep let a loaded
    // machine claim after the clock had moved, so the pass took a fresh lease and nothing was left to take over.
    let take_over = async {
        entered.notified().await;
        clock.advance(40);
        let id = Uuid::new_v4();
        let other = krishiv_platform_computes::claims::claim(
            &db.store,
            id,
            clock.now(),
            krishiv_platform_computes::claims::LEASE,
        )
        .await;
        open.notify_one();
        other
    };
    let (outcome, other) = tokio::join!(exec.run(), take_over);
    assert!(other?.is_some(), "the lapsed lease is claimed");
    assert_eq!(outcome?, Outcome::Lost(key));
    let rows = members(&db, key).await?;
    assert_eq!((one(&rows)?.1.as_str(), one(&rows)?.4), ("pending", false));
    Ok(())
}

async fn member_micros(
    db: &TestDb,
    key: ComputeKey,
    sql: &'static str,
    id: Uuid,
) -> Result<Option<i64>, Box<dyn Error>> {
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    let (us,): (Option<i64>,) = sqlx::query_as(sql).bind(id).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(us)
}

async fn last_seen(db: &TestDb, key: ComputeKey, id: Uuid) -> Result<Option<i64>, Box<dyn Error>> {
    member_micros(
        db,
        key,
        "SELECT (extract(epoch FROM last_seen_at) * 1000000)::bigint FROM compute_members WHERE id = $1",
        id,
    )
    .await
}

async fn token_minted_at(
    db: &TestDb,
    key: ComputeKey,
    id: Uuid,
) -> Result<Option<i64>, Box<dyn Error>> {
    member_micros(
        db,
        key,
        "SELECT (extract(epoch FROM token_minted_at) * 1000000)::bigint FROM compute_members WHERE id = $1",
        id,
    )
    .await
}

/// The group document numbered `n` of [`FixedSpecs::groups`].
fn member_groups(n: i64) -> MemberGroups {
    MemberGroups {
        document: groups_document(n),
        limits_version: format!("limits-{n}"),
    }
}

fn groups_document(n: i64) -> Value {
    let mut root = Map::new();
    root.insert("hardConcurrencyLimit".to_owned(), Value::from(n));
    Value::Object(root)
}

async fn groups_version_of(
    db: &TestDb,
    key: ComputeKey,
    id: Uuid,
) -> Result<Option<String>, Box<dyn Error>> {
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    let (v,): (Option<String>,) =
        sqlx::query_as("SELECT groups_version FROM compute_members WHERE id = $1")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
    tx.commit().await?;
    Ok(v)
}

async fn trust_version_of(
    db: &TestDb,
    key: ComputeKey,
    id: Uuid,
) -> Result<Option<String>, Box<dyn Error>> {
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    let (v,): (Option<String>,) =
        sqlx::query_as("SELECT trust_version FROM compute_members WHERE id = $1")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
    tx.commit().await?;
    Ok(v)
}

async fn stopped_at(db: &TestDb, key: ComputeKey, id: Uuid) -> Result<Option<i64>, Box<dyn Error>> {
    member_micros(
        db,
        key,
        "SELECT (extract(epoch FROM stopped_at) * 1000000)::bigint FROM compute_intervals WHERE member_id = $1",
        id,
    )
    .await
}

async fn router_version(db: &TestDb) -> Result<i64, Box<dyn Error>> {
    let mut tx = db.store.cross_organization().await?;
    let (v,): (i64,) = sqlx::query_as("SELECT v FROM router_table_version")
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(v)
}

async fn ask_start(db: &TestDb, key: ComputeKey) -> TestResult {
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    sqlx::query(
        "UPDATE computes SET desired_state = 'running', stop_reason = NULL, start_refusal = NULL, \
         generation = generation + 1 WHERE id = $1",
    )
    .bind(key.compute_id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE compute_claims SET start_cause = 'start', due_at = now() WHERE compute_id = $1",
    )
    .bind(key.compute_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn a_drain_spans_passes_and_a_start_during_it_is_not_held() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "p11", true).await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let exec = executor(&db, &fake, &clock, Policy::default());
    pass(&exec, &clock, key, 1).await?;
    pass(&exec, &clock, key, 2).await?;
    let old = one(&members(&db, key).await?)?.0;
    fake.set(old, ObservedState::Running).await;
    pass(&exec, &clock, key, 2).await?;
    {
        let mut s = fake.state.lock().await;
        s.stop_keeps_alive = true;
        s.signal_error_once = Some(BackendError::Unavailable {
            reason: "busy".into(),
        });
    }

    // The graceful stop is not delivered (retryable): draining, nothing recorded, and the next pass sends it.
    stop_by_person(&db, key).await?;
    pass(&exec, &clock, key, 11).await?;
    let rows = members(&db, key).await?;
    assert_eq!(
        (one(&rows)?.1.as_str(), one(&rows)?.2.as_deref()),
        ("draining", None)
    );
    assert!(fake.state.lock().await.signals.is_empty());
    pass(&exec, &clock, key, 2).await?;
    let rows = members(&db, key).await?;
    assert_eq!(one(&rows)?.2.as_deref(), Some("stop_sent"));
    assert_eq!(fake.state.lock().await.signals, vec![old]);

    // Delivered once: the next passes only look, on the timer, and send nothing.
    pass(&exec, &clock, key, 11).await?;
    assert_eq!(
        fake.state.lock().await.signals,
        vec![old],
        "never a second graceful stop"
    );
    assert!(fake.state.lock().await.stops.is_empty());

    // A person starts it again while it drains: the next pass inserts a member beside the draining one.
    ask_start(&db, key).await?;
    pass(&exec, &clock, key, 2).await?;
    let rows = members(&db, key).await?;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(
        (rows[0].1.as_str(), rows[1].1.as_str()),
        ("draining", "pending")
    );
    assert_eq!(rows[1].3, "start");

    // The grace ends: the backend's stop with no grace kills it, and the next pass sees it ended.
    pass(&exec, &clock, key, 301).await?;
    let stops = fake.state.lock().await.stops.clone();
    assert!(stops.contains(&(old, Duration::ZERO)), "{stops:?}");
    pass(&exec, &clock, key, 2).await?;
    let rows = members(&db, key).await?;
    let old_row = rows.iter().find(|m| m.0 == old).ok_or("old member")?;
    assert_eq!(old_row.1, "stopped");
    Ok(())
}

/// A compute with one running member, then stopped by a person: the next pass drains it.
async fn draining_member(
    db: &TestDb,
    fake: &Fake,
    exec: &Executor<'_, Fake, FixedSpecs, impl Fn() -> Timestamp + Send + Sync>,
    clock: &Clock,
    label: &str,
) -> Result<(ComputeKey, Uuid), Box<dyn Error>> {
    let key = compute(db, label, true).await?;
    pass(exec, clock, key, 1).await?;
    pass(exec, clock, key, 2).await?;
    let id = one(&members(db, key).await?)?.0;
    fake.set(id, ObservedState::Running).await;
    pass(exec, clock, key, 2).await?;
    fake.state.lock().await.stop_keeps_alive = true;
    stop_by_person(db, key).await?;
    Ok((key, id))
}

fn refused() -> BackendError {
    BackendError::NotSupported {
        backend: "fake",
        operation: "stop",
    }
}

#[tokio::test]
async fn a_refused_graceful_stop_and_a_refused_kill_are_each_recorded_once() -> TestResult {
    let db = TestDb::new().await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let exec = executor(&db, &fake, &clock, Policy::default());
    let (key, id) = draining_member(&db, &fake, &exec, &clock, "p12").await?;
    fake.state.lock().await.signal_error_once = Some(refused());

    // No graceful stop on this backend: one event, and it counts as sent, so the kill waits for the grace's end.
    pass(&exec, &clock, key, 11).await?;
    let rows = members(&db, key).await?;
    assert_eq!(
        (one(&rows)?.1.as_str(), one(&rows)?.2.as_deref()),
        ("draining", Some("stop_sent"))
    );
    let refusals =
        |e: &[(String, String)]| e.iter().filter(|(r, _)| r == "MemberStopRefused").count();
    assert_eq!(refusals(&events(&db, key).await?), 1);
    pass(&exec, &clock, key, 11).await?;
    assert_eq!(
        refusals(&events(&db, key).await?),
        1,
        "the refusal is recorded once"
    );
    assert!(
        fake.state.lock().await.stops.is_empty(),
        "no kill inside the grace"
    );

    // The kill at the grace's end is refused, and again on the timer: one `kill_refused`, one more event.
    fake.state.lock().await.kill_error = Some(refused());
    pass(&exec, &clock, key, 316).await?;
    let rows = members(&db, key).await?;
    assert_eq!(one(&rows)?.2.as_deref(), Some("kill_refused"));
    assert_eq!(refusals(&events(&db, key).await?), 2);
    pass(&exec, &clock, key, 11).await?;
    let rows = members(&db, key).await?;
    assert_eq!(
        (one(&rows)?.1.as_str(), one(&rows)?.2.as_deref()),
        ("draining", Some("kill_refused"))
    );
    assert_eq!(
        refusals(&events(&db, key).await?),
        2,
        "a second refusal writes nothing"
    );
    let kills = fake
        .state
        .lock()
        .await
        .stops
        .iter()
        .filter(|(m, g)| *m == id && g.is_zero())
        .count();
    assert_eq!(kills, 2, "the kill is retried on the timer");

    // The backend kills it at last: the member is due at once, and that pass writes `Drained`.
    fake.state.lock().await.kill_error = None;
    pass(&exec, &clock, key, 11).await?;
    pass(&exec, &clock, key, 0).await?;
    let rows = members(&db, key).await?;
    assert_eq!(one(&rows)?.1, "stopped");
    Ok(())
}

#[tokio::test]
async fn an_object_gone_before_the_graceful_stop_is_due_at_once_with_no_event() -> TestResult {
    let db = TestDb::new().await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let exec = executor(&db, &fake, &clock, Policy::default());
    let (key, id) = draining_member(&db, &fake, &exec, &clock, "p13").await?;
    fake.state.lock().await.signal_error_once = Some(BackendError::NotFound(MemberId(id)));

    pass(&exec, &clock, key, 11).await?;
    let rows = members(&db, key).await?;
    assert_eq!(
        (one(&rows)?.1.as_str(), one(&rows)?.2.as_deref()),
        ("draining", None)
    );
    assert!(
        events(&db, key)
            .await?
            .iter()
            .all(|(r, _)| r != "MemberStopRefused")
    );

    // Due now: the next pass runs with no time passed, finds the object gone and ends the member.
    fake.state.lock().await.objects.remove(&id);
    pass(&exec, &clock, key, 0).await?;
    let rows = members(&db, key).await?;
    assert_ne!(one(&rows)?.1, "draining");
    Ok(())
}

/// Runs `serve` beside `steps`, which sees every pass's outcome (`None` for an error) and ends the loop by
/// returning; the loop must then return too.
async fn serving<'a, C, F, Fut>(exec: &Executor<'a, Fake, FixedSpecs, C>, steps: F) -> TestResult
where
    C: Fn() -> Timestamp + Send + Sync,
    F: FnOnce(tokio::sync::mpsc::UnboundedReceiver<Option<Outcome>>) -> Fut,
    Fut: Future<Output = TestResult>,
{
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let serve = exec.serve(
        async {
            let _ = stopped.await;
        },
        move |r| {
            let _ = tx.send(r.as_ref().ok().copied());
        },
    );
    let driver = async move {
        let r = steps(rx).await;
        let _ = stop.send(());
        r
    };
    let ((), r) = tokio::time::timeout(Duration::from_secs(60), async {
        tokio::join!(serve, driver)
    })
    .await?;
    r
}

/// The loop's next pass outcome. No deadline of its own: a wall-clock bound fails under load (the caller's
/// 60 s timeout is the only hang guard), and a test that must tell a notification's wake from the timer's
/// lengthens the timer ([`Policy::timer`]) instead of timing the wait.
async fn next(
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<Option<Outcome>>,
) -> Result<Outcome, Box<dyn Error>> {
    match rx.recv().await {
        Some(Some(o)) => Ok(o),
        Some(None) => Err("a pass failed".into()),
        None => Err("the loop ended".into()),
    }
}

#[tokio::test]
async fn the_loop_passes_until_idle_then_a_notification_wakes_it_before_the_timer() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "p1", true).await?;
    let fake = Fake::default();
    // The backend cannot start the member yet: a start that is tried again waits for the timer.
    fake.state.lock().await.create_error = Some(BackendError::Unavailable {
        reason: "not yet".into(),
    });
    let clock = Clock::default();
    // A timer that never fires within the test: a pass after the wait can only come from the notification.
    let policy = Policy {
        timer: SignedDuration::from_hours(1),
        ..Policy::default()
    };
    let exec = executor(&db, &fake, &clock, policy);
    let (db, clock, state) = (&db, &clock, &fake.state);
    serving(&exec, |mut rx| async move {
        // The due compute's pass runs at once; passes go on until none is due.
        assert_eq!(next(&mut rx).await?, Outcome::Done(key));
        loop {
            match next(&mut rx).await? {
                Outcome::Idle => break,
                Outcome::Done(k) => assert_eq!(k, key),
                other => return Err(format!("unexpected {other:?}").into()),
            }
        }
        assert_eq!(one(&members(db, key).await?)?.1, "pending");
        // Waiting on the timer (an hour here): only the notification on the channel wakes the loop.
        // The clock moves first: the loop reads it only after the wake, which may come before the commit answers.
        state.lock().await.create_error = None;
        clock.advance(2);
        notify(db, key).await?;
        assert_eq!(next(&mut rx).await?, Outcome::Done(key));
        Ok(())
    })
    .await?;
    // The loop ended on shutdown, after the member's create.
    assert_eq!(one(&members(db, key).await?)?.1, "starting");
    Ok(())
}

#[tokio::test]
async fn a_start_goes_to_running_without_the_timer_or_a_notification() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "p1", true).await?;
    let fake = Fake::default();
    let clock = Clock::following_real_time();
    // The timer never fires within the test and nothing notifies: every step of the start is the loop's own wake.
    let policy = Policy {
        timer: SignedDuration::from_hours(1),
        ..Policy::default()
    };
    let exec = executor(&db, &fake, &clock, policy);
    let (db, fake) = (&db, &fake);
    serving(&exec, |mut rx| async move {
        while members(db, key)
            .await?
            .first()
            .is_none_or(|m| m.1 != "starting")
        {
            next(&mut rx).await?;
        }
        // Not ready at the first looks: the loop goes on looking.
        for _ in 0..3 {
            while next(&mut rx).await? != Outcome::Done(key) {}
        }
        let id = one(&members(db, key).await?)?.0;
        assert_eq!(one(&members(db, key).await?)?.1, "starting");
        fake.set(id, ObservedState::Running).await;
        while one(&members(db, key).await?)?.1 != "running" {
            next(&mut rx).await?;
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_start_on_another_engine_than_the_setting_names_is_recorded_once() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "p1", true).await?;
    // The specs run 0.3.1, and the release before had 0.2.
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    sqlx::query("UPDATE computes SET engine_setting = '0.2'")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let exec = executor(&db, &fake, &clock, Policy::default());
    for _ in 0..3 {
        pass(&exec, &clock, key, 10).await?;
    }
    fake.set(one(&members(&db, key).await?)?.0, ObservedState::Running)
        .await;
    for _ in 0..3 {
        pass(&exec, &clock, key, 10).await?;
    }
    assert_eq!(one(&members(&db, key).await?)?.1, "running");
    let told: Vec<String> = events(&db, key)
        .await?
        .into_iter()
        .filter(|(reason, _)| reason == "MemberEngineNotInRelease")
        .map(|(_, message)| message)
        .collect();
    assert_eq!(told, ["set to 0.2, runs 0.3.1: this release has no 0.2"]);
    Ok(())
}

#[tokio::test]
async fn with_nothing_due_the_timer_wakes_the_loop_and_shutdown_ends_the_wait() -> TestResult {
    let db = TestDb::new().await?;
    let fake = Fake::default();
    let clock = Clock::default();
    // A 1 s timer instead of the 10 s default: the same wait, nine seconds shorter.
    let policy = Policy {
        timer: SignedDuration::from_secs(1),
        ..Policy::default()
    };
    let exec = executor(&db, &fake, &clock, policy);
    serving(&exec, |mut rx| async move {
        assert_eq!(next(&mut rx).await?, Outcome::Idle);
        // No notification: the next pass comes from the timer. A lower bound only, so load cannot fail it.
        let started = std::time::Instant::now();
        assert_eq!(next(&mut rx).await?, Outcome::Idle);
        assert!(
            started.elapsed() >= Duration::from_millis(900),
            "{:?}",
            started.elapsed()
        );
        Ok(())
    })
    .await
}

/// Sends a notification on the loops' channel and commits it.
async fn notify(db: &TestDb, key: ComputeKey) -> TestResult {
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    sqlx::query("SELECT pg_notify($1, 'test')")
        .bind(krishiv_platform_computes::claims::CHANNEL)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn shutdown_during_a_pass_lets_the_pass_finish_and_then_ends_the_loop() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "p9", true).await?;
    let (entered, open) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let fake = Fake {
        gate: Mutex::new(Some((entered.clone(), open.clone()))),
        ..Fake::default()
    };
    let clock = Clock::default();
    let exec = executor(&db, &fake, &clock, Policy::default());
    let db = &db;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let serve = exec.serve(
        async {
            let _ = stopped.await;
        },
        move |r| {
            let _ = tx.send(r.as_ref().ok().copied());
        },
    );
    let driver = async move {
        // The first pass inserts the pending member, and the next one runs at once.
        assert_eq!(next(&mut rx).await?, Outcome::Done(key));
        // That pass is inside the backend's create when shutdown comes.
        entered.notified().await;
        let _ = stop.send(());
        tokio::time::sleep(Duration::from_millis(200)).await;
        open.notify_one();
        assert_eq!(next(&mut rx).await?, Outcome::Done(key));
        Ok::<_, Box<dyn Error>>(rx)
    };
    let ((), r) = tokio::time::timeout(Duration::from_secs(60), async {
        tokio::join!(serve, driver)
    })
    .await?;
    // The loop returned after that pass and ran no other.
    assert_eq!(r?.recv().await, None);
    assert_eq!(one(&members(db, key).await?)?.1, "starting");
    Ok(())
}

async fn idle_since(db: &TestDb, key: ComputeKey, id: Uuid) -> Result<Option<i64>, Box<dyn Error>> {
    member_micros(
        db,
        key,
        "SELECT (extract(epoch FROM idle_since) * 1000000)::bigint FROM compute_members WHERE id = $1",
        id,
    )
    .await
}

/// The compute's `desired_state`, `stop_reason` and `start_refusal`.
async fn intent(
    db: &TestDb,
    key: ComputeKey,
) -> Result<(String, Option<String>, Option<String>), Box<dyn Error>> {
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    let row = sqlx::query_as(
        "SELECT desired_state, stop_reason, start_refusal FROM computes WHERE id = $1",
    )
    .bind(key.compute_id)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(row)
}

#[tokio::test]
async fn an_idle_member_stops_the_compute_after_its_timeout_and_a_start_runs_it_again() -> TestResult
{
    let db = TestDb::new().await?;
    let key = compute(&db, "p20", true).await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let specs = FixedSpecs::busy();
    let exec = executor_with(&db, &fake, &clock, Policy::default(), &specs);
    pass(&exec, &clock, key, 1).await?;
    pass(&exec, &clock, key, 2).await?;
    let id = one(&members(&db, key).await?)?.0;
    fake.set(id, ObservedState::Running).await;
    pass(&exec, &clock, key, 2).await?;
    assert_eq!(one(&members(&db, key).await?)?.1, "running");

    // Busy: no window. Idle: the window opens at the poll and an idle poll later keeps its start.
    pass(&exec, &clock, key, 11).await?;
    assert_eq!(idle_since(&db, key, id).await?, None);
    specs.idle.store(true, Ordering::SeqCst);
    pass(&exec, &clock, key, 11).await?;
    let opened = clock.now().as_microsecond();
    assert_eq!(idle_since(&db, key, id).await?, Some(opened));
    pass(&exec, &clock, key, 11).await?;
    assert_eq!(idle_since(&db, key, id).await?, Some(opened));

    // A query in between closes the window; the next idle poll opens a new one.
    specs.idle.store(false, Ordering::SeqCst);
    pass(&exec, &clock, key, 11).await?;
    assert_eq!(idle_since(&db, key, id).await?, None);
    specs.idle.store(true, Ordering::SeqCst);
    pass(&exec, &clock, key, 11).await?;
    let opened = clock.now().as_microsecond();
    assert_eq!(idle_since(&db, key, id).await?, Some(opened));

    // Under the 600 s timeout nothing stops; at it the compute is stopped with `IdleStop`, which a wake may lift.
    pass(&exec, &clock, key, 590).await?;
    assert_eq!(intent(&db, key).await?.0, "running");
    pass(&exec, &clock, key, 10).await?;
    let (desired, reason, refusal) = intent(&db, key).await?;
    assert_eq!(
        (desired.as_str(), reason.as_deref(), refusal),
        ("stopped", Some("IdleStop"), None)
    );
    assert!(events(&db, key).await?.contains(&(
        "IdleStop".to_owned(),
        "stopped after 600 s with no query".to_owned()
    )));

    // The next pass drains the member; a start then inserts a new one.
    pass(&exec, &clock, key, 1).await?;
    assert_eq!(one(&members(&db, key).await?)?.1, "draining");
    ask_start(&db, key).await?;
    pass(&exec, &clock, key, 1).await?;
    let rows = members(&db, key).await?;
    assert_eq!(rows.len(), 2, "{rows:?}");
    Ok(())
}

/// A compute at `p` with one running member whose engine reports idle from now on: the idle stop's tests start here.
async fn running_idle<C: Fn() -> Timestamp + Send + Sync>(
    db: &TestDb,
    exec: &Executor<'_, Fake, FixedSpecs, C>,
    (fake, clock, specs): (&Fake, &Clock, &FixedSpecs),
    name: &str,
) -> Result<(ComputeKey, Uuid), Box<dyn Error>> {
    let key = compute(db, name, true).await?;
    pass(exec, clock, key, 1).await?;
    pass(exec, clock, key, 2).await?;
    let id = one(&members(db, key).await?)?.0;
    fake.set(id, ObservedState::Running).await;
    pass(exec, clock, key, 2).await?;
    specs.idle.store(true, Ordering::SeqCst);
    Ok((key, id))
}

#[tokio::test]
async fn a_failed_poll_keeps_the_idle_window_and_a_later_session_moves_it() -> TestResult {
    let db = TestDb::new().await?;
    let (fake, clock, specs) = (Fake::default(), Clock::default(), FixedSpecs::busy());
    let exec = executor_with(&db, &fake, &clock, Policy::default(), &specs);
    let (key, id) = running_idle(&db, &exec, (&fake, &clock, &specs), "p21").await?;
    pass(&exec, &clock, key, 11).await?;
    let opened = clock.now().as_microsecond();
    assert_eq!(idle_since(&db, key, id).await?, Some(opened));

    // An error between two idle polls keeps the window (Fable 7f9a3e3 finding 3).
    specs.fail.store(true, Ordering::SeqCst);
    pass(&exec, &clock, key, 11).await?;
    assert_eq!(idle_since(&db, key, id).await?, Some(opened));
    specs.fail.store(false, Ordering::SeqCst);

    // A session opened after the window's start moves it there; one opened before leaves it.
    let later = opened + 5_000_000;
    specs.session.store(later, Ordering::SeqCst);
    pass(&exec, &clock, key, 11).await?;
    assert_eq!(idle_since(&db, key, id).await?, Some(later));
    specs.session.store(opened - 100_000_000, Ordering::SeqCst);
    pass(&exec, &clock, key, 11).await?;
    assert_eq!(idle_since(&db, key, id).await?, Some(later));
    Ok(())
}

#[tokio::test]
async fn the_idle_stop_needs_the_deciding_poll_to_answer_idle() -> TestResult {
    let db = TestDb::new().await?;
    let (fake, clock, specs) = (Fake::default(), Clock::default(), FixedSpecs::busy());
    let exec = executor_with(&db, &fake, &clock, Policy::default(), &specs);
    let (key, id) = running_idle(&db, &exec, (&fake, &clock, &specs), "p22").await?;
    pass(&exec, &clock, key, 11).await?;
    pass(&exec, &clock, key, 590).await?;

    // Busy at the pass that would stop it: the compute runs on and the window is closed (Fable 7f9a3e3 finding 1).
    specs.idle.store(false, Ordering::SeqCst);
    pass(&exec, &clock, key, 10).await?;
    assert_eq!(intent(&db, key).await?.0, "running");
    assert_eq!(idle_since(&db, key, id).await?, None);

    // A session opened inside the window, reported at that pass: the window moves and nothing stops.
    specs.idle.store(true, Ordering::SeqCst);
    pass(&exec, &clock, key, 11).await?;
    pass(&exec, &clock, key, 590).await?;
    let session = clock.now().as_microsecond() + 5_000_000;
    specs.session.store(session, Ordering::SeqCst);
    pass(&exec, &clock, key, 10).await?;
    assert_eq!(intent(&db, key).await?.0, "running");
    assert_eq!(idle_since(&db, key, id).await?, Some(session));

    // Past the moved window, a poll that fails or does not answer in time stops nothing.
    pass(&exec, &clock, key, 590).await?;
    specs.fail.store(true, Ordering::SeqCst);
    pass(&exec, &clock, key, 10).await?;
    assert_eq!(intent(&db, key).await?.0, "running");
    specs.fail.store(false, Ordering::SeqCst);
    specs.stall.store(true, Ordering::SeqCst);
    pass(&exec, &clock, key, 1).await?;
    assert_eq!(intent(&db, key).await?.0, "running");
    assert_eq!(idle_since(&db, key, id).await?, Some(session));

    // The next idle answer stops it.
    specs.stall.store(false, Ordering::SeqCst);
    pass(&exec, &clock, key, 1).await?;
    assert_eq!(intent(&db, key).await?.1.as_deref(), Some("IdleStop"));
    Ok(())
}

/// Auto raises the idle timeout while a pass polls, after the pass's snapshot: the stop the snapshot's timeout
/// planned is not written, and the compute stops at the raised one (review of #158, P3).
#[tokio::test]
async fn an_idle_stop_uses_the_timeout_auto_raised_after_the_snapshot() -> TestResult {
    let db = TestDb::new().await?;
    let (fake, clock, specs) = (Fake::default(), Clock::default(), FixedSpecs::busy());
    let exec = executor_with(&db, &fake, &clock, Policy::default(), &specs);
    let (key, _) = running_idle(&db, &exec, (&fake, &clock, &specs), "p23").await?;
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    sqlx::query(
        "UPDATE computes SET mode = 'auto', auto_bounds = '{\"idle_timeout_max_s\": 3600}' WHERE id = $1",
    )
    .bind(key.compute_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    pass(&exec, &clock, key, 11).await?;
    pass(&exec, &clock, key, 590).await?;
    assert_eq!(intent(&db, key).await?.0, "running");

    // At 600 s the snapshot plans the stop; Auto writes 1200 s while the pass polls.
    let (entered, open) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    *specs.poll_gate.lock().await = Some((entered.clone(), open.clone()));
    clock.advance(10);
    let raise = async {
        entered.notified().await;
        let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
        sqlx::query("UPDATE computes SET auto_values = '{\"idle_timeout\": 1200}' WHERE id = $1")
            .bind(key.compute_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        open.notify_one();
        Ok::<_, Box<dyn Error>>(())
    };
    let (ran, raised) = tokio::time::timeout(Duration::from_secs(60), async {
        tokio::join!(exec.run(), raise)
    })
    .await?;
    raised?;
    assert_eq!(ran?, Outcome::Done(key));
    assert_eq!(intent(&db, key).await?.0, "running");
    assert!(!events(&db, key).await?.iter().any(|(r, _)| r == "IdleStop"));

    // Under 1200 s it runs on; at 1200 s it stops, and the event says the timeout it stopped at.
    pass(&exec, &clock, key, 590).await?;
    assert_eq!(intent(&db, key).await?.0, "running");
    pass(&exec, &clock, key, 10).await?;
    assert_eq!(intent(&db, key).await?.1.as_deref(), Some("IdleStop"));
    assert!(events(&db, key).await?.contains(&(
        "IdleStop".to_owned(),
        "stopped after 1200 s with no query".to_owned()
    )));
    Ok(())
}

/// : the first pass after the start renews the token, then one at half its life; a failed mint or write leaves the
/// mint time and is tried again on the next pass, and the pass goes on.
#[tokio::test]
async fn a_members_token_is_renewed_at_half_its_life_and_a_failure_is_tried_again() -> TestResult {
    let db = TestDb::new().await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let specs = FixedSpecs::busy();
    let exec = executor_with(&db, &fake, &clock, Policy::default(), &specs);
    let key = compute(&db, "tok1", true).await?;
    pass(&exec, &clock, key, 1).await?;
    pass(&exec, &clock, key, 2).await?;
    let id = one(&members(&db, key).await?)?.0;
    // Launched: the create wrote the first token, and no mint time is known.
    assert_eq!(token_minted_at(&db, key, id).await?, None);
    fake.set(id, ObservedState::Running).await;
    pass(&exec, &clock, key, 2).await?;
    let first = clock.now().as_microsecond();
    assert_eq!(token_minted_at(&db, key, id).await?, Some(first));
    // The member's own transition of the same pass kept it, and a later observation does.
    assert_eq!(one(&members(&db, key).await?)?.1, "running");
    pass(&exec, &clock, key, 290).await?;
    assert_eq!(token_minted_at(&db, key, id).await?, Some(first));
    assert_eq!(fake.state.lock().await.tokens, [(id, "fresh".to_owned())]);

    specs.mint_fail.store(true, Ordering::SeqCst);
    pass(&exec, &clock, key, 10).await?;
    specs.mint_fail.store(false, Ordering::SeqCst);
    fake.state.lock().await.token_error = Some(refused());
    pass(&exec, &clock, key, 10).await?;
    assert_eq!(token_minted_at(&db, key, id).await?, Some(first));
    assert_eq!(
        last_seen(&db, key, id).await?,
        Some(clock.now().as_microsecond())
    );
    assert_eq!(fake.state.lock().await.tokens.len(), 1);

    fake.state.lock().await.token_error = None;
    pass(&exec, &clock, key, 10).await?;
    assert_eq!(
        token_minted_at(&db, key, id).await?,
        Some(clock.now().as_microsecond())
    );
    assert_eq!(fake.state.lock().await.tokens.len(), 2);
    Ok(())
}

/// A pass that stood still after its mint and lost its claim does not write its token over the new holder's.
#[tokio::test]
async fn a_token_minted_before_the_claim_was_lost_is_not_written() -> TestResult {
    let db = TestDb::new().await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let (entered, open) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let specs = FixedSpecs {
        token: "old",
        mint_gate: Mutex::new(Some((entered.clone(), open.clone()))),
        ..FixedSpecs::busy()
    };
    let exec = executor_with(&db, &fake, &clock, Policy::default(), &specs);
    let key = compute(&db, "tok2", true).await?;
    pass(&exec, &clock, key, 1).await?;
    pass(&exec, &clock, key, 2).await?;
    clock.advance(2);
    let other = executor(&db, &fake, &clock, Policy::default());
    let take_over = async {
        entered.notified().await;
        clock.advance(40);
        let r = other.run().await;
        open.notify_one();
        r
    };
    let (first, second) = tokio::join!(exec.run(), take_over);
    assert_eq!(first?, Outcome::Lost(key));
    assert_eq!(second?, Outcome::Done(key));
    let id = one(&members(&db, key).await?)?.0;
    assert_eq!(fake.state.lock().await.tokens, [(id, "fresh".to_owned())]);
    Ok(())
}

/// RT2-c: a running member gets the compute's group document once and is stamped with its version; a pass with the
/// same document makes no call; a failed write leaves the stamp and is tried again; a new document is written again.
#[tokio::test]
async fn a_running_member_gets_the_group_document_once_per_version() -> TestResult {
    let db = TestDb::new().await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let specs = FixedSpecs::busy();
    let exec = executor_with(&db, &fake, &clock, Policy::default(), &specs);
    let key = compute(&db, "groups1", true).await?;
    pass(&exec, &clock, key, 1).await?;
    pass(&exec, &clock, key, 2).await?;
    let id = one(&members(&db, key).await?)?.0;
    fake.set(id, ObservedState::Running).await;
    // No document (a backend that takes none): no call, no stamp.
    pass(&exec, &clock, key, 2).await?;
    assert_eq!(specs.groups_writes.load(Ordering::SeqCst), 0);
    assert_eq!(groups_version_of(&db, key, id).await?, None);

    specs.groups.store(4, Ordering::SeqCst);
    pass(&exec, &clock, key, 2).await?;
    assert_eq!(specs.groups_writes.load(Ordering::SeqCst), 1);
    let first = member_groups(4).stamp();
    assert_eq!(groups_version_of(&db, key, id).await?, Some(first.clone()));
    pass(&exec, &clock, key, 10).await?;
    assert_eq!(specs.groups_writes.load(Ordering::SeqCst), 1);

    // A new document; the first write fails and leaves the stamp, the next pass writes it.
    specs.groups.store(6, Ordering::SeqCst);
    specs.groups_fail.store(true, Ordering::SeqCst);
    pass(&exec, &clock, key, 10).await?;
    assert_eq!(specs.groups_writes.load(Ordering::SeqCst), 2);
    assert_eq!(groups_version_of(&db, key, id).await?, Some(first));
    assert_eq!(one(&members(&db, key).await?)?.1, "running");
    specs.groups_fail.store(false, Ordering::SeqCst);
    let errors = |step: &str| {
        format!(
            "krishiv_platform_compute_group_errors_total{{step=\"{step}\",reason=\"not_supported\"}} 1\n"
        )
    };
    let text = fake.metrics.render();
    assert!(text.contains(&errors("write")), "{text}");
    assert!(!text.contains("step=\"read\""), "{text}");

    // The document cannot be read: no write, the stamp stays, and it is counted too.
    specs.groups_unread.store(true, Ordering::SeqCst);
    pass(&exec, &clock, key, 10).await?;
    specs.groups_unread.store(false, Ordering::SeqCst);
    assert_eq!(specs.groups_writes.load(Ordering::SeqCst), 2);
    let text = fake.metrics.render();
    assert!(
        text.contains(&errors("read")) && text.contains(&errors("write")),
        "{text}"
    );

    pass(&exec, &clock, key, 10).await?;
    assert_eq!(specs.groups_writes.load(Ordering::SeqCst), 3);
    assert_eq!(
        groups_version_of(&db, key, id).await?,
        Some(member_groups(6).stamp())
    );
    Ok(())
}

/// : the start stamps the material its create wrote, so a running member gets no reload for it; a new
/// certificate is written once with a fresh token and both are stamped; a failure of the issuer or of the write
/// leaves the stamp and is tried again. (A draining member is renewed too: the plan unit in `reconcile.rs`.)
#[tokio::test]
async fn a_members_trust_is_renewed_once_when_its_certificate_changes() -> TestResult {
    let db = TestDb::new().await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let specs = FixedSpecs::busy();
    let exec = executor_with(&db, &fake, &clock, Policy::default(), &specs);
    let key = compute(&db, "trust1", true).await?;
    pass(&exec, &clock, key, 1).await?;
    pass(&exec, &clock, key, 2).await?;
    let id = one(&members(&db, key).await?)?.0;
    let first = specs.material("").version();
    assert_eq!(trust_version_of(&db, key, id).await?, Some(first.clone()));
    fake.set(id, ObservedState::Running).await;
    pass(&exec, &clock, key, 2).await?;
    pass(&exec, &clock, key, 10).await?;
    assert!(fake.state.lock().await.trusts.is_empty());
    assert_eq!(specs.trust_asks.load(Ordering::SeqCst), 0);

    // The issuer replaced the certificate; the issuer fails once, then the write once.
    specs.cert.store(2, Ordering::SeqCst);
    specs.trust_fail.store(true, Ordering::SeqCst);
    pass(&exec, &clock, key, 10).await?;
    specs.trust_fail.store(false, Ordering::SeqCst);
    fake.state.lock().await.trust_error = Some(refused());
    pass(&exec, &clock, key, 10).await?;
    assert_eq!(trust_version_of(&db, key, id).await?, Some(first));
    assert_eq!(one(&members(&db, key).await?)?.1, "running");
    fake.state.lock().await.trust_error = None;
    pass(&exec, &clock, key, 10).await?;
    let now = clock.now().as_microsecond();
    let second = specs.material("").version();
    assert_eq!(trust_version_of(&db, key, id).await?, Some(second));
    assert_eq!(token_minted_at(&db, key, id).await?, Some(now));
    assert_eq!(
        fake.state.lock().await.trusts,
        [(id, "CERT-2".to_owned(), "trusted".to_owned())]
    );
    pass(&exec, &clock, key, 10).await?;
    assert_eq!(fake.state.lock().await.trusts.len(), 1);
    assert_eq!(specs.trust_asks.load(Ordering::SeqCst), 2);
    Ok(())
}

/// A member whose stamp is not known (one started before the column) is written the current material once.
#[tokio::test]
async fn a_member_with_no_trust_stamp_is_renewed_once() -> TestResult {
    let db = TestDb::new().await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let specs = FixedSpecs::busy();
    let exec = executor_with(&db, &fake, &clock, Policy::default(), &specs);
    let key = compute(&db, "trust2", true).await?;
    pass(&exec, &clock, key, 1).await?;
    pass(&exec, &clock, key, 2).await?;
    let id = one(&members(&db, key).await?)?.0;
    let mut admin = db.connect_admin().await?;
    sqlx::query("UPDATE compute_members SET trust_version = NULL WHERE id = $1")
        .bind(id)
        .execute(&mut admin)
        .await?;
    fake.set(id, ObservedState::Running).await;
    pass(&exec, &clock, key, 2).await?;
    pass(&exec, &clock, key, 10).await?;
    assert_eq!(
        trust_version_of(&db, key, id).await?,
        Some(specs.material("").version())
    );
    assert_eq!(
        fake.state.lock().await.trusts,
        [(id, "CERT-1".to_owned(), "trusted".to_owned())]
    );
    Ok(())
}

async fn member_sizes(db: &TestDb, key: ComputeKey) -> Result<Vec<String>, Box<dyn Error>> {
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT size FROM compute_members WHERE compute_id = $1 ORDER BY created_at, id",
    )
    .bind(key.compute_id)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(rows)
}

#[tokio::test]
async fn a_resize_drains_the_old_member_then_starts_one_of_the_new_size() -> TestResult {
    use krishiv_platform_computes::start::{Asked, AskedStart, Outside, ask_resize, ask_start};
    let clear = Outside {
        plan: false,
        spending_cap: false,
        quota: false,
        org_certificate_issued: true,
        in_operations_workspace: false,
    };
    let db = TestDb::new().await?;
    let key = compute(&db, "resize1", true).await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let exec = executor(&db, &fake, &clock, Policy::default());
    pass(&exec, &clock, key, 1).await?;
    pass(&exec, &clock, key, 2).await?;
    let old = one(&members(&db, key).await?)?.0;
    fake.set(old, ObservedState::Running).await;
    pass(&exec, &clock, key, 2).await?;
    assert_eq!(one(&members(&db, key).await?)?.1, "running");

    assert_eq!(
        ask_resize(&db.store, &key, "large", &clear).await?,
        Asked::Changed
    );
    // It takes the start slot, then the old member drains; nothing is started beside it.
    pass(&exec, &clock, key, 2).await?;
    assert_eq!(one(&members(&db, key).await?)?.1, "running");
    pass(&exec, &clock, key, 0).await?;
    let rows = members(&db, key).await?;
    assert_eq!(
        (one(&rows)?.1.as_str(), one(&rows)?.2.as_deref()),
        ("draining", Some("stop_sent"))
    );
    assert_eq!(fake.state.lock().await.signals, vec![old]);
    // A statement while it drains changes the cause of nothing.
    assert_eq!(
        ask_start(
            &db.store,
            &key,
            AskedStart::Statement,
            &clear,
            &Admission::default()
        )
        .await?,
        Asked::CauseLeft
    );
    // Its end is seen on the timer; the pass after that starts the new member.
    pass(&exec, &clock, key, 11).await?;
    assert_eq!(one(&members(&db, key).await?)?.1, "stopped");
    pass(&exec, &clock, key, 2).await?;
    let rows = members(&db, key).await?;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(
        (rows[1].1.as_str(), rows[1].3.as_str()),
        ("pending", "resize")
    );
    assert_eq!(member_sizes(&db, key).await?, ["small", "large"]);
    let new = rows[1].0;
    pass(&exec, &clock, key, 2).await?;
    fake.set(new, ObservedState::Running).await;
    pass(&exec, &clock, key, 2).await?;
    assert_eq!(members(&db, key).await?[1].1, "running");
    let iv = intervals(&db, key).await?;
    assert_eq!(iv.len(), 2, "{iv:?}");
    assert_eq!(
        (iv[0].0, iv[0].1.as_deref(), iv[1].0, iv[1].4.as_deref()),
        (false, Some("stopped"), true, Some("person")),
        "the old interval closed by the resize's stop, the new one a person's start"
    );
    Ok(())
}

/// Each member's recorded `admin_trust`, oldest first.
async fn admin_trusts(db: &TestDb, key: ComputeKey) -> Result<Vec<Option<String>>, Box<dyn Error>> {
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    let words = sqlx::query_scalar(
        "SELECT admin_trust FROM compute_members WHERE compute_id = $1 ORDER BY created_at, id",
    )
    .bind(key.compute_id)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(words)
}

/// Runs `passes` passes 15 seconds apart, and has every object that was asked for run.
async fn settle<C: Fn() -> Timestamp + Send + Sync>(
    exec: &Executor<'_, Fake, FixedSpecs, C>,
    db: &TestDb,
    fake: &Fake,
    clock: &Clock,
    key: ComputeKey,
    passes: usize,
) -> TestResult {
    for _ in 0..passes {
        clock.advance(15);
        exec.run().await?;
        for m in members(db, key).await? {
            if m.1 == "starting" || m.1 == "pending" {
                fake.set(m.0, ObservedState::Running).await;
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_member_records_the_trust_of_its_start_and_with_the_router_off_is_not_replaced()
-> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "trust-off", true).await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let specs = FixedSpecs::busy();
    specs.admin_trust.store(1, Ordering::SeqCst);
    let exec = executor_with(&db, &fake, &clock, Policy::default(), &specs);
    settle(&exec, &db, &fake, &clock, key, 4).await?;
    assert_eq!(one(&members(&db, key).await?)?.1, "running");
    assert_eq!(admin_trusts(&db, key).await?, [Some("both".to_owned())]);

    // A later platformd that wants more leaves the member, and its record, alone.
    specs.admin_trust.store(2, Ordering::SeqCst);
    settle(&exec, &db, &fake, &clock, key, 8).await?;
    assert_eq!(one(&members(&db, key).await?)?.1, "running");
    assert_eq!(admin_trusts(&db, key).await?, [Some("both".to_owned())]);
    Ok(())
}

#[tokio::test]
async fn with_the_router_on_a_member_without_a_trust_is_replaced_beside_once() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "trust-on", true).await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let policy = Policy {
        router_on: true,
        ..Policy::default()
    };
    let specs = FixedSpecs::busy();
    let exec = executor_with(&db, &fake, &clock, policy, &specs);
    settle(&exec, &db, &fake, &clock, key, 8).await?;
    assert_eq!(one(&members(&db, key).await?)?.1, "running");
    assert_eq!(admin_trusts(&db, key).await?, [None]);

    specs.admin_trust.store(1, Ordering::SeqCst);
    settle(&exec, &db, &fake, &clock, key, 20).await?;
    let rows = members(&db, key).await?;
    let states: Vec<_> = rows.iter().map(|m| (m.1.as_str(), m.3.as_str())).collect();
    assert_eq!(states, [("stopped", "start"), ("running", "upgrade")]);
    assert_eq!(
        admin_trusts(&db, key).await?,
        [None, Some("both".to_owned())],
        "the member started beside records the trust it was started for"
    );
    Ok(())
}

#[tokio::test]
async fn a_resize_with_the_router_on_starts_beside_tests_and_switches() -> TestResult {
    use krishiv_platform_computes::start::{Asked, Outside, ask_resize};
    let clear = Outside {
        plan: false,
        spending_cap: false,
        quota: false,
        org_certificate_issued: true,
        in_operations_workspace: false,
    };
    let db = TestDb::new().await?;
    let key = compute(&db, "beside1", true).await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let policy = Policy {
        router_on: true,
        ..Policy::default()
    };
    let exec = executor(&db, &fake, &clock, policy);
    pass(&exec, &clock, key, 1).await?;
    pass(&exec, &clock, key, 2).await?;
    let old = one(&members(&db, key).await?)?.0;
    fake.set(old, ObservedState::Running).await;
    pass(&exec, &clock, key, 2).await?;
    assert_eq!(one(&members(&db, key).await?)?.1, "running");

    assert_eq!(
        ask_resize(&db.store, &key, "large", &clear).await?,
        Asked::Changed
    );
    // The new member is started beside the serving one, which is not drained.
    for _ in 0..4 {
        clock.advance(2);
        exec.run().await?;
        for m in members(&db, key).await? {
            if m.1 == "starting" || m.1 == "pending" {
                fake.set(m.0, ObservedState::Running).await;
            }
        }
        if members(&db, key).await?.len() == 2 {
            break;
        }
    }
    let rows = members(&db, key).await?;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0].1, "running", "the old member serves on: {rows:?}");
    assert_eq!(rows[1].3, "upgrade");
    // The test passes, the switch drains the old member; the new one then serves.
    for _ in 0..6 {
        clock.advance(15);
        exec.run().await?;
        for m in members(&db, key).await? {
            if m.1 == "starting" || m.1 == "pending" {
                fake.set(m.0, ObservedState::Running).await;
            }
        }
    }
    let rows = members(&db, key).await?;
    assert_eq!(
        rows[0].1, "stopped",
        "the old member ended after its drain: {rows:?}"
    );
    assert!(
        intervals(&db, key)
            .await?
            .iter()
            .any(|i| i.3 == "replace_overlap"),
        "the old member bills the overlap"
    );
    // The new member's own row, before the switch, was the overlap too: not billed, and the switch ended it.
    assert!(
        intervals(&db, key)
            .await?
            .iter()
            .any(|i| { i.1.as_deref() == Some("Switched") && !i.2 && i.3 == "replace_overlap" }),
        "the replacement's start is not billed"
    );
    assert_eq!(
        rows.last().map(|m| m.1.as_str()),
        Some("running"),
        "{rows:?}"
    );
    assert!(
        events(&db, key)
            .await?
            .iter()
            .any(|e| e.0 == "UpgradeSwitched"),
        "{:?}",
        events(&db, key).await?
    );
    assert_eq!(member_sizes(&db, key).await?, ["small", "large"]);
    Ok(())
}

/// `compute.local_users` of `n` users from uid 50000, resolved from fixture files.
fn users(n: u32) -> Result<UserRange, Box<dyn Error>> {
    let passwd: String = (0..n)
        .map(|i| {
            format!(
                "krishiv-cmp-{i}:x:{}:{}::/nonexistent:/usr/sbin/nologin\n",
                50_000 + i,
                50_000 + i
            )
        })
        .collect();
    let file = format!("krishiv-cmp-0 krishiv-cmp-{}\n", n - 1);
    Ok(UserRange::resolve(&file, &passwd)?)
}

/// A final member row of `key` that still holds `uid` (its user being freed) and its object (`{"member": id}`),
/// whose delete frees the user: the row written as the API's role would, its user as the loop writes it.
async fn holding(
    db: &TestDb,
    clock: &Clock,
    key: ComputeKey,
    uid: i32,
) -> Result<Uuid, Box<dyn Error>> {
    let id = Uuid::new_v4();
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    sqlx::query(
        "INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, state, state_reason, start_cause, \
         accepts_new, backend_ref, updated_at) VALUES ($1, $2, $3, $4, 'small', 'stopped', 'stopped', 'start', \
         false, jsonb_build_object('member', $3::text), to_timestamp($5::bigint / 1000000.0))",
    )
    .bind(key.org_id)
    .bind(key.workspace_id)
    .bind(id)
    .bind(key.compute_id)
    .bind(clock.now().as_microsecond())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    as_loop(
        db,
        key,
        "UPDATE compute_members SET local_uid = $2::int WHERE id = $1",
        id,
        uid,
    )
    .await?;
    Ok(id)
}

/// Runs `sql` (`$1` the member, `$2` a number) as the reconcile loop's cross-organization role, which alone writes
/// the `local_uid` columns.
async fn as_loop(db: &TestDb, key: ComputeKey, sql: &'static str, id: Uuid, n: i32) -> TestResult {
    let mut tx = db.store.cross_organization().await?;
    sqlx::query("SELECT set_config('krishiv.org_id', $1, true), set_config('krishiv.workspace_id', $2, true)")
        .bind(key.org_id.to_string())
        .bind(key.workspace_id.to_string())
        .execute(&mut *tx)
        .await?;
    let done = sqlx::query(sql).bind(id).bind(n).execute(&mut *tx).await?;
    tx.commit().await?;
    if done.rows_affected() == 1 {
        Ok(())
    } else {
        Err(format!("{sql}: {} rows", done.rows_affected()).into())
    }
}

/// `(local_uid, freed, held back)` of member `id`.
async fn local_user(
    db: &TestDb,
    key: ComputeKey,
    id: Uuid,
) -> Result<(Option<i32>, bool, bool), Box<dyn Error>> {
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    let row: (Option<i32>, bool, bool) = sqlx::query_as(
        "SELECT local_uid, local_uid_freed_at IS NOT NULL, local_uid_held_back FROM compute_members WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(row)
}

async fn local_uid(db: &TestDb, key: ComputeKey, id: Uuid) -> Result<Option<i32>, Box<dyn Error>> {
    Ok(local_user(db, key, id).await?.0)
}

/// Every backend delete fails retryably (`true`) or works again (`false`).
async fn deletes_fail(fake: &Fake, fail: bool) {
    fake.state.lock().await.delete_error = fail.then(|| BackendError::Unavailable {
        reason: "api down".into(),
    });
}

/// Another organisation's quiet compute whose final member still holds `uid`.
async fn held_elsewhere(db: &TestDb, fake: &Fake, clock: &Clock, uid: i32) -> TestResult {
    let other = compute(db, "lu0", false).await?;
    pass(
        &executor(db, fake, clock, Policy::default()),
        clock,
        other,
        0,
    )
    .await?;
    holding(db, clock, other, uid).await?;
    Ok(())
}

/// The one member of the rows other than `holder`'s.
fn started(rows: &[Member], holder: Uuid) -> Result<Member, Box<dyn Error>> {
    match rows.iter().filter(|m| m.0 != holder).collect::<Vec<_>>()[..] {
        [m] => Ok(m.clone()),
        _ => Err(format!("one member besides {holder} expected: {rows:?}").into()),
    }
}

#[tokio::test]
async fn a_local_member_takes_the_lowest_user_no_organisation_holds() -> TestResult {
    let db = TestDb::new().await?;
    let (fake, clock) = (Fake::default(), Clock::default());
    held_elsewhere(&db, &fake, &clock, 50_000).await?;
    let key = compute(&db, "lu1", true).await?;
    let range = users(3)?;
    let exec = Executor {
        local_users: Some(&range),
        on_failure: |_| {},
        ..executor(&db, &fake, &clock, Policy::default())
    };
    pass(&exec, &clock, key, 1).await?;
    pass(&exec, &clock, key, 1).await?;
    let rows = members(&db, key).await?;
    let m = one(&rows)?;
    assert_eq!((m.1.as_str(), m.4), ("starting", true));
    assert_eq!(local_uid(&db, key, m.0).await?, Some(50_001));
    Ok(())
}

#[tokio::test]
async fn a_start_with_every_user_held_by_other_computes_fails_at_once() -> TestResult {
    let db = TestDb::new().await?;
    let (fake, clock) = (Fake::default(), Clock::default());
    held_elsewhere(&db, &fake, &clock, 50_000).await?;
    let key = compute(&db, "lu2", true).await?;
    let range = users(1)?;
    let exec = Executor {
        local_users: Some(&range),
        on_failure: |_| {},
        ..executor(&db, &fake, &clock, Policy::default())
    };
    pass(&exec, &clock, key, 1).await?;
    pass(&exec, &clock, key, 1).await?;
    let rows = members(&db, key).await?;
    let m = one(&rows)?;
    assert_eq!(
        (m.1.as_str(), m.2.as_deref(), m.4),
        ("failed", Some("local_users_exhausted"), false)
    );
    assert_eq!(local_uid(&db, key, m.0).await?, None);
    assert!(fake.state.lock().await.objects.is_empty());
    let ev = events(&db, key).await?;
    assert!(
        ev.iter()
            .any(|(_, msg)| msg.contains("compute.local_users (krishiv-cmp-0 to krishiv-cmp-0)")),
        "{ev:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_start_waits_for_the_user_its_own_compute_is_freeing_and_takes_it() -> TestResult {
    let db = TestDb::new().await?;
    let (fake, clock) = (Fake::default(), Clock::default());
    let key = compute(&db, "lu3", true).await?;
    let old = holding(&db, &clock, key, 50_000).await?;
    deletes_fail(&fake, true).await;
    let range = users(1)?;
    let exec = Executor {
        local_users: Some(&range),
        on_failure: |_| {},
        ..executor(&db, &fake, &clock, Policy::default())
    };
    pass(&exec, &clock, key, 1).await?;
    pass(&exec, &clock, key, 1).await?;
    let rows = members(&db, key).await?;
    let m = started(&rows, old)?;
    assert_eq!(
        (m.1.as_str(), m.2.as_deref(), m.4),
        ("pending", Some("local_user_freeing"), false)
    );
    pass(&exec, &clock, key, 1).await?;
    assert_eq!(started(&members(&db, key).await?, old)?.1, "pending");
    // The holder's object deletes: its user is freed in the same fence and its record kept.
    deletes_fail(&fake, false).await;
    pass(&exec, &clock, key, 1).await?;
    assert_eq!(
        local_user(&db, key, old).await?,
        (Some(50_000), true, false)
    );
    // It takes the user, and that wait is over although its object is not made yet: what it waits for now is the
    // backend, in the backend's words.
    fake.state.lock().await.create_error = Some(BackendError::Unavailable {
        reason: "disk full".into(),
    });
    pass(&exec, &clock, key, 1).await?;
    let rows = members(&db, key).await?;
    let m = started(&rows, old)?;
    assert_eq!((m.1.as_str(), m.2.as_deref()), ("pending", None));
    assert_eq!(local_uid(&db, key, m.0).await?, Some(50_000));
    let told = events(&db, key).await?;
    let told: Vec<&str> = told.iter().map(|(reason, _)| reason.as_str()).collect();
    assert!(
        told.ends_with(&[
            "MemberStartWaiting",
            "MemberUserTaken",
            "MemberStartWaiting"
        ]),
        "{told:?}"
    );
    fake.state.lock().await.create_error = None;
    pass(&exec, &clock, key, 1).await?;
    let rows = members(&db, key).await?;
    let m = started(&rows, old)?;
    assert_eq!((m.1.as_str(), m.4), ("starting", true));
    assert_eq!(local_uid(&db, key, m.0).await?, Some(50_000));
    Ok(())
}

#[tokio::test]
async fn a_wait_for_a_user_ends_at_the_start_timeout_as_local_users_exhausted() -> TestResult {
    let db = TestDb::new().await?;
    let (fake, clock) = (Fake::default(), Clock::default());
    let key = compute(&db, "lu4", true).await?;
    let old = holding(&db, &clock, key, 50_000).await?;
    deletes_fail(&fake, true).await;
    let range = users(1)?;
    let exec = Executor {
        local_users: Some(&range),
        on_failure: |_| {},
        ..executor(&db, &fake, &clock, Policy::default())
    };
    pass(&exec, &clock, key, 1).await?;
    pass(&exec, &clock, key, 1).await?;
    pass(&exec, &clock, key, 121).await?;
    let rows = members(&db, key).await?;
    let m = started(&rows, old)?;
    assert_eq!(
        (m.1.as_str(), m.2.as_deref(), m.4),
        ("failed", Some("local_users_exhausted"), false)
    );
    let st = fake.state.lock().await;
    assert!(
        !st.objects.contains_key(&m.0) && st.stops.iter().all(|(id, _)| *id == old),
        "no object was made: {:?}",
        st.stops
    );
    drop(st);
    let ev = events(&db, key).await?;
    assert!(
        ev.iter()
            .any(|(_, msg)| msg.contains("no user of the range was freed within 120 s")),
        "{ev:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_timed_out_wait_a_caller_waited_on_is_not_started_again() -> TestResult {
    let db = TestDb::new().await?;
    let (fake, clock) = (Fake::default(), Clock::default());
    let key = compute(&db, "lu4b", true).await?;
    let old = holding(&db, &clock, key, 50_000).await?;
    deletes_fail(&fake, true).await;
    let range = users(1)?;
    let exec = Executor {
        local_users: Some(&range),
        on_failure: |_| {},
        ..executor(&db, &fake, &clock, Policy::default())
    };
    pass(&exec, &clock, key, 1).await?;
    pass(&exec, &clock, key, 1).await?;
    pass(&exec, &clock, key, 121).await?;
    //  row 8: a `start` that timed out is not retried, on any later pass, also once it ended more than 10
    // minutes ago (the snapshot reads the newest member at any age).
    for secs in [70, 70, 70, 700] {
        pass(&exec, &clock, key, secs).await?;
    }
    let rows = members(&db, key).await?;
    assert_eq!(
        rows.len(),
        2,
        "the holder and the timed-out start only: {rows:?}"
    );
    assert_eq!(
        started(&rows, old)?.2.as_deref(),
        Some("local_users_exhausted")
    );
    Ok(())
}

#[tokio::test]
async fn three_timed_out_waits_of_a_restart_stop_the_compute_naming_the_range() -> TestResult {
    let db = TestDb::new().await?;
    let (fake, clock) = (Fake::default(), Clock::default());
    let key = compute(&db, "lu4c", true).await?;
    holding(&db, &clock, key, 50_000).await?;
    deletes_fail(&fake, true).await;
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    sqlx::query("UPDATE compute_claims SET start_cause = 'restart' WHERE compute_id = $1")
        .bind(key.compute_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let range = users(1)?;
    let exec = Executor {
        local_users: Some(&range),
        on_failure: |_| {},
        ..executor(&db, &fake, &clock, Policy::default())
    };
    // Each wait: insert, wait, time out at 120 s; then the backoff (1 s, 10 s) before the next, with its cause.
    for backoff in [1, 10] {
        pass(&exec, &clock, key, 1).await?;
        pass(&exec, &clock, key, 1).await?;
        pass(&exec, &clock, key, 121).await?;
        pass(&exec, &clock, key, backoff).await?;
    }
    pass(&exec, &clock, key, 1).await?;
    pass(&exec, &clock, key, 121).await?;
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    let causes: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT start_cause, state_reason FROM compute_members WHERE compute_id = $1 AND local_uid IS NULL \
         ORDER BY created_at",
    )
    .bind(key.compute_id)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    assert_eq!(
        causes,
        vec![
            (
                "restart".to_owned(),
                Some("local_users_exhausted".to_owned())
            );
            3
        ],
        "each start again keeps the cause it repeats, none is a crash restart"
    );
    pass(&exec, &clock, key, 1).await?;
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    let row: (String, Option<String>) =
        sqlx::query_as("SELECT desired_state, stop_reason FROM computes WHERE id = $1")
            .bind(key.compute_id)
            .fetch_one(&mut *tx)
            .await?;
    tx.commit().await?;
    assert_eq!(row, ("stopped".into(), Some("CrashLoop".into())));
    let ev = events(&db, key).await?;
    let last = ev.last().ok_or("no event")?;
    assert_eq!(last.0, "CrashLoop");
    assert!(
        last.1
            .contains("compute.local_users (krishiv-cmp-0 to krishiv-cmp-0)")
            && last.1.contains("3 timed-out waits")
            && last.1.contains("still being freed: 50000"),
        "{last:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_starting_member_without_a_user_times_out_on_its_start_not_on_the_range() -> TestResult {
    let db = TestDb::new().await?;
    let (fake, clock) = (Fake::default(), Clock::default());
    let key = compute(&db, "lu5", true).await?;
    // Launched before the install set `compute.local_users`: `starting` with no user.
    let before = executor(&db, &fake, &clock, Policy::default());
    pass(&before, &clock, key, 1).await?;
    pass(&before, &clock, key, 1).await?;
    assert_eq!(one(&members(&db, key).await?)?.1, "starting");
    let range = users(1)?;
    let exec = Executor {
        local_users: Some(&range),
        on_failure: |_| {},
        ..executor(&db, &fake, &clock, Policy::default())
    };
    pass(&exec, &clock, key, 121).await?;
    let rows = members(&db, key).await?;
    let m = one(&rows)?;
    assert_eq!(
        (m.1.as_str(), m.2.as_deref()),
        ("failed", Some("start_timeout"))
    );
    Ok(())
}

#[tokio::test]
async fn a_member_whose_object_predates_local_users_fails_its_start_and_gets_no_user() -> TestResult
{
    let db = TestDb::new().await?;
    let (fake, clock) = (Fake::default(), Clock::default());
    let key = compute(&db, "lu7", true).await?;
    // Created before the install set `compute.local_users`; its start failed retryably, so it is still pending.
    fake.state.lock().await.start_error = Some(BackendError::Unavailable {
        reason: "busy".into(),
    });
    let before = executor(&db, &fake, &clock, Policy::default());
    pass(&before, &clock, key, 1).await?;
    pass(&before, &clock, key, 1).await?;
    let m = one(&members(&db, key).await?)?.clone();
    assert_eq!((m.1.as_str(), m.4), ("pending", true));
    fake.state.lock().await.start_error = None;
    let range = users(1)?;
    let exec = Executor {
        local_users: Some(&range),
        on_failure: |_| {},
        ..executor(&db, &fake, &clock, Policy::default())
    };
    pass(&exec, &clock, key, 1).await?;
    let failed = one(&members(&db, key).await?)?.clone();
    assert_eq!(failed.1.as_str(), "failed", "{failed:?}");
    assert_eq!(local_uid(&db, key, m.0).await?, None);
    assert_ne!(
        fake.state.lock().await.objects.get(&m.0),
        Some(&ObservedState::Starting),
        "the object was started as platformd's user"
    );
    let ev = events(&db, key).await?;
    assert!(
        ev.iter()
            .any(|(_, msg)| msg.contains("created before compute.local_users was set")),
        "{ev:?}"
    );
    Ok(())
}

/// Opus review 6749c958e, finding 1: the object was made before `compute.local_users` was set, but the create's
/// answer was lost, so the row has no reference and the guard on `backend_ref` does not see it. The create with
/// the user is refused, so the member fails and the object, made as `platformd`'s user, is never started.
#[tokio::test]
async fn a_member_whose_create_answer_was_lost_before_local_users_fails_its_start() -> TestResult {
    let db = TestDb::new().await?;
    let (fake, clock) = (Fake::default(), Clock::default());
    let key = compute(&db, "lu8", true).await?;
    fake.state.lock().await.create_error = Some(BackendError::Unavailable {
        reason: "busy".into(),
    });
    let before = executor(&db, &fake, &clock, Policy::default());
    pass(&before, &clock, key, 1).await?;
    pass(&before, &clock, key, 1).await?;
    let m = one(&members(&db, key).await?)?.clone();
    assert_eq!((m.1.as_str(), m.4), ("pending", false));
    {
        // What the lost create left: the object, made with no user, and no reference on the row.
        let mut s = fake.state.lock().await;
        s.create_error = None;
        s.objects.insert(m.0, ObservedState::Created);
        s.run_as.insert(m.0, None);
    }
    let range = users(1)?;
    let exec = Executor {
        local_users: Some(&range),
        on_failure: |_| {},
        ..executor(&db, &fake, &clock, Policy::default())
    };
    pass(&exec, &clock, key, 1).await?;
    let failed = one(&members(&db, key).await?)?.clone();
    assert_eq!(
        (failed.1.as_str(), failed.4),
        ("failed", false),
        "{failed:?}"
    );
    let s = fake.state.lock().await;
    assert_eq!(
        s.objects.get(&m.0),
        Some(&ObservedState::Created),
        "the object was started as platformd's user"
    );
    assert_eq!(s.run_as.get(&m.0), Some(&None));
    drop(s);
    let ev = events(&db, key).await?;
    assert!(
        ev.iter()
            .any(|(_, msg)| msg.contains("created as user None")),
        "{ev:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_pending_member_whose_spec_never_resolved_times_out_on_its_start() -> TestResult {
    let db = TestDb::new().await?;
    let (fake, clock) = (Fake::default(), Clock::default());
    let specs = FixedSpecs::busy();
    specs.spec_unavailable.store(true, Ordering::SeqCst);
    let key = compute(&db, "lu6", true).await?;
    let range = users(1)?;
    let exec = Executor {
        local_users: Some(&range),
        on_failure: |_| {},
        ..executor_with(&db, &fake, &clock, Policy::default(), &specs)
    };
    pass(&exec, &clock, key, 1).await?;
    pass(&exec, &clock, key, 1).await?;
    assert_eq!(one(&members(&db, key).await?)?.1, "pending");
    pass(&exec, &clock, key, 121).await?;
    let rows = members(&db, key).await?;
    let m = one(&rows)?;
    assert_eq!(
        (m.1.as_str(), m.2.as_deref()),
        ("failed", Some("start_timeout"))
    );
    let ev = events(&db, key).await?;
    assert!(
        !ev.iter()
            .any(|(_, msg)| msg.contains("compute.local_users")),
        "{ev:?}"
    );
    Ok(())
}

/// A pending member of `key` with no user yet, written as the API's role would.
async fn pending_member(db: &TestDb, key: ComputeKey) -> Result<Uuid, Box<dyn Error>> {
    let id = Uuid::new_v4();
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    sqlx::query(
        "INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, state, start_cause, accepts_new) \
         VALUES ($1, $2, $3, $4, 'small', 'pending', 'start', false)",
    )
    .bind(key.org_id)
    .bind(key.workspace_id)
    .bind(id)
    .bind(key.compute_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

#[tokio::test]
async fn two_organisations_allocating_at_once_never_take_the_same_user() -> TestResult {
    use krishiv_platform_computes::claims::{LEASE, LOCAL_UID_LOCK, claim, fence};
    let db = TestDb::new().await?;
    let clock = Clock::default();
    let range = users(2)?;
    let mut members_of = HashMap::new();
    for label in ["lu7a", "lu7b"] {
        let key = compute(&db, label, true).await?;
        members_of.insert(key, pending_member(&db, key).await?);
    }
    clock.advance(3600);
    let (Some(first), Some(second)) = (
        claim(&db.store, Uuid::new_v4(), clock.now(), LEASE).await?,
        claim(&db.store, Uuid::new_v4(), clock.now(), LEASE).await?,
    ) else {
        return Err("both computes are claimed".into());
    };
    let Some(mut a) = fence(&db.store, &first, clock.now(), LEASE).await? else {
        return Err("the first fence opens".into());
    };
    let a_uid = a.take_local_uid(members_of[&first.key], &range).await?;
    assert_eq!(a_uid, Some(50_000));
    let Some(mut b) = fence(&db.store, &second, clock.now(), LEASE).await? else {
        return Err("the second fence opens".into());
    };
    let b_member = members_of[&second.key];
    let b_uid = {
        let second_take = b.take_local_uid(b_member, &range);
        tokio::pin!(second_take);
        // The second allocation is seen waiting on the allocation lock in `pg_locks` before the first commits
        // (which would then see the first's commit without the lock). The timeout is only the hang guard.
        let mut admin = db.connect_admin().await?;
        let waiting = async {
            loop {
                let n: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted \
                     AND classid::bigint = $1 AND objid::bigint = $2 \
                     AND database = (SELECT oid FROM pg_database WHERE datname = $3)",
                )
                .bind(LOCAL_UID_LOCK >> 32)
                .bind(LOCAL_UID_LOCK & 0xffff_ffff)
                .bind(&db.name)
                .fetch_one(&mut admin)
                .await?;
                if n > 0 {
                    return Ok::<_, sqlx::Error>(());
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::select! {
            biased;
            seen = tokio::time::timeout(Duration::from_secs(60), waiting) => seen??,
            taken = &mut second_take => {
                return Err(format!("the second allocation ended before it waited on the first's lock: {taken:?}").into());
            }
        }
        a.commit().await?;
        tokio::time::timeout(Duration::from_secs(10), second_take).await??
    };
    assert_eq!(b_uid, Some(50_001));
    b.commit().await?;
    Ok(())
}

#[tokio::test]
async fn a_final_member_without_an_object_frees_its_user_on_the_next_pass() -> TestResult {
    let db = TestDb::new().await?;
    let (fake, clock) = (Fake::default(), Clock::default());
    let key = compute(&db, "lu8", false).await?;
    let old = holding(&db, &clock, key, 50_000).await?;
    // A start that failed after its user was given: no object.
    as_loop(
        &db,
        key,
        "UPDATE compute_members SET backend_ref = NULL WHERE id = $1 AND $2::int = 0",
        old,
        0,
    )
    .await?;
    let exec = executor(&db, &fake, &clock, Policy::default());
    pass(&exec, &clock, key, 1).await?;
    assert_eq!(
        local_user(&db, key, old).await?,
        (Some(50_000), true, false)
    );
    // Freed only after the backend was asked to remove what the member id left.
    assert_eq!(fake.state.lock().await.member_deletes, vec![old]);
    Ok(())
}

#[tokio::test]
async fn a_user_whose_members_leftovers_do_not_delete_is_kept_then_held_back() -> TestResult {
    let db = TestDb::new().await?;
    let (fake, clock) = (Fake::default(), Clock::default());
    let key = compute(&db, "lu8b", false).await?;
    let old = holding(&db, &clock, key, 50_000).await?;
    as_loop(
        &db,
        key,
        "UPDATE compute_members SET backend_ref = NULL WHERE id = $1 AND $2::int = 0",
        old,
        0,
    )
    .await?;
    deletes_fail(&fake, true).await;
    let exec = executor(&db, &fake, &clock, Policy::default());
    pass(&exec, &clock, key, 1).await?;
    assert_eq!(
        local_user(&db, key, old).await?,
        (Some(50_000), false, false),
        "freed while the backend still holds what the member left"
    );
    pass(&exec, &clock, key, 3601).await?;
    assert_eq!(
        local_user(&db, key, old).await?,
        (Some(50_000), false, true)
    );
    let ev = events(&db, key).await?;
    assert!(
        ev.iter().any(|(kind, msg)| kind == "MemberObjectOrphaned"
            && msg.contains("did not delete within 60 minutes")
            && msg.contains("its compute.local_users user 50000 is held back")),
        "{ev:?}"
    );
    // Held back: nothing is due for it, and no later pass asks again.
    let asked = fake.state.lock().await.member_deletes.len();
    clock.advance(1);
    assert_eq!(exec.run().await?, Outcome::Idle);
    assert_eq!(fake.state.lock().await.member_deletes.len(), asked);
    Ok(())
}

#[tokio::test]
async fn an_orphaned_members_user_is_held_back_and_never_handed_out() -> TestResult {
    let db = TestDb::new().await?;
    let (fake, clock) = (Fake::default(), Clock::default());
    let key = compute(&db, "lu9", false).await?;
    let old = holding(&db, &clock, key, 50_000).await?;
    deletes_fail(&fake, true).await;
    let exec = executor(&db, &fake, &clock, Policy::default());
    pass(&exec, &clock, key, 1).await?;
    assert_eq!(
        local_user(&db, key, old).await?,
        (Some(50_000), false, false)
    );
    pass(&exec, &clock, key, 3601).await?;
    assert_eq!(
        local_user(&db, key, old).await?,
        (Some(50_000), false, true)
    );
    let ev = events(&db, key).await?;
    assert!(
        ev.iter()
            .any(|(_, msg)| msg.contains("did not delete within 60 minutes")
                && msg.contains("its compute.local_users user 50000 is held back")),
        "{ev:?}"
    );
    // A held-back user is held, and not being freed: a start finding no other user fails at once.
    let other = compute(&db, "lu9b", true).await?;
    let range = users(1)?;
    let exec = Executor {
        local_users: Some(&range),
        on_failure: |_| {},
        ..executor(&db, &fake, &clock, Policy::default())
    };
    pass(&exec, &clock, other, 1).await?;
    pass(&exec, &clock, other, 1).await?;
    let rows = members(&db, other).await?;
    let m = one(&rows)?;
    assert_eq!(
        (m.1.as_str(), m.2.as_deref()),
        ("failed", Some("local_users_exhausted"))
    );
    Ok(())
}

#[tokio::test]
async fn a_freed_user_goes_to_the_waiting_member_of_its_last_holders_compute() -> TestResult {
    use krishiv_platform_computes::claims::{LEASE, claim, fence};
    let db = TestDb::new().await?;
    let clock = Clock::default();
    // Compute "a" freed 50000 and its next member waits for a user; compute "b"'s member has not asked yet.
    let a = compute(&db, "lu10a", true).await?;
    let holder = holding(&db, &clock, a, 50_000).await?;
    as_loop(
        &db,
        a,
        "UPDATE compute_members SET backend_ref = NULL, local_uid_freed_at = now() WHERE id = $1 AND $2::int = 0",
        holder,
        0,
    )
    .await?;
    let waiter = pending_member(&db, a).await?;
    as_loop(
        &db,
        a,
        "UPDATE compute_members SET state_reason = 'local_user_freeing' WHERE id = $1 AND $2::int = 0",
        waiter,
        0,
    )
    .await?;
    let b = compute(&db, "lu10b", true).await?;
    let asker = pending_member(&db, b).await?;
    clock.advance(3600);
    let mut fences = HashMap::new();
    for _ in 0..2 {
        let Some(c) = claim(&db.store, Uuid::new_v4(), clock.now(), LEASE).await? else {
            return Err("both computes are claimed".into());
        };
        fences.insert(c.key, c);
    }
    let take = |key: ComputeKey, member: Uuid, n: u32| {
        let (store, claimed, now) = (&db.store, &fences[&key], clock.now());
        async move {
            let range = users(n)?;
            let Some(mut f) = fence(store, claimed, now, LEASE).await? else {
                return Err::<Option<u32>, Box<dyn Error>>("the fence opens".into());
            };
            let got = f.take_local_uid(member, &range).await?;
            drop(f);
            Ok(got)
        }
    };
    // With one user, "b" asking first gets none: 50000 is kept for "a"'s waiter, which then takes it.
    assert_eq!(take(b, asker, 1).await?, None);
    assert_eq!(take(a, waiter, 1).await?, Some(50_000));
    // With two, "b" takes the user no waiter is matched to.
    assert_eq!(take(b, asker, 2).await?, Some(50_001));
    Ok(())
}

/// Makes an operation of `kind` and leaves it on the claim row, as the compute routes do.
async fn hold_operation(db: &TestDb, key: ComputeKey, kind: &str) -> Result<Uuid, Box<dyn Error>> {
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    let op = operation::create(
        &mut tx,
        key.org_id,
        Scope::Workspace(key.workspace_id),
        kind,
        ResourceRef::of(ComputeId::from_uuid(key.compute_id)),
        Uuid::new_v4(),
    )
    .await
    .map_err(|e| e.message().to_owned())?;
    sqlx::query("UPDATE compute_claims SET operation_id = $1 WHERE compute_id = $2")
        .bind(op.id.as_uuid())
        .bind(key.compute_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(op.id.as_uuid())
}

/// The operation's state and error class, and the claim row's operation.
async fn operation_end(
    db: &TestDb,
    key: ComputeKey,
    id: Uuid,
) -> Result<(String, Option<String>, Option<Uuid>), Box<dyn Error>> {
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    let row = sqlx::query_as(
        "SELECT o.state, o.error ->> 'class', k.operation_id FROM operations o, compute_claims k \
         WHERE o.id = $1 AND k.compute_id = $2",
    )
    .bind(id)
    .bind(key.compute_id)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(row)
}

/// Gives the operation the progress of a start that waits.
async fn say_queued(db: &TestDb, key: ComputeKey, id: Uuid) -> TestResult {
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    let scope = Scope::Workspace(key.workspace_id);
    let queued = serde_json::json!({"state": "queued", "class": "interactive"});
    let id = OperationId::from_uuid(id);
    assert!(operation::report(&mut tx, scope, id, Some(&queued)).await?);
    tx.commit().await?;
    Ok(())
}

async fn says_queued(db: &TestDb, key: ComputeKey, id: Uuid) -> Result<bool, Box<dyn Error>> {
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    let scope = Scope::Workspace(key.workspace_id);
    let op = operation::get(&mut tx, scope, OperationId::from_uuid(id)).await?;
    Ok(op.progress.is_some_and(|p| p["state"] == "queued"))
}

#[tokio::test]
async fn a_start_operation_says_queued_until_its_compute_gets_the_slot() -> TestResult {
    let db = TestDb::new().await?;
    one_slot(&db).await?;
    let first = compute(&db, "q1", true).await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let exec = executor(&db, &fake, &clock, Policy::default());
    pass(&exec, &clock, first, 1).await?;

    let second = compute(&db, "q2", false).await?;
    let op = start_with_operation(&db, second).await?;
    say_queued(&db, second, op).await?;
    pass_over(&exec, &clock, second, 0).await?;
    assert!(says_queued(&db, second, op).await?, "no slot yet");

    pass(&exec, &clock, first, 2).await?;
    fake.set(one(&members(&db, first).await?)?.0, ObservedState::Running)
        .await;
    pass(&exec, &clock, first, 2).await?;
    pass_over(&exec, &clock, second, 0).await?;
    assert_eq!(one(&members(&db, second).await?)?.1, "pending");
    assert!(!says_queued(&db, second, op).await?, "it has the slot");
    assert_eq!(operation_end(&db, second, op).await?.0, "pending");

    // A pass that died before that write: the next one makes it.
    say_queued(&db, second, op).await?;
    pass_over(&exec, &clock, second, 2).await?;
    assert!(!says_queued(&db, second, op).await?);
    Ok(())
}

#[tokio::test]
async fn a_start_operation_succeeds_once_its_member_runs() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "q1", true).await?;
    let op = hold_operation(&db, key, "compute.start").await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let exec = executor(&db, &fake, &clock, Policy::default());
    pass(&exec, &clock, key, 1).await?;
    pass(&exec, &clock, key, 1).await?;
    let id = one(&members(&db, key).await?)?.0;
    fake.set(id, ObservedState::Running).await;
    pass(&exec, &clock, key, 1).await?;
    assert_eq!(operation_end(&db, key, op).await?.0, "pending");
    // The next pass sees the member run.
    pass(&exec, &clock, key, 1).await?;
    assert_eq!(
        operation_end(&db, key, op).await?,
        ("succeeded".to_owned(), None, None)
    );
    Ok(())
}

#[tokio::test]
async fn a_start_operation_fails_with_its_member() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "q2", true).await?;
    let op = hold_operation(&db, key, "compute.start").await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let exec = executor(&db, &fake, &clock, Policy::default());
    fake.state.lock().await.start_error = Some(BackendError::Invalid {
        reason: "binary missing".into(),
    });
    pass(&exec, &clock, key, 1).await?;
    pass(&exec, &clock, key, 1).await?;
    assert_eq!(one(&members(&db, key).await?)?.1, "failed");
    pass(&exec, &clock, key, 1).await?;
    assert_eq!(
        operation_end(&db, key, op).await?,
        (
            "failed".to_owned(),
            Some("KRISHIV_COMPUTE_START_FAILED".to_owned()),
            None
        )
    );
    Ok(())
}

#[tokio::test]
async fn a_restart_drains_the_member_starts_a_new_one_and_ends_its_operation() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "q3", true).await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let exec = executor(&db, &fake, &clock, Policy::default());
    pass(&exec, &clock, key, 1).await?;
    pass(&exec, &clock, key, 1).await?;
    let old = one(&members(&db, key).await?)?.0;
    fake.set(old, ObservedState::Running).await;
    pass(&exec, &clock, key, 1).await?;

    let outside = Outside {
        plan: false,
        spending_cap: false,
        quota: false,
        org_certificate_issued: true,
        in_operations_workspace: false,
    };
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    start::ask_restart_in(&mut tx, &key, &outside).await?;
    tx.commit().await?;
    let op = hold_operation(&db, key, "compute.restart").await?;

    // Its start slot, the drain, then its end on the timer, then the new member with the restart's cause.
    for _ in 0..7 {
        pass(&exec, &clock, key, 11).await?;
        if let Some(new) = members(&db, key).await?.iter().find(|m| m.0 != old) {
            fake.set(new.0, ObservedState::Running).await;
        }
    }
    let rows = members(&db, key).await?;
    let causes: Vec<(&str, &str)> = rows.iter().map(|m| (m.1.as_str(), m.3.as_str())).collect();
    assert_eq!(causes, [("stopped", "start"), ("running", "restart")]);
    assert_eq!(
        operation_end(&db, key, op).await?,
        ("succeeded".to_owned(), None, None)
    );
    Ok(())
}

/// A compute whose member runs and was started with the catalogs `main` and `samples`; answers the member.
async fn with_catalogs(
    db: &TestDb,
    fake: &Fake,
    clock: &Clock,
    specs: &FixedSpecs,
    label: &str,
) -> Result<(ComputeKey, Uuid), Box<dyn Error>> {
    let key = compute(db, label, true).await?;
    specs.declare(&["main", "samples"]).await;
    let exec = executor_with(db, fake, clock, Policy::default(), specs);
    pass_over(&exec, clock, key, 1).await?;
    pass_over(&exec, clock, key, 1).await?;
    let member = one(&members(db, key).await?)?.0;
    fake.set(member, ObservedState::Running).await;
    pass_over(&exec, clock, key, 1).await?;
    Ok((key, member))
}

/// Seven passes, each new member running at once: what a whole replacement takes. Answers each member's state and
/// cause.
async fn seven_passes(
    db: &TestDb,
    fake: &Fake,
    clock: &Clock,
    specs: &FixedSpecs,
    key: ComputeKey,
) -> Result<Vec<(String, String)>, Box<dyn Error>> {
    let exec = executor_with(db, fake, clock, Policy::default(), specs);
    for _ in 0..7 {
        pass(&exec, clock, key, 11).await?;
        // Only a starting member: marking the old one would revive it after its stop.
        for new in members(db, key).await?.iter().filter(|m| m.1 == "starting") {
            fake.set(new.0, ObservedState::Running).await;
        }
    }
    Ok(members(db, key)
        .await?
        .into_iter()
        .map(|m| (m.1, m.3))
        .collect())
}

fn states(rows: &[(String, String)]) -> Vec<(&str, &str)> {
    rows.iter()
        .map(|(state, cause)| (state.as_str(), cause.as_str()))
        .collect()
}

const REPLACED: [(&str, &str); 2] = [("stopped", "start"), ("running", "platform_replace")];

#[tokio::test]
async fn an_unused_member_is_replaced_once_to_take_up_a_new_catalog() -> TestResult {
    let db = TestDb::new().await?;
    let (fake, clock, specs) = (Fake::default(), Clock::default(), FixedSpecs::busy());
    let (key, _) = with_catalogs(&db, &fake, &clock, &specs, "ct1").await?;
    specs.idle.store(true, Ordering::SeqCst);
    // It has every catalog: it stays.
    let rows = seven_passes(&db, &fake, &clock, &specs, key).await?;
    assert_eq!(states(&rows), [("running", "start")]);

    specs.declare(&["main", "samples", "sales"]).await;
    let rows = seven_passes(&db, &fake, &clock, &specs, key).await?;
    assert_eq!(states(&rows), REPLACED);
    // The new member declares it, so it is not replaced again.
    let rows = seven_passes(&db, &fake, &clock, &specs, key).await?;
    assert_eq!(states(&rows), REPLACED);
    Ok(())
}

#[tokio::test]
async fn a_member_at_work_is_kept_until_the_work_ends() -> TestResult {
    let db = TestDb::new().await?;
    let (fake, clock, specs) = (Fake::default(), Clock::default(), FixedSpecs::busy());
    let (key, _) = with_catalogs(&db, &fake, &clock, &specs, "ct2").await?;
    specs.declare(&["main", "samples", "sales"]).await;
    // A query the engine reports; then work only the platform knows of; then an engine that does not answer.
    let rows = seven_passes(&db, &fake, &clock, &specs, key).await?;
    assert_eq!(states(&rows), [("running", "start")], "busy");
    specs.idle.store(true, Ordering::SeqCst);
    specs.open.store(true, Ordering::SeqCst);
    let rows = seven_passes(&db, &fake, &clock, &specs, key).await?;
    assert_eq!(states(&rows), [("running", "start")], "open work");
    specs.open.store(false, Ordering::SeqCst);
    specs.fail.store(true, Ordering::SeqCst);
    let rows = seven_passes(&db, &fake, &clock, &specs, key).await?;
    assert_eq!(states(&rows), [("running", "start")], "no answer");
    specs.fail.store(false, Ordering::SeqCst);
    let rows = seven_passes(&db, &fake, &clock, &specs, key).await?;
    assert_eq!(states(&rows), REPLACED);
    Ok(())
}

#[tokio::test]
async fn a_dropped_catalog_or_an_unrecorded_member_replaces_nothing() -> TestResult {
    let db = TestDb::new().await?;
    let (fake, clock, specs) = (Fake::default(), Clock::default(), FixedSpecs::busy());
    let (key, member) = with_catalogs(&db, &fake, &clock, &specs, "ct3").await?;
    specs.idle.store(true, Ordering::SeqCst);
    specs.declare(&["samples"]).await;
    let rows = seven_passes(&db, &fake, &clock, &specs, key).await?;
    assert_eq!(states(&rows), [("running", "start")], "dropped");

    // A member started before the names were recorded.
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    let done = sqlx::query("UPDATE compute_members SET declared_catalogs = NULL WHERE id = $1")
        .bind(member)
        .execute(&mut *tx)
        .await?;
    assert_eq!(done.rows_affected(), 1);
    tx.commit().await?;
    specs.declare(&["main", "samples", "sales"]).await;
    let rows = seven_passes(&db, &fake, &clock, &specs, key).await?;
    assert_eq!(states(&rows), [("running", "start")], "not recorded");
    Ok(())
}

#[tokio::test]
async fn a_statement_during_a_replacement_leaves_it_the_platforms() -> TestResult {
    let db = TestDb::new().await?;
    let (fake, clock, specs) = (Fake::default(), Clock::default(), FixedSpecs::busy());
    let (key, _) = with_catalogs(&db, &fake, &clock, &specs, "ct4").await?;
    specs.idle.store(true, Ordering::SeqCst);
    specs.declare(&["main", "samples", "sales"]).await;
    let exec = executor_with(&db, &fake, &clock, Policy::default(), &specs);
    let mut passes = 0;
    while one(&members(&db, key).await?)?.1 == "running" {
        assert!(passes < 7, "the member never drained");
        pass(&exec, &clock, key, 2).await?;
        passes += 1;
    }
    // A statement is recorded before it is sent, so one that begins during the engine's answer is seen.
    assert!(specs.open_read_last.load(Ordering::SeqCst));
    let asked = start::ask_start(
        &db.store,
        &key,
        AskedStart::Statement,
        &CLEAR,
        &Admission::default(),
    )
    .await?;
    assert_eq!(asked, Asked::CauseLeft);
    let rows = seven_passes(&db, &fake, &clock, &specs, key).await?;
    assert_eq!(states(&rows), REPLACED);
    let iv = intervals(&db, key).await?;
    let kinds: Vec<Option<&str>> = iv.iter().map(|i| i.4.as_deref()).collect();
    assert_eq!(kinds, [Some("person"), Some("platform")]);
    Ok(())
}

#[tokio::test]
async fn a_replacement_is_not_asked_while_a_start_waits() -> TestResult {
    let db = TestDb::new().await?;
    let (fake, clock, specs) = (Fake::default(), Clock::default(), FixedSpecs::busy());
    let (key, _) = with_catalogs(&db, &fake, &clock, &specs, "ct7").await?;
    one_slot(&db).await?;
    let exec = executor_with(&db, &fake, &clock, Policy::default(), &specs);
    // One start has the slot and another waits for it.
    let holder = compute(&db, "ct8", true).await?;
    pass_over(&exec, &clock, holder, 0).await?;
    let waiting = compute(&db, "ct9", true).await?;
    pass_over(&exec, &clock, waiting, 0).await?;
    assert_eq!(
        entry(&db, waiting).await?.0.map(|e| e.0).as_deref(),
        Some("queued")
    );

    specs.idle.store(true, Ordering::SeqCst);
    specs.declare(&["main", "samples", "sales"]).await;
    for _ in 0..3 {
        pass_over(&exec, &clock, key, 11).await?;
        assert_eq!(entry(&db, key).await?.0, None);
    }
    assert_eq!(one(&members(&db, key).await?)?.1, "running");

    // Neither is wanted any more: the replacement goes on.
    for other in [waiting, holder] {
        start::ask_stop(&db.store, &other, &CLEAR).await?;
        pass_over(&exec, &clock, other, 0).await?;
    }
    for _ in 0..8 {
        pass_over(&exec, &clock, key, 11).await?;
        for new in members(&db, key)
            .await?
            .iter()
            .filter(|m| m.1 == "starting")
        {
            fake.set(new.0, ObservedState::Running).await;
        }
    }
    assert_eq!(
        member_causes(&db, key).await?,
        ["start", "platform_replace"]
    );
    Ok(())
}

/// The slot is asked with the replacement: computes that all lack one catalog do not fill the queue.
#[tokio::test]
async fn one_new_catalog_queues_one_replacement_at_a_time() -> TestResult {
    let db = TestDb::new().await?;
    let (fake, clock, specs) = (Fake::default(), Clock::default(), FixedSpecs::busy());
    let mut keys = Vec::new();
    for label in ["ct11", "ct12", "ct13"] {
        keys.push(with_catalogs(&db, &fake, &clock, &specs, label).await?.0);
    }
    one_slot(&db).await?;
    specs.idle.store(true, Ordering::SeqCst);
    specs.declare(&["main", "samples", "sales"]).await;
    let exec = executor_with(&db, &fake, &clock, Policy::default(), &specs);
    // One pass of each: the first gets the slot, the second waits for it, the third asks nothing.
    pass_over(&exec, &clock, keys[0], 11).await?;
    for key in &keys[1..] {
        pass_over(&exec, &clock, *key, 0).await?;
    }
    let mut standings = Vec::new();
    for key in &keys {
        standings.push(entry(&db, *key).await?.0.map(|e| e.0));
    }
    let queued = standings
        .iter()
        .filter(|s| s.as_deref() == Some("queued"))
        .count();
    assert_eq!(slots_in_use(&db).await?, 1, "{standings:?}");
    assert_eq!(queued, 1, "{standings:?}");
    assert_eq!(
        standings.iter().filter(|s| s.is_none()).count(),
        1,
        "{standings:?}"
    );
    Ok(())
}

/// The object of a launch that is tried again may be the first try's, so the member keeps the names of the first.
#[tokio::test]
async fn a_launch_that_is_tried_again_keeps_the_catalogs_of_its_first_try() -> TestResult {
    let db = TestDb::new().await?;
    let (fake, clock, specs) = (Fake::default(), Clock::default(), FixedSpecs::busy());
    let key = compute(&db, "ct10", true).await?;
    specs.declare(&["main"]).await;
    fake.state.lock().await.create_error = Some(BackendError::Unavailable {
        reason: "no answer".into(),
    });
    let exec = executor_with(&db, &fake, &clock, Policy::default(), &specs);
    pass(&exec, &clock, key, 1).await?;
    pass(&exec, &clock, key, 1).await?;
    fake.state.lock().await.create_error = None;
    specs.declare(&["main", "sales"]).await;
    pass(&exec, &clock, key, 11).await?;
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    let kept: Vec<(Uuid, Option<Vec<String>>)> =
        sqlx::query_as("SELECT id, declared_catalogs FROM compute_members WHERE compute_id = $1")
            .bind(key.compute_id)
            .fetch_all(&mut *tx)
            .await?;
    tx.commit().await?;
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(kept[0].1.as_deref(), Some(&["main".to_owned()][..]));
    Ok(())
}

#[tokio::test]
async fn work_that_begins_while_a_replacement_waits_for_its_slot_puts_it_off() -> TestResult {
    let db = TestDb::new().await?;
    one_slot(&db).await?;
    let (fake, clock, specs) = (Fake::default(), Clock::default(), FixedSpecs::busy());
    let key = compute(&db, "ct5", true).await?;
    specs.declare(&["main", "samples"]).await;
    let exec = executor_with(&db, &fake, &clock, Policy::default(), &specs);
    pass_over(&exec, &clock, key, 1).await?;
    pass_over(&exec, &clock, key, 1).await?;
    let old = one(&members(&db, key).await?)?.0;
    fake.set(old, ObservedState::Running).await;
    pass_over(&exec, &clock, key, 1).await?;
    assert_eq!(slots_in_use(&db).await?, 0);

    // Another compute has the one slot when the replacement is asked for.
    let holder = compute(&db, "ct6", true).await?;
    pass_over(&exec, &clock, holder, 0).await?;
    specs.idle.store(true, Ordering::SeqCst);
    specs.declare(&["main", "samples", "sales"]).await;
    for secs in [11, 11, 11] {
        pass_over(&exec, &clock, key, secs).await?;
    }
    assert_eq!(entry(&db, key).await?.0, Some(("queued".to_owned(), 1)));
    assert_eq!(one(&members(&db, key).await?)?.1, "running");

    // Work begins on the member, then the slot is free: it is not drained, and it keeps no slot.
    specs.open.store(true, Ordering::SeqCst);
    start::ask_stop(&db.store, &holder, &CLEAR).await?;
    pass_over(&exec, &clock, holder, 0).await?;
    for secs in [0, 0, 11, 11] {
        pass_over(&exec, &clock, key, secs).await?;
        assert_eq!(one(&members(&db, key).await?)?.1, "running");
    }
    assert!(fake.state.lock().await.signals.is_empty());
    assert_eq!(slots_in_use(&db).await?, 0);

    // The work ends: the member is replaced.
    specs.open.store(false, Ordering::SeqCst);
    for _ in 0..8 {
        pass_over(&exec, &clock, key, 11).await?;
        for new in members(&db, key)
            .await?
            .iter()
            .filter(|m| m.1 == "starting")
        {
            fake.set(new.0, ObservedState::Running).await;
        }
    }
    assert_eq!(fake.state.lock().await.signals, vec![old]);
    assert_eq!(
        member_causes(&db, key).await?,
        ["start", "platform_replace"]
    );
    Ok(())
}

#[tokio::test]
async fn a_restart_whose_member_waits_out_third_ends_failed_though_the_pass_stops_the_compute()
-> TestResult {
    // Fable b3a6c1fb3, finding 1: the pass that plans `UserWaitLoop` also ends the person's restart; its stop
    // raises the generation, so the end goes first or it is refused and the next pass ends it `cancelled`.
    let db = TestDb::new().await?;
    let (fake, clock) = (Fake::default(), Clock::default());
    let key = compute(&db, "lu4d", true).await?;
    holding(&db, &clock, key, 50_000).await?;
    deletes_fail(&fake, true).await;
    let ask_restart = || async {
        let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
        sqlx::query("UPDATE compute_claims SET start_cause = 'restart' WHERE compute_id = $1")
            .bind(key.compute_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        TestResult::Ok(())
    };
    ask_restart().await?;
    let range = users(1)?;
    let exec = Executor {
        local_users: Some(&range),
        on_failure: |_| {},
        ..executor(&db, &fake, &clock, Policy::default())
    };
    // Two waits: insert, wait, time out at 120 s, the 1 s backoff, insert, wait, time out.
    pass(&exec, &clock, key, 1).await?;
    pass(&exec, &clock, key, 1).await?;
    pass(&exec, &clock, key, 121).await?;
    pass(&exec, &clock, key, 1).await?;
    pass(&exec, &clock, key, 1).await?;
    pass(&exec, &clock, key, 121).await?;
    // A person's `:restart` again: its operation is held and its member inserted at once; it waits out too.
    let op = hold_operation(&db, key, "compute.restart").await?;
    ask_restart().await?;
    pass(&exec, &clock, key, 1).await?;
    pass(&exec, &clock, key, 1).await?;
    pass(&exec, &clock, key, 121).await?;
    assert_eq!(operation_end(&db, key, op).await?.0, "pending");
    pass(&exec, &clock, key, 1).await?;
    assert_eq!(
        operation_end(&db, key, op).await?,
        (
            "failed".to_owned(),
            Some("KRISHIV_COMPUTE_START_FAILED".to_owned()),
            None
        )
    );
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    let row: (String, Option<String>) =
        sqlx::query_as("SELECT desired_state, stop_reason FROM computes WHERE id = $1")
            .bind(key.compute_id)
            .fetch_one(&mut *tx)
            .await?;
    tx.commit().await?;
    assert_eq!(row, ("stopped".into(), Some("CrashLoop".into())));
    Ok(())
}

/// One start at a time for the install.
async fn one_slot(db: &TestDb) -> TestResult {
    let mut admin = db.connect_admin().await?;
    // Pinned: the starts of the test do not move the limit.
    sqlx::query("UPDATE compute_admission SET slots = 1, slots_initial = 1, slots_max = 1")
        .execute(&mut admin)
        .await?;
    Ok(())
}

/// Starts `name` with a target of 30 s: its member runs `secs` after the backend accepted it, or with `None` ends by the
/// start timeout. The limit after it.
async fn limit_after(
    db: &TestDb,
    name: &str,
    secs: Option<i64>,
) -> Result<(i32, i32), Box<dyn Error>> {
    let key = compute(db, name, true).await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let exec = executor(db, &fake, &clock, Policy::default());
    pass_over(&exec, &clock, key, 1).await?;
    pass_over(&exec, &clock, key, 2).await?;
    let id = one(&members(db, key).await?)?.0;
    if secs.is_some() {
        fake.set(id, ObservedState::Running).await;
    }
    pass_over(&exec, &clock, key, secs.unwrap_or(121)).await?;
    let state = if secs.is_some() { "running" } else { "failed" };
    assert_eq!(one(&members(db, key).await?)?.1, state);
    let mut admin = db.connect_admin().await?;
    Ok(sqlx::query_as("SELECT slots, fast FROM compute_admission")
        .fetch_one(&mut admin)
        .await?)
}

/// Sets the limit and puts a compute beside the test's that holds a slot all the time.
async fn slots_with_one_taken(db: &TestDb, slots: i32) -> TestResult {
    let beside = compute(db, "beside", false).await?;
    let mut admin = db.connect_admin().await?;
    sqlx::query("UPDATE compute_admission SET slots = $1, slots_initial = $1")
        .bind(slots)
        .execute(&mut admin)
        .await?;
    sqlx::query(
        "INSERT INTO compute_start_queue (org_id, workspace_id, compute_id, class, state, deadline, org_served, \
                                          workspace_served, queued_at, admitted_at) \
         VALUES ($1, $2, $3, 2, 'admitted', now(), 0, 0, now(), now())",
    )
    .bind(beside.org_id)
    .bind(beside.workspace_id)
    .bind(beside.compute_id)
    .execute(&mut admin)
    .await?;
    Ok(())
}

#[tokio::test]
async fn a_start_that_reaches_running_moves_the_limit_by_how_long_the_backend_took() -> TestResult {
    let db = TestDb::new().await?;
    slots_with_one_taken(&db, 3).await?;
    // Two of three slots are in use at each: the third fast start adds one.
    assert_eq!(limit_after(&db, "f1", Some(5)).await?, (3, 1));
    assert_eq!(limit_after(&db, "f2", Some(5)).await?, (3, 2));
    assert_eq!(limit_after(&db, "f3", Some(5)).await?, (4, 0));
    // Slow ones: the first says nothing, another compute's halves the limit.
    assert_eq!(limit_after(&db, "s1", Some(45)).await?, (4, 0));
    assert_eq!(limit_after(&db, "s2", Some(45)).await?, (2, 0));
    Ok(())
}

#[tokio::test]
async fn starts_that_run_into_the_start_timeout_are_slow_ones() -> TestResult {
    let db = TestDb::new().await?;
    slots_with_one_taken(&db, 4).await?;
    assert_eq!(limit_after(&db, "t1", None).await?, (4, 0));
    assert_eq!(limit_after(&db, "t2", None).await?, (2, 0));
    Ok(())
}

/// The state and the turn of the compute's queue entry, and the turn its claim row keeps.
async fn entry(
    db: &TestDb,
    key: ComputeKey,
) -> Result<(Option<(String, i64)>, Option<i64>), Box<dyn Error>> {
    let mut admin = db.connect_admin().await?;
    let queued =
        sqlx::query_as("SELECT state, turn FROM compute_start_queue WHERE org_id = $2 AND workspace_id = $3 AND compute_id = $1")
            .bind(key.compute_id)
            .bind(key.org_id)
            .bind(key.workspace_id)
            .fetch_optional(&mut admin)
            .await?;
    let turn = sqlx::query_scalar("SELECT start_turn FROM compute_claims WHERE org_id = $2 AND workspace_id = $3 AND compute_id = $1")
        .bind(key.compute_id)
        .bind(key.org_id)
        .bind(key.workspace_id)
        .fetch_one(&mut admin)
        .await?;
    Ok((queued, turn))
}

#[tokio::test]
async fn a_start_waits_for_a_slot_and_the_pass_that_frees_it_makes_it_due() -> TestResult {
    let db = TestDb::new().await?;
    one_slot(&db).await?;
    let first = compute(&db, "q1", true).await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let exec = executor(&db, &fake, &clock, Policy::default());

    pass(&exec, &clock, first, 1).await?;
    let admitted = (Some(("admitted".to_owned(), 1)), Some(1));
    assert_eq!(entry(&db, first).await?, admitted);

    // The only slot is taken: no member, and no pass of it before its turn or the timer.
    let second = compute(&db, "q2", true).await?;
    pass(&exec, &clock, second, 0).await?;
    assert_eq!(members(&db, second).await?, vec![]);
    let queued = (Some(("queued".to_owned(), 1)), Some(1));
    assert_eq!(entry(&db, second).await?, queued);

    pass(&exec, &clock, first, 2).await?;
    let id = one(&members(&db, first).await?)?.0;
    assert_eq!(entry(&db, first).await?, admitted);
    fake.set(id, ObservedState::Running).await;
    pass(&exec, &clock, first, 2).await?;
    assert_eq!(one(&members(&db, first).await?)?.1, "running");
    assert_eq!(entry(&db, first).await?, (None, None));

    // The first got its slot at once, in one of its three passes; the second has none yet.
    let wait = "krishiv_platform_admission_wait_seconds";
    let counted = |n: u32| format!("{wait}_count{{class=\"restore\"}} {n}\n");
    let text = fake.metrics.render();
    assert!(text.contains(&counted(1)), "{text}");
    assert!(
        text.contains(&format!("{wait}_sum{{class=\"restore\"}} 0\n")),
        "{text}"
    );

    // Due at once: the clock has not moved.
    pass(&exec, &clock, second, 0).await?;
    assert_eq!(one(&members(&db, second).await?)?.1, "pending");
    assert_eq!(entry(&db, second).await?, admitted);
    let text = fake.metrics.render();
    assert!(text.contains(&counted(2)), "{text}");
    assert!(
        !text.contains(&format!("{wait}_sum{{class=\"restore\"}} 0\n")),
        "it waited: {text}"
    );
    Ok(())
}

#[tokio::test]
async fn a_start_that_fails_gives_its_slot_back() -> TestResult {
    let db = TestDb::new().await?;
    one_slot(&db).await?;
    let key = compute(&db, "q1", true).await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let exec = executor(&db, &fake, &clock, Policy::default());

    pass(&exec, &clock, key, 1).await?;
    fake.state.lock().await.create_error = Some(refused());
    pass(&exec, &clock, key, 2).await?;
    assert_eq!(one(&members(&db, key).await?)?.1, "failed");
    assert_eq!(entry(&db, key).await?, (None, None));

    let other = compute(&db, "q2", true).await?;
    pass(&exec, &clock, other, 0).await?;
    assert_eq!(one(&members(&db, other).await?)?.1, "pending");
    Ok(())
}

#[tokio::test]
async fn a_queued_start_that_is_stopped_leaves_the_queue_and_holds_back_no_one() -> TestResult {
    let db = TestDb::new().await?;
    let outside = Outside {
        plan: false,
        spending_cap: false,
        quota: false,
        org_certificate_issued: true,
        in_operations_workspace: false,
    };
    one_slot(&db).await?;
    let first = compute(&db, "q1", true).await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let exec = executor(&db, &fake, &clock, Policy::default());
    pass(&exec, &clock, first, 1).await?;

    let stopped = compute(&db, "q2", true).await?;
    pass(&exec, &clock, stopped, 0).await?;
    let third = compute(&db, "q3", true).await?;
    pass(&exec, &clock, third, 0).await?;
    assert_eq!(entry(&db, third).await?.0, Some(("queued".to_owned(), 1)));

    start::ask_stop(&db.store, &stopped, &outside).await?;
    pass(&exec, &clock, stopped, 0).await?;
    assert_eq!(entry(&db, stopped).await?, (None, None));

    // A stop of the member that holds the slot frees it, and the stopped compute is not in the third one's way.
    start::ask_stop(&db.store, &first, &outside).await?;
    pass(&exec, &clock, first, 0).await?;
    assert_eq!(one(&members(&db, first).await?)?.1, "stopped");
    // Due since the slot was freed, so before the first one's next pass.
    pass(&exec, &clock, third, 0).await?;
    assert_eq!(one(&members(&db, third).await?)?.1, "pending");
    Ok(())
}

const CLEAR: Outside = Outside {
    plan: false,
    spending_cap: false,
    quota: false,
    org_certificate_issued: true,
    in_operations_workspace: false,
};

/// `desired_state`, `stop_reason`, the asked cause.
async fn asked_intent(
    db: &TestDb,
    key: ComputeKey,
) -> Result<(String, Option<String>, Option<String>), Box<dyn Error>> {
    let mut admin = db.connect_admin().await?;
    Ok(sqlx::query_as(
        "SELECT c.desired_state, c.stop_reason, k.start_cause \
         FROM computes c JOIN compute_claims k ON k.org_id = c.org_id AND k.workspace_id = c.workspace_id AND k.compute_id = c.id WHERE c.org_id = $2 AND c.workspace_id = $3 AND c.id = $1",
    )
    .bind(key.compute_id)
    .bind(key.org_id)
    .bind(key.workspace_id)
    .fetch_one(&mut admin)
    .await?)
}

/// A `:start` of the stopped `key` with its operation, as the route writes them.
async fn start_with_operation(db: &TestDb, key: ComputeKey) -> Result<Uuid, Box<dyn Error>> {
    start::ask_start(
        &db.store,
        &key,
        AskedStart::Start,
        &CLEAR,
        &Admission::default(),
    )
    .await?;
    let op = hold_operation(db, key, "compute.start").await?;
    let mut admin = db.connect_admin().await?;
    sqlx::query(
        "UPDATE compute_claims SET operation_deadline = now() + interval '65 minutes' WHERE org_id = $2 AND workspace_id = $3 AND compute_id = $1",
    )
    .bind(key.compute_id)
    .bind(key.org_id)
    .bind(key.workspace_id)
    .execute(&mut admin)
    .await?;
    on_the_tests_clock(db, key).await?;
    Ok(op)
}

/// Moves the entry's times to the tests' [`Clock`], which is ahead of the database's that queued it.
async fn on_the_tests_clock(db: &TestDb, key: ComputeKey) -> TestResult {
    let mut admin = db.connect_admin().await?;
    sqlx::query(
        "UPDATE compute_start_queue SET deadline = deadline + interval '1 hour', \
             parked_until = parked_until + interval '1 hour' WHERE org_id = $2 AND workspace_id = $3 AND compute_id = $1",
    )
    .bind(key.compute_id)
    .bind(key.org_id)
    .bind(key.workspace_id)
    .execute(&mut admin)
    .await?;
    Ok(())
}

#[tokio::test]
async fn a_stopped_compute_runs_only_once_its_start_is_admitted() -> TestResult {
    let db = TestDb::new().await?;
    one_slot(&db).await?;
    let first = compute(&db, "q1", true).await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let exec = executor(&db, &fake, &clock, Policy::default());
    pass(&exec, &clock, first, 1).await?;

    let second = compute(&db, "q2", false).await?;
    assert_eq!(
        start::ask_start(
            &db.store,
            &second,
            AskedStart::Wake,
            &CLEAR,
            &Admission::default()
        )
        .await?,
        Asked::Queued { displaced: false }
    );
    on_the_tests_clock(&db, second).await?;
    pass_over(&exec, &clock, second, 0).await?;
    let waits = ("stopped".to_owned(), None, Some("wake".to_owned()));
    assert_eq!(asked_intent(&db, second).await?, waits);
    assert_eq!(entry(&db, second).await?.0, Some(("queued".to_owned(), 1)));
    assert_eq!(
        statements::waiting_for_start(&db.store, &second, &CLEAR).await?,
        Waiting::Queued
    );
    // Another request joins the entry.
    assert_eq!(
        start::ask_start(
            &db.store,
            &second,
            AskedStart::Statement,
            &CLEAR,
            &Admission::default()
        )
        .await?,
        Asked::Queued { displaced: false }
    );
    assert_eq!(entry(&db, second).await?.0, Some(("queued".to_owned(), 1)));

    start::ask_stop(&db.store, &first, &CLEAR).await?;
    pass_over(&exec, &clock, first, 0).await?;
    pass_over(&exec, &clock, second, 0).await?;
    assert_eq!(
        asked_intent(&db, second).await?,
        ("running".to_owned(), None, None)
    );
    assert_eq!(one(&members(&db, second).await?)?.1, "pending");
    assert_eq!(
        entry(&db, second).await?.0,
        Some(("admitted".to_owned(), 1))
    );
    Ok(())
}

#[tokio::test]
async fn a_start_past_its_deadline_ends_with_the_queue_timeout_and_the_compute_stays_stopped()
-> TestResult {
    let db = TestDb::new().await?;
    one_slot(&db).await?;
    let first = compute(&db, "q1", true).await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let exec = executor(&db, &fake, &clock, Policy::default());
    pass(&exec, &clock, first, 1).await?;

    let second = compute(&db, "q2", false).await?;
    let op = start_with_operation(&db, second).await?;
    say_queued(&db, second, op).await?;
    pass_over(&exec, &clock, second, 0).await?;
    assert_eq!(operation_end(&db, second, op).await?.0, "pending");

    pass_over(&exec, &clock, second, 301).await?;
    assert!(!says_queued(&db, second, op).await?, "it waits no more");
    let (state, class, _) = operation_end(&db, second, op).await?;
    assert_eq!(
        (state.as_str(), class.as_deref()),
        ("failed", Some("KRISHIV_COMPUTE_START_QUEUE_TIMEOUT"))
    );
    pass_over(&exec, &clock, second, 1).await?;
    assert_eq!(
        asked_intent(&db, second).await?,
        ("stopped".to_owned(), None, None)
    );
    assert_eq!(entry(&db, second).await?, (None, None));
    assert_eq!(members(&db, second).await?, vec![]);
    assert_eq!(
        statements::waiting_for_start(&db.store, &second, &CLEAR).await?,
        Waiting::Off(NotRun::QueueTimeout)
    );

    // The next start says nothing of the last one: a stop of it is a plain end.
    start::ask_start(
        &db.store,
        &second,
        AskedStart::Start,
        &CLEAR,
        &Admission::default(),
    )
    .await?;
    assert_eq!(
        statements::waiting_for_start(&db.store, &second, &CLEAR).await?,
        Waiting::Queued
    );
    start::ask_stop(&db.store, &second, &CLEAR).await?;
    assert_eq!(
        statements::waiting_for_start(&db.store, &second, &CLEAR).await?,
        Waiting::Off(NotRun::NoMember)
    );
    Ok(())
}

#[tokio::test]
async fn a_start_operation_ends_at_its_own_deadline_and_a_parked_wake_keeps_the_place() -> TestResult
{
    let db = TestDb::new().await?;
    one_slot(&db).await?;
    let first = compute(&db, "q1", true).await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let exec = executor(&db, &fake, &clock, Policy::default());
    pass(&exec, &clock, first, 1).await?;

    let second = compute(&db, "q2", false).await?;
    let op = start_with_operation(&db, second).await?;
    // The operation's and the entry's deadlines from the pass's clock, however long the setup took.
    let now_us = clock.now().as_microsecond();
    let mut admin = db.connect_admin().await?;
    sqlx::query(
        "UPDATE compute_claims SET operation_deadline = to_timestamp(($4::bigint + 300000000) / 1000000.0) \
         WHERE org_id = $2 AND workspace_id = $3 AND compute_id = $1",
    )
    .bind(second.compute_id)
    .bind(second.org_id)
    .bind(second.workspace_id)
    .bind(now_us)
    .execute(&mut admin)
    .await?;
    sqlx::query(
        "UPDATE compute_start_queue SET deadline = to_timestamp(($4::bigint + 300000000) / 1000000.0), \
                parked_until = to_timestamp(($4::bigint + 3600000000) / 1000000.0) \
         WHERE org_id = $2 AND workspace_id = $3 AND compute_id = $1",
    )
    .bind(second.compute_id)
    .bind(second.org_id)
    .bind(second.workspace_id)
    .bind(now_us)
    .execute(&mut admin)
    .await?;
    pass_over(&exec, &clock, second, 301).await?;
    assert_eq!(
        operation_end(&db, second, op).await?.1.as_deref(),
        Some("KRISHIV_COMPUTE_START_QUEUE_TIMEOUT")
    );
    assert_eq!(
        entry(&db, second).await?,
        (Some(("queued".to_owned(), 1)), Some(1))
    );
    assert_eq!(asked_intent(&db, second).await?.2.as_deref(), Some("start"));

    // No client comes back: at the end of the grace its pass takes the place out, and nothing starts.
    pass_over(&exec, &clock, second, 3_600).await?;
    assert_eq!(entry(&db, second).await?, (None, None));
    assert_eq!(
        asked_intent(&db, second).await?,
        ("stopped".to_owned(), None, None)
    );
    assert_eq!(members(&db, second).await?, vec![]);
    Ok(())
}

/// A person presses Start again before the pass of the compute has seen that the first start waited too long.
#[tokio::test]
async fn a_start_right_after_the_queue_timeout_is_queued_and_started() -> TestResult {
    let db = TestDb::new().await?;
    one_slot(&db).await?;
    let first = compute(&db, "q1", true).await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let exec = executor(&db, &fake, &clock, Policy::default());
    pass(&exec, &clock, first, 1).await?;
    pass(&exec, &clock, first, 2).await?;

    let second = compute(&db, "q2", false).await?;
    let late = start_with_operation(&db, second).await?;
    let mut admin = db.connect_admin().await?;
    sqlx::query(
        "UPDATE compute_start_queue SET deadline = now() - interval '1 second' WHERE org_id = $2 AND workspace_id = $3 AND compute_id = $1",
    )
    .bind(second.compute_id)
    .bind(second.org_id)
    .bind(second.workspace_id)
    .execute(&mut admin)
    .await?;
    let again = start_with_operation(&db, second).await?;
    assert_eq!(
        entry(&db, second).await?,
        (Some(("queued".to_owned(), 2)), Some(2))
    );

    fake.set(one(&members(&db, first).await?)?.0, ObservedState::Running)
        .await;
    pass_over(&exec, &clock, first, 2).await?;
    pass_over(&exec, &clock, second, 0).await?;
    assert_eq!(one(&members(&db, second).await?)?.1, "pending");
    let (state, class, _) = operation_end(&db, second, late).await?;
    assert_eq!(
        (state.as_str(), class.as_deref()),
        ("failed", Some("KRISHIV_COMPUTE_START_QUEUE_TIMEOUT"))
    );
    let (_, class, held) = operation_end(&db, second, again).await?;
    assert_eq!(
        (class, held),
        (None, Some(again)),
        "not ended for the old one"
    );
    Ok(())
}

#[tokio::test]
async fn a_displaced_start_ends_as_over_share_also_when_a_new_one_came_before_its_pass()
-> TestResult {
    let db = TestDb::new().await?;
    one_slot(&db).await?;
    let first = compute(&db, "q1", true).await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let exec = executor(&db, &fake, &clock, Policy::default());
    pass(&exec, &clock, first, 1).await?;

    let mut admin = db.connect_admin().await?;
    for (name, again) in [("q2", false), ("q3", true)] {
        let key = compute(&db, name, false).await?;
        let op = start_with_operation(&db, key).await?;
        sqlx::query("UPDATE compute_start_queue SET state = 'displaced' WHERE org_id = $2 AND workspace_id = $3 AND compute_id = $1")
            .bind(key.compute_id)
            .bind(key.org_id)
            .bind(key.workspace_id)
            .execute(&mut admin)
            .await?;
        if again {
            start::ask_start(
                &db.store,
                &key,
                AskedStart::Wake,
                &CLEAR,
                &Admission::default(),
            )
            .await?;
            assert_eq!(
                entry(&db, key).await?,
                (Some(("queued".to_owned(), 2)), Some(2))
            );
        } else {
            pass_over(&exec, &clock, key, 0).await?;
            assert_eq!(entry(&db, key).await?, (None, None));
            assert_eq!(
                asked_intent(&db, key).await?,
                ("stopped".to_owned(), None, None)
            );
            assert_eq!(
                statements::waiting_for_start(&db.store, &key, &CLEAR).await?,
                Waiting::Off(NotRun::QueueFull)
            );
        }
        let (state, class, _) = operation_end(&db, key, op).await?;
        assert_eq!(
            (state.as_str(), class.as_deref()),
            ("failed", Some("KRISHIV_COMPUTE_START_QUEUE_FULL")),
            "{name}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_stop_of_a_waiting_start_voids_it() -> TestResult {
    let db = TestDb::new().await?;
    one_slot(&db).await?;
    let first = compute(&db, "q1", true).await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let exec = executor(&db, &fake, &clock, Policy::default());
    pass(&exec, &clock, first, 1).await?;

    let second = compute(&db, "q2", false).await?;
    start::ask_start(
        &db.store,
        &second,
        AskedStart::Start,
        &CLEAR,
        &Admission::default(),
    )
    .await?;
    start::ask_stop(&db.store, &second, &CLEAR).await?;
    let spec = ("stopped".to_owned(), Some("Spec".to_owned()), None);
    assert_eq!(asked_intent(&db, second).await?, spec);
    pass_over(&exec, &clock, second, 0).await?;
    assert_eq!(entry(&db, second).await?, (None, None));
    assert_eq!(asked_intent(&db, second).await?, spec);
    Ok(())
}

async fn member_causes(db: &TestDb, key: ComputeKey) -> Result<Vec<String>, Box<dyn Error>> {
    let mut admin = db.connect_admin().await?;
    Ok(sqlx::query_scalar(
        "SELECT start_cause FROM compute_members WHERE org_id = $2 AND workspace_id = $3 AND compute_id = $1 ORDER BY created_at, id",
    )
    .bind(key.compute_id)
    .bind(key.org_id)
    .bind(key.workspace_id)
    .fetch_all(&mut admin)
    .await?)
}

/// The slots in use, over every compute.
async fn slots_in_use(db: &TestDb) -> Result<i64, Box<dyn Error>> {
    let mut admin = db.connect_admin().await?;
    Ok(
        sqlx::query_scalar("SELECT count(*) FROM compute_start_queue WHERE state = 'admitted'")
            .fetch_one(&mut admin)
            .await?,
    )
}

#[tokio::test]
async fn a_crash_restart_queued_past_the_recent_window_stays_a_crash_restart() -> TestResult {
    let db = TestDb::new().await?;
    one_slot(&db).await?;
    let key = compute(&db, "q1", true).await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let exec = executor(&db, &fake, &clock, Policy::default());
    pass(&exec, &clock, key, 1).await?;
    pass(&exec, &clock, key, 2).await?;
    let first = one(&members(&db, key).await?)?.0;
    fake.set(first, ObservedState::Running).await;
    pass(&exec, &clock, key, 2).await?;

    // Another compute takes the slot and keeps it.
    let holder = compute(&db, "q2", true).await?;
    pass(&exec, &clock, holder, 0).await?;
    fake.set(first, ObservedState::Exited { code: Some(137) })
        .await;
    for secs in [11, 2, 11] {
        pass_over(&exec, &clock, key, secs).await?;
    }
    assert_eq!(entry(&db, key).await?.0, Some(("queued".to_owned(), 1)));
    assert_eq!(member_causes(&db, key).await?, ["start"]);

    start::ask_stop(&db.store, &holder, &CLEAR).await?;
    pass_over(&exec, &clock, holder, 0).await?;
    // Its turn comes only after the crash has left the window the causes are read from.
    pass_over(&exec, &clock, key, 11 * 60).await?;
    assert_eq!(member_causes(&db, key).await?, ["start", "crash_restart"]);
    Ok(())
}

#[tokio::test]
async fn a_replacement_waits_for_its_slot_while_the_old_member_serves() -> TestResult {
    let db = TestDb::new().await?;
    one_slot(&db).await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let exec = executor(&db, &fake, &clock, Policy::default());
    let mut old = Vec::new();
    let keys = [
        compute(&db, "q1", true).await?,
        compute(&db, "q2", true).await?,
    ];
    for key in keys {
        pass_over(&exec, &clock, key, 1).await?;
        pass_over(&exec, &clock, key, 1).await?;
        let id = one(&members(&db, key).await?)?.0;
        fake.set(id, ObservedState::Running).await;
        pass_over(&exec, &clock, key, 1).await?;
        assert_eq!(one(&members(&db, key).await?)?.1, "running");
        old.push(id);
    }
    assert_eq!(slots_in_use(&db).await?, 0);

    // Another compute has the one slot: neither a restart nor a resize stops its member.
    let holder = compute(&db, "q3", true).await?;
    pass_over(&exec, &clock, holder, 0).await?;
    let mut tx = db
        .store
        .workspace(keys[0].org_id, keys[0].workspace_id)
        .await?;
    start::ask_restart_in(&mut tx, &keys[0], &CLEAR).await?;
    tx.commit().await?;
    start::ask_resize(&db.store, &keys[1], "large", &CLEAR).await?;
    for key in keys {
        for secs in [11, 11] {
            pass_over(&exec, &clock, key, secs).await?;
        }
        assert_eq!(entry(&db, key).await?.0, Some(("queued".to_owned(), 1)));
        assert_eq!(one(&members(&db, key).await?)?.1, "running");
    }
    assert!(fake.state.lock().await.signals.is_empty());

    // A stop gives the place in the queue back.
    start::ask_stop(&db.store, &keys[1], &CLEAR).await?;
    pass_over(&exec, &clock, keys[1], 0).await?;
    assert_eq!(entry(&db, keys[1]).await?.0, None);

    // The slot is free: the restart takes it, keeps it during the drain, and its new member starts with it.
    start::ask_stop(&db.store, &holder, &CLEAR).await?;
    pass_over(&exec, &clock, holder, 0).await?;
    pass_over(&exec, &clock, keys[0], 0).await?;
    assert_eq!(slots_in_use(&db).await?, 1);
    assert_eq!(one(&members(&db, keys[0]).await?)?.1, "running");
    pass_over(&exec, &clock, keys[0], 0).await?;
    assert_eq!(one(&members(&db, keys[0]).await?)?.1, "draining");
    assert_eq!(slots_in_use(&db).await?, 1);
    for secs in [11, 2] {
        pass_over(&exec, &clock, keys[0], secs).await?;
        assert_eq!(slots_in_use(&db).await?, 1);
    }
    let rows = members(&db, keys[0]).await?;
    let causes: Vec<(&str, &str)> = rows.iter().map(|m| (m.1.as_str(), m.3.as_str())).collect();
    assert_eq!(causes, [("stopped", "start"), ("pending", "restart")]);
    pass_over(&exec, &clock, keys[0], 1).await?;
    fake.set(rows[1].0, ObservedState::Running).await;
    pass_over(&exec, &clock, keys[0], 1).await?;
    assert_eq!(members(&db, keys[0]).await?[1].1, "running");
    assert_eq!(entry(&db, keys[0]).await?, (None, None));
    Ok(())
}

#[tokio::test]
async fn a_queued_start_that_is_deleted_leaves_the_queue() -> TestResult {
    let db = TestDb::new().await?;
    one_slot(&db).await?;
    let first = compute(&db, "q1", true).await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let exec = executor(&db, &fake, &clock, Policy::default());
    pass(&exec, &clock, first, 1).await?;
    let second = compute(&db, "q2", false).await?;
    start::ask_start(
        &db.store,
        &second,
        AskedStart::Start,
        &CLEAR,
        &Admission::default(),
    )
    .await?;
    let mut admin = db.connect_admin().await?;
    sqlx::query("UPDATE computes SET deleted_at = now(), start_refusal = 'deleted' WHERE org_id = $2 AND workspace_id = $3 AND id = $1")
        .bind(second.compute_id)
        .bind(second.org_id)
        .bind(second.workspace_id)
        .execute(&mut admin)
        .await?;
    pass_over(&exec, &clock, second, 0).await?;
    assert_eq!(entry(&db, second).await?, (None, None));
    assert_eq!(members(&db, second).await?, vec![]);
    Ok(())
}

#[tokio::test]
async fn a_start_that_times_out_gives_its_slot_back() -> TestResult {
    let db = TestDb::new().await?;
    one_slot(&db).await?;
    let key = compute(&db, "q1", true).await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let exec = executor(&db, &fake, &clock, Policy::default());
    pass(&exec, &clock, key, 1).await?;
    pass(&exec, &clock, key, 2).await?;
    assert_eq!(slots_in_use(&db).await?, 1);
    pass(&exec, &clock, key, 121).await?;
    assert_eq!(
        one(&members(&db, key).await?)?.2.as_deref(),
        Some("start_timeout")
    );
    assert_eq!(entry(&db, key).await?, (None, None));
    Ok(())
}

/// The replica died after the commit that admitted its compute: the claim lapses, and another replica ends the start.
#[tokio::test]
async fn a_pass_that_dies_after_the_admission_leaks_no_slot() -> TestResult {
    let db = TestDb::new().await?;
    one_slot(&db).await?;
    let key = compute(&db, "q1", true).await?;
    let clock = Clock::default();
    let claim = claims::claim(&db.store, Uuid::new_v4(), clock.now(), claims::LEASE)
        .await?
        .ok_or("the compute is due")?;
    let mut f = claims::fence(&db.store, &claim, clock.now(), claims::LEASE)
        .await?
        .ok_or("the claim is held")?;
    assert!(f.take_slot(StartCause::Start, clock.now()).await?);
    f.commit().await?;
    assert_eq!(slots_in_use(&db).await?, 1);

    let fake = Fake::default();
    let exec = executor(&db, &fake, &clock, Policy::default());
    assert_eq!(exec.run().await?, Outcome::Idle, "the dead replica's lease");
    pass(&exec, &clock, key, claims::LEASE.as_secs() + 1).await?;
    assert_eq!(
        slots_in_use(&db).await?,
        1,
        "the same slot, not a second one"
    );
    pass(&exec, &clock, key, 2).await?;
    fake.set(one(&members(&db, key).await?)?.0, ObservedState::Running)
        .await;
    pass(&exec, &clock, key, 2).await?;
    assert_eq!(slots_in_use(&db).await?, 0);
    Ok(())
}

/// The process died after the commit that freed the slot and before it made the next compute due: the timer finds it.
#[tokio::test]
async fn a_freed_slot_that_no_one_was_told_of_is_taken_within_the_timer() -> TestResult {
    let db = TestDb::new().await?;
    one_slot(&db).await?;
    let first = compute(&db, "q1", true).await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let exec = executor(&db, &fake, &clock, Policy::default());
    pass(&exec, &clock, first, 1).await?;
    pass(&exec, &clock, first, 2).await?;
    let second = compute(&db, "q2", true).await?;
    pass_over(&exec, &clock, second, 0).await?;

    let mut admin = db.connect_admin().await?;
    sqlx::query(
        "REVOKE EXECUTE ON FUNCTION compute_start_next(timestamptz) FROM krishiv_platform_xorg",
    )
    .execute(&mut admin)
    .await?;
    fake.set(one(&members(&db, first).await?)?.0, ObservedState::Running)
        .await;
    clock.advance(2);
    assert!(exec.run().await.is_err(), "it ended before the next step");
    assert_eq!(slots_in_use(&db).await?, 0, "the slot is free");
    sqlx::query(
        "GRANT EXECUTE ON FUNCTION compute_start_next(timestamptz) TO krishiv_platform_xorg",
    )
    .execute(&mut admin)
    .await?;

    let after = executor(&db, &fake, &clock, Policy::default());
    assert_eq!(after.run().await?, Outcome::Idle, "no one was told");
    pass_over(&after, &clock, second, claims::TIMER.as_secs()).await?;
    assert_eq!(one(&members(&db, second).await?)?.1, "pending");
    Ok(())
}

/// The queue is in the database: a program that starts anew goes on with it where the last one was.
#[tokio::test]
async fn queued_starts_go_on_in_their_order_after_a_restart() -> TestResult {
    let db = TestDb::new().await?;
    one_slot(&db).await?;
    let mut queued = Vec::new();
    for n in 0..12 {
        let key = compute(&db, &format!("o{n}"), false).await?;
        start::ask_start(
            &db.store,
            &key,
            AskedStart::Start,
            &CLEAR,
            &Admission::default(),
        )
        .await?;
        queued.push(key.compute_id);
    }
    let mut admin = db.connect_admin().await?;
    // Past the tests' clock, however long the queue takes.
    sqlx::query("UPDATE compute_start_queue SET deadline = deadline + interval '1 day'")
        .execute(&mut admin)
        .await?;
    let fake = Fake::default();
    let clock = Clock::default();
    let mut exec = executor(&db, &fake, &clock, Policy::default());
    let mut order: Vec<Uuid> = Vec::new();
    for _ in 0..1_000 {
        let idle = exec.run().await? == Outcome::Idle;
        assert!(slots_in_use(&db).await? <= 1);
        let started: Vec<(Uuid, Uuid, String)> = sqlx::query_as(
            "SELECT compute_id, id, state FROM compute_members ORDER BY created_at, id",
        )
        .fetch_all(&mut admin)
        .await?;
        for (compute, member, state) in started {
            if !order.contains(&compute) {
                order.push(compute);
                if order.len().is_multiple_of(4) {
                    exec = executor(&db, &fake, &clock, Policy::default());
                }
            }
            if state == "starting" {
                fake.set(member, ObservedState::Running).await;
            }
        }
        if order.len() == queued.len() {
            break;
        }
        if idle {
            clock.advance(1);
        }
    }
    assert_eq!(order, queued);
    Ok(())
}

#[tokio::test]
async fn three_replicas_never_start_more_computes_at_once_than_the_slots() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    // Pinned: the starts of the test do not raise the limit.
    sqlx::query("UPDATE compute_admission SET slots_max = 4")
        .execute(&mut admin)
        .await?;
    let mut keys = Vec::new();
    for n in 0..40 {
        keys.push(compute(&db, &format!("r{n}"), true).await?);
    }
    let fake = Fake::default();
    let clock = Clock::default();
    let (a, b, c) = (
        executor(&db, &fake, &clock, Policy::default()),
        executor(&db, &fake, &clock, Policy::default()),
        executor(&db, &fake, &clock, Policy::default()),
    );
    for _ in 0..400 {
        for _ in 0..4 {
            let (x, y, z) = tokio::join!(a.run(), b.run(), c.run());
            x?;
            y?;
            z?;
            let starting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM compute_members WHERE state IN ('pending', 'queued', 'starting')",
            )
            .fetch_one(&mut admin)
            .await?;
            assert!(starting <= 4, "{starting} computes start at once");
            assert!(slots_in_use(&db).await? <= 4);
        }
        let started: Vec<Uuid> =
            sqlx::query_scalar("SELECT id FROM compute_members WHERE state = 'starting'")
                .fetch_all(&mut admin)
                .await?;
        for id in started {
            fake.set(id, ObservedState::Running).await;
        }
        let running: i64 =
            sqlx::query_scalar("SELECT count(*) FROM compute_members WHERE state = 'running'")
                .fetch_one(&mut admin)
                .await?;
        if running == 40 {
            assert_eq!(slots_in_use(&db).await?, 0);
            return Ok(());
        }
        clock.advance(1);
    }
    Err("the 40 computes did not all start".into())
}

/// A request attaches to the entry after a pass found it dead: the write that would remove it decides again.
#[tokio::test]
async fn a_request_that_attaches_after_a_turn_was_found_dead_keeps_the_entry() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "q1", false).await?;
    start::ask_start(
        &db.store,
        &key,
        AskedStart::Start,
        &CLEAR,
        &Admission::default(),
    )
    .await?;
    let late = Timestamp::now().checked_add(SignedDuration::from_secs(400))?;
    let lease = SignedDuration::from_secs(60);
    let claim = claims::claim(&db.store, Uuid::now_v7(), late, lease)
        .await?
        .ok_or("nothing due")?;
    assert_eq!(claim.key, key);

    let mut admin = db.connect_admin().await?;
    for (wait, ended) in [("1 hour", false), ("1 minute", true)] {
        sqlx::query(
            "UPDATE compute_start_queue SET state = 'queued', admitted_at = NULL, deadline = now() + $2::interval \
             WHERE org_id = $3 AND workspace_id = $4 AND compute_id = $1",
        )
        .bind(key.compute_id)
        .bind(wait)
        .bind(key.org_id)
        .bind(key.workspace_id)
        .execute(&mut admin)
        .await?;
        let mut f = claims::fence(&db.store, &claim, late, lease)
            .await?
            .ok_or("the claim is lost")?;
        assert_eq!(f.end_turn(EndedAs::Timeout, 1, late).await?, ended);
        // Kept, it got the free slot here, so its wait is counted here.
        let class = f.waited(late).await?.map(|(class, _)| class);
        assert_eq!(class, (!ended).then_some("interactive"));
        f.commit().await?;
        let (queued, turn) = entry(&db, key).await?;
        assert_eq!((queued.is_none(), turn.is_none()), (ended, ended));
        assert_eq!(asked_intent(&db, key).await?.2.is_none(), ended);
    }
    Ok(())
}

/// Starts that displace others, wakes, stops and the passes of two replicas on the same computes at once: no
/// transaction is aborted, so the lock order holds on every path.
#[tokio::test]
async fn starts_wakes_stops_and_passes_at_once_abort_no_transaction() -> TestResult {
    // A displacement's wake runs after the commit and only logs its failure: the log is the test's evidence.
    let wake_failures = Arc::new(AtomicUsize::new(0));
    let _logs = tracing::subscriber::set_default(
        tracing_subscriber::registry().with(StartWarnings(wake_failures.clone())),
    );
    let db = TestDb::new().await?;
    one_slot(&db).await?;
    let mut keys = Vec::new();
    for n in 0..8 {
        keys.push(compute(&db, &format!("x{n}"), false).await?);
    }
    let fake = Fake::default();
    let clock = Clock::default();
    let (a, b) = (
        executor(&db, &fake, &clock, Policy::default()),
        executor(&db, &fake, &clock, Policy::default()),
    );
    let settings = Admission {
        queue_max: 3,
        ..Admission::default()
    };
    let asks = async |asked: AskedStart, step: usize| -> Result<usize, Box<dyn Error>> {
        let mut displaced = 0;
        for round in 0..250 {
            let key = &keys[(round * step) % keys.len()];
            match start::ask_start(&db.store, key, asked, &CLEAR, &settings).await {
                Ok(Asked::Queued { displaced: true }) => displaced += 1,
                Ok(_) | Err(start::AskError::Refused(_) | start::AskError::Full(_)) => {}
                Err(e) => return Err(format!("{asked:?}, round {round}: {e:?}").into()),
            }
        }
        Ok(displaced)
    };
    let stops = async {
        for round in 0..250 {
            start::ask_stop(&db.store, &keys[(round * 7 + 4) % keys.len()], &CLEAR)
                .await
                .map_err(|e| format!("stop, round {round}: {e:?}"))?;
        }
        Ok::<_, Box<dyn Error>>(())
    };
    let passes = async {
        let mut admin = db.connect_admin().await?;
        for _ in 0..250 {
            clock.advance(1);
            let (x, y) = tokio::join!(a.run(), b.run());
            x?;
            y?;
            let starting: Vec<Uuid> =
                sqlx::query_scalar("SELECT id FROM compute_members WHERE state = 'starting'")
                    .fetch_all(&mut admin)
                    .await?;
            for id in starting {
                fake.set(id, ObservedState::Running).await;
            }
            assert!(slots_in_use(&db).await? <= 1);
        }
        Ok::<_, Box<dyn Error>>(())
    };
    let (started, woken, stopped, passed) = tokio::join!(
        asks(AskedStart::Start, 3),
        asks(AskedStart::Wake, 5),
        stops,
        passes
    );
    stopped?;
    passed?;
    assert!(started? + woken? > 0, "no start displaced another");
    assert_eq!(
        wake_failures.load(Ordering::SeqCst),
        0,
        "a displaced start's wake failed after its commit"
    );
    Ok(())
}

/// Counts the warnings of the start module: its only one is a displaced start's failed wake.
struct StartWarnings(Arc<AtomicUsize>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for StartWarnings {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        let meta = event.metadata();
        if *meta.level() == tracing::Level::WARN
            && meta.target() == "krishiv_platform_computes::start"
        {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
}
