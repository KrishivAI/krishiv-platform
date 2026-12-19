// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! `krishiv-sandboxd enter <policy> -- <program> [argument...]`: the step between the agent and user code.
//!
//! The agent starts every process of the sandbox, the file helper too, as itself with `enter`. The new process gives
//! up what the sandbox may not have and then becomes the program. A step of its own, and not code between `fork` and
//! `exec`, because the workspace forbids `unsafe` and nothing between the two may allocate.
//!
//! In this order, before any thread exists: refuse a descriptor the program would inherit by mistake; a session of
//! its own, no capability to hand on, no gain of privileges by `exec`; the file limits (Landlock); the system calls
//! ([`crate::seccomp`]); the user and the folder; the program.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use krishiv_sandbox_protocol::{Landlock, SandboxLimits, SandboxUser};
use landlock::{
    ABI, Access as _, AccessFs, CompatLevel, Compatible as _, PathFd, Ruleset, RulesetAttr as _,
    RulesetCreatedAttr as _, RulesetError, Scope, path_beneath_rules,
};
use rustix::thread::{CapabilitySet, CapabilitySets};
use serde::{Deserialize, Serialize};

/// Exit code: the limits could not be applied, so the program was not started.
pub const NOT_CONFINED: u8 = 125;
/// Exit code: the program was found and could not be started.
pub const NOT_STARTED: u8 = 126;
/// Exit code: there is no such program, or no such folder to start it in.
pub const NOT_FOUND: u8 = 127;

/// What the agent puts before the name of each of the program's variables. This step runs as the agent, and a
/// variable such as `LD_PRELOAD` would otherwise run user code in it, before anything is given up.
pub(crate) const VARIABLE: &str = "KRISHIV_ENTER_";

/// Devices every program may use, besides what the configuration lists.
const DEVICES_WRITE: &[&str] = &["/dev/null"];
const DEVICES_READ: &[&str] = &["/dev/zero", "/dev/full", "/dev/random", "/dev/urandom"];

/// What one process is confined to. It is an argument, so it holds no secret.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Policy {
    pub(crate) user: Option<SandboxUser>,
    pub(crate) cwd: PathBuf,
    pub(crate) limits: SandboxLimits,
}

/// Confines this process and becomes the program. It returns only when that failed, with the exit code.
pub(crate) fn run(args: impl Iterator<Item = OsString>) -> u8 {
    let mut args = args;
    let (Some(policy), Some(dashes), Some(program)) = (args.next(), args.next(), args.next())
    else {
        return crate::usage();
    };
    let policy = policy
        .to_str()
        .and_then(|p| serde_json::from_str::<Policy>(p).ok());
    let Some(policy) = policy.filter(|_| dashes == "--") else {
        return crate::usage();
    };
    if let Err(e) = confine(&policy) {
        crate::note(format_args!(
            "the limits of the sandbox cannot be applied: {e}"
        ));
        return NOT_CONFINED;
    }
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(&policy.cwd)
        .env_clear()
        .envs(variables(std::env::vars_os()));
    if let Some(user) = policy.user {
        // As root the standard library also empties the supplementary groups, and it changes the folder as the user.
        command.uid(user.uid).gid(user.gid);
    }
    let e = command.exec();
    crate::note(format_args!("the command cannot be started: {e}"));
    if e.kind() == io::ErrorKind::NotFound {
        NOT_FOUND
    } else {
        NOT_STARTED
    }
}

/// The program's variables: those under [`VARIABLE`], without it.
fn variables(
    own: impl Iterator<Item = (OsString, OsString)>,
) -> impl Iterator<Item = (OsString, OsString)> {
    own.filter_map(|(name, value)| {
        let name = name.as_bytes().strip_prefix(VARIABLE.as_bytes())?;
        Some((OsStr::from_bytes(name).to_owned(), value))
    })
}

#[derive(Debug, thiserror::Error)]
enum ConfineError {
    #[error("descriptor {0} would stay open in the program")]
    Inherited(String),
    #[error("reading this process's descriptors: {0}")]
    Descriptors(io::Error),
    #[error("{0}: {1}")]
    System(&'static str, rustix::io::Errno),
    #[error("Landlock: {0}")]
    Landlock(#[from] RulesetError),
    #[error("a path of the limits cannot be opened: {0}")]
    Path(#[from] landlock::PathFdError),
    #[error("seccomp: {0}")]
    Seccomp(#[from] crate::seccomp::Error),
}

fn confine(policy: &Policy) -> Result<(), ConfineError> {
    refuse_inherited()?;
    let system = |what| move |e| ConfineError::System(what, e);
    rustix::process::setsid().map_err(system("setsid"))?;
    let held = rustix::thread::capabilities(None).map_err(system("capget"))?;
    rustix::thread::set_capabilities(
        None,
        CapabilitySets {
            inheritable: CapabilitySet::empty(),
            ..held
        },
    )
    .map_err(system("capset"))?;
    rustix::thread::clear_ambient_capability_set().map_err(system("ambient capabilities"))?;
    rustix::thread::set_no_new_privs(true).map_err(system("no_new_privs"))?;
    landlock(&policy.limits)?;
    crate::seccomp::apply(policy.limits.inet)?;
    Ok(())
}

/// Every descriptor of the agent is close-on-exec. One that is not came from whoever started the agent, or is a
/// mistake, and the user code would hold it.
fn refuse_inherited() -> Result<(), ConfineError> {
    for entry in std::fs::read_dir("/proc/self/fdinfo").map_err(ConfineError::Descriptors)? {
        let entry = entry.map_err(ConfineError::Descriptors)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if matches!(name.as_str(), "0" | "1" | "2") {
            continue;
        }
        let info = std::fs::read_to_string(entry.path()).map_err(ConfineError::Descriptors)?;
        if !closes_on_exec(&info) {
            return Err(ConfineError::Inherited(name));
        }
    }
    Ok(())
}

/// Reads the `flags:` line (octal) of a descriptor's `fdinfo`.
fn closes_on_exec(info: &str) -> bool {
    info.lines()
        .find_map(|l| l.strip_prefix("flags:"))
        .and_then(|f| u32::from_str_radix(f.trim(), 8).ok())
        .is_some_and(|f| f & 0o2_000_000 != 0)
}

fn landlock(limits: &SandboxLimits) -> Result<(), ConfineError> {
    let required = limits.landlock == Landlock::Required;
    let writes = || {
        let devices = DEVICES_WRITE.iter().map(Path::new);
        limits.write.iter().map(PathBuf::as_path).chain(devices)
    };
    let reads = || {
        let devices = DEVICES_READ.iter().map(Path::new);
        limits.read.iter().map(PathBuf::as_path).chain(devices)
    };
    if required {
        // `path_beneath_rules` leaves out a path it cannot open, without a word.
        for path in writes().chain(reads()) {
            PathFd::new(path)?;
        }
    }
    let level = if required {
        CompatLevel::HardRequirement
    } else {
        CompatLevel::BestEffort
    };
    let abi = ABI::V5;
    Ruleset::default()
        .set_compatibility(level)
        .handle_access(AccessFs::from_all(abi))?
        .scope(Scope::Signal)?
        .scope(Scope::AbstractUnixSocket)?
        .create()?
        .add_rules(path_beneath_rules(reads(), AccessFs::from_read(abi)))?
        .add_rules(path_beneath_rules(writes(), AccessFs::from_all(abi)))?
        .restrict_self()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::closes_on_exec;

    #[test]
    fn the_close_on_exec_flag_is_read() {
        assert!(closes_on_exec("pos:\t0\nflags:\t02100000\nmnt_id:\t9\n"));
        assert!(!closes_on_exec("pos:\t0\nflags:\t0100000\nmnt_id:\t9\n"));
        assert!(!closes_on_exec("pos:\t0\n"));
    }
}
