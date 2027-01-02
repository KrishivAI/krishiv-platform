// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Starting a sandbox: its files, the log writer, then the agent.
//!
//! ```text
//!   agent  stdout, stderr ──pipe──▶ stdin   log writer ──▶ logs/1/
//!          stdin          ──pipe──▶ stdout
//!          (how it ended)
//! ```
//!
//! The log writer runs first, so that nothing the agent prints is lost, and it outlives both the agent and
//! `platformd`. The sandbox itself holds the pipes only, never a file of the ring.

use std::fs::OpenOptions;
use std::io;
use std::net::{Ipv4Addr, TcpListener};
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::Duration;

use krishiv_platform_backend_common::{cgroup, cgroup::Cgroups, files, procfs};
use krishiv_platform_sandbox_backend::{Egress, Profile, SandboxError, SandboxSpec};
use krishiv_platform_types::PlatformId as _;
use krishiv_sandbox_protocol::{
    AgentConfig, Endpoint, Landlock, SandboxCommand, SandboxLimits, Sensitive,
};
use uuid::Uuid;

use crate::place::Place;
use crate::processes::wait_until;
use crate::record::{Process, Program};
use crate::{Inner, invalid, lock, shared, unavailable};

/// How long a started program may take to move into its cgroup.
const MOVE_LIMIT: Duration = Duration::from_secs(5);
/// The search path of the agent and the log writer.
const PATH: &str = "/usr/local/bin:/usr/bin:/bin";
/// The argument that makes the log writer read how the sandbox ended from its second pipe.
pub(crate) const NOTE_ARG: &str = "--note-on-stdout";
/// The agent's first argument.
pub(crate) const RUN_ARG: &str = "run";

/// What user code may read of this machine, as far as it exists.
///
/// Of `/etc` only what programs need: the rest may hold the configuration of `platformd`, which runs as the same
/// user.
const READABLE: [&str; 27] = [
    "/usr",
    "/lib",
    "/lib64",
    "/bin",
    "/sbin",
    "/proc",
    "/etc/alternatives",
    "/etc/ca-certificates",
    "/etc/fonts",
    "/etc/gai.conf",
    "/etc/group",
    "/etc/host.conf",
    "/etc/hosts",
    "/etc/ld.so.cache",
    "/etc/ld.so.conf",
    "/etc/ld.so.conf.d",
    "/etc/localtime",
    "/etc/mime.types",
    "/etc/nsswitch.conf",
    "/etc/passwd",
    "/etc/pki",
    "/etc/protocols",
    "/etc/python3",
    "/etc/resolv.conf",
    "/etc/services",
    "/etc/ssl",
    "/etc/timezone",
];

/// The variable that names the sandbox's directory to its user code. Without a cgroup, user code that outlived its
/// agent is found by it.
pub(crate) const DIR_VARIABLE: &str = "KRISHIV_SANDBOX_DIR";

/// Whether the spec lets the sandbox open network sockets.
pub(crate) fn has_network(spec: &SandboxSpec) -> bool {
    !matches!(spec.egress, Egress::DenyAll)
}

impl Inner {
    /// Makes the sandbox's files and starts its two programs. Whatever it leaves after an error, the caller clears.
    pub(crate) fn start(&self, place: &Place, spec: &SandboxSpec) -> Result<Process, SandboxError> {
        let id = spec.id.as_uuid();
        for dir in [place.home(), place.identity(), place.tmp(), place.logs()] {
            make_dir(&dir)?;
        }
        if spec.profile == Profile::Task {
            make_dir(&place.values())?;
        }
        let port = spec.has_server().then(free_port).transpose()?;
        let config = self.agent_config(place, spec, port);
        config
            .check()
            .map_err(|e| invalid(format!("the sandbox cannot be started: {e}")))?;
        let bytes = serde_json::to_vec(&config)
            .map_err(|e| unavailable(format!("the agent's configuration: {e}")))?;
        let path = place.agent_config();
        files::write_replace(&path, &bytes, 0o600).map_err(|e| at(&path, &e))?;

        let (output, printed) = pipe()?;
        let (notes, noted) = pipe()?;
        let writer = self.start_writer(place, id, output, notes)?;

        let mut agent = self.command(
            self.cgroups.as_ref(),
            id,
            &self.config.agent,
            &[RUN_ARG.into(), path],
        );
        if let Some(cgroups) = &self.cgroups {
            cgroups
                .prepare(id, spec.size.memory_bytes, spec.size.cpu_millis)
                .map_err(shared)?;
        }
        let errors = printed
            .try_clone()
            .map_err(|e| unavailable(format!("the sandbox's output pipe: {e}")))?;
        agent
            .current_dir("/")
            .stdin(noted)
            .stdout(printed)
            .stderr(errors)
            .process_group(0);
        let agent = self.spawn(self.cgroups.as_ref(), id, agent, "the sandbox's agent")?;
        Ok(Process::new(agent, writer))
    }

    fn start_writer(
        &self,
        place: &Place,
        id: Uuid,
        output: io::PipeReader,
        notes: io::PipeReader,
    ) -> Result<Program, SandboxError> {
        let ring = place.ring();
        krishiv_platform_logring::make_ring_dir(&ring).map_err(|e| at(&ring, &e))?;
        let path = place.writer_errors();
        let errors = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| at(&path, &e))?;
        let cgroups = self.cgroups.as_ref().map(Cgroups::writers);
        if let Some(cgroups) = &cgroups {
            cgroups.prepare_writer(id).map_err(shared)?;
        }
        let mut writer = self.command(
            cgroups.as_ref(),
            id,
            &self.config.log_writer,
            &[ring, NOTE_ARG.into()],
        );
        writer
            .current_dir(place.dir())
            .stdin(output)
            .stdout(notes)
            .stderr(errors);
        let writer = self.spawn(cgroups.as_ref(), id, writer, "the log writer")?;
        if procfs::alive(writer.pid, writer.ticks) {
            return Ok(writer);
        }
        let said = std::fs::read_to_string(&path).unwrap_or_default();
        Err(unavailable(format!(
            "the log writer ended before the sandbox started: {}",
            said.trim()
        )))
    }

    /// The command that runs `program` with `args`, in the sandbox's cgroup where there is one.
    fn command(
        &self,
        cgroups: Option<&Cgroups>,
        id: Uuid,
        program: &Path,
        args: &[PathBuf],
    ) -> Command {
        let mut command = if let Some(cgroups) = cgroups {
            cgroups.command(id, program, args)
        } else {
            let mut command = Command::new(program);
            command.args(args);
            command
        };
        command.env_clear().env("PATH", PATH);
        command
    }

    /// Starts `command` and waits until it is in its cgroup. The command is dropped here, and with it this
    /// process's ends of the pipes: the log writer sees the end of the output only when the sandbox's own are closed.
    fn spawn(
        &self,
        cgroups: Option<&Cgroups>,
        id: Uuid,
        mut command: Command,
        what: &str,
    ) -> Result<Program, SandboxError> {
        let child = command
            .spawn()
            .map_err(|e| unavailable(format!("{what} did not start: {e}")))?;
        drop(command);
        let pid = i32::try_from(child.id()).map_err(|e| unavailable(format!("{what}: {e}")))?;
        // Its start time is there for as long as nobody has collected it, also when it has ended already.
        let ticks = procfs::proc_stat(pid).map(|(_, ticks)| ticks);
        let mut child = self.keep(child, cgroups, id, pid, what)?;
        let Some(ticks) = ticks else {
            let _ = child.kill();
            lock(&self.children).push(child);
            return Err(unavailable(format!("{what} has no entry in /proc")));
        };
        lock(&self.children).push(child);
        Ok(Program { pid, ticks })
    }

    /// Waits until `child` is in the cgroup. On a failure the child is ended and kept to be collected.
    fn keep(
        &self,
        mut child: Child,
        cgroups: Option<&Cgroups>,
        id: Uuid,
        pid: i32,
        what: &str,
    ) -> Result<Child, SandboxError> {
        let Some(cgroups) = cgroups else {
            return Ok(child);
        };
        let mut problem = None;
        let settled = wait_until(MOVE_LIMIT, || match cgroups.contains(id, pid) {
            Ok(true) => true,
            Ok(false) => match child.try_wait() {
                Ok(None) => false,
                Ok(Some(status)) => {
                    if cgroup::failed_move(false, status.code().unwrap_or_default()) {
                        problem = Some(unavailable(format!("{what} could not enter its cgroup")));
                    }
                    true
                }
                Err(e) => {
                    problem = Some(unavailable(format!("{what}: {e}")));
                    true
                }
            },
            Err(e) => {
                problem = Some(shared(e));
                true
            }
        });
        if !settled {
            problem = Some(unavailable(format!(
                "{what} did not enter its cgroup in time"
            )));
        }
        let Some(problem) = problem else {
            return Ok(child);
        };
        let _ = child.kill();
        lock(&self.children).push(child);
        Err(problem)
    }

    /// What the agent is told. `port` is the one of the spec's server.
    fn agent_config(&self, place: &Place, spec: &SandboxSpec, port: Option<u16>) -> AgentConfig {
        let mut env = spec.env.clone();
        // `/tmp` is closed to the sandbox: it belongs to everybody on this machine.
        env.entry("TMPDIR".to_owned())
            .or_insert_with(|| place.tmp().display().to_string());
        env.insert(DIR_VARIABLE.to_owned(), place.dir().display().to_string());
        let mut read: Vec<PathBuf> = READABLE.iter().map(PathBuf::from).collect();
        read.push(self.config.helper.clone());
        read.extend(self.config.runtimes.iter().cloned());
        read.retain(|path| path.exists());
        let mut write = vec![place.home(), place.tmp()];
        if spec.profile == Profile::Task {
            write.push(place.values());
        }
        AgentConfig {
            version: AgentConfig::VERSION,
            sandbox: spec.id.to_string(),
            bootstrap: Sensitive::new(spec.bootstrap.expose()),
            endpoint: Endpoint::Unix {
                path: place.socket(),
                peers: vec![self.uid],
            },
            identity_dir: place.identity(),
            home: place.home(),
            values_file: (spec.profile == Profile::Task).then(|| place.values().join("values")),
            user: None,
            command: spec.command.clone().map(|argv| SandboxCommand {
                argv,
                is_work: port.is_none(),
                port,
            }),
            env,
            deadline_ms: spec.hard_limit_at.as_millisecond(),
            limits: SandboxLimits {
                inet: has_network(spec),
                read,
                write,
                landlock: Landlock::BestEffort,
            },
            helper: self.config.helper.clone(),
            cgroup: self
                .cgroups
                .as_ref()
                .map(|cgroups| cgroups.path(spec.id.as_uuid())),
            end_on_stdin: true,
            end_file: None,
            // Its log ring counts what it drops.
            start_mark: None,
        }
    }
}

/// A loopback port nobody has now. Every sandbox here shares this machine's ports: another program may take it before
/// the server does, and can open the server's port. That is one of the reasons why this backend separates nobody.
fn free_port() -> Result<u16, SandboxError> {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .and_then(|listener| listener.local_addr())
        .map(|address| address.port())
        .map_err(|e| unavailable(format!("no port for the sandbox's server: {e}")))
}

fn make_dir(path: &Path) -> Result<(), SandboxError> {
    files::make_dir(path).map_err(|e| at(path, &e))
}

fn pipe() -> Result<(io::PipeReader, io::PipeWriter), SandboxError> {
    io::pipe().map_err(|e| unavailable(format!("a pipe for the sandbox: {e}")))
}

/// A file step that failed.
pub(crate) fn at(path: &Path, e: &io::Error) -> SandboxError {
    unavailable(format!("{}: {e}", path.display()))
}
