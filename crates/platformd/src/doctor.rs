// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `platformd doctor [--json]`: the installation's checks, run on its own host. It changes nothing.
//!
//! Each check stays with its crate, behind [`Check`]; this module only collects, bounds their time and prints.
//! The exit code is the worst status: `0` all ok, `1` a warning, `3` a failure (`2` is a wrong command line, as
//! for every `platformd` command).

use std::borrow::Cow;
use std::fmt::Write as _;
use std::time::Duration;

use krishiv_platform_compute_kubernetes::doctor::Definition;
use krishiv_platform_compute_kubernetes::placement::Placement;
use krishiv_platform_computes::backend::InstallId;
use krishiv_platform_computes::local::{SubtreeFault, inspect_subtree};
use krishiv_platform_store::Store;
use krishiv_platform_store::doctor::{DatabaseRoles, DatabaseSchema};
use krishiv_platform_types::doctor::{Check, CheckFuture, CheckStatus, Finding};
use serde::Serialize;

use crate::compute_loop::Computes;
use crate::ext::Extensions;
use crate::serve::{AUTHORITY_DIR, LISTEN_COMPUTE_INTERNAL, RELEASE, ServeError};
use crate::status::TELEMETRY;

mod sandboxes;

/// How long one check may take.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(10);

/// One line of the report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    /// [`Check::name`].
    pub name: &'static str,
    /// What the check found.
    pub finding: Found,
}

/// A [`Finding`] whose texts may be made at run time, as the sandbox backend's are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// The status.
    pub status: CheckStatus,
    /// What was found: no secret, address or path.
    pub reason: Cow<'static, str>,
    /// What to do, `None` for [`CheckStatus::Ok`].
    pub fix: Option<Cow<'static, str>>,
}

impl From<Finding> for Found {
    fn from(finding: Finding) -> Self {
        Self {
            status: finding.status,
            reason: Cow::Borrowed(finding.reason),
            fix: finding.fix.map(Cow::Borrowed),
        }
    }
}

/// Every check's answer, in the order run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report(pub Vec<Line>);

#[derive(Serialize)]
struct JsonReport<'a> {
    version: &'static str,
    status: &'static str,
    checks: Vec<JsonCheck<'a>>,
}

#[derive(Serialize)]
struct JsonCheck<'a> {
    name: &'static str,
    status: &'static str,
    reason: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    fix: Option<&'a str>,
}

impl Report {
    /// The worst status; [`CheckStatus::Ok`] with no check.
    #[must_use]
    pub fn worst(&self) -> CheckStatus {
        self.0
            .iter()
            .map(|l| l.finding.status)
            .max()
            .unwrap_or(CheckStatus::Ok)
    }

    /// The process's exit code.
    #[must_use]
    pub fn exit_code(&self) -> u8 {
        match self.worst() {
            CheckStatus::Ok => 0,
            CheckStatus::Warning => 1,
            CheckStatus::Failure => 3,
        }
    }

    /// For a person: one line a check, and its fix under it.
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut text = String::new();
        for line in &self.0 {
            // Writing into a String cannot fail.
            let _ = writeln!(
                text,
                "{:<8}{}: {}",
                line.finding.status.as_str(),
                line.name,
                line.finding.reason
            );
            if let Some(fix) = &line.finding.fix {
                let _ = writeln!(text, "        fix: {fix}");
            }
        }
        text
    }

    /// `--json`: one line.
    ///
    /// # Errors
    /// The serializer failed.
    pub fn to_json(&self) -> serde_json::Result<String> {
        serde_json::to_string(&JsonReport {
            version: env!("CARGO_PKG_VERSION"),
            status: self.worst().as_str(),
            checks: self
                .0
                .iter()
                .map(|l| JsonCheck {
                    name: l.name,
                    status: l.finding.status.as_str(),
                    reason: &l.finding.reason,
                    fix: l.finding.fix.as_deref(),
                })
                .collect(),
        })
    }
}

/// Runs `checks` one after another, each for at most `limit`.
pub async fn collect(checks: &[&dyn Check], limit: Duration) -> Report {
    let mut lines = Vec::with_capacity(checks.len());
    for check in checks {
        let finding = tokio::time::timeout(limit, check.run())
            .await
            .unwrap_or_else(|_| no_answer());
        lines.push(Line {
            name: check.name(),
            finding: finding.into(),
        });
    }
    Report(lines)
}

fn no_answer() -> Finding {
    Finding::failure(
        "the check did not answer in time",
        "look at what it asks: a database or a daemon may hang",
    )
}

/// [`Definition::from_environment`] on a thread of its own, under [`CHECK_TIMEOUT`]: a kubeconfig's credential
/// plugin may block, and a thread left behind does not hold the process open. `None`: it did not answer.
async fn definition_from_environment(
    placement: Placement,
    install: Option<InstallId>,
) -> Option<Definition> {
    let runtime = tokio::runtime::Handle::current();
    let (send, receive) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let definition = runtime.block_on(Definition::from_environment(placement, install));
        // The receiver is gone once the time is up.
        let _ = send.send(definition);
    });
    tokio::time::timeout(CHECK_TIMEOUT, receive)
        .await
        .ok()?
        .ok()
}

/// The id this install's objects are labelled with. `None`: not set up, or the database did not answer in time.
async fn install_id(store: Option<&Store>) -> Option<InstallId> {
    let identity = tokio::time::timeout(CHECK_TIMEOUT, store?.install_identity());
    Some(InstallId(identity.await.ok()?.ok()??.org_id))
}

/// The cluster's client could not be made in time.
struct NoCluster;

impl Check for NoCluster {
    fn name(&self) -> &'static str {
        "compute-definition"
    }

    fn run(&self) -> CheckFuture<'_> {
        Box::pin(async { no_answer() })
    }
}

/// The database settings could not be read, so no database check can run.
struct NoDatabaseSettings;

impl Check for NoDatabaseSettings {
    fn name(&self) -> &'static str {
        "database-settings"
    }

    fn run(&self) -> CheckFuture<'_> {
        Box::pin(async {
            Finding::failure(
                "a database URL file is not set, cannot be read or holds no postgres URL",
                "run it with the environment `platformd serve` has; `serve` names the variable",
            )
        })
    }
}

/// The compute settings `serve` would read, and what a `local` backend needs of its delegated cgroup.
struct ComputeSettings(Finding);

impl ComputeSettings {
    async fn new(
        computes: Result<Option<Computes>, ServeError>,
        var: &impl Fn(&str) -> Option<String>,
    ) -> Self {
        let listening = var(LISTEN_COMPUTE_INTERNAL).is_some_and(|address| !address.is_empty());
        Self(match computes {
            Err(_) => Finding::failure(
                "a compute setting is missing or malformed, or two backends are set",
                "run it with the environment `platformd serve` has; `serve` names the variable",
            ),
            Ok(None) => Finding::ok("no compute backend is configured"),
            // `serve` refuses to start a backend without the authority its members are to trust.
            Ok(Some(_)) if var(AUTHORITY_DIR).is_none_or(|dir| dir.is_empty()) => Finding::failure(
                "a compute backend is set but KRISHIV_AUTHORITY_DIR is not: serve would not start",
                "set KRISHIV_AUTHORITY_DIR as for `platformd serve`",
            ),
            Ok(Some(ref c)) if Computes::check_access_check(Some(c), listening).is_err() => {
                Finding::failure(
                    "computes ask platformd before they open a session, but KRISHIV_LISTEN_COMPUTE_INTERNAL is not \
                     set: serve would not start",
                    "set KRISHIV_LISTEN_COMPUTE_INTERNAL as for `platformd serve`",
                )
            }
            Ok(Some(Computes::Kubernetes(_))) => {
                Finding::ok("the kubernetes settings are complete")
            }
            Ok(Some(Computes::Plugged(_))) => {
                Finding::ok("computes run on the backend this binary links")
            }
            Ok(Some(Computes::Local(computes))) => match computes.local.cgroup {
                None => Finding::warning(
                    "no delegated cgroup: members' memory and CPU limits are not enforced",
                    "set KRISHIV_COMPUTES_LOCAL_CGROUP to a cgroup delegated to platformd (`Delegate=yes`)",
                ),
                Some(root) => tokio::task::spawn_blocking(move || inspect_subtree(&root))
                    .await
                    .map_or_else(|_| no_answer(), delegated),
            },
        })
    }
}

fn delegated(subtree: Result<bool, SubtreeFault>) -> Finding {
    const FIX: &str =
        "delegate a cgroup v2 subtree to platformd (`Delegate=yes`), Linux 5.14 or later";
    match subtree {
        Ok(true) => Finding::ok("the delegated cgroup has the controllers members need"),
        Ok(false) => Finding::warning(
            "the cpu controller is not delegated: members' CPU limits are not enforced",
            FIX,
        ),
        Err(SubtreeFault::NotCgroup2(_)) => Finding::failure(
            "the delegated cgroup is not a readable cgroup v2 directory",
            FIX,
        ),
        Err(SubtreeFault::NoKill) => Finding::failure("the kernel has no cgroup.kill", FIX),
        Err(SubtreeFault::Missing { .. }) => {
            Finding::failure("the memory or pids controller is not delegated", FIX)
        }
    }
}

impl Check for ComputeSettings {
    fn name(&self) -> &'static str {
        "computes"
    }

    fn run(&self) -> CheckFuture<'_> {
        Box::pin(async { self.0.clone() })
    }
}

/// [`TELEMETRY`].
struct Telemetry;

impl Check for Telemetry {
    fn name(&self) -> &'static str {
        "telemetry"
    }

    fn run(&self) -> CheckFuture<'_> {
        // This release has no sender, so there is one mode; the assertion below holds the sentence to the constant.
        Box::pin(async { Finding::ok("telemetry is off; this release sends none") })
    }
}

/// This installation's checks, run. `store` is [`crate::status::store`]'s answer; `var` reads the environment
/// `serve` would have.
pub async fn run(store: Result<Store, ServeError>, var: impl Fn(&str) -> Option<String>) -> Report {
    // Boxed: the checks' future is large.
    Box::pin(run_with(store, &Extensions::open(), var)).await
}

/// [`run`] for a binary that links `ext`.
pub async fn run_with(
    store: Result<Store, ServeError>,
    ext: &Extensions,
    var: impl Fn(&str) -> Option<String>,
) -> Report {
    let read =
        || Computes::from_vars(&var).and_then(|c| Computes::or_plugged(c, ext.computes.as_ref()));
    let computes = ComputeSettings::new(read(), &var).await;
    let definition = match read() {
        Ok(Some(Computes::Kubernetes(k))) => {
            let install = install_id(store.as_ref().ok()).await;
            Some(definition_from_environment(k.kubernetes.placement, install).await)
        }
        _ => None,
    };
    let mut checks: Vec<&dyn Check> = Vec::new();
    let roles;
    let schema;
    match &store {
        Ok(store) => {
            roles = DatabaseRoles(store);
            schema = DatabaseSchema {
                store,
                release: RELEASE,
            };
            checks.extend([&roles as &dyn Check, &schema]);
        }
        Err(_) => checks.push(&NoDatabaseSettings),
    }
    checks.push(&computes);
    match &definition {
        Some(Some(definition)) => checks.push(definition),
        Some(None) => checks.push(&NoCluster),
        None => {}
    }
    checks.push(&Telemetry);
    let mut report = collect(&checks, CHECK_TIMEOUT).await;
    let sandboxes = sandboxes::lines(store.as_ref().ok(), &var).await;
    // Telemetry stays the last line.
    let last = report.0.len().saturating_sub(1);
    report.0.splice(last..last, sandboxes);
    report
}

const _: () = assert!(matches!(TELEMETRY.as_bytes(), b"off"));
