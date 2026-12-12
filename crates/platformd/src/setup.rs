// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! `platformd setup --open | --print`, the single-binary form's `krishiv setup` (the compose form's host script
//! `deploy/install/krishiv` has the same two commands and answers).
//!
//! `--open` reads I5's `setup` first ([`crate::status::setup`]): `done` is [`Answer::AlreadyDone`] and `unknown` is
//! [`Answer::Failed`], both without `init`. Then it decides whether there is a browser here ([`opener`]), before
//! any opener runs and before `init` makes a link: none is [`Answer::NoBrowser`] and no link is made. Only then
//! does `init --print-link` make the link, which goes to the opener's argv and nowhere else ([`launch`]). The
//! command prints exactly one of four fixed lines ([`Answer::line`]).
//!
//! **The argv is readable.** Other accounts of the machine can read a process's arguments, the opener's and then the
//! browser's, and the link works for whoever opens it first. Accepted for `--open`: a local file that redirects
//! would keep it out of argv, but a sandboxed browser may not be able to read one, and a desktop may open it in an
//! editor. On a machine other people use, `--print` is the way (`docs/reference/identity/index.md`).
//!
//! `--print` prints the link for the person's own terminal (`init --print-link`'s output), or
//! [`ALREADY_DONE`] once setup is done (a link would only be `init`'s refusal, which names `--recover`).

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::status::Setup;

/// The usage line.
pub const USAGE: &str = "usage: krishiv setup --open | --print (or platformd setup)";
/// [`Answer::Opened`]'s line.
pub const OPENED: &str = "opened setup page";
/// [`Answer::AlreadyDone`]'s line.
pub const ALREADY_DONE: &str = "setup already done";
/// [`Answer::NoBrowser`]'s line.
pub const NO_BROWSER: &str = "no browser found";
/// [`Answer::Failed`]'s line.
pub const FAILED: &str = "setup failed";
/// How long the opener is watched: one still running then counts as opened and is left running (a browser in
/// the foreground of `xdg-open` on a bare window manager). It is never killed.
pub const OPENER_WAIT: Duration = Duration::from_secs(10);
/// How often a running opener is looked at.
const POLL: Duration = Duration::from_millis(100);

/// The two commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// `--open`: the setup page in this machine's browser.
    Open,
    /// `--print`: the link on stdout.
    Print,
}

/// `setup`'s words after the command: exactly `--open` or `--print`.
///
/// # Errors
/// The usage problem, for standard error.
pub fn parse_args(args: &[String]) -> Result<Mode, String> {
    match args {
        [one] if one == "--open" => Ok(Mode::Open),
        [one] if one == "--print" => Ok(Mode::Print),
        [] => Err("--open or --print is required".to_owned()),
        [one] => Err(format!("unknown flag `{one}`")),
        _ => Err("takes one flag".to_owned()),
    }
}

/// `--open`'s answer: one line on stdout and the exit code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// The opener took the link (exited 0, or still runs after [`OPENER_WAIT`]); exit 0.
    Opened,
    /// Setup is done; exit 0.
    AlreadyDone,
    /// No browser here (no link was made), or the opener failed within [`OPENER_WAIT`]; exit 4.
    NoBrowser,
    /// `setup` cannot be read, or `init` failed while setup is still pending; exit 1.
    Failed,
}

impl Answer {
    /// The line the command prints.
    #[must_use]
    pub const fn line(self) -> &'static str {
        match self {
            Self::Opened => OPENED,
            Self::AlreadyDone => ALREADY_DONE,
            Self::NoBrowser => NO_BROWSER,
            Self::Failed => FAILED,
        }
    }

    /// The exit code.
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            Self::Opened | Self::AlreadyDone => 0,
            Self::Failed => 1,
            Self::NoBrowser => 4,
        }
    }
}

/// Is there a browser here, and which opener reaches it: `open` on macOS, `xdg-open` elsewhere, found on `PATH`.
/// `None` over SSH (`SSH_CONNECTION` or `SSH_TTY` set: `open` would show the page on the console user's screen),
/// and off macOS without `DISPLAY` and `WAYLAND_DISPLAY` (`xdg-open` would start a text browser in the caller's
/// terminal, which hangs; WSL without WSLg lands here). An empty variable counts as unset, as in the host script.
/// With `PATH` unset it answers `None`, although `Command` would still search a default path: on purpose, the
/// safe side of the check (Fable 9dc12f3cf nit 3).
#[must_use]
pub fn opener(macos: bool, var: impl Fn(&str) -> Option<String>) -> Option<&'static str> {
    let set = |name: &str| var(name).is_some_and(|v| !v.is_empty());
    if set("SSH_CONNECTION") || set("SSH_TTY") {
        return None;
    }
    let name = if macos {
        "open"
    } else {
        if !set("DISPLAY") && !set("WAYLAND_DISPLAY") {
            return None;
        }
        "xdg-open"
    };
    on_path(name, &var("PATH").unwrap_or_default()).then_some(name)
}

/// Whether `PATH` (`:`-separated; an empty entry is the current folder, as for the shell) holds an executable
/// file `name`.
fn on_path(name: &str, path: &str) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    path.split(':').any(|dir| {
        let dir = if dir.is_empty() { "." } else { dir };
        std::fs::metadata(std::path::Path::new(dir).join(name))
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })
}

/// Hands `link` to `program` as its one argument and watches it for `wait`: `true` when it exits 0 or still runs
/// then (it is left running, never killed), `false` when it cannot start or exits non-zero. Its stdin is
/// `/dev/null`, its stdout and stderr are discarded (`xdg-open` and `gio` print errors that can hold the URL) and
/// `BROWSER` is unset. Off macOS it starts in a process group of its own, so a signal to the caller's group does
/// not reach it; macOS's `open` returns as soon as LaunchServices has the URL, so it runs directly there.
pub async fn launch(program: &str, link: &str, wait: Duration) -> bool {
    let mut command = Command::new(program);
    command
        .arg(link)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_remove("BROWSER");
    if !cfg!(target_os = "macos") {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    let Ok(mut child) = command.spawn() else {
        return false;
    };
    let deadline = Instant::now() + wait;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if Instant::now() >= deadline => return true,
            Ok(None) => tokio::time::sleep(POLL).await,
            Err(_) => return false,
        }
    }
}

/// `--open`: `state` reads I5's `setup`, `opener` is [`opener`]'s choice, `init` runs `init --print-link` and gives
/// its link (`None` when it failed; its causes are not shown, so the command prints one line).
pub async fn open(
    state: impl AsyncFn() -> Setup,
    opener: Option<&str>,
    init: impl AsyncFnOnce() -> Option<String>,
    wait: Duration,
) -> Answer {
    match state().await {
        Setup::Done => return Answer::AlreadyDone,
        Setup::Unknown => return Answer::Failed,
        Setup::Pending => {}
    }
    let Some(program) = opener else {
        return Answer::NoBrowser;
    };
    let Some(link) = init().await else {
        // `init` refuses once setup finished in between: read `setup` again rather than trust an exit code.
        return match state().await {
            Setup::Done => Answer::AlreadyDone,
            Setup::Pending | Setup::Unknown => Answer::Failed,
        };
    };
    if launch(program, &link, wait).await {
        Answer::Opened
    } else {
        Answer::NoBrowser
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::HashMap;

    use super::*;

    fn words(list: &[&str]) -> Vec<String> {
        list.iter().map(|w| (*w).to_owned()).collect()
    }

    #[test]
    fn exactly_one_flag() {
        assert_eq!(parse_args(&words(&["--open"])), Ok(Mode::Open));
        assert_eq!(parse_args(&words(&["--print"])), Ok(Mode::Print));
        for bad in [&[][..], &["--json"], &["--open", "--print"], &["open"]] {
            assert!(parse_args(&words(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn answers_have_their_lines_and_codes() {
        let all = [
            (Answer::Opened, OPENED, 0),
            (Answer::AlreadyDone, ALREADY_DONE, 0),
            (Answer::NoBrowser, NO_BROWSER, 4),
            (Answer::Failed, FAILED, 1),
        ];
        for (answer, line, code) in all {
            assert_eq!((answer.line(), answer.code()), (line, code));
        }
    }

    /// A fresh folder holding executable `xdg-open` and `open`, and a non-executable `plain`; removed on drop.
    struct Bin(std::path::PathBuf);

    impl Drop for Bin {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn bin() -> Result<Bin, std::io::Error> {
        use std::os::unix::fs::PermissionsExt as _;
        // A test-only scratch folder with a v4 UUID name, created exclusively (`create_dir` fails on an existing
        // name); no security decision reads it.
        // nosemgrep: rust.lang.security.temp-dir.temp-dir
        let dir = std::env::temp_dir().join(format!("platformd-setup-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir)?;
        let dir = Bin(dir);
        for (name, mode) in [("xdg-open", 0o755), ("open", 0o755), ("plain", 0o644)] {
            let path = dir.0.join(name);
            std::fs::write(&path, "#!/bin/sh\n")?;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))?;
        }
        Ok(dir)
    }

    fn vars(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |name| map.get(name).cloned()
    }

    #[test]
    fn the_browser_is_decided_from_ssh_the_display_and_path() -> Result<(), std::io::Error> {
        let dir = bin()?;
        let path = format!("/nonexistent:{}", dir.0.display());
        let path = path.as_str();
        assert_eq!(
            opener(false, vars(&[("PATH", path), ("DISPLAY", ":0")])),
            Some("xdg-open")
        );
        assert_eq!(
            opener(false, vars(&[("PATH", path), ("WAYLAND_DISPLAY", "w")])),
            Some("xdg-open")
        );
        assert_eq!(opener(true, vars(&[("PATH", path)])), Some("open"));
        // Over SSH: none, whatever the display.
        for ssh in ["SSH_CONNECTION", "SSH_TTY"] {
            let env = [("PATH", path), ("DISPLAY", ":0"), (ssh, "x")];
            assert_eq!(opener(false, vars(&env)), None, "{ssh}");
            assert_eq!(opener(true, vars(&env)), None, "{ssh}");
        }
        // An empty SSH variable is unset; an empty display is no display.
        assert_eq!(
            opener(
                false,
                vars(&[("PATH", path), ("DISPLAY", ":0"), ("SSH_TTY", "")])
            ),
            Some("xdg-open")
        );
        assert_eq!(
            opener(false, vars(&[("PATH", path), ("DISPLAY", "")])),
            None
        );
        // No opener on PATH, or no PATH.
        assert_eq!(
            opener(false, vars(&[("PATH", "/nonexistent"), ("DISPLAY", ":0")])),
            None
        );
        assert_eq!(opener(false, vars(&[("DISPLAY", ":0")])), None);
        Ok(())
    }

    #[test]
    fn path_needs_an_executable_file() -> Result<(), std::io::Error> {
        let dir = bin()?;
        let path = dir.0.display().to_string();
        assert!(on_path("xdg-open", &path));
        assert!(!on_path("plain", &path));
        assert!(!on_path("missing", &path));
        // A folder of the name is not an opener.
        std::fs::create_dir(dir.0.join("sub"))?;
        assert!(!on_path("sub", &path));
        Ok(())
    }

    #[tokio::test]
    async fn the_opener_counts_by_its_exit_or_its_running() {
        assert!(launch("true", "http://localhost:8470/setup/s", OPENER_WAIT).await);
        assert!(!launch("false", "http://localhost:8470/setup/s", OPENER_WAIT).await);
        assert!(!launch("/nonexistent/xdg-open", "x", OPENER_WAIT).await);
        // Still running at the end of the wait: opened, and left running.
        let started = Instant::now();
        assert!(launch("sleep", "3", Duration::from_millis(300)).await);
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[tokio::test]
    async fn open_runs_init_only_when_pending_with_a_browser() {
        // I4's whole wait: `true` and `false` exit at once, so it costs nothing, and a `false` slow to start on a
        // loaded runner is never read as still running (Fable d47205d7b finding 2).
        let wait = OPENER_WAIT;
        let ran = Cell::new(0);
        let init = async || {
            ran.set(ran.get() + 1);
            Some("3".to_owned())
        };
        let fixed = |s: Setup| async move || s;

        assert_eq!(
            open(fixed(Setup::Done), Some("true"), &init, wait).await,
            Answer::AlreadyDone
        );
        assert_eq!(
            open(fixed(Setup::Unknown), Some("true"), &init, wait).await,
            Answer::Failed
        );
        assert_eq!(
            open(fixed(Setup::Pending), None, &init, wait).await,
            Answer::NoBrowser
        );
        assert_eq!(
            ran.get(),
            0,
            "no link is made before the browser check passes"
        );

        assert_eq!(
            open(fixed(Setup::Pending), Some("true"), &init, wait).await,
            Answer::Opened
        );
        assert_eq!(
            open(fixed(Setup::Pending), Some("false"), &init, wait).await,
            Answer::NoBrowser
        );
        // The link is the opener's one argument: `sleep 3` still runs at the end of a short wait.
        assert_eq!(
            open(
                fixed(Setup::Pending),
                Some("sleep"),
                &init,
                Duration::from_millis(300)
            )
            .await,
            Answer::Opened
        );
        assert_eq!(ran.get(), 3);
    }

    #[tokio::test]
    async fn a_failed_init_reads_setup_again() {
        let wait = OPENER_WAIT;
        let failed = async || None;
        // Setup finished between the first read and init's refusal.
        let reads = Cell::new(0);
        let finishing = async || {
            reads.set(reads.get() + 1);
            if reads.get() == 1 {
                Setup::Pending
            } else {
                Setup::Done
            }
        };
        assert_eq!(
            open(finishing, Some("true"), &failed, wait).await,
            Answer::AlreadyDone
        );
        assert_eq!(reads.get(), 2);
        let pending = async || Setup::Pending;
        assert_eq!(
            open(pending, Some("true"), &failed, wait).await,
            Answer::Failed
        );
        let gone = Cell::new(0);
        let stopped = async || {
            gone.set(gone.get() + 1);
            if gone.get() == 1 {
                Setup::Pending
            } else {
                Setup::Unknown
            }
        };
        assert_eq!(
            open(stopped, Some("true"), &failed, wait).await,
            Answer::Failed
        );
    }
}
