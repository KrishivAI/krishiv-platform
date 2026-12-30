// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `platformd init` (I11): writes the install's identity (the organization's id, region and cell) where it has
//! none and makes the one live setup or recover link, in one cross-organization transaction. Nothing is printed to
//! stdout before that transaction commits, so a refused run leaves stdout empty.
//!
//! The forms: `init` prints the information and the link on stdout; `init --print-link` prints the link and one
//! newline on stdout and everything else on stderr; `init --no-link` writes the identity only (the install's last
//! step, I11) and makes no link. `--recover` makes a `recover` link instead of a `setup` link.

use std::io::Write;

use krishiv_platform_store::install::{
    InstallIdentity, LinkKind, NewLink, init_identity, mint_link,
};
use krishiv_platform_store::program_secret::{self as secret_store, Replace};
use krishiv_platform_store::records::audit::{
    AuditRecord, Object, Outcome, RecordTable, write_cross_org_record,
};
use krishiv_platform_store::{CrossOrgTx, Store, StoreError};
use uuid::Uuid;

use crate::program_secret::{self, SecretArg};

/// The console's origin when `KRISHIV_CONSOLE_URL` is not set.
pub const DEFAULT_CONSOLE_URL: &str = "http://localhost:8470";

/// What `init` does with the link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkOutput {
    /// The information and the link on stdout.
    Plain,
    /// The link and one newline on stdout, nothing else; every other line on stderr (`--print-link`).
    PrintLink,
    /// No link is made; the identity is written and its lines go to stderr (`--no-link`).
    NoLink,
}

/// The arguments of `platformd init`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitArgs {
    /// `--recover`: a `recover` link, refused while the organization's row does not exist.
    pub recover: bool,
    /// `--print-link`, `--no-link` or neither.
    pub output: LinkOutput,
    /// `--region <label>`: kept when stored, written on the first run (default `local`).
    pub region: Option<String>,
    /// `--cell <label>`: as `region`.
    pub cell: Option<String>,
    /// `--program-secret`, once for each program and role.
    pub secrets: Vec<SecretArg>,
    /// `--rotate` and `--now`: what happens to a secret that exists.
    pub replace: Replace,
}

/// The usage line of `platformd init`, under both its names (ux K1c).
pub const USAGE: &str = "usage: krishiv admin init (or platformd init) [--recover] [--print-link | --no-link] [--region <label>] [--cell <label>] [--program-secret <program>:<role>:<path>]... [--rotate [--now]]";

/// The name `init`'s answers start with: the words the person typed, `krishiv admin init` or `platformd init`
/// (ux K1c), so an error names the command they ran.
#[must_use]
pub fn command_name(words: &[String]) -> &'static str {
    if words.first().map(String::as_str) == Some("admin") {
        "krishiv admin init"
    } else {
        "platformd init"
    }
}

/// The words after the program name, with `admin init` read as `init`. The console, the API's hints and the
/// docs name the command `krishiv admin init`, and the install links `krishiv` to `platformd`, so both
/// spellings run the same `init` with the same flags. Any other word list is returned as it came: `admin`
/// alone, or before another word, stays an unknown subcommand.
#[must_use]
pub fn fold_admin(mut words: Vec<String>) -> Vec<String> {
    if words.first().map(String::as_str) == Some("admin")
        && words.get(1).map(String::as_str) == Some("init")
    {
        words.remove(0);
    }
    words
}

/// Reads `init`'s arguments (the words after `init`).
///
/// # Errors
/// A message naming the word that is not understood, or the two flags that do not go together.
pub fn parse_args<I>(words: I) -> Result<InitArgs, String>
where
    I: IntoIterator<Item = String>,
{
    let mut args = InitArgs {
        recover: false,
        output: LinkOutput::Plain,
        region: None,
        cell: None,
        secrets: Vec::new(),
        replace: Replace::Never,
    };
    let mut rotate = false;
    let mut now = false;
    let mut print_link = false;
    let mut no_link = false;
    let mut words = words.into_iter();
    while let Some(word) = words.next() {
        let (flag, inline) = match word.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => {
                (flag.to_owned(), Some(value.to_owned()))
            }
            _ => (word.clone(), None),
        };
        match flag.as_str() {
            "--recover" | "--print-link" | "--no-link" if inline.is_some() => {
                return Err(format!("`{flag}` takes no value"));
            }
            "--recover" => args.recover = true,
            "--print-link" => print_link = true,
            "--no-link" => no_link = true,
            "--rotate" | "--now" if inline.is_some() => {
                return Err(format!("`{flag}` takes no value"));
            }
            "--rotate" => rotate = true,
            "--now" => now = true,
            "--program-secret" => {
                let value = inline
                    .or_else(|| words.next())
                    .ok_or_else(|| format!("`{flag}` needs a value"))?;
                let secret = SecretArg::parse(&value)?;
                if args.secrets.iter().any(|s| {
                    s.path == secret.path || (s.program == secret.program && s.role == secret.role)
                }) {
                    return Err("`--program-secret` names a path or a pair twice".to_owned());
                }
                args.secrets.push(secret);
            }
            "--region" | "--cell" => {
                let value = match inline {
                    Some(value) => value,
                    None => words
                        .next()
                        .ok_or_else(|| format!("`{flag}` needs a value"))?,
                };
                let slot = if flag == "--region" {
                    &mut args.region
                } else {
                    &mut args.cell
                };
                if slot.replace(value).is_some() {
                    return Err(format!("`{flag}` is given twice"));
                }
            }
            _ => return Err(format!("`{word}` is not an argument of `init`")),
        }
    }
    args.output = match (print_link, no_link) {
        (true, true) => return Err("`--print-link` and `--no-link` do not go together".to_owned()),
        (true, false) => LinkOutput::PrintLink,
        (false, true) => LinkOutput::NoLink,
        (false, false) => LinkOutput::Plain,
    };
    if args.recover && args.output == LinkOutput::NoLink {
        return Err("`--recover` makes a link, and `--no-link` makes none".to_owned());
    }
    args.replace = match (rotate, now) {
        (false, false) => Replace::Never,
        (false, true) => return Err("`--now` goes with `--rotate`".to_owned()),
        (true, _) if args.secrets.is_empty() => {
            return Err("`--rotate` goes with `--program-secret`".to_owned());
        }
        (true, false) => Replace::Rotate,
        (true, true) => Replace::RotateNow,
    };
    Ok(args)
}

/// Why `init` did not finish.
#[derive(Debug, thiserror::Error)]
pub enum InitError {
    /// The store refused the run (a stored value differs, the organization exists, or does not yet); exit 1.
    #[error("{0}")]
    Refused(String),
    /// The database or the output failed; exit 1.
    #[error("{0}")]
    Failed(String),
}

impl From<StoreError> for InitError {
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::Refused(m) => Self::Refused(m),
            other => Self::Failed(other.to_string()),
        }
    }
}

impl From<std::io::Error> for InitError {
    fn from(e: std::io::Error) -> Self {
        Self::Failed(format!("writing the output: {e}"))
    }
}

/// The link a person opens: `<console>/setup/<secret>`.
#[must_use]
pub fn link_url(console: &str, secret: &str) -> String {
    format!("{}/setup/{secret}", console.trim_end_matches('/'))
}

/// `init`'s one transaction: the install's identity and, unless `--no-link`, one link, committed. It is the only
/// cross-organization call of `init`, and the extension suite installs through it too. The last value is why a
/// secret's file could not be written, after the commit: the caller still has the link to show.
pub(crate) async fn write(
    store: &Store,
    args: &InitArgs,
) -> Result<
    (
        InstallIdentity,
        LinkKind,
        Option<NewLink>,
        Option<InitError>,
    ),
    InitError,
> {
    let mut tx = store.cross_organization().await?;
    let identity = init_identity(
        &mut tx,
        Uuid::new_v4(),
        args.region.as_deref(),
        args.cell.as_deref(),
    )
    .await?;
    let kind = if args.recover {
        LinkKind::Recover
    } else {
        LinkKind::Setup
    };
    let link = match args.output {
        LinkOutput::NoLink => None,
        LinkOutput::Plain | LinkOutput::PrintLink => {
            Some(mint_link(&mut tx, identity.org_id, kind).await?)
        }
    };
    if let (LinkKind::Recover, Some(link)) = (kind, &link) {
        record_recover(&mut tx, identity.org_id, link).await?;
    }
    let mut secrets = Vec::with_capacity(args.secrets.len());
    for arg in &args.secrets {
        let secret = program_secret::generate()?;
        secret_store::set(
            &mut tx,
            identity.org_id,
            arg.program.as_str(),
            &arg.role,
            &program_secret::hash(&secret),
            args.replace,
        )
        .await?;
        secrets.push((arg, secret));
    }
    tx.commit().await?;
    // The hashes are stored first: a file is never one platformd does not know.
    let mut unwritten = Vec::new();
    for (arg, secret) in secrets {
        if let Err(e) = program_secret::write_file(arg, &secret) {
            unwritten.push(format!("{}: {e}", arg.path.display()));
        }
    }
    let failed = (!unwritten.is_empty()).then(|| {
        InitError::Failed(format!(
            "writing {}; these secrets are stored, run again with --rotate",
            unwritten.join(", ")
        ))
    });
    Ok((identity, kind, link, failed))
}

/// Runs `init` against `store` (whose cross-organization pool is the one used). `console` is the console's origin.
///
/// A secret file that cannot be written fails the run after the link is shown.
///
/// Every line is written only after the transaction committed; a refusal writes nothing, so the caller prints the
/// error on stderr and stdout stays empty.
///
/// # Errors
/// [`InitError::Refused`] for the store's refusals; [`InitError::Failed`] otherwise.
pub async fn run(
    store: &Store,
    args: &InitArgs,
    console: &str,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Result<(), InitError> {
    let (identity, kind, link, failed) = write(store, args).await?;

    let info: &mut dyn Write = match args.output {
        LinkOutput::Plain => stdout,
        LinkOutput::PrintLink | LinkOutput::NoLink => stderr,
    };
    writeln!(info, "organization: {}", identity.org_id)?;
    writeln!(info, "region: {}", identity.region)?;
    writeln!(info, "cell: {}", identity.cell)?;
    let Some(link) = link else {
        info.flush()?;
        return failed.map_or(Ok(()), Err);
    };
    let url = link_url(console, &link.secret);
    writeln!(
        info,
        "{} link, one use, until {}; any earlier link no longer works",
        kind.as_str(),
        link.expires_at
    )?;
    info.flush()?;
    match args.output {
        LinkOutput::Plain => writeln!(info, "{url}")?,
        LinkOutput::PrintLink | LinkOutput::NoLink => {
            stdout.write_all(url.as_bytes())?;
            stdout.write_all(b"\n")?;
        }
    }
    failed.map_or(Ok(()), Err)
}

/// Records `--recover` in the organization's audit log, in the run's own transaction: `organization.recover`, by no
/// principal (the operator at the machine, whom the platform does not know), with the link's expiry and `via =
/// platformd init`, so a reader tells it from an action made through the API. A recover link reaches organization
/// admin, so it is never made unrecorded. The action is made by no route, so it has no `RouteEntry`: the action
/// registry lists it by hand.
async fn record_recover(
    tx: &mut CrossOrgTx,
    org_id: Uuid,
    link: &NewLink,
) -> Result<(), StoreError> {
    let org = org_id.to_string();
    let expires_at = link.expires_at.to_string();
    let details = [
        ("link", "recover"),
        ("expires_at", expires_at.as_str()),
        ("via", "platformd init"),
    ];
    let mut record = AuditRecord::new(
        Uuid::new_v4(),
        RecordTable::Organization,
        "organization.recover",
        Outcome::Allowed,
    );
    record.object = Some(Object {
        kind: "organization",
        id: Some(&org),
        name: None,
    });
    record.details = &details;
    write_cross_org_record(tx, org_id, &record).await?;
    Ok(())
}
