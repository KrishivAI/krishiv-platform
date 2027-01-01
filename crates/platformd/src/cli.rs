// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `platformd` words (`serve`, `migrate`, `backup-worker`, `backup`, `restore`, `init`, `admin root-key add`,
//! `probe`, `status`, `setup`, `upgrade-check`, `purge`), run over the [`Extensions`](crate::ext::Extensions) an
//! edition's binary links ([`run`]).

use std::io::Write as _;
use std::process::ExitCode;

use krishiv_platform_computes::engine::Channel;

use crate::ext::Extensions;
use crate::program_secret;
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
        Some(word @ ("backup-worker" | "backup")) => backup(word, rest).await,
        Some("restore") => restore(rest).await,
        Some("init") => init_main(name, rest.to_vec()).await,
        Some("admin") if rest.first().is_some_and(|w| w == "program-secret") => {
            program_secret_main(name, &rest[1..]).await
        }
        Some("admin") if rest.first().is_some_and(|word| word == "root-key") => {
            root_key(rest.get(1..).unwrap_or_default())
        }
        Some("probe") => probe(rest).await,
        Some("status") => status(rest).await,
        Some("setup") => setup(rest).await,
        Some("upgrade-check") => upgrade_check(rest).await,
        Some("purge") => purge(rest).await,
        Some("doctor") => doctor(rest).await,
        Some(other) => {
            let _ = writeln!(
                std::io::stderr().lock(),
                "platformd: unknown command `{other}` (serve, migrate, backup-worker, backup now | init | kit | role-sql, restore, init or admin init, admin root-key add <file>, admin program-secret list | remove, probe --ready, status --json, setup --open | --print, upgrade-check, purge held | release, doctor [--json], --version)"
            );
            ExitCode::from(2)
        }
    }
}

/// `backup-worker` and the `backup` commands.
async fn backup(word: &str, rest: &[String]) -> ExitCode {
    let var = |name: &str| std::env::var(name).ok();
    let rest: Vec<&str> = rest.iter().map(String::as_str).collect();
    let ended = match (word, rest.as_slice()) {
        ("backup-worker", []) => backup_worker(var).await,
        ("backup", ["now", "--upgrade"]) => crate::backup::worker::before_upgrade(var)
            .await
            .map(|id| println!("the backup {id} is complete")),
        ("backup", ["role-sql"]) => print(krishiv_platform_store::roles::BOOTSTRAP_SQL.as_bytes()),
        ("backup", ["init"]) => backup_init(var, false).await,
        ("backup", ["init", "--replace"]) => backup_init(var, true).await,
        ("backup", ["kit"]) => backup_kit(var).await,
        _ => {
            let _ = writeln!(
                std::io::stderr().lock(),
                "platformd {word}: usage: platformd backup-worker | platformd backup now --upgrade | init [--replace] | kit | role-sql"
            );
            return ExitCode::from(2);
        }
    };
    match ended {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let _ = writeln!(std::io::stderr().lock(), "platformd {word}: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `backup init`: the worker's key file is the first line, the kit is the rest. Secret, so nothing else is printed.
async fn backup_init(
    var: impl Fn(&str) -> Option<String>,
    replace: bool,
) -> Result<(), crate::serve::ServeError> {
    let keys = crate::backup::init::init(var, replace).await?;
    print(&keys.worker)?;
    print(b"\n")?;
    print(&keys.kit)
}

/// `backup kit`: the old kit on standard input, the new one on standard output.
async fn backup_kit(var: impl Fn(&str) -> Option<String>) -> Result<(), crate::serve::ServeError> {
    // Read to its end before anything is locked or connected. A kit holds a private key, so its text is wiped.
    let old = kit_text("the old kit").await?;
    print(&crate::backup::init::kit(var, &old).await?)
}

/// The `restore` commands, which `krishiv-host restore` runs. The kit is on standard input.
async fn restore(rest: &[String]) -> ExitCode {
    use crate::backup::files;
    use crate::backup::pipelines;
    use crate::backup::restore::{self as work, Restorer, Wanted};
    let var = |name: &str| std::env::var(name).ok();
    let id = |text: &str| {
        work::uuid_of::<krishiv_platform_types::BackupId>(text)
            .ok_or_else(|| crate::serve::ServeError::Config(format!("`{text}` is no backup's id")))
    };
    let rest: Vec<&str> = rest.iter().map(String::as_str).collect();
    let ended = match rest.as_slice() {
        ["prepare", database, backup, options @ ..]
            if options
                .iter()
                .all(|option| matches!(*option, "--dry-run" | "--keep-tokens")) =>
        {
            let wanted = Wanted {
                backup: (*backup).to_owned(),
                database: (*database).to_owned(),
                dry_run: options.contains(&"--dry-run"),
                keep_tokens: options.contains(&"--keep-tokens"),
            };
            async {
                let kit = read_kit().await?;
                let report = Restorer::from_vars(var)?.prepare(&wanted, kit).await?;
                print(report.to_string().as_bytes())
            }
            .await
        }
        ["authority", backup] => {
            async {
                let backup = id(backup)?;
                work::put_authority(var, backup, &read_kit().await?)
            }
            .await
        }
        ["authority", "--undo", backup] => {
            id(backup).and_then(|backup| work::undo_authority(var, backup))
        }
        ["check-files"] => match files::check(var).await {
            Ok(found) => print(found.to_string().as_bytes()),
            Err(e) => Err(e),
        },
        ["accept", table] => match work::uuid_of::<krishiv_platform_types::TableId>(table) {
            Some(table) => match files::accept(var, table).await {
                Ok(waiting) => {
                    print(format!("Accepted. {} tables still wait.\n", waiting.len()).as_bytes())
                }
                Err(e) => Err(e),
            },
            None => Err(crate::serve::ServeError::Config(format!(
                "`{table}` is no table's id"
            ))),
        },
        ["pipelines"] => match pipelines::waiting(var).await {
            Ok(waiting) => print(waiting.to_string().as_bytes()),
            Err(e) => Err(e),
        },
        ["start-pipelines", which] if *which == "--all" || !which.starts_with('-') => {
            let _ = writeln!(
                std::io::stderr().lock(),
                "platformd restore: {}",
                pipelines::CONFIRM
            );
            return ExitCode::from(2);
        }
        ["start-pipelines", "--all", pipelines::CONFIRMED] => {
            match pipelines::start_all(var).await {
                Ok(done) => print(done.to_string().as_bytes()).and_then(|()| done.whole()),
                Err(e) => Err(e),
            }
        }
        ["start-pipelines", pipeline, pipelines::CONFIRMED] if !pipeline.starts_with('-') => {
            match work::uuid_of::<krishiv_platform_types::PipelineId>(pipeline) {
                Some(id) => match pipelines::start(var, id).await {
                    Ok(()) => print(b"The pipeline starts runs again.\n"),
                    Err(e) => Err(e),
                },
                None => Err(crate::serve::ServeError::Config(format!(
                    "`{pipeline}` is no pipeline's id"
                ))),
            }
        }
        ["held"] => match work::held(var).await {
            Ok(held) => print(if held { b"held\n" } else { b"released\n" }),
            Err(e) => Err(e),
        },
        ["release"] => match work::release(var).await {
            Ok(Some(_)) => print(
                b"The hold is released: schedules, expiry and clean-up run again.\n\
                      Pipelines still start no run: `krishiv-host restore pipelines` lists them.\n",
            ),
            Ok(None) => print(b"The installation is not held.\n"),
            Err(e) => Err(e),
        },
        _ => {
            let _ = writeln!(
                std::io::stderr().lock(),
                "platformd restore: usage: platformd restore prepare DATABASE BACKUP [--dry-run] [--keep-tokens] | authority [--undo] BACKUP | check-files | accept TABLE | held | release | pipelines | start-pipelines PIPELINE|--all --old-runs-stopped"
            );
            return ExitCode::from(2);
        }
    };
    match ended {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let _ = writeln!(std::io::stderr().lock(), "platformd restore: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The kit on standard input. Its text holds private keys and is wiped.
async fn read_kit() -> Result<krishiv_platform_backup::Kit, crate::serve::ServeError> {
    let text = kit_text("the kit").await?;
    krishiv_platform_backup::Kit::parse(&text)
        .map_err(|e| crate::serve::ServeError::Config(e.to_string()))
}

/// Standard input to its end, read off the runtime: whoever types or pipes it may take a while. `what` names it in an
/// error.
async fn kit_text(
    what: &'static str,
) -> Result<zeroize::Zeroizing<Vec<u8>>, crate::serve::ServeError> {
    tokio::task::spawn_blocking(|| {
        let mut text = zeroize::Zeroizing::new(Vec::new());
        std::io::Read::read_to_end(
            &mut std::io::Read::take(std::io::stdin().lock(), KIT_BYTES),
            &mut text,
        )
        .map(|_| text)
    })
    .await
    .map_err(std::io::Error::other)
    .and_then(|read| read)
    .map_err(|e| crate::serve::ServeError::Config(format!("{what}: {e}")))
}

/// The most a kit may be long: one is some kilobytes.
const KIT_BYTES: u64 = 1 << 20;

fn print(bytes: &[u8]) -> Result<(), crate::serve::ServeError> {
    let mut out = std::io::stdout().lock();
    out.write_all(bytes)
        .and_then(|()| out.flush())
        .map_err(|e| crate::serve::ServeError::Config(format!("standard output: {e}")))
}

/// The log: JSON lines of the closed field list on standard error. A second subscriber cannot be set; the process logs
/// through the first then.
fn log_to_stderr(word: &str) {
    if krishiv_platform_telemetry::init(krishiv_platform_telemetry::LevelFilter::INFO).is_err() {
        let _ = writeln!(
            std::io::stderr().lock(),
            "platformd {word}: a log subscriber was already set"
        );
    }
}

async fn backup_worker(
    var: impl Fn(&str) -> Option<String>,
) -> Result<(), crate::serve::ServeError> {
    log_to_stderr("backup-worker");
    let stop = signals()?;
    crate::backup::worker::Worker::from_vars(var)?
        .run(stop)
        .await
}

async fn serve(ext: &Extensions) -> Result<(), crate::serve::ServeError> {
    log_to_stderr("serve");
    // The signal streams exist before the start's checks: a stop during them is kept, never the default action.
    let shutdown = signals()?;
    let config = ServeConfig::from_vars(|name| std::env::var(name).ok())?;
    let started = start_with(&config, ext).await?;
    started.run(shutdown).await
}

/// `doctor [--json]`: the report on standard output; the exit code is the worst check's, 2 on a usage error.
async fn doctor(words: &[String]) -> ExitCode {
    let json = match words {
        [] => false,
        [flag] if flag == "--json" => true,
        _ => {
            let _ = writeln!(
                std::io::stderr().lock(),
                "platformd doctor: usage: platformd doctor [--json]"
            );
            return ExitCode::from(2);
        }
    };
    let store = crate::status::store(|name| std::env::var(name).ok());
    let report = crate::doctor::run(store, |name| std::env::var(name).ok()).await;
    let text = if json {
        match report.to_json() {
            Ok(line) => line + "\n",
            Err(e) => {
                let _ = writeln!(std::io::stderr().lock(), "platformd doctor: {e}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        report.to_text()
    };
    // A blocked reader of stdout must not stall a runtime thread.
    let written =
        tokio::task::spawn_blocking(move || std::io::stdout().lock().write_all(text.as_bytes()));
    if !matches!(written.await, Ok(Ok(()))) {
        return ExitCode::FAILURE;
    }
    ExitCode::from(report.exit_code())
}

/// `admin program-secret list | remove <program>:<role>`.
async fn program_secret_main(name: &str, words: &[String]) -> ExitCode {
    let command = match program_secret::parse_admin(words) {
        Ok(command) => command,
        Err(e) => {
            let _ = writeln!(std::io::stderr().lock(), "{name}: {e}");
            return ExitCode::from(2);
        }
    };
    let env = |key: &str| std::env::var(key).ok();
    let result = match crate::config::init_store(&env) {
        Ok((store, _)) => program_secret::admin(&store, &command, &mut std::io::stdout().lock())
            .await
            .map_err(|e| e.to_string()),
        Err(e) => Err(e.to_string()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let _ = writeln!(std::io::stderr().lock(), "{name}: {e}");
            ExitCode::FAILURE
        }
    }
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
    let var = |name: &str| std::env::var(name).ok();
    let shipped = crate::compute_loop::Computes::from_vars(&var).and_then(|c| {
        let engines = c.map(|c| c.engines()).transpose()?;
        Ok(engines.and_then(|e| e.channel(Channel::Stable).map(ToString::to_string)))
    });
    let list = match (crate::status::store(var), shipped) {
        (Ok(store), Ok(shipped)) => crate::upgrade_check::list(&store, shipped.as_deref()).await,
        (Err(e), _) | (_, Err(e)) => Err(e),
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

/// `purge held | release <time>`: what the trash purge's safety stop holds, or its release. Exit 1 when it could not
/// be read or nothing was released, 2 on a usage error.
async fn purge(args: &[String]) -> ExitCode {
    let asked = match crate::purge_release::parse_args(args) {
        Ok(asked) => asked,
        Err(e) => {
            let _ = writeln!(std::io::stderr().lock(), "platformd purge: {e}");
            return ExitCode::from(2);
        }
    };
    let done = match crate::status::store(|name| std::env::var(name).ok()) {
        Ok(store) => crate::purge_release::run(&store, asked)
            .await
            .map_err(|e| e.to_string()),
        Err(e) => Err(e.to_string()),
    };
    match done {
        Ok(text) => {
            let _ = std::io::stdout().lock().write_all(text.as_bytes());
            ExitCode::SUCCESS
        }
        Err(e) => {
            let _ = writeln!(std::io::stderr().lock(), "platformd purge: {e}");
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
        secrets: Vec::new(),
        replace: krishiv_platform_store::program_secret::Replace::Never,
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
