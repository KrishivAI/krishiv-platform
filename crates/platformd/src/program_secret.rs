// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Bootstrap secrets for the programs that ask platformd for a certificate:
//! the `--program-secret` values of `admin init` and the files they write.

use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write as _};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use krishiv_platform_http::internal::Program;
use krishiv_platform_store::Store;
use krishiv_platform_store::program_secret as secret_store;
use sha2::{Digest, Sha256};

use crate::init::InitError;

/// The code every refused program and role pair carries.
const REFUSED: &str = "program_secret_refused";

/// The mode of a secret file: its owner and the programs' shared group read it.
const MODE: u32 = 0o440;

/// Checks that `program` may hold a bootstrap secret for `role`.
pub(crate) fn pair(program: &str, role: &str) -> Result<Program, String> {
    let program: Program = program.parse().map_err(|e| format!("{REFUSED}: {e}"))?;
    if !program.bootstrap_roles().contains(&role) {
        return Err(format!(
            "{REFUSED}: `{}` has no bootstrap secret for the role `{role}`",
            program.as_str()
        ));
    }
    Ok(program)
}

/// One `--program-secret <program>:<role>:<path>` value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretArg {
    /// The program that reads the file.
    pub program: Program,
    /// The role it asks a certificate for.
    pub role: String,
    /// Where the secret is written.
    pub path: PathBuf,
}

impl SecretArg {
    /// Reads `<program>:<role>:<path>`.
    pub(crate) fn parse(value: &str) -> Result<Self, String> {
        let mut parts = value.splitn(3, ':');
        match (parts.next(), parts.next(), parts.next()) {
            (Some(program), Some(role), Some(path)) if !path.is_empty() => Ok(Self {
                program: pair(program, role)?,
                role: role.to_owned(),
                path: PathBuf::from(path),
            }),
            _ => Err("`--program-secret` takes <program>:<role>:<path>".to_owned()),
        }
    }
}

/// A new secret: 32 random bytes as base64url.
pub(crate) fn generate() -> io::Result<String> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| io::Error::other(e.to_string()))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// What platformd keeps of a secret: its SHA-256 in hexadecimal.
pub(crate) fn hash(secret: &str) -> String {
    let mut hex = String::with_capacity(64);
    for byte in Sha256::digest(secret.as_bytes()) {
        // Writing to a String cannot fail.
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// Writes `secret` to the file of `arg`: a new file in the same directory,
/// then a rename over the old one, so a reader never sees half a secret.
pub(crate) fn write_file(arg: &SecretArg, secret: &str) -> io::Result<()> {
    let name = arg
        .path
        .file_name()
        .ok_or_else(|| io::Error::other("the secret path names no file"))?;
    let mut temp_name = std::ffi::OsString::from(".");
    temp_name.push(name);
    temp_name.push(".new");
    let temp = arg.path.with_file_name(temp_name);
    // A run that stopped half way leaves a read-only file behind.
    match fs::remove_file(&temp) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let written = write_new(&temp, secret).and_then(|()| fs::rename(&temp, &arg.path));
    if written.is_err() {
        // Best effort: the next run removes it too.
        let _ = fs::remove_file(&temp);
        return written;
    }
    // The rename lasts through a crash only once the directory is on disk.
    let parent = arg.path.parent().filter(|p| !p.as_os_str().is_empty());
    fs::File::open(parent.unwrap_or_else(|| Path::new(".")))?.sync_all()
}

fn write_new(temp: &Path, secret: &str) -> io::Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(MODE)
        .open(temp)?;
    file.write_all(secret.as_bytes())?;
    // The umask may have taken the group's read away.
    file.set_permissions(fs::Permissions::from_mode(MODE))?;
    file.sync_all()
}

/// The words of `admin program-secret` after that word.
pub const ADMIN_USAGE: &str = "admin program-secret list | remove <program>:<role>";

/// What `admin program-secret` is asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Admin {
    /// Each program and role, and how long its earlier secrets still pass.
    List,
    /// Drop the current and the earlier secrets of one program and role.
    Remove {
        /// The program.
        program: Program,
        /// Its database role.
        role: String,
    },
}

/// # Errors
/// Words that are not one of [`ADMIN_USAGE`], or a pair no secret is kept for.
pub fn parse_admin(words: &[String]) -> Result<Admin, String> {
    match words {
        [word] if word == "list" => Ok(Admin::List),
        [word, value] if word == "remove" => {
            let (program, role) = value
                .split_once(':')
                .ok_or_else(|| format!("`{value}` is not <program>:<role>"))?;
            Ok(Admin::Remove {
                program: pair(program, role)?,
                role: role.to_owned(),
            })
        }
        _ => Err(format!("expected: {ADMIN_USAGE}")),
    }
}

/// Runs one [`Admin`] command in a transaction of its own.
///
/// # Errors
/// The database, the output, or `remove` of a pair that has no secret.
pub async fn admin(
    store: &Store,
    command: &Admin,
    out: &mut impl io::Write,
) -> Result<(), InitError> {
    let mut tx = store.cross_organization().await?;
    match command {
        Admin::List => {
            for entry in secret_store::list(&mut tx).await? {
                writeln!(out, "{}:{} current", entry.program, entry.role)?;
                for until in entry.previous_until {
                    writeln!(
                        out,
                        "{}:{} previous, accepted until {until} (unix seconds)",
                        entry.program, entry.role
                    )?;
                }
            }
        }
        Admin::Remove { program, role } => {
            let removed = match secret_store::installed_org(&mut tx).await? {
                Some(org) => secret_store::remove(&mut tx, org, program.as_str(), role).await?,
                None => false,
            };
            if !removed {
                return Err(InitError::Refused(format!(
                    "program_secret_refused: {}:{role} has no secret",
                    program.as_str()
                )));
            }
            writeln!(out, "removed {}:{role}", program.as_str())?;
        }
    }
    tx.commit().await?;
    Ok(())
}
