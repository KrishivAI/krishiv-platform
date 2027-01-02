// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The manager: takes the requests, starts the sandboxes it was asked for, and looks after all of them in a loop.
//!
//! The row is the truth. A change is made under a claim (`store.rs`), and nothing here waits for a backend or an
//! agent with a transaction open. What only this process knows is the start's secrets: a start that its manager does
//! not finish has failed, and the loop of any manager says so.

mod backends;
mod counts;
mod look;
mod output;
mod results;
mod revocations;
mod start;
mod sweep;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::sandboxes::{
    ComputeRoute, CreateSandbox, HomePath, InputFile, LEASE, MAX_FILE_COUNT, MAX_FILES, MAX_RESULT,
    MAX_RESULT_COUNT, MAX_RESULTS, MAX_SECRET_FILE_COUNT, MAX_SECRET_FILES, MAX_SOURCE_HOSTS,
    RequestedBy, SandboxFuture, SandboxKey, SandboxService, SandboxView, StopReason,
};
use krishiv_platform_api::{store_cause, store_error};
use krishiv_platform_sandbox_backend::{
    BootstrapCredential, Egress, Image, InCellEndpoint, IngressRole, InstallId, IpRange, Policy,
    Profile, SandboxSpec,
};
use krishiv_platform_store::Store;
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_types::clock::Clock;
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ComputeId, ErrorCode, FieldProblem, Secret};
use krishiv_sandbox_protocol::{FileName, IdentityFile, Sensitive};
use serde_json::Value;
use tokio::task::JoinSet;
use tokio::time::MissedTickBehavior;
use uuid::Uuid;

use crate::backend::AnyBackend;
use crate::credential::ControlKey;
use crate::network;
use crate::row::{Row, STOPPED};
use crate::seams::{
    Agents, Identities, IdentityError, IdentityFiles, Results, Settings, WorkspaceSettings,
};
use crate::store::{self, Changed, Inserted, NewRow};
use backends::Seen;
use output::Shipped;
use revocations::{Position, Renewals};

/// The longest a session lives, and a task without a deadline.
pub const DAY_LIMIT: Duration = Duration::from_secs(24 * 60 * 60);
/// The longest a task's deadline may be; a longer one is cut to it.
pub const TASK_LIMIT: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// The identity files an ingest may have; none of them opens anything. Only the names are checked here: that its
/// `endpoints.json` lists no endpoint is up to what makes the files ([`Identities::files`]).
const INGEST_FILES: [&str; 2] = ["trust.pem", "endpoints.json"];

/// How often the loop looks for sandboxes that are due.
const TICK: Duration = Duration::from_secs(1);
/// How often each backend is asked for sandboxes without a row.
const SWEEP_EVERY: Duration = Duration::from_secs(60);
/// The most sandboxes one manager looks at at once.
const PASSES: usize = 16;

/// What an install sets.
#[derive(Debug, Clone)]
pub struct Config {
    /// The install: the label of its sandboxes.
    pub install: InstallId,
    /// Which backends are good enough.
    pub policy: Policy,
    /// The address ranges no sandbox reaches through an open network.
    pub private_ranges: Vec<IpRange>,
    /// What a sandbox reaches inside the cell.
    pub endpoints: Vec<InCellEndpoint>,
    /// What a Git operation reaches inside the cell.
    pub git_endpoints: Vec<InCellEndpoint>,
    /// The image of a backend that runs images, for a workspace that has set none.
    pub default_image: Option<Image>,
}

impl Config {
    /// The in-cell endpoint of `route`. A task that would not find its compute is refused, not started.
    fn route(&self, route: ComputeRoute) -> Result<InCellEndpoint, ApiError> {
        let name = route.endpoint();
        self.endpoints
            .iter()
            .find(|endpoint| endpoint.name == name)
            .cloned()
            .ok_or_else(|| {
                invalid(
                    "requested_by.routes",
                    format!("this install has no {name} endpoint for sandboxes"),
                )
            })
    }
}

/// What a manager is made of.
#[derive(Debug)]
pub struct Parts {
    /// The database.
    pub store: Store,
    /// The backends, the preferred one first.
    pub backends: Vec<Arc<dyn AnyBackend>>,
    /// The agents.
    pub agents: Arc<dyn Agents>,
    /// The identity files.
    pub identities: Arc<dyn Identities>,
    /// The workspaces' settings.
    pub settings: Arc<dyn Settings>,
    /// Where the files and the output of tasks are kept. Without one they are not, and the log says so of files.
    pub results: Option<Arc<dyn Results>>,
    /// The time.
    pub clock: Arc<dyn Clock>,
    /// The process's metrics.
    pub metrics: Arc<Metrics>,
    /// The install's key for control credentials.
    pub control_key: ControlKey,
    /// The key's id, which each row records.
    pub control_key_id: Uuid,
    /// What the install sets.
    pub config: Config,
}

/// The sandbox manager. A clone is the same manager.
#[derive(Debug, Clone)]
pub struct Manager(Arc<Inner>);

#[derive(Debug)]
struct Inner {
    parts: Parts,
    id: Uuid,
    since: Timestamp,
    renewals: Renewals,
    position: Position,
    shipped: Shipped,
    seen: Seen,
}

/// What only the request has and the start needs.
struct Work {
    spec: SandboxSpec,
    /// The request's image or the workspace's; the chosen backend's own without one.
    image: Option<Image>,
    settings: WorkspaceSettings,
    secret_files: Vec<IdentityFile>,
    files: BTreeMap<HomePath, InputFile>,
}

impl Manager {
    /// A manager. It does nothing for sandboxes that exist until [`run`](Self::run).
    #[must_use]
    pub fn new(parts: Parts) -> Self {
        let since = parts.clock.now();
        Self(Arc::new(Inner {
            parts,
            id: Uuid::now_v7(),
            since,
            renewals: Renewals::default(),
            position: Position::default(),
            shipped: Shipped::default(),
            seen: Seen::default(),
        }))
    }

    /// Looks after the sandboxes until `shutdown` resolves. The sandboxes live on then, and the next manager finds
    /// them by their rows.
    pub async fn run(&self, shutdown: impl Future<Output = ()>) {
        tokio::pin!(shutdown);
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut sweep = tokio::time::interval(SWEEP_EVERY);
        sweep.set_missed_tick_behavior(MissedTickBehavior::Delay);
        // Dropped at the end, which stops what is in them: a claim then lapses by itself.
        let mut looks = JoinSet::new();
        let mut sweeps = JoinSet::new();
        let mut revoking = JoinSet::new();
        loop {
            tokio::select! {
                () = &mut shutdown => return,
                Some(done) = looks.join_next() => ended_well(done),
                Some(done) = sweeps.join_next() => ended_well(done),
                Some(done) = revoking.join_next() => ended_well(done),
                _ = tick.tick() => {
                    if revoking.is_empty() {
                        let inner = Arc::clone(&self.0);
                        revoking.spawn(async move {
                            if let Err(error) = inner.revocations().await {
                                tracing::warn!(cause = %store_cause(&error), "the events that take rights away were not all acted on");
                            }
                        });
                    }
                    self.claim_due(&mut looks).await;
                }
                _ = sweep.tick() => {
                    if sweeps.is_empty() {
                        let inner = Arc::clone(&self.0);
                        sweeps.spawn(async move {
                            inner.sweep().await;
                        });
                    }
                }
            }
        }
    }

    async fn claim_due(&self, looks: &mut JoinSet<()>) {
        while looks.len() < PASSES {
            let inner = Arc::clone(&self.0);
            match store::claim(&inner.parts.store, inner.id, inner.now()).await {
                Ok(Some(claim)) => {
                    looks.spawn(async move {
                        if let Err(error) = inner.look(&claim).await {
                            tracing::warn!(sandbox_id = %claim.key.id, cause = %store_cause(&error), "a look at a sandbox failed");
                        }
                    });
                }
                Ok(None) => return,
                Err(error) => {
                    tracing::warn!(cause = %store_cause(&error), "no sandbox can be claimed");
                    return;
                }
            }
        }
    }

    async fn take_request(&self, request: CreateSandbox) -> Result<SandboxView, ApiError> {
        let inner = &self.0;
        check(&request)?;
        let settings = inner
            .parts
            .settings
            .workspace(request.org, request.workspace, &request.requested_by)
            .await
            .map_err(|e| {
                ApiError::new(
                    ErrorCode::Unavailable,
                    "the settings of the workspace cannot be read now",
                )
                .with_cause(e.0)
            })?;
        let now = inner.now();
        let egress = match network::egress(
            &settings.network,
            &inner.parts.config.private_ranges,
            &settings.package_hosts,
            &request.requested_by,
        ) {
            Ok(egress) => egress,
            Err(refused) => {
                // A repeated request gets its sandbox, whatever the workspace has set since.
                if let Some(view) = inner.known(&request).await? {
                    return Ok(view);
                }
                let field = match request.requested_by {
                    RequestedBy::Ingest { .. } => "requested_by.hosts",
                    _ => "requested_by.host",
                };
                return Err(invalid(
                    field,
                    format!(
                        "the workspace's network does not allow {}:{}",
                        refused.host, refused.port
                    ),
                ));
            }
        };
        let (spec, deadline) = match inner.spec(&request, &settings, egress, now) {
            Ok(made) => made,
            Err(refused) => {
                // Here too: the install may have lost an endpoint since.
                return inner.known(&request).await?.ok_or(refused);
            }
        };
        let idle_limit_s = spec
            .idle_limit
            .map(|limit| i32::try_from(limit.as_secs()).unwrap_or(i32::MAX));
        let policy = Value::Object(network::record(&spec.egress, &spec.in_cell_endpoints));
        let new = NewRow {
            request: &request,
            network_policy: &policy,
            idle_limit_s,
            hard_limit_at: spec.hard_limit_at,
            deadline,
            lease_until: after(now, LEASE),
            manager: inner.id,
        };
        match store::insert(&inner.parts.store, &new, now)
            .await
            .map_err(store_error)?
        {
            Inserted::New(claim, row) => {
                let work = Work {
                    spec,
                    image: request.image.or_else(|| settings.image.clone()),
                    settings,
                    secret_files: request
                        .secret_files
                        .into_iter()
                        .map(|(name, secret)| IdentityFile {
                            name,
                            content: Sensitive::new(secret.expose().to_owned()),
                        })
                        .collect(),
                    files: request.files,
                };
                let starter = Arc::clone(inner);
                tokio::spawn(async move {
                    if let Err(error) = starter.start(&claim, work).await {
                        // Its claim lapses, and the loop says that the start failed.
                        tracing::warn!(sandbox_id = %claim.key.id, cause = %store_cause(&error), "a start was not recorded");
                    }
                });
                Ok(row.view())
            }
            Inserted::Known(row) => Ok(row.view()),
            Inserted::Late => Err(ApiError::new(
                ErrorCode::Unavailable,
                "the sandbox was asked for too late",
            )),
            Inserted::Taken => Err(ApiError::new(
                ErrorCode::InvalidRequest,
                "this id belongs to another sandbox",
            )),
        }
    }
}

impl SandboxService for Manager {
    fn create(&self, request: CreateSandbox) -> SandboxFuture<'_, SandboxView> {
        Box::pin(self.take_request(request))
    }

    fn keep(&self, key: SandboxKey) -> SandboxFuture<'_, ()> {
        Box::pin(async move {
            let now = self.0.now();
            let changed = store::keep(&self.0.parts.store, &key, now, after(now, LEASE)).await;
            live(changed.map_err(store_error)?)
        })
    }

    fn get(&self, key: SandboxKey) -> SandboxFuture<'_, SandboxView> {
        Box::pin(async move {
            let row = store::get(&self.0.parts.store, &key)
                .await
                .map_err(store_error)?;
            row.map(|r| r.view()).ok_or_else(ApiError::not_found)
        })
    }

    fn set_compute(&self, key: SandboxKey, compute: ComputeId) -> SandboxFuture<'_, ()> {
        Box::pin(async move {
            let changed =
                store::set_compute(&self.0.parts.store, &key, compute, self.0.now()).await;
            live(changed.map_err(store_error)?)
        })
    }

    fn stop(&self, key: SandboxKey, reason: StopReason) -> SandboxFuture<'_, ()> {
        Box::pin(async move {
            let changed = store::stop(&self.0.parts.store, &key, reason, self.0.now()).await;
            match changed.map_err(store_error)? {
                Changed::Yes | Changed::Ended => Ok(()),
                Changed::NotFound => Err(ApiError::not_found()),
            }
        })
    }
}

impl Inner {
    fn now(&self) -> Timestamp {
        self.parts.clock.now()
    }

    /// The identity files of a sandbox, as they may go into it. An ingest runs a connector's code next to a source's
    /// secrets: whatever makes the files, only those of [`INGEST_FILES`] get there, so no token of the platform does.
    async fn identity(&self, row: &Row) -> Result<IdentityFiles, IdentityError> {
        let files = self.parts.identities.files(row, self.now()).await?;
        if row.is_ingest()
            && let Some(other) = files
                .files
                .keys()
                .find(|name| !INGEST_FILES.contains(&name.as_str()))
        {
            return Err(IdentityError::Unavailable(format!(
                "an ingest was to get {}",
                other.as_str()
            )));
        }
        Ok(files)
    }

    fn backend(&self, kind: &str) -> Option<&Arc<dyn AnyBackend>> {
        self.parts.backends.iter().find(|b| b.kind() == kind)
    }

    /// The sandbox an earlier request with the same id, owner and purpose made.
    async fn known(&self, request: &CreateSandbox) -> Result<Option<SandboxView>, ApiError> {
        let row = store::get(&self.parts.store, &request.key())
            .await
            .map_err(store_error)?;
        Ok(row
            .filter(|r| {
                r.owner == crate::row::owner(&request.owner)
                    && r.requested_by == crate::row::requested_by(&request.requested_by)
            })
            .map(|r| r.view()))
    }

    /// The spec of a request, with the image still open, and whether its hard limit is the request's deadline.
    fn spec(
        &self,
        request: &CreateSandbox,
        settings: &WorkspaceSettings,
        egress: Egress,
        now: Timestamp,
    ) -> Result<(SandboxSpec, bool), ApiError> {
        let session = request.profile == Profile::Session;
        let (limit, deadline) = match request.deadline {
            Some(deadline) if deadline <= TASK_LIMIT => (deadline, true),
            Some(_) => (TASK_LIMIT, false),
            None => (DAY_LIMIT, false),
        };
        let config = &self.parts.config;
        let in_cell_endpoints = match &request.requested_by {
            _ if egress == Egress::DenyAll => Vec::new(),
            RequestedBy::GitOperation { .. } => config.git_endpoints.clone(),
            RequestedBy::Ingest { .. } => Vec::new(),
            RequestedBy::Route { routes, .. } => routes
                .iter()
                .map(|route| config.route(*route))
                .collect::<Result<_, _>>()?,
            RequestedBy::Notebook(_) | RequestedBy::Run { .. } => config.endpoints.clone(),
        };
        let spec = SandboxSpec {
            id: request.id,
            org: request.org,
            workspace: request.workspace,
            install: config.install,
            profile: request.profile,
            image: request.image.clone().unwrap_or(Image::Host),
            size: request.size,
            command: request.command.clone(),
            env: request.env.clone(),
            mounts: request.mounts.clone(),
            egress,
            in_cell_endpoints,
            ingress_from: session.then_some(IngressRole::KernelRelay),
            manager_files: !request.files.is_empty() || !request.results.is_empty(),
            bootstrap: BootstrapCredential::new(random_hex()?),
            idle_limit: settings
                .idle_limit
                .filter(|_| session)
                .map(|limit| Duration::from_secs(limit.as_secs().max(1))),
            hard_limit_at: after(now, limit),
            local_user: None,
        };
        spec.validate()
            .map_err(|problem| invalid("sandbox", problem.to_string()))?;
        Ok((spec, deadline))
    }
}

/// `length` after `at`, in whole microseconds as the table has them.
fn after(at: Timestamp, length: Duration) -> Timestamp {
    let then = SignedDuration::try_from(length)
        .ok()
        .and_then(|length| at.checked_add(length).ok())
        .unwrap_or(Timestamp::MAX);
    Timestamp::from_microsecond(then.as_microsecond()).unwrap_or(then)
}

/// 32 random bytes as hex digits.
fn random_hex() -> Result<String, ApiError> {
    let mut bytes = zeroize::Zeroizing::new([0_u8; 32]);
    getrandom::fill(bytes.as_mut_slice()).map_err(|_| {
        ApiError::new(ErrorCode::Internal, "the system has no random numbers")
            .with_cause("random: failed")
    })?;
    let mut hex = String::with_capacity(64);
    for byte in bytes.iter() {
        for half in [byte >> 4, byte & 15] {
            hex.extend(char::from_digit(half.into(), 16));
        }
    }
    Ok(hex)
}

/// Refuses a request whose parts do not go together.
fn check(request: &CreateSandbox) -> Result<(), ApiError> {
    let without = match request.requested_by {
        RequestedBy::GitOperation { .. } => Some("a Git operation has no compute"),
        RequestedBy::Ingest { .. } => Some("an ingest has no compute"),
        RequestedBy::Notebook(_) | RequestedBy::Run { .. } | RequestedBy::Route { .. } => None,
    };
    if without.is_some() == request.compute.is_some() {
        return Err(invalid(
            "compute",
            without.unwrap_or("is required").to_owned(),
        ));
    }
    if matches!(&request.requested_by, RequestedBy::Route { routes, .. } if routes.is_empty()) {
        return Err(invalid(
            "requested_by.routes",
            "at least one is required".to_owned(),
        ));
    }
    if matches!(&request.requested_by, RequestedBy::Ingest { hosts, .. } if hosts.len() > MAX_SOURCE_HOSTS)
    {
        return Err(invalid(
            "requested_by.hosts",
            format!("more than {MAX_SOURCE_HOSTS} hosts"),
        ));
    }
    // The limits and the network hang on the profile, and the purpose decides it.
    let profile = match request.requested_by {
        RequestedBy::Notebook(_) => Profile::Session,
        RequestedBy::Run { .. }
        | RequestedBy::GitOperation { .. }
        | RequestedBy::Ingest { .. }
        | RequestedBy::Route { .. } => Profile::Task,
    };
    if request.profile != profile {
        return Err(invalid(
            "profile",
            "is not the one of its purpose".to_owned(),
        ));
    }
    if request.profile == Profile::Session && request.deadline.is_some() {
        return Err(invalid("deadline", "a session has none".to_owned()));
    }
    if request.deadline.is_some_and(|d| d.is_zero()) {
        return Err(invalid("deadline", "must be longer than 0".to_owned()));
    }
    let files = &request.secret_files;
    if let Some(name) = files.keys().find(|name| name.is_platform()) {
        return Err(invalid(
            "secret_files",
            format!("{} is a file of the platform", name.as_str()),
        ));
    }
    if files.len() > MAX_SECRET_FILE_COUNT {
        return Err(invalid(
            "secret_files",
            format!("more than {MAX_SECRET_FILE_COUNT} files"),
        ));
    }
    let length =
        |(name, content): (&FileName, &Secret)| name.as_str().len() + content.expose().len();
    if files.iter().map(length).sum::<usize>() > MAX_SECRET_FILES {
        return Err(invalid(
            "secret_files",
            format!("together more than {MAX_SECRET_FILES} bytes"),
        ));
    }
    check_files(request)?;
    check_results(request)
}

/// Whether files go into and out of a sandbox of this purpose: a job's task only.
const fn moves_files(requested_by: &RequestedBy) -> bool {
    matches!(
        requested_by,
        RequestedBy::Run { .. } | RequestedBy::Route { .. }
    )
}

fn check_files(request: &CreateSandbox) -> Result<(), ApiError> {
    let files = &request.files;
    let refused = |problem: String| Err(invalid("files", problem));
    if !files.is_empty() && !moves_files(&request.requested_by) {
        return refused("only a job's task has files".to_owned());
    }
    if files.len() > MAX_FILE_COUNT {
        return refused(format!("more than {MAX_FILE_COUNT} files"));
    }
    if files.values().map(|file| file.0.len()).sum::<usize>() > MAX_FILES {
        return refused(format!("together more than {MAX_FILES} bytes"));
    }
    for folder in files.keys() {
        if files.keys().any(|path| folder.is_folder_of(path)) {
            return refused(format!("{} is a file and a folder", folder.as_str()));
        }
    }
    Ok(())
}

fn check_results(request: &CreateSandbox) -> Result<(), ApiError> {
    let results = &request.results;
    let refused = |problem: String| Err(invalid("results", problem));
    if !results.is_empty() && !moves_files(&request.requested_by) {
        return refused("only a job's task has results".to_owned());
    }
    if results.len() > MAX_RESULT_COUNT {
        return refused(format!("more than {MAX_RESULT_COUNT} results"));
    }
    if results
        .iter()
        .any(|r| r.max_size == 0 || r.max_size > MAX_RESULT)
    {
        return refused(format!("a result has 1 to {MAX_RESULT} bytes"));
    }
    if results.iter().map(|r| r.max_size).sum::<u64>() > MAX_RESULTS {
        return refused(format!("together more than {MAX_RESULTS} bytes"));
    }
    let names: BTreeSet<_> = results.iter().map(|r| &r.name).collect();
    if names.len() < results.len() {
        return refused("two results have the same name".to_owned());
    }
    Ok(())
}

fn invalid(field: &str, problem: String) -> ApiError {
    ApiError::invalid_fields(
        "the sandbox cannot be made as requested",
        vec![FieldProblem {
            field: field.to_owned(),
            problem,
        }],
    )
}

/// The answer to a change that only a live sandbox takes.
fn live(changed: Changed) -> Result<(), ApiError> {
    match changed {
        Changed::Yes => Ok(()),
        Changed::Ended => Err(ApiError::new(
            ErrorCode::NotReady,
            "the sandbox is ending or has ended",
        )
        .with_class(STOPPED, None)),
        Changed::NotFound => Err(ApiError::not_found()),
    }
}

/// Logs a task that panicked: its sandbox is looked at again once the claim lapses.
fn ended_well(done: Result<(), tokio::task::JoinError>) {
    if let Err(error) = done {
        let cause = Cause::new(if error.is_panic() {
            "task: panicked"
        } else {
            "task: cancelled"
        });
        tracing::error!(cause = %cause, "a task of the sandbox manager ended early");
    }
}

/// Whole milliseconds an agent sent, never in the future: a sandbox must not look busy tomorrow.
fn agent_time(ms: Option<i64>, now: Timestamp) -> Option<Timestamp> {
    let at = Timestamp::from_millisecond(ms?).ok()?;
    Some(at.min(now))
}

#[cfg(test)]
mod tests {
    mod cases;
    mod fakes;
}
