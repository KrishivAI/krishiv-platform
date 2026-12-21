// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `platformd doctor [--json]`: the installation's checks, run on its own host. It changes nothing.
//!
//! Each check stays with its crate, behind [`Check`]; this module only collects, bounds their time and prints.
//! The exit code is the worst status: `0` all ok, `1` a warning, `3` a failure (`2` is a wrong command line, as
//! for every `platformd` command).

use std::fmt::Write as _;
use std::time::Duration;

use krishiv_platform_store::Store;
use krishiv_platform_store::doctor::{DatabaseRoles, DatabaseSchema};
use krishiv_platform_types::doctor::{Check, CheckFuture, CheckStatus, Finding};
use serde::Serialize;

use crate::serve::{RELEASE, ServeError};
use crate::status::TELEMETRY;

/// How long one check may take.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(10);

/// One line of the report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    /// [`Check::name`].
    pub name: &'static str,
    /// What the check found.
    pub finding: Finding,
}

/// Every check's answer, in the order run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report(pub Vec<Line>);

#[derive(Serialize)]
struct JsonReport {
    version: &'static str,
    status: &'static str,
    checks: Vec<JsonCheck>,
}

#[derive(Serialize)]
struct JsonCheck {
    name: &'static str,
    status: &'static str,
    reason: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    fix: Option<&'static str>,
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
            if let Some(fix) = line.finding.fix {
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
                    reason: l.finding.reason,
                    fix: l.finding.fix,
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
            .unwrap_or_else(|_| {
                Finding::failure(
                    "the check did not answer in time",
                    "look at what it asks: a database or a daemon may hang",
                )
            });
        lines.push(Line {
            name: check.name(),
            finding,
        });
    }
    Report(lines)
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

/// This installation's checks, run. `store` is [`crate::status::store`]'s answer.
pub async fn run(store: Result<Store, ServeError>) -> Report {
    match store {
        Ok(store) => {
            let roles = DatabaseRoles(&store);
            let schema = DatabaseSchema {
                store: &store,
                release: RELEASE,
            };
            collect(&[&roles, &schema, &Telemetry], CHECK_TIMEOUT).await
        }
        Err(_) => collect(&[&NoDatabaseSettings, &Telemetry], CHECK_TIMEOUT).await,
    }
}

const _: () = assert!(matches!(TELEMETRY.as_bytes(), b"off"));
