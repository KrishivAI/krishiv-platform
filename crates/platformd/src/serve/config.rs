// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What `serve` needs, read from the environment and checked: the addresses, the four roles' connections and the
//! folders.

use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use axum::http::HeaderName;
use krishiv_platform_api::forwarded::{Forwarded, ProxyNetwork};
use krishiv_platform_computes::admission::Admission;
use krishiv_platform_identity::secret_ref::EnvOrFile;
use krishiv_platform_outbound::Egress;
use sqlx::postgres::PgConnectOptions;

use super::{ServeError, log};
use crate::compute_loop::Computes;
use crate::config::console_url;
use crate::managed::{STORAGE_ROOT, StorageRoot};
use crate::object_store::ObjectStoreConfig;
use crate::settings_file::Settings;

/// The file holding the application role's database URL.
pub const APP_URL_FILE: &str = "KRISHIV_DATABASE_APP_URL_FILE";

/// The file holding the cross-organization role's database URL.
pub const XORG_URL_FILE: &str = "KRISHIV_DATABASE_XORG_URL_FILE";

/// The file holding the relay's position role's database URL.
pub const POSITION_URL_FILE: &str = "KRISHIV_DATABASE_POSITION_URL_FILE";

/// The file holding the housekeeping role's database URL (records partitions).
pub const HOUSEKEEPING_URL_FILE: &str = "KRISHIV_DATABASE_HOUSEKEEPING_URL_FILE";

/// The public listener's address (`ip:port`). Plain HTTP, so a loopback address only (`127.0.0.0/8`, `::1`;
/// [`check_plain_listener`]) unless [`CONTAINER_PUBLISHED_ON_LOOPBACK`] is set.
pub const LISTEN_PUBLIC: &str = "KRISHIV_LISTEN_PUBLIC";

/// The ops listener's address (`ip:port`): a loopback address only, as [`LISTEN_PUBLIC`].
pub const LISTEN_OPS: &str = "KRISHIV_LISTEN_OPS";

/// `1` lets the public and ops listeners bind a non-loopback address: the compose form only, whose container address
/// is published on the host's loopback. Not a config-file key and not in the config reference; every start with it
/// set and such a bind logs a warning naming it. Unset or empty: off; any other value is refused.
pub const CONTAINER_PUBLISHED_ON_LOOPBACK: &str =
    "KRISHIV_PLATFORMD_CONTAINER_PUBLISHED_ON_LOOPBACK";

/// The reason word when a plain-HTTP listener is given a non-loopback address: `serve` has no TLS
/// certificate and key to serve it with.
pub const PUBLIC_BIND_NEEDS_TLS: &str = "public_bind_needs_tls";

/// The reason word for an IPv4-mapped IPv6 listen address (`::ffff:127.0.0.1`): no form of an address is left
/// undefined.
pub const LISTEN_MAPPED_ADDRESS: &str = "listen_mapped_address";

/// The reason word for a listen address that is not an IP literal with a port (a host name such as
/// `localhost`): the listener binds exactly the address it is given, never a name's lookup.
pub const LISTEN_NOT_IP: &str = "listen_not_ip";

/// A console build directory served in place of the compiled-in files (development); optional.
pub const CONSOLE_DIR: &str = "KRISHIV_CONSOLE_DIR";

/// The program-internal Unix socket's path; optional (unset or empty: no program-internal listener). Its directory
/// must give others no access ([`bind_unix`](krishiv_platform_api::serve::bind_unix)).
pub const LISTEN_PROGRAMS: &str = "KRISHIV_LISTEN_PROGRAMS";

/// The compute-internal listener's address ([`crate::compute_internal`]); unset or empty: no such listener. A
/// loopback address only ([`check_compute_internal`]): the listener is plain HTTP until it presents TA4.20's
/// server certificate.
pub const LISTEN_COMPUTE_INTERNAL: &str = "KRISHIV_LISTEN_COMPUTE_INTERNAL";

/// The install authority's directory (`computes.md` section 6.8), under `platformd`'s data directory and
/// readable by its user only; optional (unset or empty: no authority, and no program certificate for the engine
/// calls). The first start or first use after `init` that finds no authority and no record of one makes it, with
/// an `install_authority.create` record; one that does not read, is missing or is not the recorded one stops the
/// start, never replaced ([`crate::install_authority`]).
pub const AUTHORITY_DIR: &str = "KRISHIV_AUTHORITY_DIR";

/// The sample bundle's folder (`deploy/samples/build.sh`'s output: `<dir>/<table>/*.parquet`); optional. Set, it
/// must open ([`DirBundle::open`](krishiv_platform_catalog::samples::bundle::DirBundle::open)) and needs [`STORAGE_ROOT`], or the start stops; unset or empty, the console's
/// "Load sample data" ends `failed` (no files) and nothing else changes.
pub const SAMPLES_DIR: &str = "KRISHIV_SAMPLES_DIR";

/// The number of trusted reverse proxies in front of the public listener; unset or `0` (the default): none, the
/// TCP peer is the caller's address and any forwarded header is ignored
/// ([`krishiv_platform_api::forwarded`]).
pub const PUBLIC_TRUSTED_PROXIES: &str = "KRISHIV_PUBLIC_TRUSTED_PROXIES";

/// The header those proxies append the caller's address to; only with [`PUBLIC_TRUSTED_PROXIES`] above `0`.
/// Default `x-forwarded-for`.
pub const PUBLIC_FORWARDED_HEADER: &str = "KRISHIV_PUBLIC_FORWARDED_HEADER";

/// The networks the innermost of those proxies connects from, comma-separated (`10.0.0.0/8, 2001:db8::/32`; a bare
/// address is one address); required with [`PUBLIC_TRUSTED_PROXIES`] above `0`, refused without it. A request whose
/// TCP peer is in none of them is refused (`400`).
pub const PUBLIC_TRUSTED_NETWORKS: &str = "KRISHIV_PUBLIC_TRUSTED_NETWORKS";

/// What `serve` needs: the four roles' connections, the two addresses and the object store.
///
/// The listener rule is checked by [`ServeConfig::from_vars`], which `platformd serve` goes through; a config
/// built by hand, as in the tests, is not checked.
#[derive(Clone)]
pub struct ServeConfig {
    /// The application role.
    pub app: PgConnectOptions,
    /// The cross-organization role.
    pub cross_org: PgConnectOptions,
    /// The relay's position role.
    pub position: PgConnectOptions,
    /// The housekeeping role (records partitions only).
    pub housekeeping: PgConnectOptions,
    /// The public listener's address.
    pub public: SocketAddr,
    /// The ops listener's address.
    pub ops: SocketAddr,
    /// The object store, when the install gives one ([`ObjectStoreConfig::from_vars`]).
    pub object_store: Option<ObjectStoreConfig>,
    /// A console build directory to serve instead of the compiled-in files ([`CONSOLE_DIR`]).
    pub console_dir: Option<PathBuf>,
    /// The public listener's forwarded-address rule; `None`: the TCP peer is the caller's address.
    pub forwarded: Option<Forwarded>,
    /// The console's origin ([`CONSOLE_URL`](crate::config::CONSOLE_URL), read by [`console_url`]): the one origin a cookie session's
    /// state-changing request is admitted from, and the sign-in routes' host.
    pub console_url: String,
    /// The program-internal socket's path ([`LISTEN_PROGRAMS`]); `None`: no program-internal listener.
    pub programs_socket: Option<PathBuf>,
    /// The compute-internal listener's address ([`LISTEN_COMPUTE_INTERNAL`]); `None`: no compute-internal listener.
    pub compute_internal: Option<SocketAddr>,
    /// The install authority's directory ([`AUTHORITY_DIR`]); `None`: no authority.
    pub authority_dir: Option<PathBuf>,
    /// The compute loop's settings ([`crate::compute_loop::Computes`]); `None`: no compute loop.
    pub computes: Option<Computes>,
    /// The managed storage root ([`crate::managed::STORAGE_ROOT`]); `None`: the Iceberg commit path refuses every
    /// commit, and the start logs a warning.
    pub storage_root: Option<StorageRoot>,
    /// The sample bundle's folder ([`SAMPLES_DIR`]); `None`: no bundle.
    pub samples_dir: Option<PathBuf>,
    /// `[admission]` of the settings file ([`crate::settings_file::SETTINGS_FILE`]).
    pub admission: Admission,
    /// The address policy of the OIDC client's requests ([`Egress::from_vars`]: the cell's ranges, the named
    /// private hosts); empty: globally routable addresses only.
    pub egress: Egress,
    /// Where the OIDC client reads a provider's client secret ([`EnvOrFile::from_vars`]).
    pub oidc_secrets: EnvOrFile,
}

impl fmt::Debug for ServeConfig {
    // The connection options carry passwords: only the addresses are shown.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServeConfig")
            .field("public", &self.public)
            .field("ops", &self.ops)
            .field("object_store", &self.object_store)
            .field("console_dir", &self.console_dir)
            .field("forwarded", &self.forwarded)
            .field("console_url", &self.console_url)
            .field("programs_socket", &self.programs_socket)
            .field("compute_internal", &self.compute_internal)
            .field("authority_dir", &self.authority_dir)
            .field("computes", &self.computes)
            .field("storage_root", &self.storage_root)
            .field("samples_dir", &self.samples_dir)
            .field("admission", &self.admission)
            .finish_non_exhaustive()
    }
}

impl ServeConfig {
    /// Reads the configuration through `var` (the process environment in `main`): each database URL from the
    /// file its `*_URL_FILE` variable names (a mounted secret), each address from its variable, and the object
    /// store's settings ([`ObjectStoreConfig::from_vars`]) and the console's origin ([`CONSOLE_URL`](crate::config::CONSOLE_URL)).
    ///
    /// # Errors
    /// [`ServeError::Config`] naming the variable that is missing, unreadable or malformed.
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Self, ServeError> {
        let required =
            |name: &str| var(name).ok_or_else(|| ServeError::Config(format!("{name} is not set")));
        let url = |name: &str| database_url(&var, name);
        let addr = |name: &str| -> Result<SocketAddr, ServeError> {
            let text = required(name)?;
            text.parse().map_err(|e| {
                ServeError::Config(format!(
                    "{LISTEN_NOT_IP}: {name}: `{text}` is not an IP address and port: {e}"
                ))
            })
        };
        let authority_dir = var(AUTHORITY_DIR)
            .filter(|path| !path.is_empty())
            .map(PathBuf::from);
        let computes = Computes::from_vars(&var)?;
        if let Some(computes) = &computes
            && authority_dir.is_none()
        {
            return Err(ServeError::Config(format!(
                "{} is set but {AUTHORITY_DIR} is not: members are given the install authority's trust",
                computes.selector()
            )));
        }
        let published = published_on_loopback(&var)?;
        Ok(Self {
            app: url(APP_URL_FILE)?,
            cross_org: url(XORG_URL_FILE)?,
            position: url(POSITION_URL_FILE)?,
            housekeeping: url(HOUSEKEEPING_URL_FILE)?,
            public: check_plain_listener(LISTEN_PUBLIC, addr(LISTEN_PUBLIC)?, published)?,
            ops: check_plain_listener(LISTEN_OPS, addr(LISTEN_OPS)?, published)?,
            object_store: ObjectStoreConfig::from_vars(&var)?,
            // An empty value is unset, as a shell's `KRISHIV_CONSOLE_DIR=` means.
            console_dir: var(CONSOLE_DIR)
                .filter(|dir| !dir.is_empty())
                .map(PathBuf::from),
            forwarded: forwarded(&var)?,
            console_url: console_url(&var).map_err(|e| ServeError::Config(e.to_string()))?,
            programs_socket: var(LISTEN_PROGRAMS)
                .filter(|path| !path.is_empty())
                .map(PathBuf::from),
            compute_internal: match var(LISTEN_COMPUTE_INTERNAL).filter(|a| !a.is_empty()) {
                Some(_) => Some(check_compute_internal(addr(LISTEN_COMPUTE_INTERNAL)?)?),
                None => None,
            },
            authority_dir,
            computes,
            storage_root: var(STORAGE_ROOT)
                .filter(|root| !root.is_empty())
                .map(|root| StorageRoot::parse(&root))
                .transpose()
                .map_err(|e| ServeError::Config(format!("{STORAGE_ROOT}: {e}")))?,
            samples_dir: var(SAMPLES_DIR)
                .filter(|dir| !dir.is_empty())
                .map(PathBuf::from),
            admission: Settings::from_vars(&var)?.admission,
            egress: Egress::from_vars(&var).map_err(|e| ServeError::Config(e.to_string()))?,
            oidc_secrets: EnvOrFile::from_vars(&var),
        })
    }
}

/// Refuses a compute-internal address that is not loopback (`127.0.0.0/8`, `::1`). The listener speaks plain HTTP:
/// TA4.20's server certificate (the install authority's server-certificate key, which members trust through their
/// trust material) is not built yet, and a member token or `x-krishiv-act-as-user` must never cross a network in
/// clear text. A wildcard address is refused too: it listens on every interface. An IPv4-mapped address
/// (`::ffff:127.0.0.1`) is refused by name ([`listen_loopback`]).
///
/// # Errors
/// [`ServeError::Config`] naming [`LISTEN_COMPUTE_INTERNAL`], or [`LISTEN_MAPPED_ADDRESS`] for a mapped address.
pub fn check_compute_internal(addr: SocketAddr) -> Result<SocketAddr, ServeError> {
    if listen_loopback(LISTEN_COMPUTE_INTERNAL, addr)? {
        Ok(addr)
    } else {
        Err(ServeError::Config(format!(
            "{LISTEN_COMPUTE_INTERNAL}: `{addr}` is not a loopback address; the compute-internal listener is plain \
             HTTP until it serves TLS with the install's server certificate"
        )))
    }
}

/// The connection options in the file the variable `name` names (a mounted secret).
///
/// # Errors
/// [`ServeError::Config`] naming the variable when it is missing, its file unreadable or not a postgres URL; never
/// the URL itself.
pub fn database_url(
    var: impl Fn(&str) -> Option<String>,
    name: &str,
) -> Result<PgConnectOptions, ServeError> {
    let path = var(name).ok_or_else(|| ServeError::Config(format!("{name} is not set")))?;
    let text = std::fs::read_to_string(Path::new(&path))
        .map_err(|e| ServeError::Config(format!("{name}: cannot read {path}: {e}")))?;
    // The parse error may quote the URL, password included: only the variable is named.
    PgConnectOptions::from_str(text.trim())
        .map_err(|_| ServeError::Config(format!("{name}: {path} does not hold a postgres URL")))
}

/// The public listener's forwarded-address rule from [`PUBLIC_TRUSTED_PROXIES`], [`PUBLIC_FORWARDED_HEADER`] and
/// [`PUBLIC_TRUSTED_NETWORKS`].
pub(super) fn forwarded(
    var: &impl Fn(&str) -> Option<String>,
) -> Result<Option<Forwarded>, ServeError> {
    let trusted = match var(PUBLIC_TRUSTED_PROXIES) {
        None => 0,
        Some(text) => text.trim().parse::<usize>().map_err(|e| {
            ServeError::Config(format!(
                "{PUBLIC_TRUSTED_PROXIES}: `{text}` is not a count of proxies: {e}"
            ))
        })?,
    };
    let header = var(PUBLIC_FORWARDED_HEADER);
    let networks = var(PUBLIC_TRUSTED_NETWORKS);
    let Some(trusted) = NonZeroUsize::new(trusted) else {
        // A header or networks without proxies would be ignored: say so rather than serve the proxy's address for
        // every caller.
        return match (header, networks) {
            (Some(_), _) => Err(ServeError::Config(format!(
                "{PUBLIC_FORWARDED_HEADER} is set but {PUBLIC_TRUSTED_PROXIES} is not above 0"
            ))),
            (None, Some(_)) => Err(ServeError::Config(format!(
                "{PUBLIC_TRUSTED_NETWORKS} is set but {PUBLIC_TRUSTED_PROXIES} is not above 0"
            ))),
            (None, None) => Ok(None),
        };
    };
    let networks = networks
        .as_deref()
        .unwrap_or("")
        .split(',')
        .filter(|n| !n.trim().is_empty())
        .map(|n| {
            n.parse::<ProxyNetwork>()
                .map_err(|e| ServeError::Config(format!("{PUBLIC_TRUSTED_NETWORKS}: {e}")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if networks.is_empty() {
        // Without them every request would be refused, or (the old rule) a direct caller chooses its address.
        return Err(ServeError::Config(format!(
            "{PUBLIC_TRUSTED_PROXIES} is above 0 but {PUBLIC_TRUSTED_NETWORKS} names no network"
        )));
    }
    let text = header.unwrap_or_else(|| Forwarded::DEFAULT_HEADER.to_owned());
    let name = HeaderName::try_from(text.trim().to_ascii_lowercase()).map_err(|e| {
        ServeError::Config(format!(
            "{PUBLIC_FORWARDED_HEADER}: `{text}` is not a header name: {e}"
        ))
    })?;
    Ok(Some(Forwarded::new(name, trusted, networks)))
}

/// Whether [`CONTAINER_PUBLISHED_ON_LOOPBACK`] is on: `1`; unset or empty is off.
///
/// # Errors
/// [`ServeError::Config`] naming the variable for any other value.
pub(super) fn published_on_loopback(
    var: impl Fn(&str) -> Option<String>,
) -> Result<bool, ServeError> {
    match var(CONTAINER_PUBLISHED_ON_LOOPBACK).as_deref() {
        None | Some("") => Ok(false),
        Some("1") => Ok(true),
        Some(other) => Err(ServeError::Config(format!(
            "{CONTAINER_PUBLISHED_ON_LOOPBACK}: `{other}` is not `1` (unset it to turn it off)"
        ))),
    }
}

/// Whether `addr` is a loopback address (`127.0.0.0/8`, `::1`).
///
/// # Errors
/// [`ServeError::Config`] with [`LISTEN_MAPPED_ADDRESS`] naming `name` for an IPv4-mapped IPv6 address, loopback
/// or not.
pub fn listen_loopback(name: &str, addr: SocketAddr) -> Result<bool, ServeError> {
    match addr.ip() {
        IpAddr::V6(ip) if ip.to_ipv4_mapped().is_some() => Err(ServeError::Config(format!(
            "{LISTEN_MAPPED_ADDRESS}: {name}: `{addr}` is an IPv4-mapped address; give the IPv4 address itself"
        ))),
        ip => Ok(ip.is_loopback()),
    }
}

/// Refuses a plain-HTTP listener's address (public, ops) that is not loopback: `serve` has no TLS certificate
/// and key, and a session cookie, a token or a password must never cross a network in clear text. A wildcard
/// address is refused too: it listens on every interface. With `published_on_loopback`
/// ([`CONTAINER_PUBLISHED_ON_LOOPBACK`]) a non-loopback address is taken, and a warning naming the variable is
/// logged.
///
/// # Errors
/// [`ServeError::Config`] naming `name`: [`PUBLIC_BIND_NEEDS_TLS`] for a non-loopback address,
/// [`LISTEN_MAPPED_ADDRESS`] for an IPv4-mapped one.
pub fn check_plain_listener(
    name: &str,
    addr: SocketAddr,
    published_on_loopback: bool,
) -> Result<SocketAddr, ServeError> {
    if listen_loopback(name, addr)? {
        return Ok(addr);
    }
    if published_on_loopback {
        log(
            "listen_not_loopback",
            &format!(
                "{name} binds `{addr}` because {CONTAINER_PUBLISHED_ON_LOOPBACK} is set: only the compose form, \
                 whose container port is published on the host's loopback, may set it"
            ),
        );
        return Ok(addr);
    }
    Err(ServeError::Config(format!(
        "{PUBLIC_BIND_NEEDS_TLS}: {name}: `{addr}` is not a loopback address (127.0.0.0/8, ::1), and this listener \
         speaks plain HTTP: no TLS certificate and key are configured"
    )))
}
