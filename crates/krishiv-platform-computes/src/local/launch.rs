// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The launch step of `compute.local_users`: the `krishiv-launch` helper binary, which changes to a member's user
//! and execs the engine.
//!
//! **Why a helper and not the forked child of `platformd`.** The spec's step makes direct system calls in the child
//! between `fork` and `execve`; in Rust that is `CommandExt::pre_exec`, which is `unsafe`, and the platform forbids
//! `unsafe_code` everywhere. So `platformd` (which holds `CAP_SETUID CAP_SETGID` as ambient capabilities, nothing
//! else, no file capabilities) execs this small helper, and the helper, a **single-threaded** process from its own
//! `execve`, makes the same calls with rustix's per-thread functions, which for a process of one thread are the
//! process's ids *(CM-T3; mine)*. The helper refuses to run with more than one thread.
//!
//! **`run`**: `krishiv-launch run --uid <uid> [--cgroup-procs <path>] -- <engine> [<arg>...]`. In order:
//! 0. in the cgroup form, first of all, the helper writes its own pid into the member's `cgroup.procs` while it is
//!    still `platformd`'s user, which owns the delegated subtree (this replaces the `/bin/sh` trampoline of the
//!    form without users), so nothing of the member runs outside its cgroup; a failed write exits [`MOVE_FAILED`];
//! 1. one thread, and no descriptor open but 0, 1 and 2 (everything std opens is close-on-exec, so this holds for
//!    `platformd`'s spawn; anything else is refused, never closed blindly);
//! 2. the uid is checked against the root-owned files themselves, never against its arguments:
//!    [`COMPUTE_USERS_FILE`] (the uid must be in the range), [`SANDBOX_USERS_FILE`] when it exists (no overlap),
//!    not 0, not the helper's own uid (`platformd`'s); the group is the uid's `/etc/passwd` entry's, never 0;
//! 3. the engine must be a regular file that it and every directory above it are root's and not group- or
//!    other-writable ([`check_root_owned`]), so a stolen `platformd` cannot run a program of its own as a
//!    member's user *(reading mine: the spec's "fixed `krishiv server` path", with one binary per engine
//!    version)*;
//! 4. `setgroups([])`, `setresgid`, `setresuid` (real, effective, saved), then the ambient set cleared and the
//!    permitted, effective and inheritable sets emptied explicitly (a change between two non-zero uids clears none
//!    of them, and ambient capabilities survive `execve`), then `no_new_privs`; each read back and checked;
//! 5. `execve` of the engine with the arguments and the environment it was given (`platformd` clears it).
//!
//! Any refusal prints one line to stderr and exits [`REFUSED`]; the engine never runs. The member's stderr is its
//! `logs/stderr.log`, or with `LocalConfig::log_writer` set its shared log ring in `logs/` (read through
//! `krishiv-platform-logring`).
//!
//! **`signal`** and **`clean`**: a member that runs as its own user cannot be signalled by `platformd` (no
//! `CAP_KILL`), so its signals go through the helper too, after steps 1, 2 and 4 (no engine), where step 4 changes
//! the **effective** uid and gid only: the real and saved uid stay `platformd`'s, so the member's own code cannot
//! signal (stop, kill) the helper, since `kill(2)` needs the sender's real or effective uid to be the target's
//! real or saved uid, while the helper's signals and opens act as the member's user (Fable 11fded480 F1). With its
//! real uid `platformd`'s, the helper could also signal `platformd`'s own processes, so every signal it sends to
//! one process goes through a pidfd opened **before** the process's start time or ids are read, so a pid reused
//! after that read is never signalled (the group signal goes by number: see `send`). The wall is the signal one
//! only: the member's code can still lower the helper's scheduling (`setpriority`, `sched_setscheduler`,
//! `sched_setaffinity` compare the caller's effective uid with the target's effective or real uid), which slows a
//! helper but cannot stop it:
//! - `krishiv-launch signal --uid <uid> --pid <pid> --ticks <start ticks> --signal TERM|HUP|KILL [--group]`: as the
//!   member's user, signals the process (or its group) only while `/proc/<pid>/stat` still shows that start time (a
//!   zombie leader included, so its group can still be ended); a process that is gone is not an error. This is's
//!   `stop` helper (the graceful stop, and the trust renewal's `SIGHUP`);
//! - `krishiv-launch clean --uid <uid> [--dir <member directory>]`: as the member's user, ends every process of
//!   the user (the hard stop where no cgroup is delegated), then removes everything inside the directory and
//!   keeps the directory, which is `platformd`'s and is then removed by `platformd` with `rmdir`. Rustix has no
//!   `kill(-1, ..)`, so the helper walks `/proc` and sends `SIGSTOP`, then `SIGKILL`, to every process whose real
//!   or saved uid is the member's, pass after pass until a pass finds none (it refuses a `/proc` mounted with `hidepid`, whose listing can leave
//!   a process of the user out) *(reading mine; the kernel lets the user signal only
//!   its own processes, so a pid read wrong is refused, never another user's process)*.
//!
//! **`read`**: `krishiv-launch read --uid <uid> --dir <events dir> [--segment <n> [--from <offset>] [--max
//! <bytes>]]`, after steps 1, 2 and 4: as the member's user, lists the segments of the member's event file or
//! streams a window of one on stdout, never through a link and never anything but a regular file
//! (`local/events.rs`, until engine need CM-E3).
//!
//! **`key`** and **`groups`**: `krishiv-launch key --uid <uid> --dir <member directory>`, after steps 1, 2 and 4: as
//! the member's user, reads the member's private key on stdin (at most [`super::own_file::MAX_BYTES`]) and writes it
//! as `<dir>/key.pem`, mode `0600`, the member's own file, which is what the engine accepts for a key
//! (`local/own_file.rs`, HQ1-2 4b). `groups` does the same with the resource-group file, `resource-groups.json`,
//! which the engine replaces only when it is its own. The names are fixed, so a call writes nothing but its one file,
//! and only where the member's user may write.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Write as _};
use std::os::fd::OwnedFd;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use rustix::io::Errno;
use rustix::process::{
    Gid, Pid, PidfdFlags, Signal, Uid, getegid, geteuid, getgid, getuid, kill_process_group,
    pidfd_open, pidfd_send_signal,
};

use super::own_file::OwnFile;
use rustix::thread::{
    CapabilitySet, CapabilitySets, capabilities, clear_ambient_capability_set, no_new_privs,
    set_capabilities, set_no_new_privs, set_thread_groups, set_thread_res_gid, set_thread_res_uid,
};

use super::users::{
    COMPUTE_USERS_FILE, PASSWD_FILE, RangeError, SANDBOX_USERS_FILE, UserRange, check_root_owned,
};

/// The helper's binary name; `platformd` finds it at the configured path ([`super::LocalUsers::launch`]).
pub const BINARY: &str = "krishiv-launch";

/// The exit code of a refused launch (the engine never ran).
pub const REFUSED: i32 = 126;

/// The exit code of a failed write into the member's `cgroup.procs`, the trampoline's
/// (`cgroup::MOVE_FAILED`), so `start` reads both forms alike.
pub const MOVE_FAILED: i32 = super::cgroup::MOVE_FAILED;

/// A parsed `run`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    /// The member's user.
    pub uid: u32,
    /// The member's `cgroup.procs`, in the cgroup form.
    pub cgroup_procs: Option<PathBuf>,
    /// The engine binary.
    pub program: PathBuf,
    /// The engine's arguments.
    pub args: Vec<OsString>,
}

/// Why the helper refused.
#[derive(Debug, thiserror::Error)]
pub enum LaunchError {
    /// The arguments are not `run --uid <uid> [--cgroup-procs <path>] -- <engine> [<arg>...]`.
    #[error("usage: {BINARY} run --uid <uid> [--cgroup-procs <path>] -- <engine> [<arg>...]: {0}")]
    Usage(String),
    /// A range file refused, or the uid is not one the helper may change to.
    #[error("{0}")]
    Range(#[from] RangeError),
    /// The uid is outside `compute.local_users`.
    #[error("uid {uid} is not in compute.local_users ({first} to {last})")]
    NotInRange {
        /// The uid asked for.
        uid: u32,
        /// The range's first user.
        first: String,
        /// The range's last user.
        last: String,
    },
    /// The uid's `/etc/passwd` entry is missing, or its group is root's.
    #[error("uid {0}: {1}")]
    Group(u32, &'static str),
    /// The process is not as the helper needs it (threads, descriptors).
    #[error("{0}")]
    Process(String),
    /// A system call of the change of user failed, or its result read back wrong.
    #[error("{step}: {reason}")]
    Drop {
        /// The step.
        step: &'static str,
        /// What went wrong.
        reason: String,
    },
    /// `signal`, `clean` or `read` could not do its work as the member's user.
    #[error("{0}")]
    Work(String),
}

/// A signal `signal` sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sig {
    /// The graceful stop.
    Term,
    /// The trust renewal's reload (the engine alone).
    Hup,
    /// The hard stop of a group.
    Kill,
}

impl Sig {
    fn name(self) -> &'static str {
        match self {
            Self::Term => "TERM",
            Self::Hup => "HUP",
            Self::Kill => "KILL",
        }
    }

    fn signal(self) -> Signal {
        match self {
            Self::Term => Signal::TERM,
            Self::Hup => Signal::HUP,
            Self::Kill => Signal::KILL,
        }
    }
}

/// A parsed `signal`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignalCall {
    /// The member's user.
    pub uid: u32,
    /// The process.
    pub pid: i32,
    /// Its start time in clock ticks since boot, as `state.json` records it.
    pub ticks: u64,
    /// The signal.
    pub signal: Sig,
    /// To the process's group rather than the process alone.
    pub group: bool,
}

/// A parsed `clean`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanCall {
    /// The member's user.
    pub uid: u32,
    /// The member's directory, emptied and kept.
    pub dir: Option<PathBuf>,
}

/// A parsed `read` (`local/events.rs`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadCall {
    /// The member's user.
    pub uid: u32,
    /// The member's event directory, `<member dir>/events`.
    pub dir: PathBuf,
    /// The segment to stream; `None` lists the segments.
    pub segment: Option<SegmentRead>,
}

/// The window of a segment `read` streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmentRead {
    /// The segment's number.
    pub number: u64,
    /// The offset to start at.
    pub from: u64,
    /// The most bytes to stream ([`super::events::READ_MAX`] at most).
    pub max: u64,
}

/// A parsed `key` or `groups` (`local/own_file.rs`): the content comes on stdin, never in an argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteCall {
    /// The file: the subcommand names it.
    pub file: OwnFile,
    /// The member's user.
    pub uid: u32,
    /// The member's directory, where the file is written.
    pub dir: PathBuf,
}

/// A parsed call of the helper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    /// `run`.
    Run(Run),
    /// `signal`.
    Signal(SignalCall),
    /// `clean`.
    Clean(CleanCall),
    /// `read`.
    Read(ReadCall),
    /// `key` or `groups`.
    Write(WriteCall),
}

/// The flags of `signal` and `clean`, a flag and its value as given (a value keeps its OS bytes).
type Flags = Vec<(&'static str, Option<OsString>)>;

/// The flags of `signal` and `clean`: each `--name value` at most once, or `--name` alone for a bare one.
fn flags(
    args: impl IntoIterator<Item = OsString>,
    valued: &[&'static str],
    bare: &[&'static str],
) -> Result<Flags, LaunchError> {
    let usage = |why: String| LaunchError::Usage(why);
    let mut out: Flags = Vec::new();
    let mut args = args.into_iter();
    while let Some(flag) = args.next() {
        let flag = flag.to_str().unwrap_or("");
        let seen = |name: &str| out.iter().any(|(n, _)| *n == name);
        if let Some(name) = valued.iter().find(|n| **n == flag) {
            if seen(name) {
                return Err(usage(format!("{flag} is repeated")));
            }
            let v = args
                .next()
                .ok_or_else(|| usage(format!("{flag} needs a value")))?;
            out.push((name, Some(v)));
        } else if let Some(name) = bare.iter().find(|n| **n == flag) {
            if seen(name) {
                return Err(usage(format!("{flag} is repeated")));
            }
            out.push((name, None));
        } else {
            return Err(usage(format!("unknown flag {flag:?}")));
        }
    }
    Ok(out)
}

/// The value of a flag of [`flags`]'s answer as given.
fn raw<'a>(got: &'a [(&'static str, Option<OsString>)], name: &str) -> Option<&'a OsStr> {
    got.iter()
        .find(|(n, _)| *n == name)
        .and_then(|(_, v)| v.as_deref())
}

/// The value of a flag of [`flags`]'s answer, parsed from its text (numbers and signal names are text).
fn value<T: std::str::FromStr>(
    got: &[(&'static str, Option<OsString>)],
    name: &str,
) -> Result<Option<T>, LaunchError> {
    raw(got, name)
        .map(|v| {
            v.to_str()
                .and_then(|t| t.parse().ok())
                .ok_or_else(|| LaunchError::Usage(format!("{name} is not valid: {v:?}")))
        })
        .transpose()
}

fn required<T: std::str::FromStr>(
    got: &[(&'static str, Option<OsString>)],
    name: &str,
) -> Result<T, LaunchError> {
    value(got, name)?.ok_or_else(|| LaunchError::Usage(format!("no {name}")))
}

impl Call {
    /// Parses the arguments after the binary's name.
    ///
    /// # Errors
    /// [`LaunchError::Usage`].
    pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Self, LaunchError> {
        let mut args = args.into_iter().peekable();
        match args.peek().and_then(|a| a.to_str()) {
            Some("run") => Run::parse(args).map(Self::Run),
            Some("signal") => {
                let got = flags(
                    args.skip(1),
                    &["--uid", "--pid", "--ticks", "--signal"],
                    &["--group"],
                )?;
                let pid: i32 = required(&got, "--pid")?;
                if pid <= 0 {
                    return Err(LaunchError::Usage(format!("--pid {pid} is not a process")));
                }
                let signal = match required::<String>(&got, "--signal")?.as_str() {
                    "TERM" => Sig::Term,
                    "HUP" => Sig::Hup,
                    "KILL" => Sig::Kill,
                    other => {
                        return Err(LaunchError::Usage(format!(
                            "--signal {other:?} is not TERM, HUP or KILL"
                        )));
                    }
                };
                Ok(Self::Signal(SignalCall {
                    uid: required(&got, "--uid")?,
                    pid,
                    ticks: required(&got, "--ticks")?,
                    signal,
                    group: got.iter().any(|(n, _)| *n == "--group"),
                }))
            }
            Some("clean") => {
                let got = flags(args.skip(1), &["--uid", "--dir"], &[])?;
                // A path, not text: a member directory may be a path that is not UTF-8.
                let dir = raw(&got, "--dir").map(PathBuf::from);
                if dir.as_deref().is_some_and(|d| !d.is_absolute()) {
                    return Err(LaunchError::Usage(
                        "the directory is not absolute".to_owned(),
                    ));
                }
                Ok(Self::Clean(CleanCall {
                    uid: required(&got, "--uid")?,
                    dir,
                }))
            }
            Some("read") => {
                let got = flags(
                    args.skip(1),
                    &["--uid", "--dir", "--segment", "--from", "--max"],
                    &[],
                )?;
                let dir = raw(&got, "--dir")
                    .map(PathBuf::from)
                    .ok_or_else(|| LaunchError::Usage("no --dir".to_owned()))?;
                if !dir.is_absolute() {
                    return Err(LaunchError::Usage(
                        "the directory is not absolute".to_owned(),
                    ));
                }
                let from: Option<u64> = value(&got, "--from")?;
                let max: Option<u64> = value(&got, "--max")?;
                let segment = match value::<u64>(&got, "--segment")? {
                    Some(number) => {
                        let max = max.unwrap_or(super::events::READ_MAX);
                        if max > super::events::READ_MAX {
                            return Err(LaunchError::Usage(format!(
                                "--max {max} is over {}",
                                super::events::READ_MAX
                            )));
                        }
                        Some(SegmentRead {
                            number,
                            from: from.unwrap_or(0),
                            max,
                        })
                    }
                    None if from.is_some() || max.is_some() => {
                        return Err(LaunchError::Usage(
                            "--from and --max need --segment".to_owned(),
                        ));
                    }
                    None => None,
                };
                Ok(Self::Read(ReadCall {
                    uid: required(&got, "--uid")?,
                    dir,
                    segment,
                }))
            }
            Some(name @ ("key" | "groups")) => {
                let file = if name == OwnFile::Key.call() {
                    OwnFile::Key
                } else {
                    OwnFile::Groups
                };
                let got = flags(args.skip(1), &["--uid", "--dir"], &[])?;
                let dir = raw(&got, "--dir")
                    .map(PathBuf::from)
                    .ok_or_else(|| LaunchError::Usage("no --dir".to_owned()))?;
                if !dir.is_absolute() {
                    return Err(LaunchError::Usage(
                        "the directory is not absolute".to_owned(),
                    ));
                }
                Ok(Self::Write(WriteCall {
                    file,
                    uid: required(&got, "--uid")?,
                    dir,
                }))
            }
            _ => Err(LaunchError::Usage(
                "the subcommand is `run`, `signal`, `clean`, `read`, `key` or `groups`".to_owned(),
            )),
        }
    }

    /// The member's user.
    #[must_use]
    pub fn uid(&self) -> u32 {
        match self {
            Self::Run(r) => r.uid,
            Self::Signal(s) => s.uid,
            Self::Clean(c) => c.uid,
            Self::Read(r) => r.uid,
            Self::Write(w) => w.uid,
        }
    }

    /// The command `platformd` spawns for it.
    #[must_use]
    pub fn command(&self, helper: &Path) -> Command {
        match self {
            Self::Run(r) => r.command(helper),
            Self::Signal(s) => {
                let mut c = Command::new(helper);
                c.arg("signal")
                    .args(["--uid", &s.uid.to_string()])
                    .args(["--pid", &s.pid.to_string()])
                    .args(["--ticks", &s.ticks.to_string()])
                    .args(["--signal", s.signal.name()]);
                if s.group {
                    c.arg("--group");
                }
                c
            }
            Self::Clean(cl) => {
                let mut c = Command::new(helper);
                c.arg("clean").args(["--uid", &cl.uid.to_string()]);
                if let Some(d) = &cl.dir {
                    c.arg("--dir").arg(d);
                }
                c
            }
            Self::Read(r) => {
                let mut c = Command::new(helper);
                c.arg("read")
                    .args(["--uid", &r.uid.to_string()])
                    .arg("--dir")
                    .arg(&r.dir);
                if let Some(s) = &r.segment {
                    c.args(["--segment", &s.number.to_string()])
                        .args(["--from", &s.from.to_string()])
                        .args(["--max", &s.max.to_string()]);
                }
                c
            }
            Self::Write(w) => {
                let mut c = Command::new(helper);
                c.arg(w.file.call())
                    .args(["--uid", &w.uid.to_string()])
                    .arg("--dir")
                    .arg(&w.dir);
                c
            }
        }
    }
}

impl Run {
    /// Parses the arguments after the binary's name.
    ///
    /// # Errors
    /// [`LaunchError::Usage`].
    pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Self, LaunchError> {
        let usage = |why: &str| LaunchError::Usage(why.to_owned());
        let mut args = args.into_iter();
        if args.next().as_deref() != Some(OsStr::new("run")) {
            return Err(usage("the only subcommand is `run`"));
        }
        let mut uid = None;
        let mut cgroup_procs = None;
        loop {
            let flag = args.next().ok_or_else(|| usage("no `--`"))?;
            match flag.to_str() {
                Some("--") => break,
                Some("--uid") if uid.is_none() => {
                    let v = args.next().ok_or_else(|| usage("--uid needs a value"))?;
                    let v = v.to_str().and_then(|s| s.parse::<u32>().ok());
                    uid = Some(v.ok_or_else(|| usage("--uid is not a number"))?);
                }
                Some("--cgroup-procs") if cgroup_procs.is_none() => {
                    let v = args
                        .next()
                        .ok_or_else(|| usage("--cgroup-procs needs a value"))?;
                    cgroup_procs = Some(PathBuf::from(v));
                }
                _ => return Err(usage("unknown or repeated flag")),
            }
        }
        let uid = uid.ok_or_else(|| usage("no --uid"))?;
        let program = PathBuf::from(args.next().ok_or_else(|| usage("no engine"))?);
        if !program.is_absolute() {
            return Err(usage("the engine path is not absolute"));
        }
        Ok(Self {
            uid,
            cgroup_procs,
            program,
            args: args.collect(),
        })
    }

    /// The command `platformd` spawns: `helper run --uid <uid> [--cgroup-procs <path>] -- <engine> <args>`.
    #[must_use]
    pub fn command(&self, helper: &Path) -> Command {
        let mut c = Command::new(helper);
        c.arg("run").arg("--uid").arg(self.uid.to_string());
        if let Some(p) = &self.cgroup_procs {
            c.arg("--cgroup-procs").arg(p);
        }
        c.arg("--").arg(&self.program).args(&self.args);
        c
    }
}

/// The checks of step 2 on given file texts: `uid` must be in `compute`, which must pass
/// [`UserRange::check`] against `own_uid` and `sandbox`; returns the uid's group from `passwd`.
///
/// # Errors
/// [`LaunchError::Range`], [`LaunchError::NotInRange`] or [`LaunchError::Group`].
pub fn check_user(
    uid: u32,
    own_uid: u32,
    compute: &UserRange,
    sandbox: Option<&UserRange>,
    passwd: &str,
) -> Result<u32, LaunchError> {
    compute.check(own_uid, sandbox)?;
    if !compute.contains(uid) {
        let (first, last) = compute.names();
        return Err(LaunchError::NotInRange {
            uid,
            first: first.to_owned(),
            last: last.to_owned(),
        });
    }
    match passwd_gid(passwd, uid) {
        None => Err(LaunchError::Group(uid, "no /etc/passwd entry")),
        Some(0) => Err(LaunchError::Group(uid, "its group is root's (gid 0)")),
        Some(gid) => Ok(gid),
    }
}

/// The group of the first `/etc/passwd` line with `uid` (as `getpwuid`).
fn passwd_gid(passwd: &str, uid: u32) -> Option<u32> {
    passwd
        .lines()
        .filter(|l| !l.starts_with('#'))
        .find_map(|l| {
            let mut f = l.split(':').skip(2);
            let u: u32 = f.next()?.parse().ok()?;
            let g: u32 = f.next()?.parse().ok()?;
            (u == uid).then_some(g)
        })
}

/// Step 1: one thread, and no descriptor but 0, 1 and 2.
fn check_process() -> Result<(), LaunchError> {
    let status = fs::read_to_string("/proc/self/status")
        .map_err(|e| LaunchError::Process(format!("/proc/self/status: {e}")))?;
    let threads = status
        .lines()
        .find_map(|l| l.strip_prefix("Threads:"))
        .map(str::trim);
    if threads != Some("1") {
        return Err(LaunchError::Process(format!(
            "{BINARY} must be single-threaded (Threads: {})",
            threads.unwrap_or("?")
        )));
    }
    let listed: Vec<u32> = fs::read_dir("/proc/self/fd")
        .map_err(|e| LaunchError::Process(format!("/proc/self/fd: {e}")))?
        .filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok())
        .collect();
    // The listing's own descriptor is closed by now, so it no longer shows.
    let open: Vec<u32> = listed
        .into_iter()
        .filter(|&fd| fd > 2 && Path::new(&format!("/proc/self/fd/{fd}")).exists())
        .collect();
    if open.is_empty() {
        Ok(())
    } else {
        Err(LaunchError::Process(format!(
            "descriptors other than 0, 1 and 2 are open: {open:?}"
        )))
    }
}

/// Which ids step 4 changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ids {
    /// `run`: real, effective and saved, since the engine is the member's process.
    All,
    /// `signal`, `clean` and `read`: the effective ids only. The real and saved uid stay `platformd`'s, so the
    /// member's code cannot signal the helper (`kill(2)` needs the sender's real or effective uid to be the target's
    /// real or saved uid), while the helper's own signals and opens act as the member (Fable 11fded480 F1).
    Effective,
}

impl Ids {
    /// The four ids of a `status` line (real, effective, saved, file system) after the change from `own` to
    /// `target`.
    fn expected(self, own: u32, target: u32) -> [u32; 4] {
        match self {
            Self::All => [target; 4],
            Self::Effective => [own, target, own, target],
        }
    }
}

/// Step 4, then the read-back.
fn drop_to(uid: u32, gid: u32, ids: Ids) -> Result<(), LaunchError> {
    let step = |step: &'static str| {
        move |e: rustix::io::Errno| LaunchError::Drop {
            step,
            reason: io::Error::from(e).to_string(),
        }
    };
    let (own_uid, own_gid) = (getuid(), getgid());
    let (u, g) = (Uid::from_raw(uid), Gid::from_raw(gid));
    set_thread_groups(&[]).map_err(step("setgroups"))?;
    match ids {
        Ids::All => {
            set_thread_res_gid(g, g, g).map_err(step("setresgid"))?;
            set_thread_res_uid(u, u, u).map_err(step("setresuid"))?;
        }
        Ids::Effective => {
            set_thread_res_gid(own_gid, g, own_gid).map_err(step("setresgid"))?;
            set_thread_res_uid(own_uid, u, own_uid).map_err(step("setresuid"))?;
        }
    }
    clear_ambient_capability_set().map_err(step("clear the ambient capabilities"))?;
    let none = CapabilitySets {
        effective: CapabilitySet::empty(),
        permitted: CapabilitySet::empty(),
        inheritable: CapabilitySet::empty(),
    };
    set_capabilities(None, none).map_err(step("capset"))?;
    set_no_new_privs(true).map_err(step("no_new_privs"))?;
    let wrong = |step: &'static str, reason: String| LaunchError::Drop { step, reason };
    // Every id that was set: real, effective, saved and file-system uid and gid (rustix has no `getresuid`, so
    // this thread's status), and no supplementary group.
    let status = fs::read_to_string("/proc/thread-self/status")
        .map_err(|e| wrong("read back", format!("/proc/thread-self/status: {e}")))?;
    for (key, own, want) in [
        ("Uid:", own_uid.as_raw(), uid),
        ("Gid:", own_gid.as_raw(), gid),
    ] {
        let seen = status_ids(&status, key);
        let expected = ids.expected(own, want);
        if seen != expected {
            return Err(wrong(
                "read back",
                format!("{key} {seen:?} after the change to {want}, not {expected:?}"),
            ));
        }
    }
    let (real_u, real_g) = match ids {
        Ids::All => (u, g),
        Ids::Effective => (own_uid, own_gid),
    };
    let groups = rustix::process::getgroups().map_err(step("getgroups"))?;
    if getuid() != real_u
        || geteuid() != u
        || getgid() != real_g
        || getegid() != g
        || !groups.is_empty()
    {
        return Err(wrong(
            "read back",
            format!(
                "uid {} euid {} gid {} egid {} groups {:?} after the change",
                getuid().as_raw(),
                geteuid().as_raw(),
                getgid().as_raw(),
                getegid().as_raw(),
                groups.iter().map(|g| g.as_raw()).collect::<Vec<_>>()
            ),
        ));
    }
    let left = capabilities(None).map_err(step("capget"))?;
    if left != none {
        return Err(wrong("read back", format!("capabilities left: {left:?}")));
    }
    if !no_new_privs().map_err(step("read no_new_privs"))? {
        return Err(wrong("read back", "no_new_privs is not set".to_owned()));
    }
    Ok(())
}

/// Reads and checks a range file ([`check_root_owned`], then [`UserRange::resolve`]).
fn load(path: &str, passwd: &str) -> Result<UserRange, LaunchError> {
    check_root_owned(Path::new(path))?;
    let text = fs::read_to_string(path).map_err(|e| RangeError::File {
        path: path.to_owned(),
        reason: e.to_string(),
    })?;
    Ok(UserRange::resolve(&text, passwd)?)
}

/// Steps 1 to 4 of `run` (all but the cgroup move and the exec); `engine` is `None` for `signal`, `clean`,
/// `read`, `key` and `groups`.
fn prepare(uid: u32, engine: Option<&Path>) -> Result<(), LaunchError> {
    check_process()?;
    let passwd = fs::read_to_string(PASSWD_FILE).map_err(|e| RangeError::File {
        path: PASSWD_FILE.to_owned(),
        reason: e.to_string(),
    })?;
    let compute = load(COMPUTE_USERS_FILE, &passwd)?;
    let sandbox = if Path::new(SANDBOX_USERS_FILE).exists() {
        Some(load(SANDBOX_USERS_FILE, &passwd)?)
    } else {
        None
    };
    let gid = check_user(uid, getuid().as_raw(), &compute, sandbox.as_ref(), &passwd)?;
    if let Some(engine) = engine {
        check_root_owned(engine)?;
        drop_to(uid, gid, Ids::All)
    } else {
        drop_to(uid, gid, Ids::Effective)
    }
}

/// `signal`, as the member's user: only while the process still has its recorded start time.
fn send(call: &SignalCall) -> Result<(), LaunchError> {
    let Some(pid) = Pid::from_raw(call.pid) else {
        return Ok(());
    };
    // The pidfd first, then the start time: the pidfd names one process for its whole life, so a pid reused
    // after the check is never signalled. The helper's real uid is `platformd`'s, so a plain `kill` of a reused
    // pid could reach a process of `platformd`'s user (Fable 11fded480 F1).
    let pidfd = match pidfd_open(pid, PidfdFlags::empty()) {
        Ok(fd) => fd,
        // `EINVAL`: the number now names a thread that leads no group: not the recorded process either.
        Err(Errno::SRCH | Errno::INVAL) => return Ok(()),
        Err(e) => {
            return Err(LaunchError::Work(format!(
                "pidfd_open {}: {}",
                call.pid,
                io::Error::from(e)
            )));
        }
    };
    // A zombie keeps its start time: a leader that ended unreaped still names its group.
    if super::proc_stat(call.pid).map(|(_, t)| t) != Some(call.ticks) {
        return Ok(());
    }
    let sig = call.signal.signal();
    let sent = if call.group {
        // The group is gone (`ESRCH` once it is empty) but the leader may not be (it left the group): the leader
        // alone, as `platformd` does; a leader gone too is `ESRCH`, no error below. The group signal alone goes
        // by number (`kill(-pid)`): rustix's `pidfd_send_signal` has no flags argument for the kernel's
        // `PIDFD_SIGNAL_PROCESS_GROUP` (6.9). The kernel does not hand the number out again while the leader or
        // any process of its group is left; a leader adopted after a restart is reaped by `init` at once, so if
        // its group is also empty the number is free between the start-time read above and this call, a window
        // of microseconds that also needs the pid counter to wrap (Fable 4a9ef2808 nit).
        kill_process_group(pid, sig).or_else(|_| pidfd_send_signal(&pidfd, sig))
    } else {
        pidfd_send_signal(&pidfd, sig)
    };
    match sent {
        Ok(()) | Err(Errno::SRCH) => Ok(()),
        Err(e) => Err(LaunchError::Work(format!(
            "signal {} to {}: {}",
            call.signal.name(),
            call.pid,
            io::Error::from(e)
        ))),
    }
}

/// The ids of a `/proc/<pid>/status` line such as `Uid:` (real, effective, saved, file system).
fn status_ids(status: &str, key: &str) -> Vec<u32> {
    status
        .lines()
        .find_map(|l| l.strip_prefix(key))
        .map(|v| {
            v.split_whitespace()
                .filter_map(|n| n.parse().ok())
                .collect()
        })
        .unwrap_or_default()
}

/// A `/proc` read failed because the process (or thread) ended meanwhile: `ENOENT` at open, `ESRCH` at read.
fn gone(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(Errno::SRCH.raw_os_error())
}

/// The state letter of a `status` record's `State:` line.
fn status_state(status: &str) -> Option<char> {
    status
        .lines()
        .find_map(|l| l.strip_prefix("State:"))
        .and_then(|v| v.trim().chars().next())
}

/// A zombie (`Z`) or dead (`X`) task.
fn ended(state: char) -> bool {
    matches!(state, 'Z' | 'X')
}

/// Whether a thread of `pid` still runs. A thread-group leader that exited stays a zombie while its other threads
/// run, so a zombie leader is the user's process until every thread under `/proc/<pid>/task` has ended too.
fn live_threads(pid: u32) -> Result<bool, LaunchError> {
    let dir = format!("/proc/{pid}/task");
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if gone(&e) => return Ok(false),
        Err(e) => return Err(LaunchError::Work(format!("{dir}: {e}"))),
    };
    for entry in entries {
        let entry = entry.map_err(|e| LaunchError::Work(format!("{dir}: {e}")))?;
        let path = entry.path().join("status");
        match fs::read(&path) {
            Ok(bytes) => {
                if !status_state(&String::from_utf8_lossy(&bytes)).is_some_and(ended) {
                    return Ok(true);
                }
            }
            Err(e) if gone(&e) => {}
            Err(e) => return Err(LaunchError::Work(format!("{}: {e}", path.display()))),
        }
    }
    Ok(false)
}

/// How many passes `clean` makes over `/proc` before it gives up on a user whose processes keep appearing.
const CLEAN_PASSES: usize = 200;

/// How many pidfds one `clean` pass holds for its kills at most, so a fork loop cannot run the helper out of
/// descriptors. It bounds the descriptors, never the processes stopped: every process a pass finds is stopped at
/// once, and one found past the bound is left stopped (its pidfd closed) for the next pass to find and kill
/// (Fable 4a9ef2808, finding 1).
const CLEAN_HELD: usize = 256;

/// Stops every process whose real or saved uid is `uid`, but this one and zombies (already ended), each through
/// a pidfd opened before its ids were read, so a pid reused after the read is never signalled (the helper's real
/// uid is `platformd`'s, whose own processes a plain `kill` could reach). Up to [`CLEAN_HELD`] of the pidfds go
/// to `held` for the pass's kills. Answers how many processes it found.
fn stop_processes_of(uid: u32, held: &mut Vec<OwnedFd>) -> Result<usize, LaunchError> {
    let own = std::process::id();
    let mut found = 0;
    let entries = fs::read_dir("/proc").map_err(|e| LaunchError::Work(format!("/proc: {e}")))?;
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == own {
            continue;
        }
        let Some(raw) = i32::try_from(pid).ok().and_then(Pid::from_raw) else {
            continue;
        };
        let pidfd = match pidfd_open(raw, PidfdFlags::empty()) {
            Ok(fd) => fd,
            // `EINVAL`: the number now names a thread that leads no group, or nothing: gone, as `ESRCH`.
            Err(Errno::SRCH | Errno::INVAL) => continue,
            Err(e) => {
                return Err(LaunchError::Work(format!(
                    "pidfd_open {pid}: {}",
                    io::Error::from(e)
                )));
            }
        };
        // Bytes, not text: `Name:` may hold any bytes but a NUL, and only the ASCII fields below are read.
        let status = match fs::read(format!("/proc/{pid}/status")) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(e) if gone(&e) => continue,
            // Fail closed. On a `/proc` mounted `hidepid=1` every other user's `status` is unreadable here, so
            // the line names it for the operator (`clean` refuses the hiding values before it scans).
            Err(e) => {
                return Err(LaunchError::Work(format!(
                    "/proc/{pid}/status: {e} (a /proc mounted with hidepid hides other users' processes)"
                )));
            }
        };
        if status_state(&status).is_some_and(ended) && !live_threads(pid)? {
            continue;
        }
        // `Uid:` is real, effective, saved, file system; `kill` checks the real and the saved one.
        let ids = status_ids(&status, "Uid:");
        if ids.first() == Some(&uid) || ids.get(2) == Some(&uid) {
            found += 1;
            // `EPERM`: not the user's after all (its ids changed); `ESRCH`: ended meanwhile.
            let _ = pidfd_send_signal(&pidfd, Signal::STOP);
            if held.len() < CLEAN_HELD {
                held.push(pidfd);
            }
        }
    }
    Ok(found)
}

/// The `hidepid` value of the `/proc` mount in `mountinfo` (the last mount on `/proc`, which is the one seen),
/// `None` when it shows every process (`hidepid=0`/`off`, or no `hidepid` option). With `hidepid=2` (`invisible`)
/// or `4` (`ptraceable`) the listing leaves out every process this caller may not trace, such as a non-dumpable
/// process of its own user, with no error; `hidepid=1` (`noaccess`) lists them but makes their `status`
/// unreadable, which [`stop_processes_of`] already refuses. So `clean` fails closed on any of them.
fn proc_hidepid(mountinfo: &str) -> Option<String> {
    let line = mountinfo
        .lines()
        .rfind(|l| l.split(' ').nth(4) == Some("/proc"))?;
    // After the ` - ` separator: file system type, source, super options.
    let (_, after) = line.split_once(" - ")?;
    let options = after.split(' ').nth(2)?;
    options
        .split(',')
        .find_map(|o| o.strip_prefix("hidepid="))
        .filter(|v| !matches!(*v, "0" | "off"))
        .map(str::to_owned)
}

/// `clean`, as the member's user: every process of the user ended, then the directory emptied. Each pass stops
/// every process as it finds it, then kills the ones it holds a pidfd for, so a fork loop cannot outrun the kills: a
/// stopped process forks no more, and only children made before their parent's stop are left for the next pass.
fn clean(call: &CleanCall) -> Result<(), LaunchError> {
    let mountinfo = fs::read_to_string("/proc/self/mountinfo")
        .map_err(|e| LaunchError::Work(format!("/proc/self/mountinfo: {e}")))?;
    if let Some(hidepid) = proc_hidepid(&mountinfo) {
        return Err(LaunchError::Work(format!(
            "/proc is mounted with hidepid={hidepid}: it can leave a process of uid {} out of its listing, so \
             clean cannot show that every one ended (mount /proc without hidepid on a host with \
             compute.local_users)",
            call.uid
        )));
    }
    let mut left = true;
    for _ in 0..CLEAN_PASSES {
        let mut held = Vec::new();
        if stop_processes_of(call.uid, &mut held)? == 0 {
            left = false;
            break;
        }
        for pidfd in held {
            let _ = pidfd_send_signal(&pidfd, Signal::KILL);
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    if left {
        return Err(LaunchError::Work(format!(
            "processes of uid {} are left after {CLEAN_PASSES} passes",
            call.uid
        )));
    }
    if let Some(dir) = &call.dir {
        krishiv_platform_backend_common::tree::empty(dir)
            .map_err(|e| LaunchError::Work(format!("empty {}: {e}", dir.display())))?;
    }
    Ok(())
}

/// `read`, as the member's user: the listing or the segment's window on stdout (`local/events.rs`).
fn read(call: &ReadCall) -> Result<(), LaunchError> {
    let mut out = io::stdout().lock();
    let done = match &call.segment {
        None => super::events::write_list(&call.dir, &mut out),
        Some(s) => super::events::read(&call.dir, s.number, s.from, s.max, &mut out).map(|_| ()),
    };
    done.map_err(|e| LaunchError::Work(format!("read {}: {e}", call.dir.display())))
}

/// `key` and `groups`, as the member's user: stdin written as the member's own file, `0600` (`local/own_file.rs`).
fn write_own(call: &WriteCall) -> Result<(), LaunchError> {
    let content = super::own_file::read(io::stdin().lock())
        .map_err(|e| LaunchError::Work(format!("read {}: {e}", call.file.name())))?;
    super::own_file::write(&call.dir, call.file, &content).map_err(|e| {
        LaunchError::Work(format!(
            "write {}: {e}",
            call.dir.join(call.file.name()).display()
        ))
    })
}

/// The helper's `main`: runs `run` and answers the exit code of a refusal (a launch that went through never
/// returns).
#[must_use]
pub fn main(args: impl IntoIterator<Item = OsString>) -> i32 {
    let refuse = |code: i32, e: &dyn std::fmt::Display| {
        // Nothing else to tell: the line is the member's log.
        let _ignored = writeln!(io::stderr(), "{BINARY}: refused: {e}");
        code
    };
    let run = match Call::parse(args) {
        Ok(Call::Run(run)) => run,
        Ok(call @ (Call::Signal(_) | Call::Clean(_) | Call::Read(_) | Call::Write(_))) => {
            let done = prepare(call.uid(), None).and_then(|()| match &call {
                Call::Signal(s) => send(s),
                Call::Clean(c) => clean(c),
                Call::Read(r) => read(r),
                Call::Write(w) => write_own(w),
                Call::Run(_) => Ok(()),
            });
            return match done {
                Ok(()) => 0,
                Err(e) => refuse(REFUSED, &e),
            };
        }
        Err(e) => return refuse(REFUSED, &e),
    };
    if let Some(procs) = &run.cgroup_procs {
        // Before anything else that could fail, as the trampoline: nothing of the member runs outside its cgroup.
        let moved = fs::OpenOptions::new()
            .write(true)
            .open(procs)
            .and_then(|mut f| f.write_all(std::process::id().to_string().as_bytes()));
        if let Err(e) = moved {
            return refuse(MOVE_FAILED, &format!("{}: {e}", procs.display()));
        }
    }
    if let Err(e) = prepare(run.uid, Some(&run.program)) {
        return refuse(REFUSED, &e);
    }
    let e = Command::new(&run.program).args(&run.args).exec();
    refuse(REFUSED, &format!("exec {}: {e}", run.program.display()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn clean_refuses_a_proc_that_hides_processes() {
        let line = |opts: &str| {
            format!(
                "22 1 0:21 / /proc rw,nosuid,nodev,noexec,relatime shared:12 - proc proc {opts}\n"
            )
        };
        let root = "1 0 252:1 / / rw,relatime shared:1 - ext4 /dev/vda1 rw\n";
        assert_eq!(super::proc_hidepid(&format!("{root}{}", line("rw"))), None);
        assert_eq!(
            super::proc_hidepid(&format!("{root}{}", line("rw,hidepid=off"))),
            None
        );
        assert_eq!(
            super::proc_hidepid(&format!("{root}{}", line("rw,hidepid=0"))),
            None
        );
        assert_eq!(
            super::proc_hidepid(&format!("{root}{}", line("rw,hidepid=invisible,gid=10")))
                .as_deref(),
            Some("invisible")
        );
        assert_eq!(
            super::proc_hidepid(&format!("{root}{}", line("rw,hidepid=2"))).as_deref(),
            Some("2")
        );
        // The last mount on /proc is the one seen.
        assert_eq!(
            super::proc_hidepid(&format!("{}{}", line("rw"), line("rw,hidepid=ptraceable")))
                .as_deref(),
            Some("ptraceable")
        );
        assert_eq!(
            super::proc_hidepid(&format!("{}{}", line("rw,hidepid=2"), line("rw"))),
            None
        );
        // Another mount's options do not count.
        assert_eq!(
            super::proc_hidepid(
                "5 1 0:30 / /proc/sys/fs/binfmt_misc rw - binfmt_misc x rw,hidepid=2\n"
            ),
            None
        );
    }

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    const PASSWD: &str = "root:x:0:0:root:/root:/bin/bash\n\
        krishiv:x:1000:1000::/home/krishiv:/bin/bash\n\
        krishiv-cmp-0:x:2000:2000::/nonexistent:/usr/sbin/nologin\n\
        krishiv-cmp-1:x:2001:0::/nonexistent:/usr/sbin/nologin\n\
        krishiv-cmp-2:x:2002:2002::/nonexistent:/usr/sbin/nologin\n\
        krishiv-sbx-0:x:2003:2003::/nonexistent:/usr/sbin/nologin\n";

    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    fn usage(args: &[&str]) -> bool {
        matches!(Run::parse(os(args)), Err(LaunchError::Usage(_)))
    }

    #[test]
    fn the_state_letter_is_read_from_a_status_with_a_name_that_is_not_utf8() {
        let bytes = b"Name:\t\xff\xfeworker\nState:\tZ (zombie)\nUid:\t7\t7\t7\t7\n";
        let status = String::from_utf8_lossy(bytes);
        assert_eq!(status_state(&status), Some('Z'));
        assert_eq!(status_ids(&status, "Uid:"), [7, 7, 7, 7]);
        assert!(ended('Z') && ended('X') && !ended('S') && !ended('R'));
    }

    #[test]
    fn a_running_process_has_a_live_thread() -> Result<(), LaunchError> {
        assert!(live_threads(std::process::id())?);
        assert!(!live_threads(u32::MAX)?);
        Ok(())
    }

    #[test]
    fn signal_and_clean_keep_the_real_and_saved_ids() {
        // `run` changes every id; `signal` and `clean` the effective and file-system ones only, so the member
        // cannot signal the helper (Fable 11fded480 F1).
        assert_eq!(Ids::All.expected(1000, 70001), [70001; 4]);
        assert_eq!(
            Ids::Effective.expected(1000, 70001),
            [1000, 70001, 1000, 70001]
        );
    }

    #[test]
    fn status_ids_reads_all_four_ids_of_a_line() {
        let status = "Name:\tsh\nUid:\t1000\t1001\t1002\t1003\nGid:\t7\t7\t7\t7\nGroups:\t\n";
        assert_eq!(status_ids(status, "Uid:"), vec![1000, 1001, 1002, 1003]);
        assert_eq!(status_ids(status, "Gid:"), vec![7, 7, 7, 7]);
        assert!(status_ids(status, "Groups:").is_empty());
        assert!(status_ids(status, "NoSuch:").is_empty());
        // This thread's own line reads as its real uid first.
        let own = fs::read_to_string("/proc/thread-self/status").unwrap_or_default();
        assert_eq!(status_ids(&own, "Uid:").first(), Some(&getuid().as_raw()));
    }

    #[test]
    fn a_run_round_trips_through_its_command() -> TestResult {
        let run = Run {
            uid: 2001,
            cgroup_procs: Some(PathBuf::from("/sys/fs/cgroup/x/cgroup.procs")),
            program: PathBuf::from("/opt/krishiv/0.3.1/krishiv"),
            args: os(&["server", "--", "--uid", "x y"]),
        };
        let c = run.command(Path::new("/usr/libexec/krishiv-launch"));
        assert_eq!(c.get_program(), "/usr/libexec/krishiv-launch");
        assert_eq!(Run::parse(c.get_args().map(OsStr::to_owned))?, run);
        let bare = Run {
            cgroup_procs: None,
            args: Vec::new(),
            ..run
        };
        let c = bare.command(Path::new("/h"));
        assert_eq!(Run::parse(c.get_args().map(OsStr::to_owned))?, bare);
        Ok(())
    }

    #[test]
    fn signal_and_clean_round_trip_through_their_commands() -> TestResult {
        let h = Path::new("/usr/libexec/krishiv-launch");
        for call in [
            Call::Signal(SignalCall {
                uid: 2001,
                pid: 42,
                ticks: 123_456,
                signal: Sig::Hup,
                group: false,
            }),
            Call::Signal(SignalCall {
                uid: 2001,
                pid: 42,
                ticks: 7,
                signal: Sig::Kill,
                group: true,
            }),
            Call::Clean(CleanCall {
                uid: 2002,
                dir: Some(PathBuf::from("/var/lib/krishiv-computes/m")),
            }),
            Call::Clean(CleanCall {
                uid: 2002,
                dir: None,
            }),
            Call::Read(ReadCall {
                uid: 2003,
                dir: PathBuf::from("/var/lib/krishiv-computes/m/events"),
                segment: None,
            }),
            Call::Read(ReadCall {
                uid: 2003,
                dir: PathBuf::from("/var/lib/krishiv-computes/m/events"),
                segment: Some(SegmentRead {
                    number: 12,
                    from: 4096,
                    max: 1 << 20,
                }),
            }),
            Call::Write(WriteCall {
                file: OwnFile::Key,
                uid: 2004,
                dir: PathBuf::from("/var/lib/krishiv-computes/m"),
            }),
            Call::Write(WriteCall {
                file: OwnFile::Groups,
                uid: 2004,
                dir: PathBuf::from("/var/lib/krishiv-computes/m"),
            }),
        ] {
            let c = call.command(h);
            assert_eq!(Call::parse(c.get_args().map(OsStr::to_owned))?, call);
        }
        Ok(())
    }

    #[test]
    fn clean_keeps_a_directory_that_is_not_utf8() -> Result<(), LaunchError> {
        use std::os::unix::ffi::OsStrExt;
        let dir = PathBuf::from(OsStr::from_bytes(b"/members/m-\xff\xfe"));
        let call = Call::Clean(CleanCall {
            uid: 2002,
            dir: Some(dir.clone()),
        });
        let c = call.command(Path::new("/usr/libexec/krishiv-launch"));
        assert_eq!(Call::parse(c.get_args().map(OsStr::to_owned))?, call);
        let mut args = os(&["clean", "--uid", "2002", "--dir"]);
        args.push(dir.into_os_string());
        assert!(matches!(
            Call::parse(args)?,
            Call::Clean(CleanCall { dir: Some(_), .. })
        ));
        let mut bad_uid = os(&["clean", "--dir", "/m", "--uid"]);
        bad_uid.push(OsStr::from_bytes(b"\xff").to_owned());
        assert!(matches!(Call::parse(bad_uid), Err(LaunchError::Usage(_))));
        Ok(())
    }

    #[test]
    fn signal_and_clean_refuse_malformed_arguments() {
        let bad = |args: &[&str]| matches!(Call::parse(os(args)), Err(LaunchError::Usage(_)));
        assert!(bad(&["stop", "--uid", "1"]));
        assert!(bad(&["signal", "--uid", "1", "--pid", "2", "--ticks", "3"]));
        assert!(bad(&[
            "signal", "--uid", "1", "--pid", "2", "--ticks", "3", "--signal", "USR1"
        ]));
        assert!(bad(&[
            "signal", "--uid", "1", "--pid", "0", "--ticks", "3", "--signal", "TERM"
        ]));
        assert!(bad(&[
            "signal", "--uid", "1", "--pid", "-1", "--ticks", "3", "--signal", "TERM"
        ]));
        assert!(bad(&[
            "signal", "--uid", "1", "--pid", "2", "--ticks", "3", "--signal", "TERM", "--group",
            "--group"
        ]));
        assert!(bad(&["clean"]));
        assert!(bad(&["clean", "--uid", "1", "--dir", "relative"]));
        assert!(bad(&["clean", "--uid", "1", "--uid", "1"]));
        assert!(bad(&["clean", "--uid", "1", "--dir"]));
        assert!(bad(&["read", "--uid", "1"]));
        assert!(bad(&["key", "--uid", "1"]));
        assert!(bad(&["key", "--uid", "1", "--dir", "member"]));
        assert!(bad(&["key", "--dir", "/m"]));
        assert!(bad(&["key", "--uid", "1", "--dir", "/m", "--segment", "1"]));
        assert!(bad(&["groups", "--uid", "1"]));
        assert!(bad(&["groups", "--uid", "1", "--dir", "member"]));
        assert!(bad(&["read", "--uid", "1", "--dir", "events"]));
        assert!(bad(&["read", "--uid", "1", "--dir", "/e", "--from", "3"]));
        assert!(bad(&["read", "--uid", "1", "--dir", "/e", "--max", "3"]));
        assert!(bad(&[
            "read",
            "--uid",
            "1",
            "--dir",
            "/e",
            "--segment",
            "x"
        ]));
        let over = (super::super::events::READ_MAX + 1).to_string();
        assert!(bad(&[
            "read",
            "--uid",
            "1",
            "--dir",
            "/e",
            "--segment",
            "1",
            "--max",
            &over
        ]));
        assert!(matches!(
            Call::parse(os(&["read", "--uid", "1", "--dir", "/e", "--segment", "1"])),
            Ok(Call::Read(ReadCall {
                segment: Some(SegmentRead {
                    from: 0,
                    max: super::super::events::READ_MAX,
                    ..
                }),
                ..
            }))
        ));
    }

    #[test]
    fn refuses_malformed_arguments() {
        assert!(usage(&[]));
        assert!(usage(&["stop", "--uid", "1", "--", "/e"]));
        assert!(usage(&["run", "--uid", "1", "/e"]));
        assert!(usage(&["run", "--", "/e"]));
        assert!(usage(&["run", "--uid", "x", "--", "/e"]));
        assert!(usage(&["run", "--uid", "-1", "--", "/e"]));
        assert!(usage(&["run", "--uid", "1", "--uid", "2", "--", "/e"]));
        assert!(usage(&["run", "--uid", "1", "--other", "--", "/e"]));
        assert!(usage(&["run", "--uid", "1", "--"]));
        assert!(usage(&["run", "--uid", "1", "--", "relative/e"]));
    }

    #[test]
    fn the_user_must_be_in_the_range_with_a_group_that_is_not_roots() -> TestResult {
        let compute = UserRange::resolve("krishiv-cmp-0 krishiv-cmp-2", PASSWD)?;
        assert_eq!(check_user(2000, 1000, &compute, None, PASSWD)?, 2000);
        assert!(matches!(
            check_user(2003, 1000, &compute, None, PASSWD),
            Err(LaunchError::NotInRange { uid: 2003, .. })
        ));
        assert!(matches!(
            check_user(1000, 1000, &compute, None, PASSWD),
            Err(LaunchError::NotInRange { .. })
        ));
        assert!(matches!(
            check_user(2001, 1000, &compute, None, PASSWD),
            Err(LaunchError::Group(2001, _))
        ));
        // The range itself is checked again: here it holds the helper's own uid.
        assert!(matches!(
            check_user(2002, 2000, &compute, None, PASSWD),
            Err(LaunchError::Range(RangeError::Own(2000)))
        ));
        let sandbox = UserRange::resolve("krishiv-cmp-2 krishiv-sbx-0", PASSWD)?;
        assert!(matches!(
            check_user(2000, 1000, &compute, Some(&sandbox), PASSWD),
            Err(LaunchError::Range(RangeError::Overlap))
        ));
        Ok(())
    }

    #[test]
    fn the_group_is_the_first_entry_of_the_uid() {
        let passwd = "#c:x:5:5\na:x:7:70\nb:x:7:71\nbad:x:z:1\n";
        assert_eq!(passwd_gid(passwd, 7), Some(70));
        assert_eq!(passwd_gid(passwd, 5), None);
    }
}
