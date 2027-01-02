// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! `krishiv-sandboxd`, the agent inside every sandbox (sandboxes spec 4.1), the same on every backend. An Apache-2.0
//! island crate: it ships inside images that customers extend, and links no platform crate but the protocol.
//!
//! ```text
//! krishiv-sandboxd run <file>                     the agent; <file> is an AgentConfig, read once and deleted
//! krishiv-sandboxd enter <policy> -- <program>…   confine this process, then become the program (the agent's own use)
//! krishiv-sandboxd kernel                         prints the kernel's release (a launcher's check of the runtime)
//! krishiv-sandboxd dial <address> <port>…         prints which ports answer (a launcher's check of the firewall)
//! krishiv-sandbox-files [identity <dir>]          one file operation over standard input and output (the agent's own use)
//! ```
//!
//! What it does: starts the sandbox's command once the identity directory is there, confined (`enter`, `seccomp`);
//! ends everything at the deadline, whatever else it is doing (`deadline`); answers the control channel (`control`:
//! identity, deadline, status, values, stop) and the data channel (`data`: a command with its input and output, or a
//! file). Who may connect is settled before the first frame (`listen`): on a Unix socket by the user the kernel names,
//! on a TCP port by the certificate the caller shows (`tls`).
//!
//! Three rules hold it together:
//!
//! - **It never opens a path of the sandbox's tree.** User code can put a link or a pipe there. A helper process with
//!   the user's own rights does it (`files`, `helper`), and the agent checks what the helper answers.
//! - **No secret is an argument or a variable.** The credential comes in the configuration file, tokens over the
//!   control channel, and both reach a disk only in the identity directory.
//! - **Every process it starts goes through `enter`**, the file helper too.

mod agent;
mod channel;
mod control;
mod data;
mod deadline;
mod dial;
mod enter;
mod files;
mod helper;
mod inherited;
mod listen;
mod processes;
mod record;
mod seccomp;
mod server;
mod tls;
mod trust;

use std::ffi::OsString;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use krishiv_sandbox_protocol::{AgentConfig, start_note};
use rustix::event::{PollFd, PollFlags, Timespec};

pub use deadline::DEADLINE;
pub use enter::{NOT_CONFINED, NOT_FOUND, NOT_STARTED};

/// Exit code: the arguments are wrong.
pub const USAGE: u8 = 2;
/// Exit code: the agent could not start; no user code ran.
pub const NOT_RUN: u8 = 3;

/// Runs `krishiv-sandboxd`; `args` without the program name. Returns the exit code: 0 after a stop, [`DEADLINE`]
/// after the deadline. `run` closes every descriptor of the process but the first three, so a program calls this first.
#[must_use]
pub fn main(args: impl IntoIterator<Item = OsString>) -> u8 {
    let mut args = args.into_iter();
    let first = args.next();
    match first.as_ref().and_then(|a| a.to_str()) {
        Some("enter") => enter::run(args),
        Some("run") => match (args.next(), args.next()) {
            (Some(file), None) => run(Path::new(&file)),
            _ => usage(),
        },
        Some("dial") => dial::run(args),
        Some("kernel") if args.next().is_none() => kernel(),
        _ => usage(),
    }
}

/// Runs `krishiv-sandbox-files`; `args` without the program name. Returns the exit code.
#[must_use]
pub fn files_main(args: impl IntoIterator<Item = OsString>) -> u8 {
    helper::run(args.into_iter())
}

/// Writes a message to standard error, and drops it when it cannot be written at once.
///
/// Never `eprintln!` here: the sandbox's command has the same standard error. It can fill the pipe, set it not to
/// wait, or outlive the reader, and `eprintln!` then waits for ever or panics.
///
/// The command can still fill the pipe between the look and the write, and the write then waits for the reader. So
/// the thread that ends the sandbox at its deadline never calls this.
pub(crate) fn note(text: std::fmt::Arguments<'_>) {
    write_note(&format!("krishiv-sandboxd: {text}\n"));
}

/// The note a launcher looks for. Nothing else has written yet, so there is room for it.
fn first_note(line: &str) {
    write_note(&format!("{line}\n"));
}

fn write_note(message: &str) {
    // As much as a pipe that has room takes without waiting (`PIPE_BUF`).
    let message = message.as_bytes();
    let message = message.get(..4096).unwrap_or(message);
    let to = rustix::stdio::stderr();
    let mut ready = [PollFd::new(&to, PollFlags::OUT)];
    let now = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    if matches!(rustix::event::poll(&mut ready, Some(&now)), Ok(1..)) {
        let _ = rustix::io::write(to, message);
    }
}

fn usage() -> u8 {
    note(format_args!(
        "usage: krishiv-sandboxd run <configuration file> | krishiv-sandboxd kernel | \
         krishiv-sandboxd dial <address> <port>…"
    ));
    USAGE
}

/// Prints the release of the kernel this process runs on: a launcher that asked for gVisor learns whether it got it.
fn kernel() -> u8 {
    let release = rustix::system::uname();
    let written = std::io::stdout().write_all(release.release().to_bytes());
    if written.is_ok() { 0 } else { NOT_RUN }
}

fn run(file: &Path) -> u8 {
    // The first step: nothing of the agent's own is open yet.
    if let Err(e) = inherited::close() {
        note(format_args!("the open descriptors cannot be listed: {e}"));
        return NOT_RUN;
    }
    match read_config(file).and_then(|config| Ok((config, own_path()?))) {
        Ok((config, exe)) => {
            if let Some(mark) = &config.start_mark {
                first_note(&start_note(mark));
            }
            agent::run(config, exe)
        }
        Err(e) => {
            note(format_args!("{e}"));
            NOT_RUN
        }
    }
}

fn own_path() -> Result<PathBuf, String> {
    // From the kernel's `/proc/self/exe`, read before any user code runs.
    // nosemgrep: rust.lang.security.current-exe.current-exe
    std::env::current_exe().map_err(|e| format!("the agent's own program cannot be found: {e}"))
}

/// Reads the configuration and deletes it: the credential in it must not be on the disk when user code starts.
fn read_config(file: &Path) -> Result<AgentConfig, String> {
    let read = std::fs::read(file);
    let deleted = std::fs::remove_file(file);
    let read = read.map_err(|e| format!("the configuration cannot be read: {e}"))?;
    deleted.map_err(|e| format!("the configuration cannot be deleted: {e}"))?;
    // Only the place of the error: its text can quote the content.
    let config: AgentConfig = serde_json::from_slice(&read).map_err(|e| {
        format!(
            "the configuration is not valid at line {}, column {}",
            e.line(),
            e.column()
        )
    })?;
    config
        .check()
        .map_err(|e| format!("the configuration: {e}"))?;
    Ok(config)
}
