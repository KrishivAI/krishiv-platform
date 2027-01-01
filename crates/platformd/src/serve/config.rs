// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What `serve` needs, read from the environment and checked: the addresses, the four roles' connections and the
//! folders.

use std::fmt;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use krishiv_platform_api::forwarded::Forwarded;
use krishiv_platform_api::limits::RequestLimits;
use krishiv_platform_computes::admission::Admission;
use krishiv_platform_identity::secret_ref::EnvOrFile;
use krishiv_platform_outbound::Egress;
use sqlx::postgres::PgConnectOptions;

use krishiv_platform_computes::router_stream::is_domain;

use super::ServeError;
use super::listeners::{check_plain_listener, forwarded, listen_loopback, published_on_loopback};
use crate::backup::targets::BackupSettings;
use crate::compute_loop::Computes;
use crate::config::console_url;
use crate::managed::{STORAGE_ROOT, StorageRoot};
use crate::object_store::ObjectStoreConfig;
use crate::programs_tls::ProgramsTlsConfig;
use crate::root_key::RootKeyFiles;
use crate::sandbox_loop::SandboxSettings;
use crate::sandbox_wall;
use crate::settings_file::{ComputeSettings, JobSettings, MailSettings, Settings};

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
/// The install's router domain (`computes.md`, `router.md`), lower case without a leading dot; optional. Set, the
/// program-internal listeners serve `krishiv-router`'s table stream and wake call; unset or empty, they do not.
pub const ROUTER_DOMAIN: &str = "KRISHIV_ROUTER_DOMAIN";
/// The user id `krishiv-router` runs as on the program-internal socket, which proves it there as the router;
/// optional, and only with [`ROUTER_DOMAIN`] and [`LISTEN_PROGRAMS`]. The socket's group must let it connect. A
/// router that reaches `platformd` over TLS needs no user id.
pub const PROGRAMS_ROUTER_UID: &str = "KRISHIV_PROGRAMS_ROUTER_UID";

/// The user id the data plane's role `external` runs as on the program-internal socket, which proves it there; optional,
/// and only with [`LISTEN_PROGRAMS`]. Unset: no program takes the tests of connections, unless one comes over TLS.
pub const PROGRAMS_EXTERNAL_UID: &str = "KRISHIV_PROGRAMS_EXTERNAL_UID";

/// The compute-internal listener's address ([`crate::compute_internal`]); unset or empty: no such listener. A
/// loopback address only ([`check_compute_internal`]): the listener is plain HTTP until it presents TA4.20's
/// server certificate.
pub const LISTEN_COMPUTE_INTERNAL: &str = "KRISHIV_LISTEN_COMPUTE_INTERNAL";

/// The program-internal TLS listener's address ([`crate::programs_tls`]); unset or empty: no such listener. Any
/// address but an IPv4-mapped one or one another listener has; needs [`AUTHORITY_DIR`].
pub const LISTEN_PROGRAMS_TLS: &str = "KRISHIV_LISTEN_PROGRAMS_TLS";

/// The program TLS listener's server-certificate names: comma-separated DNS names, at least one.
pub const LISTEN_PROGRAMS_TLS_NAMES: &str = "KRISHIV_LISTEN_PROGRAMS_TLS_NAMES";

/// An absolute path `platformd` writes the install root's PEM to (mode 0444, by a rename) each time it reads or
/// makes the install authority, for the router to trust the program TLS listener with; optional, and only with
/// [`LISTEN_PROGRAMS_TLS`].
pub const INSTALL_ROOT_FILE: &str = "KRISHIV_INSTALL_ROOT_FILE";

/// The install authority's directory (`computes.md` section 6.8), under `platformd`'s data directory and
/// readable by its user only; optional (unset or empty: no authority, and no program certificate for the engine
/// calls). The first start or first use after `init` that finds no authority and no record of one makes it, with
/// an `install_authority.create` record; one that does not read, is missing or is not the recorded one stops the
/// start, never replaced ([`crate::install_authority`]).
pub const AUTHORITY_DIR: &str = "KRISHIV_AUTHORITY_DIR";

/// The sample bundle's folder (`deploy/samples/build.sh`'s output: `<dir>/<table>/*.parquet`); optional. Set, it
/// must open ([`DirBundle::open`](krishiv_platform_catalog::samples::bundle::DirBundle::open)) and needs
/// [`STORAGE_ROOT`], or the start stops; unset or empty, the console's "Load sample data" ends `failed` (no files)
/// and nothing else changes.
pub const SAMPLES_DIR: &str = "KRISHIV_SAMPLES_DIR";

/// The folder where MCP tool calls wait to be written to the activity table; unset, none is recorded.
pub const MCP_SPOOL_DIR: &str = "KRISHIV_MCP_SPOOL_DIR";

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

/// `serve`'s settings for `krishiv-router`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouterSettings {
    /// The install's router domain ([`ROUTER_DOMAIN`]).
    pub domain: String,
    /// The router's user id on the program-internal socket ([`PROGRAMS_ROUTER_UID`]).
    pub socket_uid: Option<u32>,
}

/// What `serve` needs: the four roles' connections, the two addresses and the object store.
///
/// The rule for the public and ops listeners is checked by [`ServeConfig::from_vars`], which `platformd serve` goes
/// through; for a config built by hand, as in the tests, [`start`](super::start) checks the compute-internal rules
/// only.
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
    /// The program TLS listener ([`LISTEN_PROGRAMS_TLS`]); `None`: no such listener.
    pub programs_tls: Option<ProgramsTlsConfig>,
    /// The router's routes ([`ROUTER_DOMAIN`]); `None`: not served.
    pub router: Option<RouterSettings>,
    /// The user id of the data plane's role `external` ([`PROGRAMS_EXTERNAL_UID`]); `None`: it has no way in by the
    /// socket.
    pub external_uid: Option<u32>,
    /// The install authority's directory ([`AUTHORITY_DIR`]); `None`: no authority.
    pub authority_dir: Option<PathBuf>,
    /// The root key files of the install's secrets; none, no secrets store.
    pub root_key: Option<RootKeyFiles>,
    /// The compute loop's settings ([`crate::compute_loop::Computes`]); `None`: no compute loop.
    pub computes: Option<Computes>,
    /// The sandbox manager's settings over `local-process` ([`crate::sandbox_loop`]); `None`: no manager, so a
    /// sandbox asked to start stays starting.
    pub sandboxes: Option<SandboxSettings>,
    /// The managed storage root ([`crate::managed::STORAGE_ROOT`]); `None`: the Iceberg commit path refuses every
    /// commit, and the start logs a warning.
    pub storage_root: Option<StorageRoot>,
    /// The sample bundle's folder ([`SAMPLES_DIR`]); `None`: no bundle.
    pub samples_dir: Option<PathBuf>,
    /// The MCP's activity spool ([`MCP_SPOOL_DIR`]); `None`: tool calls are not recorded.
    pub mcp_spool_dir: Option<PathBuf>,
    /// `[admission]` of the settings file ([`crate::settings_file::SETTINGS_FILE`]).
    pub admission: Admission,
    /// `[backup]` of the settings file: where backups may go.
    pub backup: BackupSettings,
    /// `[compute]` of the settings file: the rates of the compute sizes.
    pub compute: ComputeSettings,
    /// `[limits]` of the settings file: the request points.
    pub limits: RequestLimits,
    /// `[jobs]` of the same file.
    pub jobs: JobSettings,
    /// `[mail]` of the same file.
    pub mail: MailSettings,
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
            .field("programs_tls", &self.programs_tls)
            .field("router", &self.router)
            .field("external_uid", &self.external_uid)
            .field("authority_dir", &self.authority_dir)
            .field("root_key", &self.root_key)
            .field("computes", &self.computes)
            .field("storage_root", &self.storage_root)
            .field("samples_dir", &self.samples_dir)
            .field("mcp_spool_dir", &self.mcp_spool_dir)
            .field("admission", &self.admission)
            .field("backup", &self.backup)
            .field("limits", &self.limits)
            .field("jobs", &self.jobs)
            .field("mail", &self.mail)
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
        let sandboxes = SandboxSettings::from_vars(&var)?;
        if let Some(computes) = &computes
            && authority_dir.is_none()
        {
            return Err(ServeError::Config(format!(
                "{} is set but {AUTHORITY_DIR} is not: members are given the install authority's trust",
                computes.selector()
            )));
        }
        let listening = var(LISTEN_COMPUTE_INTERNAL).is_some_and(|a| !a.is_empty());
        Computes::check_access_check(computes.as_ref(), listening)?;
        let published = published_on_loopback(&var)?;
        let public = check_plain_listener(LISTEN_PUBLIC, addr(LISTEN_PUBLIC)?, published)?;
        let ops = check_plain_listener(LISTEN_OPS, addr(LISTEN_OPS)?, published)?;
        let compute_internal = match var(LISTEN_COMPUTE_INTERNAL).filter(|a| !a.is_empty()) {
            Some(_) => Some(check_compute_internal(addr(LISTEN_COMPUTE_INTERNAL)?)?),
            None => None,
        };
        let mut others = vec![(LISTEN_PUBLIC, public), (LISTEN_OPS, ops)];
        others.extend(compute_internal.map(|a| (LISTEN_COMPUTE_INTERNAL, a)));
        let programs_tls = ProgramsTlsConfig::from_vars(&var, &others, authority_dir.is_some())?;
        let object_store = ObjectStoreConfig::from_vars(&var)?;
        let bad_root = |e: String| ServeError::Config(format!("{STORAGE_ROOT}: {e}"));
        let storage_root = var(STORAGE_ROOT)
            .filter(|root| !root.is_empty())
            .map(|root| StorageRoot::parse(&root))
            .transpose()
            .map_err(bad_root)?;
        if let Some(root) = &storage_root {
            root.check_store(object_store.as_ref()).map_err(bad_root)?;
        }
        let settings = Settings::from_vars(&var)?;
        let router = router_settings(&var)?;
        let mut config = Self {
            app: url(APP_URL_FILE)?,
            cross_org: url(XORG_URL_FILE)?,
            position: url(POSITION_URL_FILE)?,
            housekeeping: url(HOUSEKEEPING_URL_FILE)?,
            public,
            ops,
            object_store,
            // An empty value is unset, as a shell's `KRISHIV_CONSOLE_DIR=` means.
            console_dir: var(CONSOLE_DIR)
                .filter(|dir| !dir.is_empty())
                .map(PathBuf::from),
            forwarded: forwarded(&var)?,
            console_url: console_url(&var).map_err(|e| ServeError::Config(e.to_string()))?,
            programs_socket: var(LISTEN_PROGRAMS)
                .filter(|path| !path.is_empty())
                .map(PathBuf::from),
            compute_internal,
            programs_tls,
            external_uid: external_uid(&var, router.as_ref().and_then(|r| r.socket_uid))?,
            router,
            authority_dir,
            root_key: RootKeyFiles::from_vars(&var).map_err(ServeError::Config)?,
            sandboxes,
            computes,
            storage_root,
            samples_dir: var(SAMPLES_DIR)
                .filter(|dir| !dir.is_empty())
                .map(PathBuf::from),
            mcp_spool_dir: var(MCP_SPOOL_DIR)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            admission: settings.admission,
            backup: settings.backup,
            compute: settings.compute,
            limits: settings.limits,
            jobs: settings.jobs,
            mail: settings.mail,
            egress: Egress::from_vars(&var).map_err(|e| ServeError::Config(e.to_string()))?,
            oidc_secrets: EnvOrFile::from_vars(&var),
        };
        // The ports to keep sandboxes off follow from every other setting.
        let ports = match &config.sandboxes {
            Some(SandboxSettings::Docker(docker)) => {
                sandbox_wall::wall_ports(docker.install, &config, &docker.extra_ports)?
            }
            Some(SandboxSettings::Local(_)) | None => Vec::new(),
        };
        if let Some(SandboxSettings::Docker(docker)) = &mut config.sandboxes {
            docker.wall_ports = ports;
        }
        Ok(config)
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

/// The user id in `name` of a program on the program-internal socket. Never `platformd`'s own: that would prove every one
/// of its own calls there to be the other program's.
fn peer_uid(
    var: &impl Fn(&str) -> Option<String>,
    name: &str,
    program: &str,
) -> Result<Option<u32>, ServeError> {
    let Some(text) = var(name).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    let uid = text
        .parse::<u32>()
        .map_err(|_| ServeError::Config(format!("{name} is not a user id")))?;
    if uid == rustix::process::geteuid().as_raw() {
        return Err(ServeError::Config(format!(
            "{name} is platformd's own user id; the {program} needs its own"
        )));
    }
    Ok(Some(uid))
}

/// [`ServeConfig::external_uid`] from the environment; `router` is the router's user id.
fn external_uid(
    var: &impl Fn(&str) -> Option<String>,
    router: Option<u32>,
) -> Result<Option<u32>, ServeError> {
    let uid = peer_uid(var, PROGRAMS_EXTERNAL_UID, "role `external`")?;
    if uid.is_some() && uid == router {
        return Err(ServeError::Config(format!(
            "{PROGRAMS_EXTERNAL_UID} is the router's user id ({PROGRAMS_ROUTER_UID}); each program needs its own"
        )));
    }
    if uid.is_some() && var(LISTEN_PROGRAMS).is_none_or(|path| path.is_empty()) {
        return Err(ServeError::Config(format!(
            "{PROGRAMS_EXTERNAL_UID} is set but {LISTEN_PROGRAMS} is not"
        )));
    }
    Ok(uid)
}

/// [`ServeConfig::router`] from the environment.
fn router_settings(
    var: &impl Fn(&str) -> Option<String>,
) -> Result<Option<RouterSettings>, ServeError> {
    let set = |name| var(name).filter(|v| !v.is_empty());
    let socket_uid = peer_uid(var, PROGRAMS_ROUTER_UID, "router")?;
    let domain = set(ROUTER_DOMAIN);
    if domain.as_deref().is_some_and(|d| !is_domain(d)) {
        return Err(ServeError::Config(format!(
            "{ROUTER_DOMAIN} is not a lower-case domain"
        )));
    }
    if socket_uid.is_some() && (domain.is_none() || set(LISTEN_PROGRAMS).is_none()) {
        return Err(ServeError::Config(format!(
            "{PROGRAMS_ROUTER_UID} is set but {ROUTER_DOMAIN} and {LISTEN_PROGRAMS} are not both set"
        )));
    }
    Ok(domain.map(|domain| RouterSettings { domain, socket_uid }))
}
