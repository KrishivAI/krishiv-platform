// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `platformd` words (`serve`, `migrate`, `init`, `admin root-key add`, `probe`, `status`, `setup`,
//! `upgrade-check`), run over the [`Extensions`](crate::ext::Extensions) an edition's binary links ([`run`]).

use std::io::Write as _;
use std::process::ExitCode;

use crate::ext::Extensions;
use crate::serve::{ServeConfig, start_with};

/// Runs the word typed on the command line over `ext`: what `platformd` does, with the extensions its edition links.
pub async fn run(ext: Extensions) -> ExitCode {
    // `krishiv admin init` is `init` ([`crate::init::fold_admin`]); its answers name the words typed.
    let raw = words();
    let name = crate::init::command_name(&raw);
    let words = crate::init::fold_admin(raw);
    let rest = words.get(1..).unwrap_or_default();
    match words.first().map(String::as_str) {
        None | Some("--version") => {
            println!("platformd {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some("serve") if words.len() > 1 => {
            let _ = writeln!(
                std::io::stderr().lock(),
                "platformd serve: takes no arguments (its settings are environment variables)"
            );
            ExitCode::from(2)
        }
        Some("serve") => match serve(&ext).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                let _ = writeln!(std::io::stderr().lock(), "platformd serve: {e}");
                ExitCode::FAILURE
            }
        },
        Some("migrate") if !rest.is_empty() => {
            let _ = writeln!(
                std::io::stderr().lock(),
                "platformd migrate: usage: platformd migrate (no arguments; the owner's URL comes from its file)"
            );
            ExitCode::from(2)
        }
        Some("migrate") => match crate::migrate::from_vars(|name| std::env::var(name).ok()).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                let _ = writeln!(std::io::stderr().lock(), "platformd migrate: {e}");
                ExitCode::FAILURE
            }
        },
        Some("init") => init_main(name, rest.to_vec()).await,
        Some("admin") if rest.first().is_some_and(|word| word == "root-key") => {
            root_key(rest.get(1..).unwrap_or_default())
        }
        Some("probe") => probe(rest).await,
        Some("status") => status(rest).await,
        Some("setup") => setup(rest).await,
        Some("upgrade-check") => upgrade_check(rest).await,
        Some(other) => {
            let _ = writeln!(
                std::io::stderr().lock(),
                "platformd: unknown command `{other}` (serve, migrate, init or admin init, admin root-key add <file>, probe --ready, status --json, setup --open | --print, upgrade-check, --version)"
            );
            ExitCode::from(2)
        }
    }
}

async fn serve(ext: &Extensions) -> Result<(), crate::serve::ServeError> {
    // The log: JSON lines of the closed field list on standard error. A second subscriber cannot be set; the
    // process logs through the first then.
    if krishiv_platform_telemetry::init(krishiv_platform_telemetry::LevelFilter::INFO).is_err() {
        let _ = writeln!(
            std::io::stderr().lock(),
            "platformd serve: a log subscriber was already set"
        );
    }
    // The signal streams exist before the start's checks: a stop during them is kept, never the default action.
    let shutdown = signals()?;
    let config = ServeConfig::from_vars(|name| std::env::var(name).ok())?;
    let started = start_with(&config, ext).await?;
    started.run(shutdown).await
}

/// `init [--recover] [--print-link | --no-link] [--region] [--cell]`: exit 0 once the transaction commits, 1 on a
/// failure, 2 on a usage error.
async fn init_main(name: &str, words: Vec<String>) -> ExitCode {
    use crate::init;
    let args = match init::parse_args(words) {
        Ok(args) => args,
        Err(e) => {
            let _ = writeln!(std::io::stderr().lock(), "{name}: {e}\n{}", init::USAGE);
            return ExitCode::from(2);
        }
    };
    match init_run(&args).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let _ = writeln!(std::io::stderr().lock(), "{name}: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `init`: the root key's file first, when one is configured and none is there, so a failure to make it leaves no
/// setup link behind. What it made goes to standard error; standard output stays the link's.
async fn init_run(args: &crate::init::InitArgs) -> Result<(), crate::init::InitError> {
    let env = |name: &str| std::env::var(name).ok();
    let (store, console) = crate::config::init_store(&env)?;
    if let Some(made) = crate::root_key::make_first(&store, env).await? {
        writeln!(std::io::stderr().lock(), "{made}")?;
    }
    let mut stdout = std::io::stdout().lock();
    let mut stderr = std::io::stderr().lock();
    crate::init::run(&store, args, &console, &mut stdout, &mut stderr).await?;
    Ok(stdout.flush()?)
}

/// `admin root-key add <file>`.
fn root_key(args: &[String]) -> ExitCode {
    use crate::root_key::{RootKeyFiles, USAGE, add};
    let [verb, file] = args else {
        let _ = writeln!(std::io::stderr().lock(), "{USAGE}");
        return ExitCode::from(2);
    };
    if verb != "add" || file.is_empty() || file.starts_with('-') {
        let _ = writeln!(std::io::stderr().lock(), "{USAGE}");
        return ExitCode::from(2);
    }
    let done = RootKeyFiles::from_vars(|name| std::env::var(name).ok()).and_then(|files| {
        add(
            std::path::Path::new(file),
            files.as_ref(),
            &mut std::io::stdout().lock(),
        )
        .map_err(|e| e.to_string())
    });
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let _ = writeln!(std::io::stderr().lock(), "admin root-key add: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `probe --ready`: exit 0 when the ops listener answers ready, 1 when it does not or cannot be reached, 2 on a
/// usage error.
async fn probe(args: &[String]) -> ExitCode {
    if args != ["--ready"] {
        let _ = writeln!(
            std::io::stderr().lock(),
            "platformd probe: usage: platformd probe --ready"
        );
        return ExitCode::from(2);
    }
    let answer = match crate::probe::ops_addr(|name| std::env::var(name).ok()) {
        Ok(addr) => crate::probe::ready(addr, crate::probe::PROBE_TIMEOUT).await,
        Err(e) => Err(e),
    };
    match answer {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => {
            let _ = writeln!(std::io::stderr().lock(), "platformd probe: not ready");
            ExitCode::FAILURE
        }
        Err(e) => {
            let _ = writeln!(std::io::stderr().lock(), "platformd probe: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `status --json [--form F] [--host-reason R]` (`--form` defaults to `binary`): I5's line on stdout; exit 0 when
/// ready, 1 when not, 2 on a usage error. Causes go to standard error, never into the line.
async fn status(args: &[String]) -> ExitCode {
    use crate::status;
    let args = match status::parse_args(args) {
        Ok(args) => args,
        Err(e) => {
            let _ = writeln!(
                std::io::stderr().lock(),
                "platformd status: {e}; usage: platformd status --json [--form compose|binary] \
                 [--host-reason public_port_not_loopback]"
            );
            return ExitCode::from(2);
        }
    };
    let var = |name: &str| std::env::var(name).ok();
    let note = |cause: &str| {
        let _ = writeln!(std::io::stderr().lock(), "platformd status: {cause}");
    };
    let line = status::line(
        &args,
        crate::probe::ops_addr(var),
        status::store(var),
        crate::config::console_url(var),
        note,
    )
    .await;
    let _ = writeln!(std::io::stdout().lock(), "{}", line.to_json());
    if line.ready() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// `upgrade-check`: the list on stdout, exit 0 whether or not it is empty; 1 when the store cannot be read, 2 on a
/// usage error.
async fn upgrade_check(args: &[String]) -> ExitCode {
    if !args.is_empty() {
        let _ = writeln!(
            std::io::stderr().lock(),
            "platformd upgrade-check: usage: platformd upgrade-check (no arguments)"
        );
        return ExitCode::from(2);
    }
    let list = match crate::status::store(|name| std::env::var(name).ok()) {
        Ok(store) => crate::upgrade_check::list(&store).await,
        Err(e) => Err(e),
    };
    // A list that could not be written whole is a failure too: a cut one would read as complete.
    let written = list.map_err(|e| e.to_string()).and_then(|text| {
        let mut stdout = std::io::stdout().lock();
        let done = stdout.write_all(text.as_bytes());
        done.and_then(|()| stdout.flush())
            .map_err(|e| e.to_string())
    });
    match written {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let _ = writeln!(std::io::stderr().lock(), "platformd upgrade-check: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `setup --open | --print` (I4): `--open` prints one of its four lines and exits 0, 1 or 4
/// ([`crate::setup::Answer`]); `--print` prints the link as `init --print-link` does, or that setup is done.
/// Exit 2 on a usage error.
async fn setup(args: &[String]) -> ExitCode {
    use crate::setup::{self, ALREADY_DONE, Mode, OPENER_WAIT};
    use crate::status::Setup;
    let mode = match setup::parse_args(args) {
        Ok(mode) => mode,
        Err(e) => {
            let _ = writeln!(
                std::io::stderr().lock(),
                "platformd setup: {e}; {}",
                setup::USAGE
            );
            return ExitCode::from(2);
        }
    };
    let var = |name: &str| std::env::var(name).ok();
    // The causes behind `unknown` are not shown: the command prints one line (the host script discards them too).
    let stored = async || crate::status::setup(crate::status::store(var), |_| {}).await;
    // `--open`'s state: a server that does not answer on its ops listener is `unknown` (I4: platformd stopped is
    // `setup failed`), even when Postgres outlives it; a server that answers but is not ready yet stays what the
    // store says, as the compose form's `exec` does (Fable 9dc12f3cf finding 1). Asked again on every read.
    let state = async || {
        let answers = match crate::probe::ops_addr(var) {
            Ok(addr) => crate::probe::ready(addr, crate::probe::PROBE_TIMEOUT)
                .await
                .is_ok(),
            Err(_) => false,
        };
        if answers {
            stored().await
        } else {
            Setup::Unknown
        }
    };
    match mode {
        Mode::Print => {
            if stored().await == Setup::Done {
                let _ = writeln!(std::io::stdout().lock(), "{ALREADY_DONE}");
                return ExitCode::SUCCESS;
            }
            init_main("platformd setup", vec!["--print-link".to_owned()]).await
        }
        Mode::Open => {
            let opener = setup::opener(cfg!(target_os = "macos"), var);
            let answer =
                setup::open(state, opener, async || print_link(&var).await, OPENER_WAIT).await;
            let _ = writeln!(std::io::stdout().lock(), "{}", answer.line());
            ExitCode::from(answer.code())
        }
    }
}

/// `init --print-link`'s link, or `None` when it failed. Its other lines are discarded, and its causes but the root
/// key file's: the link
/// goes to the opener's argv and nowhere else.
async fn print_link(var: &impl Fn(&str) -> Option<String>) -> Option<String> {
    use crate::init::{self, InitArgs, LinkOutput};
    let (store, console) = crate::config::init_store(var).ok()?;
    let args = InitArgs {
        recover: false,
        output: LinkOutput::PrintLink,
        region: None,
        cell: None,
    };
    // The one failure that is said: without the root key's file every later start fails too.
    match crate::root_key::make_first(&store, var).await {
        Ok(None) => {}
        Ok(Some(made)) => {
            let _ = writeln!(std::io::stderr().lock(), "{made}");
        }
        Err(e) => {
            let _ = writeln!(std::io::stderr().lock(), "{e}");
            return None;
        }
    }
    let mut link = Vec::new();
    init::run(&store, &args, &console, &mut link, &mut std::io::sink())
        .await
        .ok()?;
    let link = String::from_utf8(link).ok()?;
    let link = link.trim_end();
    (!link.is_empty()).then(|| link.to_owned())
}

/// The command line's words after the program's own path. The words only pick a command and its flags; nothing
/// is decided from the program path (`argv[0]`, which the caller may set to any text: the reason of semgrep's
/// `rust.lang.security.args-os.args-os`), and it is never read. `args_os`: `args` panics on a word that is not
/// UTF-8; such a word is read lossily, matches no command or flag and is refused like any unknown one.
fn words() -> Vec<String> {
    // nosemgrep: rust.lang.security.args-os.args-os
    std::env::args_os()
        .skip(1)
        .map(|w| w.to_string_lossy().into_owned())
        .collect()
}

/// SIGTERM (the orchestrator's stop) or SIGINT, both installed now.
fn signals() -> Result<impl Future<Output = ()> + Send, crate::serve::ServeError> {
    use tokio::signal::unix::{SignalKind, signal};
    let install = |kind: SignalKind, name: &str| {
        signal(kind).map_err(|e| {
            crate::serve::ServeError::Config(format!("cannot install the {name} handler: {e}"))
        })
    };
    let mut term = install(SignalKind::terminate(), "SIGTERM")?;
    let mut int = install(SignalKind::interrupt(), "SIGINT")?;
    Ok(async move {
        tokio::select! {
            _ = term.recv() => {}
            _ = int.recv() => {}
        }
    })
}
