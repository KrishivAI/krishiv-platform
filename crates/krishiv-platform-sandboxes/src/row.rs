// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! One row of `sandboxes` as the manager reads it, and the words it is stored in.
//!
//! A word that does not parse is an error and never a default: a state read wrongly could destroy a sandbox in use.

use std::path::PathBuf;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::sandboxes::{
    ComputeRoute, HomePath, RequestedBy, ResultFile, SandboxKey, SandboxOwner, SandboxProblem,
    SandboxState, SandboxView, SourceHost, StopReason, TaskAttempt,
};
use krishiv_platform_sandbox_backend::{Endpoint, Profile, SandboxRef, SandboxSize};
use krishiv_platform_store::StoreError;
use krishiv_platform_types::{ComputeId, JobId, OperationId, PlatformId, RunId};
use krishiv_sandbox_protocol::{End, FileName};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::due::Times;
use crate::state;

/// No configured backend may run the sandbox.
pub const NO_BACKEND: &str = "KRISHIV_SANDBOX_NO_BACKEND";
/// A limit on sandboxes is reached.
pub const LIMIT: &str = "KRISHIV_SANDBOX_LIMIT";
/// It did not become ready in time.
pub const TIMEOUT: &str = "KRISHIV_SANDBOX_TIMEOUT";
/// A sandbox does not reach the ports of the install's machine.
pub const HOST_UNREACHABLE: &str = "KRISHIV_SANDBOX_HOST_UNREACHABLE";
/// It is ending or has ended.
pub const STOPPED: &str = "KRISHIV_SANDBOX_STOPPED";
/// It could not be made.
pub const FAILED: &str = "KRISHIV_SANDBOX_FAILED";

/// It was open in the backup that the install was restored from.
pub const RESTORED: &str = "KRISHIV_RESTORED";

const CLASSES: [&str; 7] = [
    NO_BACKEND,
    LIMIT,
    TIMEOUT,
    HOST_UNREACHABLE,
    STOPPED,
    FAILED,
    RESTORED,
];

/// The most characters `sandboxes.problem` holds.
const PROBLEM_CHARS: usize = 2000;

/// A problem of one of this module's classes, its text cut to what the row holds.
#[must_use]
pub fn problem(class: &'static str, message: &str) -> SandboxProblem {
    SandboxProblem {
        class,
        message: message.chars().take(PROBLEM_CHARS).collect(),
    }
}

/// A sandbox, as its row says it is.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    /// Its key.
    pub key: SandboxKey,
    /// Its profile.
    pub profile: Profile,
    /// The principal whose rights its code has.
    pub owner: Uuid,
    /// What it is for, as [`requested_by`] writes it.
    pub requested_by: Value,
    /// The compute its workspace token is good at.
    pub compute: Option<ComputeId>,
    /// Its size.
    pub size: SandboxSize,
    /// Its state.
    pub state: SandboxState,
    /// When it got there.
    pub state_since: Timestamp,
    /// Why the platform ended it.
    pub stop: Option<StopReason>,
    /// What went wrong.
    pub problem: Option<SandboxProblem>,
    /// How its code ended.
    pub end: Option<End>,
    /// When it ended.
    pub finished_at: Option<Timestamp>,
    /// The backend that was chosen for it. `None`: nothing was ever asked of one.
    pub backend: Option<String>,
    /// The backend's handle, once it was made.
    pub sandbox: Option<SandboxRef>,
    /// The key its control credential is derived with.
    pub control_key: Option<Uuid>,
    /// When its caller's lease lapses.
    pub lease_until: Timestamp,
    /// When its caller last kept it.
    pub last_keep_at: Option<Timestamp>,
    /// When its code was last seen at work.
    pub last_activity_at: Timestamp,
    /// How long it may idle.
    pub idle_limit: Option<Duration>,
    /// When it ends whatever it does.
    pub hard_limit_at: Timestamp,
    /// Whether that is the task's own timeout.
    pub deadline: bool,
    /// When it was asked for.
    pub created_at: Timestamp,
    /// The operation of the person who asked it to stop.
    pub operation: Option<OperationId>,
    /// The files of its task to keep when its code has ended.
    pub results: Vec<ResultFile>,
    /// The names of those that are kept.
    pub results_kept: Vec<FileName>,
    /// Since when nothing of it is known to run, as its backend said.
    pub halted_at: Option<Timestamp>,
}

impl Row {
    /// Whether it reads a source outside the cell, and so never holds a token of the platform.
    #[must_use]
    pub fn is_ingest(&self) -> bool {
        self.requested_by.get("kind").and_then(Value::as_str) == Some(INGEST)
    }

    /// Whether a restore ended it: it belongs to the time after the backup.
    #[must_use]
    pub fn restored(&self) -> bool {
        self.problem.as_ref().is_some_and(|p| p.class == RESTORED)
    }

    /// What [`crate::due::due`] decides on.
    #[must_use]
    pub const fn times(&self) -> Times {
        Times {
            state: self.state,
            state_since: self.state_since,
            lease_until: self.lease_until,
            last_activity_at: self.last_activity_at,
            idle_limit: self.idle_limit,
            hard_limit_at: self.hard_limit_at,
            deadline: self.deadline,
        }
    }

    /// What the callers of the service see.
    #[must_use]
    pub fn view(&self) -> SandboxView {
        SandboxView {
            id: self.key.id,
            state: self.state,
            endpoint: match self.state {
                SandboxState::Running => self.sandbox.as_ref().map(|s| s.channel.clone()),
                _ => None,
            },
            end: self.end,
            stop: self.stop,
            problem: self.problem.clone(),
            finished_at: self.finished_at,
            results: self.results_kept.clone(),
        }
    }
}

/// Reads a sandbox in the transaction's own view: a tenant's, or the cross-organization role's under its holder.
///
/// # Errors
/// [`StoreError::Database`], and [`StoreError::Refused`] for a row this version cannot read.
pub async fn read(conn: &mut PgConnection, key: &SandboxKey) -> Result<Option<Row>, StoreError> {
    let Some(r) = sqlx::query!(
        r#"SELECT profile, owner_principal_id, requested_by::text AS "requested_by!", compute_id, cpu_millis,
               memory_bytes, disk_bytes, state, (extract(epoch FROM state_since) * 1000000)::bigint AS "state_since!",
               stop_reason, problem_class, problem, end_kind, end_value,
               (extract(epoch FROM finished_at) * 1000000)::bigint AS finished_at, backend,
               backend_ref::text AS backend_ref, channel_endpoint, control_key_id,
               (extract(epoch FROM lease_until) * 1000000)::bigint AS "lease_until!",
               (extract(epoch FROM last_keep_at) * 1000000)::bigint AS last_keep_at,
               (extract(epoch FROM last_activity_at) * 1000000)::bigint AS "last_activity_at!", idle_limit_s,
               (extract(epoch FROM hard_limit_at) * 1000000)::bigint AS "hard_limit_at!", hard_limit_is_deadline,
               (extract(epoch FROM created_at) * 1000000)::bigint AS "created_at!", operation_id,
               results::text AS "results!", results_kept,
               (extract(epoch FROM halted_at) * 1000000)::bigint AS halted_at
           FROM sandboxes WHERE org_id = $1 AND workspace_id = $2 AND id = $3"#,
        key.org.as_uuid(),
        key.workspace.as_uuid(),
        key.id.as_uuid(),
    )
    .fetch_optional(conn)
    .await?
    else {
        return Ok(None);
    };
    let sandbox = match (r.backend_ref, r.channel_endpoint) {
        (Some(fields), Some(channel)) => Some(SandboxRef {
            fields: object(&fields, "backend_ref")?,
            channel: parse_endpoint(&channel)?,
        }),
        _ => None,
    };
    let problem = match (r.problem_class, r.problem) {
        (Some(class), Some(message)) => Some(SandboxProblem {
            class: CLASSES
                .into_iter()
                .find(|c| *c == class)
                .ok_or_else(|| unreadable("problem_class", &class))?,
            message,
        }),
        _ => None,
    };
    Ok(Some(Row {
        key: *key,
        profile: parse_profile(&r.profile)?,
        owner: r.owner_principal_id,
        requested_by: Value::Object(object(&r.requested_by, "requested_by")?),
        compute: r.compute_id.map(ComputeId::from_uuid),
        size: SandboxSize {
            cpu_millis: number(r.cpu_millis, "cpu_millis")?,
            memory_bytes: number(r.memory_bytes, "memory_bytes")?,
            disk_bytes: number(r.disk_bytes, "disk_bytes")?,
        },
        state: parse_state(&r.state)?,
        state_since: time(r.state_since)?,
        stop: r.stop_reason.as_deref().map(parse_stop).transpose()?,
        problem,
        end: parse_end(r.end_kind.as_deref(), r.end_value)?,
        finished_at: r.finished_at.map(time).transpose()?,
        backend: r.backend,
        sandbox,
        control_key: r.control_key_id,
        lease_until: time(r.lease_until)?,
        last_keep_at: r.last_keep_at.map(time).transpose()?,
        last_activity_at: time(r.last_activity_at)?,
        idle_limit: r
            .idle_limit_s
            .map(|s| number(i64::from(s), "idle_limit_s").map(Duration::from_secs))
            .transpose()?,
        hard_limit_at: time(r.hard_limit_at)?,
        deadline: r.hard_limit_is_deadline,
        created_at: time(r.created_at)?,
        operation: r.operation_id.map(OperationId::from_uuid),
        results: parse_results(&r.results)?,
        results_kept: r
            .results_kept
            .iter()
            .map(|name| {
                name.parse()
                    .map_err(|_| unreadable("results_kept", "a name"))
            })
            .collect::<Result<_, _>>()?,
        halted_at: r.halted_at.map(time).transpose()?,
    }))
}

/// The id of a sandbox's owner, as `sandboxes.owner_principal_id` holds it.
#[must_use]
pub fn owner(owner: &SandboxOwner) -> Uuid {
    match owner {
        SandboxOwner::Person(id) => id.as_uuid(),
        SandboxOwner::ServicePrincipal(id) => id.as_uuid(),
    }
}

/// What a sandbox is for, as `sandboxes.requested_by` holds it. Two requests are for the same thing exactly when
/// these are equal.
#[must_use]
pub fn requested_by(by: &RequestedBy) -> Value {
    match by {
        RequestedBy::Notebook(session) => json!({"kind": "notebook", "session": session}),
        RequestedBy::Run {
            job,
            run,
            task,
            repair_pass,
            attempt,
        } => json!({
            "kind": "run", "job": job.to_string(), "run": run.to_string(), "task": task,
            "repair_pass": repair_pass, "attempt": attempt,
        }),
        RequestedBy::GitOperation {
            copy,
            operation,
            host,
            port,
        } => json!({
            "kind": "git_operation", "copy": copy, "operation": operation, "host": host, "port": port,
        }),
        RequestedBy::Ingest { attempt, hosts } => json!({
            "kind": INGEST, "attempt": task_attempt(attempt),
            "hosts": hosts
                .iter()
                .map(|h| json!({"name": h.name, "port": h.port}))
                .collect::<Vec<_>>(),
        }),
        RequestedBy::Route {
            attempt,
            routes,
            packages,
        } => json!({
            "kind": "route", "attempt": task_attempt(attempt),
            "routes": routes.iter().map(|r| r.endpoint()).collect::<Vec<_>>(),
            "packages": packages,
        }),
    }
}

/// The kind of an ingest in `sandboxes.requested_by`.
const INGEST: &str = "ingest";

fn task_attempt(attempt: &TaskAttempt) -> Value {
    json!({
        "job": attempt.job.to_string(), "run": attempt.run.to_string(), "task": attempt.task,
        "repair_pass": attempt.repair_pass, "attempt": attempt.attempt,
    })
}

/// Reads back what [`requested_by`] wrote.
pub(crate) fn parse_requested_by(value: &Value) -> Result<RequestedBy, StoreError> {
    let stored = Stored::deserialize(value).map_err(|_| unreadable("requested_by", "a value"))?;
    Ok(match stored {
        Stored::Notebook { session } => RequestedBy::Notebook(session),
        Stored::Run {
            job,
            run,
            task,
            repair_pass,
            attempt,
        } => RequestedBy::Run {
            job,
            run,
            task,
            repair_pass,
            attempt,
        },
        Stored::GitOperation {
            copy,
            operation,
            host,
            port,
        } => RequestedBy::GitOperation {
            copy,
            operation,
            host,
            port,
        },
        Stored::Ingest { attempt, hosts } => RequestedBy::Ingest {
            attempt: attempt.into(),
            hosts: hosts
                .into_iter()
                .map(|h| SourceHost {
                    name: h.name,
                    port: h.port,
                })
                .collect(),
        },
        Stored::Route {
            attempt,
            routes,
            packages,
        } => RequestedBy::Route {
            attempt: attempt.into(),
            routes: routes
                .iter()
                .map(|name| {
                    [ComputeRoute::SparkConnect, ComputeRoute::FlightSql]
                        .into_iter()
                        .find(|route| route.endpoint() == name)
                        .ok_or_else(|| unreadable("requested_by", "a route"))
                })
                .collect::<Result<_, _>>()?,
            packages,
        },
    })
}

/// The JSON of [`requested_by`].
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Stored {
    Notebook {
        session: Uuid,
    },
    Run {
        job: JobId,
        run: RunId,
        task: String,
        repair_pass: u32,
        attempt: u32,
    },
    GitOperation {
        copy: Uuid,
        operation: Uuid,
        host: String,
        port: u16,
    },
    Ingest {
        attempt: StoredAttempt,
        hosts: Vec<StoredHost>,
    },
    Route {
        attempt: StoredAttempt,
        routes: Vec<String>,
        packages: bool,
    },
}

/// The JSON of [`task_attempt`].
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredAttempt {
    job: JobId,
    run: RunId,
    task: String,
    repair_pass: u32,
    attempt: u32,
}

impl From<StoredAttempt> for TaskAttempt {
    fn from(s: StoredAttempt) -> Self {
        Self {
            job: s.job,
            run: s.run,
            task: s.task,
            repair_pass: s.repair_pass,
            attempt: s.attempt,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredHost {
    name: String,
    port: u16,
}

/// The word of a profile in `sandboxes.profile`.
#[must_use]
pub const fn profile_word(profile: Profile) -> &'static str {
    match profile {
        Profile::Session => "session",
        Profile::Task => "task",
    }
}

pub(crate) fn parse_profile(word: &str) -> Result<Profile, StoreError> {
    [Profile::Session, Profile::Task]
        .into_iter()
        .find(|p| profile_word(*p) == word)
        .ok_or_else(|| unreadable("profile", word))
}

pub(crate) fn parse_state(word: &str) -> Result<SandboxState, StoreError> {
    use SandboxState as S;
    [
        S::Requested,
        S::Starting,
        S::Running,
        S::Stopping,
        S::Destroyed,
        S::Refused,
        S::Failed,
    ]
    .into_iter()
    .find(|s| state::word(*s) == word)
    .ok_or_else(|| unreadable("state", word))
}

/// The word of a reason in `sandboxes.stop_reason`, the audit record and the metrics.
#[must_use]
pub const fn stop_word(reason: StopReason) -> &'static str {
    match reason {
        StopReason::Idle => "idle",
        StopReason::Lifetime => "lifetime",
        StopReason::Deadline => "deadline",
        StopReason::Lease => "lease",
        StopReason::Owner => "owner",
        StopReason::Admin => "admin",
        StopReason::BackendLost => "backend_lost",
    }
}

fn parse_stop(word: &str) -> Result<StopReason, StoreError> {
    use StopReason as R;
    [
        R::Idle,
        R::Lifetime,
        R::Deadline,
        R::Lease,
        R::Owner,
        R::Admin,
        R::BackendLost,
    ]
    .into_iter()
    .find(|r| stop_word(*r) == word)
    .ok_or_else(|| unreadable("stop_reason", word))
}

/// An end as `end_kind` and `end_value`.
pub(crate) const fn end_words(end: End) -> (&'static str, Option<i32>) {
    match end {
        End::Exited(code) => ("exited", Some(code)),
        End::Signalled(signal) => ("signalled", Some(signal)),
        End::OutOfMemory => ("out_of_memory", None),
        End::Deadline => ("deadline", None),
        End::Unknown => ("unknown", None),
    }
}

fn parse_end(kind: Option<&str>, value: Option<i32>) -> Result<Option<End>, StoreError> {
    Ok(Some(match (kind, value) {
        (None, None) => return Ok(None),
        (Some("exited"), Some(code)) => End::Exited(code),
        (Some("signalled"), Some(signal)) => End::Signalled(signal),
        (Some("out_of_memory"), None) => End::OutOfMemory,
        (Some("deadline"), None) => End::Deadline,
        (Some("unknown"), None) => End::Unknown,
        (kind, _) => return Err(unreadable("end_kind", kind.unwrap_or("none"))),
    }))
}

/// An endpoint as `sandboxes.channel_endpoint` holds it. A path that is not UTF-8 has no such text.
pub(crate) fn endpoint_text(endpoint: &Endpoint) -> Result<String, StoreError> {
    match endpoint {
        Endpoint::Unix(path) => path
            .to_str()
            .map(|p| format!("unix:{p}"))
            .ok_or_else(|| StoreError::Refused("a sandbox's socket path is not UTF-8".to_owned())),
        Endpoint::Tcp(address) => Ok(format!("tcp:{address}")),
    }
}

fn parse_endpoint(text: &str) -> Result<Endpoint, StoreError> {
    match text.split_once(':') {
        Some(("unix", path)) => Some(Endpoint::Unix(PathBuf::from(path))),
        Some(("tcp", address)) => address.parse().ok().map(Endpoint::Tcp),
        _ => None,
    }
    .ok_or_else(|| unreadable("channel_endpoint", text))
}

/// The results of a request, as `sandboxes.results` holds them.
#[must_use]
pub fn results(results: &[ResultFile]) -> Value {
    results
        .iter()
        .map(|result| {
            json!({
                "path": result.path.as_str(),
                "name": result.name.as_str(),
                "max_size": result.max_size,
            })
        })
        .collect()
}

/// Reads back what [`results`] wrote.
fn parse_results(text: &str) -> Result<Vec<ResultFile>, StoreError> {
    #[derive(Deserialize)]
    struct Stored {
        path: String,
        name: FileName,
        max_size: u64,
    }
    let stored: Vec<Stored> =
        serde_json::from_str(text).map_err(|_| unreadable("results", "a value"))?;
    stored
        .into_iter()
        .map(|result| {
            Ok(ResultFile {
                path: HomePath::try_from(result.path)
                    .map_err(|_| unreadable("results", "a path"))?,
                name: result.name,
                max_size: result.max_size,
            })
        })
        .collect()
}

fn object(text: &str, what: &str) -> Result<Map<String, Value>, StoreError> {
    serde_json::from_str(text).map_err(|e| StoreError::Refused(format!("{what} of a sandbox: {e}")))
}

fn number<T: TryFrom<i64>>(value: i64, what: &str) -> Result<T, StoreError> {
    T::try_from(value).map_err(|_| unreadable(what, &value.to_string()))
}

pub(crate) fn time(us: i64) -> Result<Timestamp, StoreError> {
    Timestamp::from_microsecond(us)
        .map_err(|e| StoreError::Refused(format!("a time of a sandbox: {e}")))
}

/// A length of time in microseconds, for a statement.
pub(crate) fn micros(length: SignedDuration) -> Result<i64, StoreError> {
    i64::try_from(length.as_micros())
        .map_err(|_| StoreError::Refused("a length of time is out of range".to_owned()))
}

fn unreadable(what: &str, value: &str) -> StoreError {
    StoreError::Refused(format!(
        "{what} of a sandbox holds {value:?}, which this version does not know"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attempt() -> TaskAttempt {
        TaskAttempt {
            job: JobId::from_uuid(Uuid::from_u128(2)),
            run: RunId::from_uuid(Uuid::from_u128(3)),
            task: "load".to_owned(),
            repair_pass: 1,
            attempt: 2,
        }
    }

    #[test]
    fn the_results_read_back() -> Result<(), Box<dyn std::error::Error>> {
        let given = vec![ResultFile {
            path: "target/run_results.json".parse()?,
            name: "run_results.json".parse()?,
            max_size: 5,
        }];
        assert_eq!(parse_results(&results(&given).to_string())?, given);
        assert_eq!(parse_results("[]")?, []);
        for bad in ["{}", r#"[{"path":"../a","name":"a","max_size":1}]"#] {
            assert!(parse_results(bad).is_err(), "{bad}");
        }
        Ok(())
    }

    #[test]
    fn what_it_is_for_reads_back() {
        let id = Uuid::from_u128;
        for by in [
            RequestedBy::Notebook(id(1)),
            RequestedBy::Run {
                job: JobId::from_uuid(id(2)),
                run: RunId::from_uuid(id(3)),
                task: "load".to_owned(),
                repair_pass: 1,
                attempt: 2,
            },
            RequestedBy::GitOperation {
                copy: id(4),
                operation: id(5),
                host: "git.example".to_owned(),
                port: 443,
            },
            RequestedBy::Ingest {
                attempt: attempt(),
                hosts: [SourceHost {
                    name: "api.example.com".to_owned(),
                    port: 443,
                }]
                .into(),
            },
            RequestedBy::Route {
                attempt: attempt(),
                routes: [ComputeRoute::SparkConnect, ComputeRoute::FlightSql].into(),
                packages: true,
            },
        ] {
            let stored = requested_by(&by);
            assert_eq!(parse_requested_by(&stored).ok(), Some(by));
        }
        for other in [
            json!({"kind": "app", "session": id(1)}),
            json!({"kind": "notebook"}),
            json!({"kind": "notebook", "session": id(1), "as": "x"}),
            json!(null),
            json!({"kind": "route", "packages": false, "routes": ["gateway"],
                "attempt": task_attempt(&attempt())}),
        ] {
            assert!(parse_requested_by(&other).is_err(), "{other}");
        }
    }

    #[test]
    fn every_end_and_endpoint_reads_back() {
        for end in [
            End::Exited(3),
            End::Signalled(9),
            End::OutOfMemory,
            End::Deadline,
            End::Unknown,
        ] {
            let (kind, value) = end_words(end);
            assert_eq!(parse_end(Some(kind), value).ok().flatten(), Some(end));
        }
        assert!(parse_end(Some("exited"), None).is_err());
        assert!(parse_end(Some("won"), None).is_err());
        for endpoint in [
            Endpoint::Unix("/run/a:b.sock".into()),
            Endpoint::Tcp(([10, 0, 0, 1], 9000).into()),
        ] {
            let text = endpoint_text(&endpoint).unwrap_or_default();
            assert_eq!(parse_endpoint(&text).ok(), Some(endpoint));
        }
        assert!(parse_endpoint("10.0.0.1:9000").is_err());
    }

    #[test]
    fn an_unknown_word_is_an_error() {
        assert!(parse_state("asleep").is_err());
        assert!(parse_stop("asleep").is_err());
        assert!(parse_profile("app").is_err());
    }

    #[test]
    fn a_long_problem_is_cut() {
        assert_eq!(
            problem(FAILED, &"ü".repeat(3000)).message.chars().count(),
            2000
        );
    }
}
