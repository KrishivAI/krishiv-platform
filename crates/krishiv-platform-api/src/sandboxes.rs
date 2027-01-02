// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! How a module of `platformd` gets a sandbox: the jobs runner one for each Python task attempt, the kernel service
//! one for each notebook session. The sandbox manager implements [`SandboxService`]; its callers meet it here,
//! because module crates never depend on each other.
//!
//! A caller asks for a sandbox, [keeps](SandboxService::keep) it while it wants it, and stops it. Nothing a caller
//! does or fails to do leaves a sandbox behind: one that is not kept ends with its lease.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use jiff::Timestamp;
use krishiv_platform_sandbox_backend::{End, Endpoint, Image, Mount, Profile, SandboxSize};
use krishiv_platform_types::{
    ApiError, ComputeId, JobId, OrgId, PersonId, RunId, SandboxId, Secret, ServicePrincipalId,
    WorkspaceId,
};
use krishiv_sandbox_protocol::FileName;
use uuid::Uuid;

/// How long a sandbox lives after its last keep.
pub const LEASE: Duration = Duration::from_secs(120);

/// How often a caller keeps a sandbox it wants.
pub const KEEP_EVERY: Duration = Duration::from_secs(30);

/// Whose rights a sandbox's code has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SandboxOwner {
    /// A person: a notebook's reader, or a job that runs as one.
    Person(PersonId),
    /// A service principal a job runs as.
    ServicePrincipal(ServicePrincipalId),
}

/// Which sandbox: its id and the workspace it is in. A caller has all three, and the store sees a workspace's rows only
/// when it is told the workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SandboxKey {
    /// The organization.
    pub org: OrgId,
    /// The workspace.
    pub workspace: WorkspaceId,
    /// The sandbox.
    pub id: SandboxId,
}

/// One attempt of a run's task.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TaskAttempt {
    /// The job.
    pub job: JobId,
    /// The run.
    pub run: RunId,
    /// The task's key in the job.
    pub task: String,
    /// The repair pass, 0 for the run itself. Attempts count from 1 again in each pass.
    pub repair_pass: u32,
    /// The attempt in the pass, from 1.
    pub attempt: u32,
}

/// A host outside the cell and the one port it is reached on, over TLS.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SourceHost {
    /// Its exact name.
    pub name: String,
    /// The port.
    pub port: u16,
}

/// An interface of the run's compute, reached through the router's port for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ComputeRoute {
    /// Spark Connect.
    SparkConnect,
    /// Flight SQL.
    FlightSql,
}

impl ComputeRoute {
    /// The name of its in-cell endpoint.
    #[must_use]
    pub const fn endpoint(self) -> &'static str {
        match self {
            Self::SparkConnect => "connect",
            Self::FlightSql => "flight-sql",
        }
    }
}

/// The object a sandbox was made for.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RequestedBy {
    /// A notebook's session, by the session's id.
    Notebook(Uuid),
    /// One attempt of a run's task.
    Run {
        /// The job.
        job: JobId,
        /// The run.
        run: RunId,
        /// The task's key in the job.
        task: String,
        /// The repair pass, 0 for the run itself. Attempts count from 1 again in each pass.
        repair_pass: u32,
        /// The attempt in the pass, from 1.
        attempt: u32,
    },
    /// One operation on a Git working copy. It reaches its repository's host and no other, and has no compute.
    GitOperation {
        /// The working copy.
        copy: Uuid,
        /// The operation.
        operation: Uuid,
        /// The repository's host. A person chose it: the egress proxy decides whether the address is a safe one.
        host: String,
        /// The port it is reached on, over TLS.
        port: u16,
    },
    /// One attempt of a task that reads a source outside the cell. It reaches the source's hosts and nothing else:
    /// no compute, no endpoint of the cell, and no token of the platform is ever put into it.
    Ingest {
        /// The attempt.
        attempt: TaskAttempt,
        /// The hosts of the connector's manifest, at most [`MAX_SOURCE_HOSTS`]. The workspace's network has to allow
        /// every one.
        hosts: BTreeSet<SourceHost>,
    },
    /// One attempt of a task that sends its work to its compute, as dbt and a pipeline's Python graph do. Inside the
    /// cell it reaches the routes it names and nothing else.
    Route {
        /// The attempt.
        attempt: TaskAttempt,
        /// The interfaces of the compute it uses, at least one.
        routes: BTreeSet<ComputeRoute>,
        /// Whether it may also reach the package hosts an admin has listed, as far as the workspace's network allows
        /// them. Without it, or with none listed, it reaches nothing outside the cell.
        packages: bool,
    },
}

/// The most a request's secret files may hold, names and contents together. They all go in one frame of the control
/// channel, because the first one lets the code start; text that JSON has to escape still fits it at this size.
pub const MAX_SECRET_FILES: usize = 128 * 1024;

/// How many secret files one request may have. Each has JSON of its own around it, which [`MAX_SECRET_FILES`] does not
/// count; with both limits the files always fit one frame.
pub const MAX_SECRET_FILE_COUNT: usize = 64;

/// How many hosts one ingest may name. They are kept with the sandbox and go to the egress proxy.
pub const MAX_SOURCE_HOSTS: usize = 64;

/// How many files one request may put into a task's home.
pub const MAX_FILE_COUNT: usize = 32;

/// The most the files a request puts into a task's home may hold together. A larger or deeper tree comes as one
/// archive, which the task's own command unpacks.
pub const MAX_FILES: usize = 32 * 1024 * 1024;

/// How many files of a task one request may have kept.
pub const MAX_RESULT_COUNT: usize = 8;

/// The largest file of a task that is kept.
pub const MAX_RESULT: u64 = 32 * 1024 * 1024;

/// The most the kept files of one task may hold together, by the sizes the request names.
pub const MAX_RESULTS: u64 = 64 * 1024 * 1024;

/// Why a text is not a [`HomePath`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "a path in the home is relative and at most {max} bytes, without a backslash, control characters, and empty, `.` \
     and `..` parts",
    max = HomePath::MAX_LEN
)]
pub struct HomePathError;

/// Where a file is in a sandbox, below its home. It names no place outside.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HomePath(String);

impl HomePath {
    /// The longest path, in bytes.
    pub const MAX_LEN: usize = 512;
    /// The longest name of a folder or a file on it, in bytes: what Linux takes.
    pub const MAX_PART: usize = 255;

    /// The path as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether `other` is a file in a folder of this name, so that not both can be there.
    #[must_use]
    pub fn is_folder_of(&self, other: &Self) -> bool {
        other
            .0
            .strip_prefix(&self.0)
            .is_some_and(|rest| rest.starts_with('/'))
    }
}

impl TryFrom<String> for HomePath {
    type Error = HomePathError;

    fn try_from(text: String) -> Result<Self, HomePathError> {
        let ok = text.len() <= Self::MAX_LEN
            && !text.chars().any(|c| c.is_control() || c == '\\')
            && text
                .split('/')
                .all(|part| !matches!(part, "" | "." | "..") && part.len() <= Self::MAX_PART);
        if ok {
            Ok(Self(text))
        } else {
            Err(HomePathError)
        }
    }
}

impl std::str::FromStr for HomePath {
    type Err = HomePathError;

    fn from_str(text: &str) -> Result<Self, HomePathError> {
        Self::try_from(text.to_owned())
    }
}

/// The content of a file for a task's home. Its `Debug` shows the length only: it is the customer's.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct InputFile(pub Vec<u8>);

impl fmt::Debug for InputFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} bytes", self.0.len())
    }
}

/// A file of a task that is kept when its command has ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultFile {
    /// Where the task's command writes it. A link is not followed, there or on the way.
    pub path: HomePath,
    /// The name it is kept under. Each result of a request has its own.
    pub name: FileName,
    /// The most bytes it may have; a larger one is not kept.
    pub max_size: u64,
}

/// A request for a sandbox.
#[derive(Debug, Clone)]
pub struct CreateSandbox {
    /// The new sandbox's id, chosen by the caller ([`SandboxService::create`] says why).
    pub id: SandboxId,
    /// The organization.
    pub org: OrgId,
    /// The workspace.
    pub workspace: WorkspaceId,
    /// Whose rights its code has.
    pub owner: SandboxOwner,
    /// The compute its workspace token is good at, and no other. [`SandboxService::set_compute`] changes it. A
    /// notebook, a run and a route must have one; a Git operation and an ingest must not, and get no workspace token.
    pub compute: Option<ComputeId>,
    /// What it is for.
    pub requested_by: RequestedBy,
    /// Its profile, which fixes its network and its limits: a caller cannot name either.
    pub profile: Profile,
    /// Its size.
    pub size: SandboxSize,
    /// Its image; the workspace's own without one.
    pub image: Option<Image>,
    /// The command of a [`Profile::Task`]. A session has none.
    pub command: Option<Vec<String>>,
    /// Variables of its code. **Never a secret**: the row and the backend hold them in the clear.
    pub env: BTreeMap<String, String>,
    /// Folders put into it. The caller has checked that the owner may read (and write) them.
    pub mounts: Vec<Mount>,
    /// Secrets, as files of the identity directory. They go to the sandbox over its control channel only: no
    /// backend, row or log sees them. A name of [`FileName::PLATFORM`] is refused, and so is more than
    /// [`MAX_SECRET_FILES`] or [`MAX_SECRET_FILE_COUNT`].
    pub secret_files: BTreeMap<FileName, Secret>,
    /// Files put into the sandbox's home before its command starts, for a job's task only. **Never a secret**: the code
    /// may change them and what it starts may read them. At most [`MAX_FILE_COUNT`], and [`MAX_FILES`] together.
    pub files: BTreeMap<HomePath, InputFile>,
    /// Files of a job's task that are kept with its log when its command has ended, whatever its exit code. One that is
    /// not there is no failure, and neither is one that cannot be kept. [`SandboxView::results`] names what is kept, once
    /// the sandbox is [`SandboxState::Destroyed`]. The task's code decides what is in them. At most [`MAX_RESULT_COUNT`], of
    /// [`MAX_RESULT`] each and [`MAX_RESULTS`] together. A sandbox that is stopped, or lost, keeps none.
    pub results: Vec<ResultFile>,
    /// A task's timeout. The profile's hard limit caps it.
    pub deadline: Option<Duration>,
    /// Until when a new sandbox may be written down; later the answer is `503 unavailable`. It is checked by the
    /// database's clock just before the commit, which can end a few seconds later, so the caller leaves room for that
    /// before its own hold on the work ends. A sandbox that is there already is answered as ever.
    pub not_after: Option<Timestamp>,
}

impl CreateSandbox {
    /// The key of the sandbox it asks for.
    #[must_use]
    pub const fn key(&self) -> SandboxKey {
        SandboxKey {
            org: self.org,
            workspace: self.workspace,
            id: self.id,
        }
    }
}

/// Where a sandbox is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SandboxState {
    /// Written, and not yet taken by a backend.
    Requested,
    /// A backend makes it.
    Starting,
    /// Its agent answers. A task's command runs, or has ended and its end is about to be recorded.
    Running,
    /// It is being ended.
    Stopping,
    /// It has ended. Final.
    Destroyed,
    /// No backend may run it, or a limit is reached. Final.
    Refused,
    /// It did not start. It is being cleaned up.
    Failed,
}

impl SandboxState {
    /// Whether it will not change any more.
    #[must_use]
    pub const fn is_final(self) -> bool {
        matches!(self, Self::Destroyed | Self::Refused)
    }
}

/// Why the platform ended a sandbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StopReason {
    /// Nothing used it for its idle limit.
    Idle,
    /// The profile's hard limit.
    Lifetime,
    /// The task's [`CreateSandbox::deadline`].
    Deadline,
    /// Nobody kept it.
    Lease,
    /// Its owner, or the module that made it, stopped it.
    Owner,
    /// An admin stopped it, or its owner lost the right to it.
    Admin,
    /// The backend lost it.
    BackendLost,
}

/// Why a sandbox was refused or did not start, for whoever asked for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxProblem {
    /// The error class (`KRISHIV_SANDBOX_NO_BACKEND`).
    pub class: &'static str,
    /// What is wrong, in words: what each backend lacks, which limit is reached. Never a secret or an output.
    pub message: String,
}

/// A sandbox as its caller sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxView {
    /// Its id.
    pub id: SandboxId,
    /// Its state.
    pub state: SandboxState,
    /// Where its agent listens, once running.
    pub endpoint: Option<Endpoint>,
    /// How its code ended. `None` while it runs, **and on a finished sandbox whose end nobody recorded**: a task
    /// attempt without an end has failed, and its exit code is not known.
    pub end: Option<End>,
    /// Why the platform ended it; `None` when its code ended by itself.
    pub stop: Option<StopReason>,
    /// Why, in [`SandboxState::Refused`] and [`SandboxState::Failed`], and on one that was `Failed` before it was
    /// [`SandboxState::Destroyed`].
    pub problem: Option<SandboxProblem>,
    /// When it ended.
    pub finished_at: Option<Timestamp>,
    /// The names of its [`CreateSandbox::results`] that are kept; complete and final once it is
    /// [`SandboxState::Destroyed`]. **A name that is not here is no result**, also when a file of that name is beside
    /// the task's log: a write that the manager gave up on can land there later. A sandbox that names any can be read
    /// as long as the logs of its run are there.
    pub results: Vec<FileName>,
}

/// The future a [`SandboxService`] answers with.
pub type SandboxFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, ApiError>> + Send + 'a>>;

/// The sandbox manager, as the modules of `platformd` call it. The callers have checked the access of whoever asked
/// them; the manager checks the limits and the policy.
pub trait SandboxService: Send + Sync + 'static {
    /// Make a sandbox. The answer comes as soon as it is written down, in [`SandboxState::Requested`]; it runs
    /// later, or is refused ([`SandboxView::problem`] says why).
    ///
    /// **A repeat is safe.** The caller chooses the id and stores it before it calls. When the answer is lost it
    /// calls again with the same request, or asks with [`get`](Self::get): an id that exists answers the sandbox as
    /// it is now and starts nothing. So one attempt of a task never runs in two sandboxes. Only the owner, the
    /// workspace and the [`RequestedBy`] are compared: a repeat that differs in its size, deadline or compute gets the
    /// first sandbox as it is.
    ///
    /// **A lost start fails.** The secrets are only in the process that took the request. When it ends before they
    /// are delivered, nothing can finish the start, and a repeat with the same id does not: the sandbox ends as
    /// [`SandboxState::Failed`], then [`SandboxState::Destroyed`], with a [`SandboxView::problem`]. It never stays in
    /// [`SandboxState::Requested`]. The caller tries again with a new id.
    ///
    /// # Errors
    /// `invalid_request` for a request that cannot be right, or an id that exists for another owner, workspace or
    /// [`RequestedBy`]; and the store's errors.
    fn create(&self, request: CreateSandbox) -> SandboxFuture<'_, SandboxView>;

    /// Say that the sandbox is still wanted: it lives for [`LEASE`] from now. Call it every [`KEEP_EVERY`].
    ///
    /// # Errors
    /// `not_found`, and `not_ready` for one that is ending or has ended.
    fn keep(&self, key: SandboxKey) -> SandboxFuture<'_, ()>;

    /// The sandbox as it is now.
    ///
    /// # Errors
    /// `not_found`.
    fn get(&self, key: SandboxKey) -> SandboxFuture<'_, SandboxView>;

    /// The sandbox's code works with another compute from now on: the token it holds is replaced by one for
    /// `compute`, and the owner's right to use a compute is asked for this one. The caller has checked that the owner
    /// may use it.
    ///
    /// # Errors
    /// `not_found`, and `not_ready` for one that is ending or has ended.
    fn set_compute(&self, key: SandboxKey, compute: ComputeId) -> SandboxFuture<'_, ()>;

    /// End the sandbox. `Ok` means the end is on its way; stopping one that has ended changes nothing.
    ///
    /// # Errors
    /// `not_found`.
    fn stop(&self, key: SandboxKey, reason: StopReason) -> SandboxFuture<'_, ()>;
}

impl fmt::Debug for dyn SandboxService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SandboxService")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use krishiv_platform_types::{ErrorCode, PlatformId};

    /// A manager that refuses every create, to hold the trait as its callers do.
    struct Refuses;

    impl SandboxService for Refuses {
        fn create(&self, _: CreateSandbox) -> SandboxFuture<'_, SandboxView> {
            Box::pin(async { Err(ApiError::new(ErrorCode::InvalidRequest, "no")) })
        }
        fn keep(&self, _: SandboxKey) -> SandboxFuture<'_, ()> {
            Box::pin(async { Ok(()) })
        }
        fn get(&self, key: SandboxKey) -> SandboxFuture<'_, SandboxView> {
            Box::pin(async move {
                Ok(SandboxView {
                    id: key.id,
                    state: SandboxState::Requested,
                    endpoint: None,
                    end: None,
                    stop: None,
                    problem: None,
                    finished_at: None,
                    results: Vec::new(),
                })
            })
        }
        fn set_compute(&self, _: SandboxKey, _: ComputeId) -> SandboxFuture<'_, ()> {
            Box::pin(async { Ok(()) })
        }

        fn stop(&self, _: SandboxKey, _: StopReason) -> SandboxFuture<'_, ()> {
            Box::pin(async { Ok(()) })
        }
    }

    #[tokio::test]
    async fn a_module_holds_the_manager_as_an_object_and_a_request_prints_no_secret()
    -> Result<(), Box<dyn std::error::Error>> {
        let manager: std::sync::Arc<dyn SandboxService> = std::sync::Arc::new(Refuses);
        let request = CreateSandbox {
            id: SandboxId::from_uuid(Uuid::nil()),
            org: OrgId::from_uuid(Uuid::nil()),
            workspace: WorkspaceId::from_uuid(Uuid::nil()),
            owner: SandboxOwner::Person(PersonId::from_uuid(Uuid::nil())),
            compute: Some(ComputeId::from_uuid(Uuid::nil())),
            requested_by: RequestedBy::Run {
                job: JobId::from_uuid(Uuid::nil()),
                run: RunId::from_uuid(Uuid::nil()),
                task: "load".into(),
                repair_pass: 0,
                attempt: 1,
            },
            profile: Profile::Task,
            size: SandboxSize {
                cpu_millis: 1000,
                memory_bytes: 1 << 30,
                disk_bytes: 1 << 30,
            },
            image: None,
            command: Some(vec!["python".into()]),
            env: BTreeMap::new(),
            mounts: Vec::new(),
            secret_files: BTreeMap::from([("db".parse()?, Secret::new("hunter2"))]),
            files: BTreeMap::from([("in/a.txt".parse()?, InputFile(b"hunter2".to_vec()))]),
            results: Vec::new(),
            deadline: Some(Duration::from_secs(60)),
            not_after: None,
        };
        assert!(!format!("{request:?}").contains("hunter2"));
        let key = request.key();
        assert!(manager.create(request).await.is_err());
        let view = manager.get(key).await.map_err(|e| format!("{e:?}"))?;
        assert!(!view.state.is_final());
        Ok(())
    }

    /// The worst content: every byte becomes six in JSON. The platform's own files come on top.
    #[test]
    fn the_most_secret_files_fit_one_frame() -> Result<(), Box<dyn std::error::Error>> {
        use krishiv_sandbox_protocol::{
            ControlRequest, IdentityFile, PutIdentity, Sensitive, encode,
        };
        let file = |name: &str, byte: &str, len: usize| -> Result<_, Box<dyn std::error::Error>> {
            Ok(IdentityFile {
                name: name.parse()?,
                content: Sensitive::new(byte.repeat(len)),
            })
        };
        // The longest names, counted as the contents are; the first file has all the content.
        let name = |n: usize| format!("{n:0>width$}", width = FileName::MAX_LEN);
        let content = MAX_SECRET_FILES - MAX_SECRET_FILE_COUNT * FileName::MAX_LEN;
        let mut files = vec![
            file("token", "t", 8 * 1024)?,
            file("trust.pem", "c", 64 * 1024)?,
            file(&name(0), "\u{1}", content)?,
        ];
        for n in 1..MAX_SECRET_FILE_COUNT {
            files.push(file(&name(n), "", 0)?);
        }
        encode(&ControlRequest::PutIdentity(PutIdentity {
            files,
            remove: Vec::new(),
        }))?;
        Ok(())
    }

    #[test]
    fn a_home_path_names_nothing_outside_the_home() {
        for path in ["a", ".profile", "target/run results.json", "a/..b/c.", "ü"] {
            assert_eq!(
                path.parse::<HomePath>().as_ref().map(HomePath::as_str),
                Ok(path)
            );
        }
        // Bytes count, not letters.
        let part = format!("{}a", "ü".repeat(HomePath::MAX_PART / 2));
        assert_eq!(part.len(), HomePath::MAX_PART);
        for path in [part.clone(), format!("{part}/{part}")] {
            assert!(path.parse::<HomePath>().is_ok(), "{path:?}");
        }
        let (folder, file) = (format!("{part}b/a"), format!("a/{part}b"));
        let long = vec!["a"; HomePath::MAX_LEN / 2 + 1].join("/");
        assert_eq!(long.len(), HomePath::MAX_LEN + 1);
        for path in [
            "", "/", "/a", "a/", "a//b", ".", "..", "./a", "a/./b", "../a", "a/../b", "a/..",
            "a\\b", "a\0b", "a\nb", &long, &folder, &file,
        ] {
            assert_eq!(path.parse::<HomePath>(), Err(HomePathError), "{path:?}");
        }
    }

    #[test]
    fn a_folder_is_told_from_a_name_that_starts_alike() -> Result<(), HomePathError> {
        let folder: HomePath = "a/b".parse()?;
        assert!(folder.is_folder_of(&"a/b/c".parse()?));
        for other in ["a/b", "a/bc", "a", "b/a/b/c"] {
            assert!(!folder.is_folder_of(&other.parse()?), "{other}");
        }
        Ok(())
    }

    #[test]
    fn a_missed_keep_does_not_end_a_sandbox() {
        assert!(LEASE >= KEEP_EVERY * 3);
    }
}
