// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Why `serve` could not start or stopped.

use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use krishiv_platform_api::console::ConsoleError;
use krishiv_platform_api::{MountError, RouteProblem};
use krishiv_platform_catalog::FoldVersionError;
use krishiv_platform_catalog::samples::sweep::SweepError;
use krishiv_platform_identity::authority::AuthorityError;
use krishiv_platform_secrets::SecretError;
use krishiv_platform_secrets::file_root::RootFileError;
use krishiv_platform_store::StoreError;
use krishiv_platform_store::migrate::{Release, SchemaCompat};

use super::START_STEP_TIMEOUT;

/// Why `serve` could not start or stopped.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    /// A setting is missing or malformed; the message names the variable, never a URL.
    #[error("{0}")]
    Config(String),
    /// The store refused a role or could not be reached.
    #[error("the store: {0}")]
    Store(#[from] StoreError),
    /// The stored name keys were made by another fold version: names would be found and compared wrongly.
    #[error("the name keys: {0}")]
    Names(#[from] FoldVersionError),
    /// The loads a stopped process left open could not be ended.
    #[error("{0}")]
    TableLoads(#[from] krishiv_platform_catalog::table_loads::recover::RecoverError),
    /// The start's sweep of stopped sample installs failed (the store, not a setting).
    #[error("the samples sweep: {0}")]
    Sweep(#[from] SweepError),
    /// The route table is inconsistent.
    #[error("the route table: {0:?}")]
    Table(Vec<RouteProblem>),
    /// A router could not be built.
    #[error("the router: {0}")]
    Router(#[from] MountError),
    /// The console's files are not a whole build.
    #[error("the console: {0}")]
    Console(#[from] ConsoleError),
    /// An address could not be bound.
    #[error("bind {addr}: {source}")]
    Bind {
        /// The address.
        addr: SocketAddr,
        /// The bind's error.
        source: io::Error,
    },
    /// The program-internal socket could not be bound.
    #[error("bind {}: {source}", .path.display())]
    BindSocket {
        /// The socket's path.
        path: PathBuf,
        /// The bind's error.
        source: io::Error,
    },
    /// The schema is not one this release may run on, or has no compatibility row.
    #[error("this binary is release {release}; the schema {}", describe(*.schema))]
    Schema {
        /// This binary's release.
        release: Release,
        /// The schema's compatibility row, `None` when the schema has none (not migrated).
        schema: Option<SchemaCompat>,
    },
    /// A database step of the start did not finish within [`START_STEP_TIMEOUT`].
    #[error("{0} did not finish within {START_STEP_TIMEOUT:?}")]
    Timeout(&'static str),
    /// A listener failed while serving, or ended before shutdown.
    #[error("serve: {0}")]
    Serve(io::Error),
    /// The install authority could not be made or read ([`crate::serve::AUTHORITY_DIR`]); the start stops (never a new one).
    #[error("{0}")]
    Authority(#[from] AuthorityError),
    /// The install authority is due for a renewal and this machine's clock is too far from the database's to sign it;
    /// nothing was written.
    #[error(
        "this machine's clock is {} s from the database's; correct the one that is wrong",
        .off.as_secs()
    )]
    AuthorityClock {
        /// How far apart the two are.
        off: Duration,
    },
    /// The install authority was renewed, but the renewal's record could not be written.
    #[error("the certificates are renewed, their record is not written: {0}")]
    AuthorityRecord(Box<ServeError>),
    /// The directory holds another authority than the install recorded.
    #[error("{}: {}: root {found}, recorded {recorded}", crate::install_authority::MISMATCH, dir.display())]
    AuthorityMismatch {
        /// The directory.
        dir: PathBuf,
        /// The recorded root fingerprint.
        recorded: String,
        /// The directory's root fingerprint.
        found: String,
    },
    /// A root key's file does not read ([`crate::root_key`]).
    #[error("{0}")]
    RootKeyFile(#[from] RootFileError),
    /// A root key is not the one the database was sealed under, or the check could not run.
    #[error("{0}")]
    RootKey(#[from] SecretError),
    /// The current root key's file is gone; never made anew, since nothing sealed would open.
    #[error(
        "no root key at {}, and the database's secrets are under {}: put its file back",
        path.display(),
        sealed_under.join(", ")
    )]
    RootKeyMissing {
        /// The current root key's file.
        path: PathBuf,
        /// The root keys the database was sealed under.
        sealed_under: Vec<String>,
    },
}

fn describe(schema: Option<SchemaCompat>) -> String {
    schema.map_or_else(
        || "has no compatibility row (not migrated)".to_owned(),
        |s| {
            format!(
                "is release {} and admits releases from {}",
                s.schema_release, s.oldest_release
            )
        },
    )
}
